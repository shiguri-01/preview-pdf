use ratatui::Frame;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_truncate::UnicodeTruncateStr;
use unicode_width::UnicodeWidthStr;

use crate::viewer::{Notice, NoticeLevel};
use crate::viewport::{LayoutMode, VisiblePages};

use super::layout::UiLayout;
use super::{border, error_text, primary_text, warning_text};

const MIN_FILENAME_ELISION_WIDTH: usize = 7;

#[derive(Debug, Clone, PartialEq)]
pub struct ChromeModel<'a> {
    pub visible_pages: VisiblePages,
    pub presentation: LayoutMode,
    pub zoom: f32,
    pub notice: Option<&'a Notice>,
    pub file_name: &'a str,
    pub page_count: usize,
    pub right_segment: Option<&'a str>,
}

pub fn draw_chrome(frame: &mut Frame<'_>, layout: UiLayout, model: &ChromeModel<'_>) {
    let widget = if let Some(notice) = model.notice {
        Paragraph::new(stylize_notice_line(notice, layout.status.width as usize))
            .style(primary_text())
            .wrap(Wrap { trim: true })
    } else {
        let status_text = build_status_text(model, layout.status.width as usize);
        Paragraph::new(stylize_status_line(&status_text))
            .style(primary_text())
            .wrap(Wrap { trim: true })
    };
    frame.render_widget(widget, layout.status);
}

fn build_status_text(model: &ChromeModel<'_>, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }

    let page_total = model.page_count.max(1);
    let base = format!(
        "{} | zoom {:.2}x",
        format_page_segment(model.visible_pages, model.presentation, page_total),
        model.zoom
    );
    let sep = " | ";

    if display_width(&base) >= max_width {
        return base.unicode_truncate(max_width).0.trim_end().to_string();
    }

    if let Some(right) = model.right_segment.filter(|s| !s.is_empty()) {
        let fixed_with_right = display_width(&base) + display_width(sep) + display_width(right);
        if fixed_with_right <= max_width {
            let with_filename_fixed = fixed_with_right + display_width(sep);
            if with_filename_fixed < max_width {
                let filename_budget = max_width - with_filename_fixed;
                let filename = format_filename_segment(model.file_name, filename_budget);
                if !filename.is_empty() {
                    return format!("{base}{sep}{filename}{sep}{right}");
                }
            }
            return format!("{base}{sep}{right}");
        }
    }

    let fixed_with_filename = display_width(&base) + display_width(sep);
    if fixed_with_filename < max_width {
        let filename_budget = max_width - fixed_with_filename;
        let filename = format_filename_segment(model.file_name, filename_budget);
        if !filename.is_empty() {
            return format!("{base}{sep}{filename}");
        }
    }

    base
}

fn format_page_segment(slots: VisiblePages, presentation: LayoutMode, page_total: usize) -> String {
    let page_width = page_total.to_string().len();
    match presentation {
        LayoutMode::Single => {
            let page_now = slots.anchor.display().min(page_total);
            format!("p.{page_now:>page_width$}/{page_total:>page_width$}")
        }
        LayoutMode::Spread => match slots.trailing {
            Some(trailing) => format!(
                "pp.{:>page_width$}-{:>page_width$}/{page_total:>page_width$}",
                slots.anchor.display(),
                trailing.display()
            ),
            None => format!(
                "pp.{:>page_width$}/{page_total:>page_width$}",
                slots.anchor.display()
            ),
        },
    }
}

fn stylize_status_line(text: &str) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (idx, part) in text.split(" | ").enumerate() {
        if idx > 0 {
            spans.push(Span::styled(" | ".to_string(), border()));
        }
        spans.push(Span::styled(part.to_string(), primary_text()));
    }
    Line::from(spans)
}

fn stylize_notice_line(notice: &Notice, max_width: usize) -> Line<'static> {
    let label = match notice.level {
        NoticeLevel::Warning => "notice",
        NoticeLevel::Error => "error",
    };
    let accent = match notice.level {
        NoticeLevel::Warning => warning_text(),
        NoticeLevel::Error => error_text(),
    };
    let text = format!("{label}: {}", notice.message);
    Line::from(vec![Span::styled(
        text.unicode_truncate(max_width).0.to_string(),
        accent,
    )])
}

fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn format_filename_segment(input: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(input) <= max_width {
        return input.to_string();
    }
    if max_width < MIN_FILENAME_ELISION_WIDTH {
        return String::new();
    }
    elide_middle_by_width(input, max_width)
}

fn elide_middle_by_width(input: &str, max_width: usize) -> String {
    const ELLIPSIS: &str = "…";
    let ellipsis_width = display_width(ELLIPSIS);
    if max_width == 0 {
        return String::new();
    }
    if display_width(input) <= max_width {
        return input.to_string();
    }
    if max_width <= ellipsis_width {
        return input.unicode_truncate(max_width).0.to_string();
    }

    let content_budget = max_width - ellipsis_width;
    let suffix_budget = (content_budget.saturating_mul(2) / 3).max(1);
    let (suffix, suffix_width) = input.unicode_truncate_start(suffix_budget);
    let prefix_budget = content_budget.saturating_sub(suffix_width);
    let prefix_limit = input.len().saturating_sub(suffix.len());
    let (prefix, _) = input[..prefix_limit].unicode_truncate(prefix_budget);

    if prefix.is_empty() {
        let (kept_suffix, _) = suffix.unicode_truncate(content_budget);
        return format!("{ELLIPSIS}{kept_suffix}");
    }

    format!("{prefix}{ELLIPSIS}{suffix}")
}
