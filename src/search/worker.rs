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

struct RunningSearchWorker {
    request_tx: Sender<WorkerRequest>,
    thread: Option<JoinHandle<()>>,
}

pub struct SearchWorker {
    sink: Arc<dyn SearchEventSink>,
    active_job_id: Arc<AtomicU64>,
    running: Option<RunningSearchWorker>,
}

impl SearchWorker {
    pub fn new(sink: Arc<dyn SearchEventSink>) -> Self {
        Self {
            sink,
            active_job_id: Arc::new(AtomicU64::new(0)),
            running: None,
        }
    }

    fn ensure_started(&mut self) -> &Sender<WorkerRequest> {
        if self.running.is_none() {
            let (request_tx, request_rx) = mpsc::channel();
            let sink = Arc::clone(&self.sink);
            let job_counter = Arc::clone(&self.active_job_id);
            let thread = thread::Builder::new()
                .name("pvf-search".to_string())
                .spawn(move || worker_main(request_rx, sink, job_counter))
                .expect("search worker thread should spawn");
            self.running = Some(RunningSearchWorker {
                request_tx,
                thread: Some(thread),
            });
        }
        &self
            .running
            .as_ref()
            .expect("search worker should be running")
            .request_tx
    }

    pub fn submit(
        &mut self,
        doc: Arc<PdfDocument>,
        query: impl Into<String>,
        matcher: SearchMatcherKind,
    ) -> u64 {
        let job_id = self.active_job_id.fetch_add(1, Ordering::AcqRel) + 1;
        let query = query.into();
        let _ = self
            .ensure_started()
            .send(WorkerRequest::Query(SearchQueryJob {
                job_id,
                doc,
                query,
                matcher,
            }));
        job_id
    }

    pub fn cancel(&mut self) {
        self.active_job_id.fetch_add(1, Ordering::AcqRel);
    }

    pub fn prewarm(&mut self, doc: Arc<PdfDocument>) {
        let _ = self.ensure_started().send(WorkerRequest::Prewarm(doc));
    }

    pub fn evict_doc(&mut self, epoch: DocEpoch) {
        if let Some(running) = &self.running {
            let _ = running.request_tx.send(WorkerRequest::EvictDoc(epoch));
        }
    }
}

