use ratatui::layout::{Constraint, Layout, Rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiLayout {
    pub viewer: Rect,
    pub status: Rect,
}

pub fn split_layout(area: Rect) -> UiLayout {
    let [viewer, status] = area.layout(&Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
    ]));
    UiLayout { viewer, status }
}
