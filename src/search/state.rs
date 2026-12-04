use std::sync::Arc;

use crate::pdf::{DocEpoch, PdfDocument, PdfRect};
use crate::viewport::PageIndex;

use super::SearchMatcherKind;
use super::highlight::{HighlightSpan, HighlightStyle, PageHighlight};
use super::worker::SearchWorker;

#[derive(Debug, Clone, PartialEq)]
pub struct SearchOccurrence {
    pub match_start: usize,
    pub match_end: usize,
    pub rects: Vec<PdfRect>,
    pub snippet: String,
    pub snippet_match_start: Option<usize>,
    pub snippet_match_end: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchPageHit {
    pub page: PageIndex,
    pub occurrences: Vec<SearchOccurrence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPaletteEntry {
    pub id: String,
    pub page: PageIndex,
    pub occurrence_index: usize,
    pub snippet: String,
    pub match_start: Option<usize>,
    pub match_end: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SearchEvent {
    Progress {
        doc_epoch: DocEpoch,
        job_id: u64,
        scanned_pages: usize,
        total_pages: usize,
        hit_pages: usize,
        new_hit: Option<SearchPageHit>,
    },
    Completed {
        doc_epoch: DocEpoch,
        job_id: u64,
        hits: Vec<SearchPageHit>,
        highlight_unavailable: bool,
    },
    PageSkipped {
        doc_epoch: DocEpoch,
        job_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchNotice {
    None,
    Searching,
    HighlightUnavailable,
    PageSkipped,
}

#[derive(Default)]
pub struct SearchState {
    query: String,
    matcher: SearchMatcherKind,
    active_doc_epoch: Option<DocEpoch>,
    active_job_id: u64,
    in_progress: bool,
    total_pages: usize,
    hit_pages_progress: usize,
    hits: Vec<SearchPageHit>,
    palette_entries: Arc<[SearchPaletteEntry]>,
    current_hit: Option<usize>,
    warned_highlight_unavailable: bool,
    warned_page_skipped: bool,
}

impl SearchState {
    pub fn is_active(&self) -> bool {
        !self.query.is_empty()
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn is_in_progress(&self) -> bool {
        self.in_progress
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn matcher(&self) -> SearchMatcherKind {
        self.matcher
    }

    pub fn palette_entries(&self) -> &[SearchPaletteEntry] {
        &self.palette_entries
    }

    #[cfg(test)]
    pub fn total_hit_pages(&self) -> usize {
        self.hits.len()
    }

    pub fn status_bar_segment(&self) -> Option<String> {
        if self.query.is_empty() {
            return None;
        }
        if let Some(current_hit) = self.current_hit {
            return Some(format!(
                "SEARCH {}/{}",
                current_hit + 1,
                self.hit_pages_progress
            ));
        }
        if self.in_progress {
            return Some(format!("SEARCH {} hits…", self.hit_pages_progress));
        }
        Some(format!("SEARCH {} hits", self.hit_pages_progress))
    }

    pub fn submit(
        &mut self,
        worker: Option<&mut SearchWorker>,
        doc: Arc<PdfDocument>,
        query: String,
        matcher: SearchMatcherKind,
    ) {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            self.cancel(worker);
            return;
        }

        self.query = trimmed.clone();
        self.matcher = matcher;
        self.active_doc_epoch = Some(doc.epoch());
        self.total_pages = doc.page_count();
        self.hit_pages_progress = 0;
        self.hits.clear();
        self.palette_entries = Arc::from([]);
        self.current_hit = None;
        self.in_progress = worker.is_some();
        self.warned_highlight_unavailable = false;
        self.warned_page_skipped = false;

        if let Some(worker) = worker {
            self.active_job_id = worker.submit(doc, trimmed, matcher);
        }
    }

    pub fn cancel(&mut self, worker: Option<&mut SearchWorker>) -> bool {
        let was_active = self.is_active();
        if let Some(worker) = worker {
            self.active_job_id = worker.cancel();
        }
        self.query.clear();
        self.active_doc_epoch = None;
        self.in_progress = false;
        self.total_pages = 0;
        self.hit_pages_progress = 0;
        self.hits.clear();
        self.palette_entries = Arc::from([]);
        self.current_hit = None;
        self.warned_highlight_unavailable = false;
        self.warned_page_skipped = false;
        was_active
    }

    pub fn on_document_reloaded(
        &mut self,
        worker: Option<&mut SearchWorker>,
        old_epoch: DocEpoch,
        new_doc: Arc<PdfDocument>,
    ) {
        let active_query = self.is_active().then(|| (self.query.clone(), self.matcher));
        if let Some(worker) = worker {
            worker.evict_doc(old_epoch);
            worker.prewarm(Arc::clone(&new_doc));
            if let Some((query, matcher)) = active_query {
                self.submit(Some(worker), new_doc, query, matcher);
            } else {
                self.active_doc_epoch = Some(new_doc.epoch());
            }
        } else if let Some((query, matcher)) = active_query {
            self.submit(None, new_doc, query, matcher);
        }
    }

    pub fn handle_event(&mut self, event: SearchEvent) -> (bool, SearchNotice) {
        if self.query.is_empty() {
            return (false, SearchNotice::None);
        }

        match event {
            SearchEvent::Progress {
                doc_epoch,
                job_id,
                total_pages,
                hit_pages,
                new_hit,
                ..
            } => {
                if !self.is_current(doc_epoch, job_id) {
                    return (false, SearchNotice::None);
                }
                self.total_pages = total_pages;
                self.hit_pages_progress = hit_pages;
                self.in_progress = true;
                if let Some(hit) = new_hit {
                    self.hits.push(hit);
                    self.palette_entries = build_palette_entries(&self.hits);
                }
                (true, SearchNotice::None)
            }
            SearchEvent::Completed {
                doc_epoch,
                job_id,
                hits,
                highlight_unavailable,
            } => {
                if !self.is_current(doc_epoch, job_id) {
                    return (false, SearchNotice::None);
                }
                self.in_progress = false;
                self.hit_pages_progress = hits.len();
                self.current_hit = None;
                self.palette_entries = build_palette_entries(&hits);
                self.hits = hits;
                let notice = if highlight_unavailable && !self.warned_highlight_unavailable {
                    self.warned_highlight_unavailable = true;
                    SearchNotice::HighlightUnavailable
                } else {
                    SearchNotice::None
                };
                (true, notice)
            }
            SearchEvent::PageSkipped { doc_epoch, job_id } => {
                if !self.is_current(doc_epoch, job_id) {
                    return (false, SearchNotice::None);
                }
                let notice = if !self.warned_page_skipped {
                    self.warned_page_skipped = true;
                    SearchNotice::PageSkipped
                } else {
                    SearchNotice::None
                };
                (notice != SearchNotice::None, notice)
            }
        }
    }

    pub fn step_hit(&mut self, forward: bool) -> Result<PageIndex, SearchNotice> {
        if self.hits.is_empty() {
            return Err(if self.in_progress {
                SearchNotice::Searching
            } else {
                SearchNotice::None
            });
        }

        let next_idx = if forward {
            match self.current_hit {
                Some(idx) => (idx + 1) % self.hits.len(),
                None => 0,
            }
        } else {
            match self.current_hit {
                Some(0) | None => self.hits.len() - 1,
                Some(idx) => idx - 1,
            }
        };

        self.current_hit = Some(next_idx);
        Ok(self.hits[next_idx].page)
    }

    pub fn select_page(&mut self, page: PageIndex) {
        self.current_hit = self.hits.iter().position(|hit| hit.page == page);
    }

    pub fn highlight_for_page(&self, page: PageIndex) -> Option<PageHighlight> {
        if self.query.is_empty() {
            return None;
        }
        let hit = self.hits.iter().find(|hit| hit.page == page)?;
        let spans: Vec<HighlightSpan> = hit
            .occurrences
            .iter()
            .filter(|occ| !occ.rects.is_empty())
            .map(|occ| HighlightSpan {
                rects: occ.rects.clone(),
                style: HighlightStyle::SEARCH_HIT,
            })
            .collect();
        PageHighlight::from_spans(page, spans)
    }

    fn is_current(&self, doc_epoch: DocEpoch, job_id: u64) -> bool {
        self.active_doc_epoch == Some(doc_epoch) && self.active_job_id == job_id
    }
}

fn build_palette_entries(hits: &[SearchPageHit]) -> Arc<[SearchPaletteEntry]> {
    let mut entries = Vec::new();
    let mut global_idx = 0usize;
    for hit in hits {
        for (occ_idx, occ) in hit.occurrences.iter().enumerate() {
            entries.push(SearchPaletteEntry {
                id: format!("result-{global_idx}"),
                page: hit.page,
                occurrence_index: occ_idx,
                snippet: occ.snippet.clone(),
                match_start: occ.snippet_match_start,
                match_end: occ.snippet_match_end,
            });
            global_idx += 1;
        }
    }
    Arc::from(entries)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crate::pdf::test_support::doc_from_text_pages;
    use crate::search::SearchMatcherKind;
    use crate::search::worker::{SearchEventSink, SearchWorker};
    use crate::viewport::PageIndex;

    use super::{SearchEvent, SearchState};

    struct VecSink(Arc<Mutex<Vec<SearchEvent>>>);

    impl SearchEventSink for VecSink {
        fn send(&self, event: SearchEvent) {
            self.0.lock().expect("sink lock").push(event);
        }
    }

    #[test]
    fn one_pass_search_produces_hits_highlights_and_evicts_old_epoch_on_reload() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut worker = SearchWorker::spawn(Arc::new(VecSink(Arc::clone(&events))));
        let doc1 = doc_from_text_pages(&["alpha target", "filler", "omega target"]);
        let mut state = SearchState::default();

        state.submit(
            Some(&mut worker),
            Arc::clone(&doc1),
            "target".to_string(),
            SearchMatcherKind::ContainsInsensitive,
        );

        let completed = loop {
            let drained: Vec<SearchEvent> = events.lock().expect("lock").drain(..).collect();
            let mut finished = false;
            for ev in drained {
                let (_, _) = state.handle_event(ev);
                if !state.is_in_progress() {
                    finished = true;
                    break;
                }
            }
            if finished {
                break true;
            }
            std::thread::yield_now();
        };
        assert!(completed);
        assert_eq!(state.total_hit_pages(), 2);
        assert_eq!(state.palette_entries().len(), 2);
        assert!(state.highlight_for_page(PageIndex(0)).is_some());
        assert!(state.highlight_for_page(PageIndex(1)).is_none());
        assert!(state.highlight_for_page(PageIndex(2)).is_some());

        let doc2 = doc_from_text_pages(&["only one target"]);
        state.on_document_reloaded(Some(&mut worker), doc1.epoch(), doc2);
        assert!(state.is_active());
    }
}
