use ratatui::style::{Color, Modifier, Style};

pub fn primary_text() -> Style {
    Style::default().fg(Color::Reset)
}

pub fn secondary_text() -> Style {
    Style::default().fg(Color::DarkGray)
}

pub fn heading_text() -> Style {
    Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD)
}

pub fn border() -> Style {
    Style::default().fg(Color::DarkGray)
}

pub fn warning_text() -> Style {
    Style::default().fg(Color::Yellow)
}

pub fn error_text() -> Style {
    Style::default().fg(Color::Red)
}

pub fn hit_highlight_text() -> Style {
    Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD)
}
