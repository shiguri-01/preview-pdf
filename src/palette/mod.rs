pub mod providers;
pub mod session;

use std::collections::VecDeque;

use crate::command::{Action, CommandSpec, PaletteKind, PaletteOpenOptions};
use crate::history::JumpHistory;
use crate::keymap::Keymap;
use crate::outline::OutlineCache;
use crate::search::{SearchMatcherKind, SearchState};
use crate::viewport::{PageIndex, ViewportState};

pub use session::PaletteSession;

const INPUT_HISTORY_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteTextTone {
    Primary,
    Secondary,
    Highlight,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteTextPart {
    pub text: String,
    pub tone: PaletteTextTone,
}

impl PaletteTextPart {
    pub fn primary(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: PaletteTextTone::Primary,
        }
    }

    pub fn secondary(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: PaletteTextTone::Secondary,
        }
    }

    pub fn highlight(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: PaletteTextTone::Highlight,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CandidateValue {
    Command(&'static CommandSpec),
    CommandEnumArg(&'static str),
    SearchMatcher(SearchMatcherKind),
    SearchResult {
        index: usize,
        page: PageIndex,
    },
    HistoryCurrent,
    HistoryEntry(u64),
    Outline {
        index: usize,
        page: PageIndex,
        title: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCandidate {
    pub(super) value: CandidateValue,
    pub label: Vec<PaletteTextPart>,
    pub detail: Vec<PaletteTextPart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteView<'a> {
    pub title: &'a str,
    pub input: &'a str,
    pub cursor_chars: usize,
    pub assistive_text: Option<&'a str>,
    pub items: &'a [PaletteCandidate],
    pub selected_idx: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputHistoryRecord {
    Command(String),
    SearchQuery(String),
}

#[derive(Debug, Default)]
pub struct InputHistory {
    commands: HistoryRing,
    search_queries: HistoryRing,
}

impl InputHistory {
    pub fn record(&mut self, record: InputHistoryRecord) {
        match record {
            InputHistoryRecord::Command(cmd) => self.commands.record(cmd),
            InputHistoryRecord::SearchQuery(query) => self.search_queries.record(query),
        }
    }

    pub fn snapshot_for(&self, kind: PaletteKind) -> Vec<String> {
        match kind {
            PaletteKind::Command => self.commands.entries.iter().cloned().collect(),
            PaletteKind::Search => self.search_queries.entries.iter().cloned().collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct HistoryRing {
    entries: VecDeque<String>,
}

impl HistoryRing {
    fn record(&mut self, value: String) {
        let normalized = value.trim().to_string();
        if normalized.is_empty() {
            return;
        }
        if let Some(idx) = self.entries.iter().position(|entry| entry == &normalized) {
            self.entries.remove(idx);
        }
        if self.entries.len() >= INPUT_HISTORY_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(normalized);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PaletteSubmitEffect {
    Close,
    Reopen {
        kind: PaletteKind,
        options: PaletteOpenOptions,
    },
    Dispatch {
        action: Action,
        history_record: Option<InputHistoryRecord>,
    },
}

pub struct PaletteReadView<'a> {
    pub page_count: usize,
    pub viewport: &'a ViewportState,
    pub search: &'a SearchState,
    pub history: &'a JumpHistory,
    pub outline: &'a OutlineCache,
    pub keymap: &'a Keymap,
}

impl PaletteReadView<'_> {
    pub fn format_page_detail(page: PageIndex) -> String {
        format!("p.{}", page.display())
    }
}