impl Drop for SearchWorker {
    fn drop(&mut self) {
        self.active_job_id.fetch_add(1, Ordering::AcqRel);
        if let Some(mut running) = self.running.take() {
            let _ = running.request_tx.send(WorkerRequest::Shutdown);
            if let Some(thread) = running.thread.take() {
                let _ = thread.join();
            }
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

enum PrewarmOutcome {
    Completed,
    Preempted,
    Aborted,
    Shutdown,
}

struct SearchWorkerState {
    pending: PendingRequests,
    page_cache: SearchPageCache,
    prewarm_finished: HashSet<DocEpoch>,
    evicted_epochs: HashSet<DocEpoch>,
}

impl SearchWorkerState {
    fn new() -> Self {
        Self {
            pending: PendingRequests::default(),
            page_cache: SearchPageCache::new(),
            prewarm_finished: HashSet::new(),
            evicted_epochs: HashSet::new(),
        }
    }

    fn queue_request(&mut self, request: WorkerRequest) -> Control {
        match request {
            WorkerRequest::Query(job) => {
                if !self.evicted_epochs.contains(&job.doc.epoch()) {
                    self.pending.query = Some(job);
                }
                Control::Continue
            }
            WorkerRequest::Prewarm(doc) => {
                if !self.evicted_epochs.contains(&doc.epoch()) {
                    self.pending.prewarm = Some(doc);
                }
                Control::Continue
            }
            WorkerRequest::EvictDoc(epoch) => {
                self.evict_epoch(epoch);
                Control::Continue
            }
            WorkerRequest::Shutdown => Control::Shutdown,
        }
    }

    fn evict_epoch(&mut self, epoch: DocEpoch) {
        self.evicted_epochs.insert(epoch);
        self.page_cache.evict_epoch(epoch);
        self.prewarm_finished.remove(&epoch);
        if self
            .pending
            .prewarm
            .as_ref()
            .is_some_and(|doc| doc.epoch() == epoch)
        {
            self.pending.prewarm = None;
        }
        if self
            .pending
            .query
            .as_ref()
            .is_some_and(|job| job.doc.epoch() == epoch)
        {
            self.pending.query = None;
        }
    }

    fn drain_requests(&mut self, request_rx: &Receiver<WorkerRequest>) -> Control {
        loop {
            match request_rx.try_recv() {
                Ok(request) => {
                    if matches!(self.queue_request(request), Control::Shutdown) {
                        return Control::Shutdown;
                    }
                }
                Err(TryRecvError::Disconnected) => return Control::Shutdown,
                Err(TryRecvError::Empty) => return Control::Continue,
            }
        }
    }

    fn prewarm_pages(
        &mut self,
        doc: &PdfDocument,
        request_rx: &Receiver<WorkerRequest>,
    ) -> PrewarmOutcome {
        let epoch = doc.epoch();
        let total_pages = doc.page_count();
        let mut text_ctx = doc.text_extract_context();

        for page in 0..total_pages {
            if matches!(self.drain_requests(request_rx), Control::Shutdown) {
                return PrewarmOutcome::Shutdown;
            }
            if self.evicted_epochs.contains(&epoch) || self.pending.prewarm.is_some() {
                return PrewarmOutcome::Aborted;
            }
            if self.pending.query.is_some() {
                return PrewarmOutcome::Preempted;
            }
            if self.page_cache.get(epoch, page).is_some() {
                continue;
            }
            if let Ok(text_page) = text_ctx.extract_text_page(page) {
                let text_page = Arc::new(text_page);
                if !self
                    .page_cache
                    .try_insert_without_eviction(epoch, page, text_page)
                {
                    return PrewarmOutcome::Completed;
                }
            }
        }

        PrewarmOutcome::Completed
    }

    fn run_prewarm(
        &mut self,
        doc: Arc<PdfDocument>,
        request_rx: &Receiver<WorkerRequest>,
    ) -> Control {
        let epoch = doc.epoch();
        if self.evicted_epochs.contains(&epoch) || self.prewarm_finished.contains(&epoch) {
            return Control::Continue;
        }

        match self.prewarm_pages(&doc, request_rx) {
            PrewarmOutcome::Completed => {
                self.prewarm_finished.insert(epoch);
                Control::Continue
            }
            PrewarmOutcome::Preempted => {
                self.pending.prewarm = Some(doc);
                Control::Continue
            }
            PrewarmOutcome::Aborted => Control::Continue,
            PrewarmOutcome::Shutdown => Control::Shutdown,
        }
    }

    fn run_query(
        &mut self,
        job: SearchQueryJob,
        request_rx: &Receiver<WorkerRequest>,
        sink: &Arc<dyn SearchEventSink>,
        active_job_id: &AtomicU64,
    ) -> Control {
        let doc_epoch = job.doc.epoch();
        if self.evicted_epochs.contains(&doc_epoch) {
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
            if matches!(self.drain_requests(request_rx), Control::Shutdown) {
                return Control::Shutdown;
            }
            if self.evicted_epochs.contains(&doc_epoch)
                || active_job_id.load(Ordering::Acquire) != job.job_id
                || self.pending.query.is_some()
            {
                return Control::Continue;
            }

            let text_page = match self.page_cache.get(doc_epoch, page) {
                Some(page_data) => Ok(page_data),
                None => text_ctx.extract_text_page(page).map(|extracted| {
                    let page_data = Arc::new(extracted);
                    self.page_cache.try_insert_without_eviction(
                        doc_epoch,
                        page,
                        Arc::clone(&page_data),
                    );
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
}

fn worker_main(
    request_rx: Receiver<WorkerRequest>,
    sink: Arc<dyn SearchEventSink>,
    active_job_id: Arc<AtomicU64>,
) {
    let mut state = SearchWorkerState::new();

    loop {
        if let Some(job) = state.pending.query.take() {
            match state.run_query(job, &request_rx, &sink, &active_job_id) {
                Control::Continue => continue,
                Control::Shutdown => break,
            }
        }

        if let Some(doc) = state.pending.prewarm.take() {
            match state.run_prewarm(doc, &request_rx) {
                Control::Continue => continue,
                Control::Shutdown => break,
            }
        }

        match request_rx.recv() {
            Ok(request) => {
                if matches!(state.queue_request(request), Control::Shutdown) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc;

    use crate::pdf::test_support::doc_from_text_pages;
    use crate::search::SearchMatcherKind;
    use crate::search::state::SearchEvent;

    use super::{SearchEventSink, SearchQueryJob, SearchWorkerState, WorkerRequest};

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

        let mut state = SearchWorkerState::new();
        state.run_prewarm(Arc::clone(&doc1), &rx);

        assert!(state.evicted_epochs.contains(&doc1.epoch()));
        assert!(!state.prewarm_finished.contains(&doc1.epoch()));
        assert!(state.page_cache.get(doc1.epoch(), 0).is_none());
        assert_eq!(
            state.pending.prewarm.as_ref().map(|d| d.epoch()),
            Some(doc2.epoch())
        );

        let sink: Arc<dyn SearchEventSink> =
            Arc::new(CollectSink(std::sync::Mutex::new(Vec::new())));
        let active_id = AtomicU64::new(1);
        state.run_query(
            SearchQueryJob {
                job_id: 1,
                doc: Arc::clone(&doc1),
                query: "alpha".to_string(),
                matcher: SearchMatcherKind::ContainsInsensitive,
            },
            &rx,
            &sink,
            &active_id,
        );
        assert!(state.page_cache.get(doc1.epoch(), 0).is_none());
    }
}
