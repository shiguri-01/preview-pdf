use std::collections::VecDeque;

use crate::viewport::PageIndex;

pub type LinkLabel = std::sync::Arc<std::sync::OnceLock<String>>;

const HISTORY_CAPACITY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavCause {
    Step,
    FirstPage,
    LastPage,
    GotoPage,
    Link { text: LinkLabel },
    Search { query: String },
    Outline { title: String },
    HistoryMove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryLabel {
    PageOnly,
    Goto(&'static str),
    Search(String),
    Outline(String),
    Link(String),
}

impl HistoryLabel {
    fn from_cause(cause: &NavCause) -> Self {
        match cause {
            NavCause::Link { text } => Self::Link(text.get().cloned().unwrap_or_default()),
            NavCause::FirstPage => Self::Goto("first-page"),
            NavCause::LastPage => Self::Goto("last-page"),
            NavCause::Search { query } if !query.is_empty() => Self::Search(query.clone()),
            NavCause::Outline { title } if !title.is_empty() => Self::Outline(title.clone()),
            _ => Self::PageOnly,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HistorySlot {
    id: u64,
    page: PageIndex,
    cause: Option<NavCause>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryViewEntry {
    pub entry_id: u64,
    pub display_index: isize,
    pub page: PageIndex,
    pub label: HistoryLabel,
    pub is_current: bool,
}

#[derive(Debug, Default)]
pub struct JumpHistory {
    next_id: u64,
    back_stack: VecDeque<HistorySlot>,
    forward_stack: VecDeque<HistorySlot>,
    current_cause: Option<NavCause>,
}

impl JumpHistory {
    pub fn clear(&mut self) {
        self.back_stack.clear();
        self.forward_stack.clear();
        self.current_cause = None;
    }

    pub fn record_navigation(&mut self, from: PageIndex, to: PageIndex, cause: NavCause) {
        if from == to {
            if matches!(cause, NavCause::Search { .. } | NavCause::Outline { .. }) {
                self.current_cause = Some(cause);
            }
            return;
        }

        match cause {
            NavCause::HistoryMove => {}
            NavCause::Step => {
                self.materialize_departed_page(from, false);
                self.current_cause = None;
                self.forward_stack.clear();
            }
            NavCause::FirstPage
            | NavCause::LastPage
            | NavCause::Link { .. }
            | NavCause::GotoPage
            | NavCause::Search { .. }
            | NavCause::Outline { .. } => {
                self.materialize_departed_page(from, true);
                self.current_cause = Some(cause);
                self.forward_stack.clear();
            }
        }
    }

    pub fn back(&mut self, current_page: PageIndex) -> Option<PageIndex> {
        let target = self.back_stack.pop_back()?;
        let slot = self.new_slot(current_page, self.current_cause.clone());
        Self::push_bounded(&mut self.forward_stack, slot);
        self.current_cause = target.cause;
        Some(target.page)
    }

    pub fn forward(&mut self, current_page: PageIndex) -> Option<PageIndex> {
        let target = self.forward_stack.pop_back()?;
        let slot = self.new_slot(current_page, self.current_cause.clone());
        Self::push_bounded(&mut self.back_stack, slot);
        self.current_cause = target.cause;
        Some(target.page)
    }

    pub fn jump_to(&mut self, current_page: PageIndex, entry_id: u64) -> Option<PageIndex> {
        if let Some(pos) = self.back_stack.iter().position(|slot| slot.id == entry_id) {
            let target = self.back_stack.remove(pos)?;
            let current_slot = self.new_slot(current_page, self.current_cause.clone());
            Self::push_bounded(&mut self.back_stack, current_slot);
            self.current_cause = target.cause;
            return Some(target.page);
        }
        if let Some(pos) = self
            .forward_stack
            .iter()
            .position(|slot| slot.id == entry_id)
        {
            let target = self.forward_stack.remove(pos)?;
            let current_slot = self.new_slot(current_page, self.current_cause.clone());
            Self::push_bounded(&mut self.back_stack, current_slot);
            self.current_cause = target.cause;
            return Some(target.page);
        }
        None
    }

    pub fn entries(&self, current_page: PageIndex) -> Vec<HistoryViewEntry> {
        let mut entries = Vec::with_capacity(self.forward_stack.len() + 1 + self.back_stack.len());
        for (i, slot) in self.forward_stack.iter().rev().enumerate().rev() {
            entries.push(HistoryViewEntry {
                entry_id: slot.id,
                display_index: (i as isize) + 1,
                page: slot.page,
                label: slot
                    .cause
                    .as_ref()
                    .map(HistoryLabel::from_cause)
                    .unwrap_or(HistoryLabel::PageOnly),
                is_current: false,
            });
        }
        entries.push(HistoryViewEntry {
            entry_id: 0,
            display_index: 0,
            page: current_page,
            label: self
                .current_cause
                .as_ref()
                .map(HistoryLabel::from_cause)
                .unwrap_or(HistoryLabel::PageOnly),
            is_current: true,
        });
        for (i, slot) in self.back_stack.iter().rev().enumerate() {
            entries.push(HistoryViewEntry {
                entry_id: slot.id,
                display_index: -((i as isize) + 1),
                page: slot.page,
                label: slot
                    .cause
                    .as_ref()
                    .map(HistoryLabel::from_cause)
                    .unwrap_or(HistoryLabel::PageOnly),
                is_current: false,
            });
        }
        entries
    }

    fn new_slot(&mut self, page: PageIndex, cause: Option<NavCause>) -> HistorySlot {
        self.next_id += 1;
        HistorySlot {
            id: self.next_id,
            page,
            cause,
        }
    }

    fn push_bounded(stack: &mut VecDeque<HistorySlot>, slot: HistorySlot) {
        if stack.len() >= HISTORY_CAPACITY {
            stack.pop_front();
        }
        stack.push_back(slot);
    }

    fn materialize_departed_page(&mut self, page: PageIndex, include_unreasoned: bool) {
        let departed_cause = self.current_cause.clone();
        if departed_cause.is_none() && !include_unreasoned {
            return;
        }
        if let Some(last) = self.back_stack.back_mut()
            && last.page == page
        {
            if let Some(cause) = departed_cause {
                last.cause = Some(cause);
            }
            return;
        }
        let slot = self.new_slot(page, departed_cause);
        Self::push_bounded(&mut self.back_stack, slot);
    }
}

#[cfg(test)]
mod tests {
    use crate::viewport::PageIndex;

    use super::{JumpHistory, NavCause};

    #[test]
    fn records_jump_and_traverses_back_and_forward_synchronously() {
        let mut history = JumpHistory::default();

        history.record_navigation(
            PageIndex(0),
            PageIndex(5),
            NavCause::Search {
                query: "needle".to_string(),
            },
        );
        history.record_navigation(PageIndex(5), PageIndex(7), NavCause::GotoPage);

        let entries = history.entries(PageIndex(7));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].page, PageIndex(7));
        assert!(entries[0].is_current);
        assert_eq!(entries[1].page, PageIndex(5));
        assert_eq!(entries[2].page, PageIndex(0));

        assert_eq!(history.back(PageIndex(7)), Some(PageIndex(5)));
        assert_eq!(history.back(PageIndex(5)), Some(PageIndex(0)));
        assert_eq!(history.forward(PageIndex(0)), Some(PageIndex(5)));

        // Jumping via the history list removes the target from its stack and records the departure.
        let entries = history.entries(PageIndex(5));
        let fwd_entry = entries
            .iter()
            .find(|e| e.display_index > 0 && e.page == PageIndex(7))
            .expect("page 7 should be in forward stack");
        assert_eq!(
            history.jump_to(PageIndex(5), fwd_entry.entry_id),
            Some(PageIndex(7))
        );
        let after_jump = history.entries(PageIndex(7));
        assert!(after_jump.iter().all(|e| e.entry_id != fwd_entry.entry_id));
        assert_eq!(after_jump.iter().filter(|e| e.is_current).count(), 1);
        assert_eq!(history.back(PageIndex(7)), Some(PageIndex(5)));
    }
}
