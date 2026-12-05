pub mod highlight;
pub mod matcher;
pub mod state;
mod worker;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMatcherKind {
    #[default]
    ContainsInsensitive,
    ContainsSensitive,
}

pub use highlight::PageHighlight;
pub use state::{Search, SearchEvent, SearchNotice, SearchState};
pub use worker::SearchEventSink;
