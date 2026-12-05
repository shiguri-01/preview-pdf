use std::sync::Arc;

use crate::pdf::{DocEpoch, PdfDocument, PdfRect};
use crate::viewport::{PageIndex, VisiblePages};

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
    pub snippet: String,
    pub match_start: Option<usize>,
    pub match_end: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SearchEvent {
    Progress {
        doc_epoch: DocEpoch,
        job_id: u64,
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
    hit_pages_progress: usize,
    hits: Vec<SearchPageHit>,
    palette_entries: Vec<SearchPaletteEntry>,
    current_hit: Option<usize>,
    warned_highlight_unavailable: bool,
    warned_page_skipped: bool,
}

impl SearchState {
    pub fn is_active(&self) -> bool {
        !self.query.is_empty()
    }

    pub fn is_in_progress(&self) -> bool {
        self.in_progress
    }

    pub fn clear_current_hit(&mut self) {
        self.current_hit = None;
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

    pub fn status_bar_segment(&self) -> Option<String> {
        if self.query.is_empty() {
            return None;
        }
        if let Some(current_hit) = self.current_hit {
            let suffix = if self.in_progress { "…" } else { "" };
            return Some(format!(
                "SEARCH {}/{}{}",
                current_hit + 1,
                self.hit_pages_progress,
                suffix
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
        self.hit_pages_progress = 0;
        self.hits.clear();
        self.palette_entries.clear();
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
        self.hit_pages_progress = 0;
        self.hits.clear();
        self.palette_entries.clear();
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
            if let Some((query, matcher)) = active_query {
                self.submit(Some(worker), Arc::clone(&new_doc), query, matcher);
            } else {
                self.active_job_id = worker.cancel();
                self.active_doc_epoch = Some(new_doc.epoch());
            }
            worker.evict_doc(old_epoch);
            worker.prewarm(new_doc);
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
                hit_pages,
                new_hit,
            } => {
                if !self.is_current(doc_epoch, job_id) {
                    return (false, SearchNotice::None);
                }
                let changed =
                    new_hit.is_some() || self.hit_pages_progress != hit_pages || !self.in_progress;
                self.hit_pages_progress = hit_pages;
                self.in_progress = true;
                if let Some(hit) = new_hit {
                    append_palette_entries(&mut self.palette_entries, &hit);
                    self.hits.push(hit);
                }
                (changed, SearchNotice::None)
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
                let selected_page = self
                    .current_hit
                    .and_then(|idx| self.hits.get(idx))
                    .map(|hit| hit.page);
                self.in_progress = false;
                self.hit_pages_progress = hits.len();
                self.current_hit =
                    selected_page.and_then(|page| hits.iter().position(|hit| hit.page == page));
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

    pub fn step_hit(
        &mut self,
        forward: bool,
        visible: VisiblePages,
    ) -> Result<PageIndex, SearchNotice> {
        if self.hits.is_empty() {
            return Err(if self.in_progress {
                SearchNotice::Searching
            } else {
                SearchNotice::None
            });
        }

        let next_idx = if let Some(idx) = self.current_hit
            && self
                .hits
                .get(idx)
                .is_some_and(|hit| visible.contains(hit.page))
        {
            if forward {
                (idx + 1) % self.hits.len()
            } else if idx == 0 {
                self.hits.len() - 1
            } else {
                idx - 1
            }
        } else if forward {
            self.hits
                .iter()
                .position(|hit| hit.page >= visible.anchor)
                .unwrap_or(0)
        } else {
            let end = visible.trailing.unwrap_or(visible.anchor);
            self.hits
                .iter()
                .rposition(|hit| hit.page <= end)
                .unwrap_or(self.hits.len() - 1)
        };

        self.current_hit = Some(next_idx);
        Ok(self.hits[next_idx].page)
    }

    pub fn select_page(&mut self, page: PageIndex) -> bool {
        let next = self.hits.iter().position(|hit| hit.page == page);
        let changed = self.current_hit != next;
        self.current_hit = next;
        changed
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

fn append_palette_entries(entries: &mut Vec<SearchPaletteEntry>, hit: &SearchPageHit) {
    for (global_idx, occ) in (entries.len()..).zip(hit.occurrences.iter()) {
        entries.push(SearchPaletteEntry {
            id: format!("result-{global_idx}"),
            page: hit.page,
            snippet: occ.snippet.clone(),
            match_start: occ.snippet_match_start,
            match_end: occ.snippet_match_end,
        });
    }
}

fn build_palette_entries(hits: &[SearchPageHit]) -> Vec<SearchPaletteEntry> {
    let mut entries = Vec::new();
    for hit in hits {
        append_palette_entries(&mut entries, hit);
    }
    entries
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
        assert_eq!(state.palette_entries().len(), 2);
        assert_eq!(state.status_bar_segment().as_deref(), Some("SEARCH 2 hits"));
        assert!(state.highlight_for_page(PageIndex(0)).is_some());
        assert!(state.highlight_for_page(PageIndex(1)).is_none());
        assert!(state.highlight_for_page(PageIndex(2)).is_some());

        let doc2 = doc_from_text_pages(&["only one target"]);
        state.on_document_reloaded(Some(&mut worker), doc1.epoch(), doc2);
        assert!(state.is_active());

        let reloaded_completed = loop {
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
        assert!(reloaded_completed);
        assert_eq!(state.palette_entries().len(), 1);
        assert_eq!(state.status_bar_segment().as_deref(), Some("SEARCH 1 hits"));
    }

    #[test]
    fn step_hit_tracks_visible_page_and_preserves_selection_across_completion() {
        use super::SearchPageHit;
        use crate::viewport::VisiblePages;

        let doc = doc_from_text_pages(&["hit p1", "filler", "hit p3", "hit p4"]);
        let epoch = doc.epoch();
        let mut state = SearchState::default();
        state.submit(
            None,
            doc,
            "hit".to_string(),
            SearchMatcherKind::ContainsInsensitive,
        );
        state.in_progress = true;
        state.active_job_id = 7;

        let hit0 = SearchPageHit {
            page: PageIndex(0),
            occurrences: Vec::new(),
        };
        let hit2 = SearchPageHit {
            page: PageIndex(2),
            occurrences: Vec::new(),
        };
        let hit3 = SearchPageHit {
            page: PageIndex(3),
            occurrences: Vec::new(),
        };

        let (changed, _) = state.handle_event(SearchEvent::Progress {
            doc_epoch: epoch,
            job_id: 7,
            hit_pages: 1,
            new_hit: Some(hit0.clone()),
        });
        assert!(changed);

        // No-op progress with same hit count and no new hit does not signal a redraw.
        let (noop_changed, _) = state.handle_event(SearchEvent::Progress {
            doc_epoch: epoch,
            job_id: 7,
            hit_pages: 1,
            new_hit: None,
        });
        assert!(!noop_changed);

        let single = |p| VisiblePages {
            anchor: PageIndex(p),
            trailing: None,
            left: Some(PageIndex(p)),
            right: None,
        };
        assert_eq!(state.step_hit(true, single(0)), Ok(PageIndex(0)));
        assert_eq!(state.status_bar_segment().as_deref(), Some("SEARCH 1/1…"));

        let _ = state.handle_event(SearchEvent::Completed {
            doc_epoch: epoch,
            job_id: 7,
            hits: vec![hit0, hit2, hit3],
            highlight_unavailable: false,
        });
        assert_eq!(state.status_bar_segment().as_deref(), Some("SEARCH 1/3"));

        // Stepping forward from unhit page 2 jumps to page 3; backward wraps from page 1.
        state.clear_current_hit();
        assert_eq!(state.step_hit(true, single(1)), Ok(PageIndex(2)));
        assert_eq!(state.status_bar_segment().as_deref(), Some("SEARCH 2/3"));

        state.clear_current_hit();
        assert_eq!(state.step_hit(false, single(1)), Ok(PageIndex(0)));
        assert_eq!(state.step_hit(false, single(0)), Ok(PageIndex(3)));
    }
}
