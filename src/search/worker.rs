use std::collections::HashSet;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

use crate::cache::{BudgetedLruCache, CacheLimits};
use crate::pdf::{DocEpoch, PdfDocument, TextGlyph, TextPage};
use crate::viewport::PageIndex;

use super::SearchMatcherKind;
use super::matcher::{locate_page_matches, prepare_query};
use super::state::{SearchEvent, SearchPageHit};

#[derive(Clone)]
pub struct SearchQueryJob {
    pub job_id: u64,
    pub doc: Arc<PdfDocument>,
    pub query: String,
    pub matcher: SearchMatcherKind,
}

enum WorkerRequest {
    Query(SearchQueryJob),
    Prewarm(Arc<PdfDocument>),
    EvictDoc(DocEpoch),
    Shutdown,
}

pub trait SearchEventSink: Send + Sync + 'static {
    fn send(&self, event: SearchEvent);
}

pub struct SearchWorker {
    request_tx: Sender<WorkerRequest>,
    active_job_id: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl SearchWorker {
    pub fn spawn(sink: Arc<dyn SearchEventSink>) -> Self {
        let (request_tx, request_rx) = mpsc::channel();
        let active_job_id = Arc::new(AtomicU64::new(0));
        let job_counter = Arc::clone(&active_job_id);
        let thread = thread::Builder::new()
            .name("pvf-search".to_string())
            .spawn(move || worker_main(request_rx, sink, job_counter))
            .expect("search worker thread should spawn");

        Self {
            request_tx,
            active_job_id,
            thread: Some(thread),
        }
    }

    pub fn submit(
        &mut self,
        doc: Arc<PdfDocument>,
        query: impl Into<String>,
        matcher: SearchMatcherKind,
    ) -> u64 {
        let job_id = self.active_job_id.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.request_tx.send(WorkerRequest::Query(SearchQueryJob {
            job_id,
            doc,
            query: query.into(),
            matcher,
        }));
        job_id
    }

    pub fn cancel(&mut self) {
        self.active_job_id.fetch_add(1, Ordering::AcqRel);
    }

    pub fn prewarm(&mut self, doc: Arc<PdfDocument>) {
        let _ = self.request_tx.send(WorkerRequest::Prewarm(doc));
    }

    pub fn evict_doc(&mut self, epoch: DocEpoch) {
        let _ = self.request_tx.send(WorkerRequest::EvictDoc(epoch));
    }
}

impl Drop for SearchWorker {
    fn drop(&mut self) {
        self.active_job_id.fetch_add(1, Ordering::AcqRel);
        let _ = self.request_tx.send(WorkerRequest::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CacheKey {
    epoch: DocEpoch,
    page: usize,
}

struct SearchPageCache {
    pages: BudgetedLruCache<CacheKey, Arc<TextPage>>,
}

impl SearchPageCache {
    const DEFAULT_MAX_ENTRIES: usize = 16_384;
    const DEFAULT_MEMORY_BUDGET_BYTES: usize = 16 * 1024 * 1024;

    fn new() -> Self {
        Self {
            pages: BudgetedLruCache::new(CacheLimits::new(
                Self::DEFAULT_MAX_ENTRIES,
                Self::DEFAULT_MEMORY_BUDGET_BYTES,
            )),
        }
    }

    fn get(&mut self, epoch: DocEpoch, page: usize) -> Option<Arc<TextPage>> {
        self.pages.get(&CacheKey { epoch, page }).map(Arc::clone)
    }

    fn try_insert_without_eviction(
        &mut self,
        epoch: DocEpoch,
        page: usize,
        text_page: Arc<TextPage>,
    ) -> bool {
        let bytes = size_of::<TextPage>() + text_page.glyphs.capacity() * size_of::<TextGlyph>();
        self.pages
            .try_insert_without_eviction(CacheKey { epoch, page }, text_page, bytes)
    }

    fn evict_epoch(&mut self, epoch: DocEpoch) {
        self.pages.remove_where(|key, _| key.epoch == epoch);
    }
}

#[derive(Default)]
struct PendingRequests {
    query: Option<SearchQueryJob>,
    prewarm: Option<Arc<PdfDocument>>,
}

enum Control {
    Continue,
    Shutdown,
}

fn worker_main(
    request_rx: Receiver<WorkerRequest>,
    sink: Arc<dyn SearchEventSink>,
    active_job_id: Arc<AtomicU64>,
) {
    let mut pending = PendingRequests::default();
    let mut page_cache = SearchPageCache::new();
    let mut prewarm_finished = HashSet::<DocEpoch>::new();
    let mut evicted_epochs = HashSet::<DocEpoch>::new();

    loop {
        if let Some(job) = pending.query.take() {
            match run_query(
                job,
                &request_rx,
                &sink,
                &active_job_id,
                &mut pending,
                &mut page_cache,
                &mut prewarm_finished,
                &mut evicted_epochs,
            ) {
                Control::Continue => continue,
                Control::Shutdown => break,
            }
        }

        if let Some(doc) = pending.prewarm.take() {
            match run_prewarm(
                doc,
                &request_rx,
                &mut pending,
                &mut page_cache,
                &mut prewarm_finished,
                &mut evicted_epochs,
            ) {
                Control::Continue => continue,
                Control::Shutdown => break,
            }
        }

        match request_rx.recv() {
            Ok(WorkerRequest::Query(job)) => {
                if !evicted_epochs.contains(&job.doc.epoch()) {
                    pending.query = Some(job);
                }
            }
            Ok(WorkerRequest::Prewarm(doc)) => {
                if !evicted_epochs.contains(&doc.epoch()) {
                    pending.prewarm = Some(doc);
                }
            }
            Ok(WorkerRequest::EvictDoc(epoch)) => {
                evict_epoch(
                    epoch,
                    &mut pending,
                    &mut page_cache,
                    &mut prewarm_finished,
                    &mut evicted_epochs,
                );
            }
            Ok(WorkerRequest::Shutdown) | Err(_) => break,
        }
    }
}

fn evict_epoch(
    epoch: DocEpoch,
    pending: &mut PendingRequests,
    page_cache: &mut SearchPageCache,
    prewarm_finished: &mut HashSet<DocEpoch>,
    evicted_epochs: &mut HashSet<DocEpoch>,
) {
    evicted_epochs.insert(epoch);
    page_cache.evict_epoch(epoch);
    prewarm_finished.remove(&epoch);
    if pending
        .prewarm
        .as_ref()
        .is_some_and(|doc| doc.epoch() == epoch)
    {
        pending.prewarm = None;
    }
    if pending
        .query
        .as_ref()
        .is_some_and(|job| job.doc.epoch() == epoch)
    {
        pending.query = None;
    }
}

fn drain_requests(
    request_rx: &Receiver<WorkerRequest>,
    pending: &mut PendingRequests,
    page_cache: &mut SearchPageCache,
    prewarm_finished: &mut HashSet<DocEpoch>,
    evicted_epochs: &mut HashSet<DocEpoch>,
) -> Control {
    loop {
        match request_rx.try_recv() {
            Ok(WorkerRequest::Query(job)) => {
                if !evicted_epochs.contains(&job.doc.epoch()) {
                    pending.query = Some(job);
                }
            }
            Ok(WorkerRequest::Prewarm(doc)) => {
                if !evicted_epochs.contains(&doc.epoch()) {
                    pending.prewarm = Some(doc);
                }
            }
            Ok(WorkerRequest::EvictDoc(epoch)) => {
                evict_epoch(epoch, pending, page_cache, prewarm_finished, evicted_epochs);
            }
            Ok(WorkerRequest::Shutdown) | Err(TryRecvError::Disconnected) => {
                return Control::Shutdown;
            }
            Err(TryRecvError::Empty) => return Control::Continue,
        }
    }
}

fn run_prewarm(
    doc: Arc<PdfDocument>,
    request_rx: &Receiver<WorkerRequest>,
    pending: &mut PendingRequests,
    page_cache: &mut SearchPageCache,
    prewarm_finished: &mut HashSet<DocEpoch>,
    evicted_epochs: &mut HashSet<DocEpoch>,
) -> Control {
    let epoch = doc.epoch();
    if evicted_epochs.contains(&epoch) || prewarm_finished.contains(&epoch) {
        return Control::Continue;
    }

    let total_pages = doc.page_count();
    let prewarm_completed = {
        let mut text_ctx = doc.text_extract_context();
        let mut completed = true;
        for page in 0..total_pages {
            match drain_requests(
                request_rx,
                pending,
                page_cache,
                prewarm_finished,
                evicted_epochs,
            ) {
                Control::Shutdown => return Control::Shutdown,
                Control::Continue => {
                    if evicted_epochs.contains(&epoch) || pending.prewarm.is_some() {
                        return Control::Continue;
                    }
                    if pending.query.is_some() {
                        completed = false;
                        break;
                    }
                }
            }

            if page_cache.get(epoch, page).is_some() {
                continue;
            }

            if let Ok(text_page) = text_ctx.extract_text_page(page) {
                let text_page = Arc::new(text_page);
                if !page_cache.try_insert_without_eviction(epoch, page, text_page) {
                    prewarm_finished.insert(epoch);
                    return Control::Continue;
                }
            }
        }
        completed
    };

    if !prewarm_completed {
        pending.prewarm = Some(doc);
        return Control::Continue;
    }

    prewarm_finished.insert(epoch);
    Control::Continue
}

#[expect(clippy::too_many_arguments)]
fn run_query(
    job: SearchQueryJob,
    request_rx: &Receiver<WorkerRequest>,
    sink: &Arc<dyn SearchEventSink>,
    active_job_id: &AtomicU64,
    pending: &mut PendingRequests,
    page_cache: &mut SearchPageCache,
    prewarm_finished: &mut HashSet<DocEpoch>,
    evicted_epochs: &mut HashSet<DocEpoch>,
) -> Control {
    let doc_epoch = job.doc.epoch();
    if evicted_epochs.contains(&doc_epoch) {
        return Control::Continue;
    }
    let prepared = prepare_query(&job.query, job.matcher);
    if prepared.is_empty() {
        sink.send(SearchEvent::Completed {
            doc_epoch,
            job_id: job.job_id,
            hits: Vec::new(),
            highlight_unavailable: false,
        });
        return Control::Continue;
    }

    let total_pages = job.doc.page_count();
    let mut text_ctx = job.doc.text_extract_context();
    let mut hits = Vec::new();
    let mut highlight_unavailable = false;

    for page in 0..total_pages {
        if active_job_id.load(Ordering::Acquire) != job.job_id {
            return Control::Continue;
        }
        if matches!(
            drain_requests(
                request_rx,
                pending,
                page_cache,
                prewarm_finished,
                evicted_epochs,
            ),
            Control::Shutdown
        ) {
            return Control::Shutdown;
        }
        if evicted_epochs.contains(&doc_epoch)
            || active_job_id.load(Ordering::Acquire) != job.job_id
            || pending.query.is_some()
        {
            return Control::Continue;
        }

        let text_page = match page_cache.get(doc_epoch, page) {
            Some(page_data) => Ok(page_data),
            None => text_ctx.extract_text_page(page).map(|extracted| {
                let page_data = Arc::new(extracted);
                page_cache.try_insert_without_eviction(doc_epoch, page, Arc::clone(&page_data));
                page_data
            }),
        };

        let mut newly_found = None;
        match text_page {
            Ok(page_data) => {
                let (occurrences, page_highlight_unavailable) =
                    locate_page_matches(page_data.as_ref(), &prepared, job.matcher);
                highlight_unavailable |= page_highlight_unavailable;
                if !occurrences.is_empty() {
                    let hit = SearchPageHit {
                        page: PageIndex::new(page),
                        occurrences,
                    };
                    newly_found = Some(hit.clone());
                    hits.push(hit);
                }
            }
            Err(_) => {
                sink.send(SearchEvent::PageSkipped {
                    doc_epoch,
                    job_id: job.job_id,
                });
            }
        }

        if newly_found.is_some() {
            sink.send(SearchEvent::Progress {
                doc_epoch,
                job_id: job.job_id,
                hit_pages: hits.len(),
                new_hit: newly_found,
            });
        }
    }

    if active_job_id.load(Ordering::Acquire) == job.job_id {
        sink.send(SearchEvent::Completed {
            doc_epoch,
            job_id: job.job_id,
            hits,
            highlight_unavailable,
        });
    }

    Control::Continue
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc;

    use crate::pdf::test_support::doc_from_text_pages;
    use crate::search::SearchMatcherKind;
    use crate::search::state::SearchEvent;

    use super::{
        PendingRequests, SearchEventSink, SearchPageCache, SearchQueryJob, WorkerRequest,
        run_prewarm, run_query,
    };

    struct CollectSink(std::sync::Mutex<Vec<SearchEvent>>);

    impl SearchEventSink for CollectSink {
        fn send(&self, event: SearchEvent) {
            self.0.lock().expect("sink").push(event);
        }
    }

    #[test]
    fn evicted_doc_aborts_prewarm_and_ignores_stale_requests() {
        let doc1 = doc_from_text_pages(&["alpha", "beta"]);
        let doc2 = doc_from_text_pages(&["gamma"]);
        let (tx, rx) = mpsc::channel();
        tx.send(WorkerRequest::Prewarm(Arc::clone(&doc2)))
            .expect("send doc2");
        tx.send(WorkerRequest::EvictDoc(doc1.epoch()))
            .expect("send evict");

        let mut pending = PendingRequests::default();
        let mut cache = SearchPageCache::new();
        let mut finished = HashSet::new();
        let mut evicted = HashSet::new();

        run_prewarm(
            Arc::clone(&doc1),
            &rx,
            &mut pending,
            &mut cache,
            &mut finished,
            &mut evicted,
        );

        assert!(evicted.contains(&doc1.epoch()));
        assert!(!finished.contains(&doc1.epoch()));
        assert!(cache.get(doc1.epoch(), 0).is_none());
        assert_eq!(
            pending.prewarm.as_ref().map(|d| d.epoch()),
            Some(doc2.epoch())
        );

        let sink: Arc<dyn SearchEventSink> =
            Arc::new(CollectSink(std::sync::Mutex::new(Vec::new())));
        let active_id = AtomicU64::new(1);
        run_query(
            SearchQueryJob {
                job_id: 1,
                doc: Arc::clone(&doc1),
                query: "alpha".to_string(),
                matcher: SearchMatcherKind::ContainsInsensitive,
            },
            &rx,
            &sink,
            &active_id,
            &mut pending,
            &mut cache,
            &mut finished,
            &mut evicted,
        );
        assert!(cache.get(doc1.epoch(), 0).is_none());
    }
}
