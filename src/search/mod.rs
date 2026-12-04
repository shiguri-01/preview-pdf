pub mod highlight;
pub mod matcher;
pub mod state;
pub mod worker;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMatcherKind {
    #[default]
    ContainsInsensitive,
    ContainsSensitive,
}

impl SearchMatcherKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContainsInsensitive => "contains-insensitive",
            Self::ContainsSensitive => "contains-sensitive",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "contains-insensitive" => Some(Self::ContainsInsensitive),
            "contains-sensitive" => Some(Self::ContainsSensitive),
            _ => None,
        }
    }
}

pub use highlight::PageHighlight;
pub use state::{SearchEvent, SearchNotice, SearchState};
