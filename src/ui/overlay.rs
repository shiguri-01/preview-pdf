use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_truncate::UnicodeTruncateStr;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::palette::{PaletteCandidate, PaletteTextPart, PaletteTextTone, PaletteView};

use super::layout::centered_rect;
use super::{border, error_text, hit_highlight_text, primary_text, secondary_text};

const PALETTE_ITEM_DECORATION_WIDTH: usize = 3;
const MIN_VISIBLE_SIDE_WIDTH: usize = 4;
const MIN_PALETTE_COLUMN_GAP: usize = 1;
const ELLIPSIS: &str = "…";

pub fn draw_loading_overlay(frame: &mut Frame<'_>, area: Rect, label: &str) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let popup_width = area.width.min(28);
    let popup_height = area.height.min(3);
    let popup = centered_rect(area, popup_width, popup_height);
    frame.render_widget(Clear, popup);
    if popup.width == 0 || popup.height == 0 {
        return;
    }

    let message = format!("Loading {label}…");
    let text = truncate_with_ellipsis(&message, popup.width as usize);
    let message_area = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .split(popup)[1];
    frame.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .style(primary_text()),
        message_area,
    );
}

pub fn draw_error_overlay(frame: &mut Frame<'_>, area: Rect, message: &str) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let popup_width = area.width.min(52);
    let popup_height = area.height.min(6);
    let popup = centered_rect(area, popup_width, popup_height);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .title("Unable to display")
        .borders(Borders::ALL)
        .style(error_text());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (text, _) = message.unicode_truncate(inner.width as usize);
    frame.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .style(error_text()),
        inner,
    );
}

pub fn draw_palette_overlay(frame: &mut Frame<'_>, area: Rect, view: &PaletteView<'_>) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let popup_width = area.width.min(72);
    let popup_height = area.height.clamp(7, 24);
    let popup = centered_rect(area, popup_width, popup_height);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .title(format!(" {} ", view.title))
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(border());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height < 3 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    let input_layout =
        build_palette_input_line(view.input, view.cursor_chars, chunks[0].width as usize);
    frame.render_widget(Paragraph::new(input_layout.line), chunks[0]);
    frame.set_cursor_position((chunks[0].x + input_layout.cursor_col, chunks[0].y));

    frame.render_widget(
        Paragraph::new("─".repeat(inner.width as usize)).style(secondary_text()),
        chunks[1],
    );

    let list_area = chunks[2];
    let mut lines = Vec::new();
    let mut overhead_lines = 0;

    if let Some(assistive) = view.assistive_text
        && !assistive.is_empty()
    {
        let max_assist = usize::from(inner.width).saturating_sub(PALETTE_ITEM_DECORATION_WIDTH);
        let text = truncate_with_ellipsis(assistive, max_assist);
        lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(text, secondary_text()),
        ]));
        overhead_lines += 1;
    }

    if !view.items.is_empty() {
        let max_items = (list_area.height as usize).saturating_sub(overhead_lines);
        if max_items > 0 {
            let selected_idx = view
                .selected_idx
                .unwrap_or(0)
                .min(view.items.len().saturating_sub(1));
            let start_idx = if view.items.len() <= max_items || selected_idx < max_items / 2 {
                0
            } else if selected_idx >= view.items.len() - max_items / 2 {
                view.items.len().saturating_sub(max_items)
            } else {
                selected_idx.saturating_sub(max_items / 2)
            };

            for (offset, item) in view
                .items
                .iter()
                .skip(start_idx)
                .take(max_items)
                .enumerate()
            {
                let selected = start_idx + offset == selected_idx;
                lines.push(build_palette_item_line(
                    item,
                    selected,
                    inner.width as usize,
                ));
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), list_area);
}

fn build_palette_item_line(item: &PaletteCandidate, selected: bool, width: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let content_width = width.saturating_sub(PALETTE_ITEM_DECORATION_WIDTH);
    if selected {
        spans.push(Span::styled(" ┃ ", selected_text_style()));
    } else {
        spans.push(Span::raw("   "));
    }

    let rendered = render_palette_row(item, selected, content_width);
    spans.extend(rendered.label.spans);
    if rendered.gap > 0 {
        let pad = " ".repeat(rendered.gap);
        spans.push(if selected {
            Span::styled(pad, selected_text_style())
        } else {
            Span::raw(pad)
        });
    }
    spans.extend(rendered.detail.spans);
    if rendered.trailing_padding > 0 {
        let pad = " ".repeat(rendered.trailing_padding);
        spans.push(if selected {
            Span::styled(pad, selected_text_style())
        } else {
            Span::raw(pad)
        });
    }
    Line::from(spans)
}

struct RenderedTextParts {
    spans: Vec<Span<'static>>,
    width: usize,
}

struct RenderedPaletteRow {
    label: RenderedTextParts,
    gap: usize,
    detail: RenderedTextParts,
    trailing_padding: usize,
}

enum PaletteRowPlan {
    Empty,
    Single {
        text_width: usize,
        trailing_padding: usize,
    },
    Split {
        left_width: usize,
        right_width: usize,
        gap: usize,
        trailing_padding: usize,
    },
}

fn render_palette_row(
    item: &PaletteCandidate,
    selected: bool,
    content_width: usize,
) -> RenderedPaletteRow {
    match plan_palette_row(item, content_width) {
        PaletteRowPlan::Empty => RenderedPaletteRow {
            label: RenderedTextParts {
                spans: Vec::new(),
                width: 0,
            },
            gap: 0,
            detail: RenderedTextParts {
                spans: Vec::new(),
                width: 0,
            },
            trailing_padding: 0,
        },
        PaletteRowPlan::Single {
            text_width,
            trailing_padding,
        } => {
            let left = render_palette_text_parts(&item.label, text_width, selected);
            let gap = text_width.saturating_sub(left.width);
            RenderedPaletteRow {
                label: left,
                gap,
                detail: RenderedTextParts {
                    spans: Vec::new(),
                    width: 0,
                },
                trailing_padding,
            }
        }
        PaletteRowPlan::Split {
            left_width,
            right_width,
            gap,
            trailing_padding,
        } => {
            let left = render_palette_text_parts(&item.label, left_width, selected);
            let right = render_palette_text_parts(&item.detail, right_width, selected);
            let gap = gap
                .saturating_add(left_width.saturating_sub(left.width))
                .saturating_add(right_width.saturating_sub(right.width));
            RenderedPaletteRow {
                label: left,
                gap,
                detail: right,
                trailing_padding,
            }
        }
    }
}

fn plan_palette_row(item: &PaletteCandidate, content_width: usize) -> PaletteRowPlan {
    if content_width == 0 {
        return PaletteRowPlan::Empty;
    }
    let trailing_padding = 1.min(content_width);
    let text_width = content_width.saturating_sub(trailing_padding);
    if text_width == 0 {
        return PaletteRowPlan::Empty;
    }
    let left_width: usize = item
        .label
        .iter()
        .map(|p| UnicodeWidthStr::width(p.text.as_str()))
        .sum();
    let right_width: usize = item
        .detail
        .iter()
        .map(|p| UnicodeWidthStr::width(p.text.as_str()))
        .sum();
    if item.detail.is_empty() {
        return PaletteRowPlan::Single {
            text_width,
            trailing_padding,
        };
    }
    if left_width
        .saturating_add(right_width)
        .saturating_add(MIN_PALETTE_COLUMN_GAP)
        <= text_width
    {
        return PaletteRowPlan::Split {
            left_width,
            right_width,
            gap: text_width.saturating_sub(left_width + right_width),
            trailing_padding,
        };
    }
    if text_width < MIN_VISIBLE_SIDE_WIDTH * 2 {
        return PaletteRowPlan::Single {
            text_width,
            trailing_padding,
        };
    }
    let gap = MIN_PALETTE_COLUMN_GAP.min(text_width);
    let available = text_width.saturating_sub(gap);
    if available < MIN_VISIBLE_SIDE_WIDTH * 2 {
        return PaletteRowPlan::Single {
            text_width,
            trailing_padding,
        };
    }
    let mut right_target = right_width
        .min((available / 3).max(MIN_VISIBLE_SIDE_WIDTH))
        .min(available.saturating_sub(MIN_VISIBLE_SIDE_WIDTH));
    let mut left_target = available.saturating_sub(right_target);
    if left_target < MIN_VISIBLE_SIDE_WIDTH {
        left_target = MIN_VISIBLE_SIDE_WIDTH;
        right_target = available.saturating_sub(left_target);
    }
    if right_target < MIN_VISIBLE_SIDE_WIDTH {
        right_target = MIN_VISIBLE_SIDE_WIDTH.min(available.saturating_sub(MIN_VISIBLE_SIDE_WIDTH));
        left_target = available.saturating_sub(right_target);
    }
    if left_target == 0 || right_target == 0 {
        return PaletteRowPlan::Single {
            text_width,
            trailing_padding,
        };
    }
    PaletteRowPlan::Split {
        left_width: left_target,
        right_width: right_target,
        gap,
        trailing_padding,
    }
}

fn render_palette_text_parts(
    parts: &[PaletteTextPart],
    max_width: usize,
    selected: bool,
) -> RenderedTextParts {
    let mut spans = Vec::new();
    let mut remaining = max_width;
    let mut width = 0usize;

    for part in parts {
        if remaining == 0 {
            break;
        }
        let part_width = UnicodeWidthStr::width(part.text.as_str());
        if part_width <= remaining {
            spans.push(Span::styled(
                part.text.clone(),
                palette_text_style(part.tone, selected),
            ));
            width = width.saturating_add(part_width);
            remaining -= part_width;
            continue;
        }
        let truncated = truncate_with_ellipsis(&part.text, remaining);
        if !truncated.is_empty() {
            width = width.saturating_add(UnicodeWidthStr::width(truncated.as_str()));
            spans.push(Span::styled(
                truncated,
                palette_text_style(part.tone, selected),
            ));
        }
        break;
    }

    RenderedTextParts { spans, width }
}

fn palette_text_style(tone: PaletteTextTone, selected: bool) -> Style {
    match (tone, selected) {
        (PaletteTextTone::Highlight, true) => hit_highlight_text().add_modifier(Modifier::REVERSED),
        (_, true) => selected_text_style(),
        (PaletteTextTone::Primary, false) => primary_text(),
        (PaletteTextTone::Secondary, false) => secondary_text(),
        (PaletteTextTone::Highlight, false) => hit_highlight_text(),
    }
}

fn selected_text_style() -> Style {
    primary_text().add_modifier(Modifier::REVERSED)
}

fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_string();
    }
    let ellipsis_width = UnicodeWidthStr::width(ELLIPSIS);
    if max_width <= ellipsis_width {
        return text.unicode_truncate(max_width).0.to_string();
    }
    let (prefix, _) = text.unicode_truncate(max_width - ellipsis_width);
    format!("{prefix}{ELLIPSIS}")
}

struct PaletteInputLayout {
    line: Line<'static>,
    cursor_col: u16,
}

fn build_palette_input_line(input: &str, cursor_chars: usize, width: usize) -> PaletteInputLayout {
    const PROMPT: &str = " > ";
    let prompt_width = UnicodeWidthStr::width(PROMPT);
    if width <= prompt_width {
        let (clipped, _) = PROMPT.unicode_truncate(width);
        return PaletteInputLayout {
            line: Line::from(vec![Span::styled(clipped.to_string(), primary_text())]),
            cursor_col: 0,
        };
    }

    let available = width - prompt_width;
    let mut byte_offsets = Vec::with_capacity(input.chars().count() + 1);
    let mut prefix_widths = Vec::with_capacity(input.chars().count() + 1);
    prefix_widths.push(0);
    for (byte_idx, ch) in input.char_indices() {
        byte_offsets.push(byte_idx);
        let prev_w = *prefix_widths.last().expect("initialized");
        prefix_widths.push(prev_w + ch.width().unwrap_or(0));
    }
    byte_offsets.push(input.len());

    let cursor_idx = cursor_chars.min(prefix_widths.len() - 1);
    let cursor_px = prefix_widths[cursor_idx];
    let mut start_idx = 0usize;
    while cursor_px.saturating_sub(prefix_widths[start_idx]) >= available && start_idx < cursor_idx
    {
        start_idx += 1;
    }
    let mut end_idx = start_idx;
    while end_idx + 1 < prefix_widths.len()
        && prefix_widths[end_idx + 1].saturating_sub(prefix_widths[start_idx]) <= available
    {
        end_idx += 1;
    }

    let visible = input[byte_offsets[start_idx]..byte_offsets[end_idx]].to_string();
    let cursor_col = (prompt_width + cursor_px.saturating_sub(prefix_widths[start_idx]))
        .min(width.saturating_sub(1)) as u16;

    PaletteInputLayout {
        line: Line::from(vec![
            Span::styled(PROMPT, secondary_text()),
            Span::styled(visible, primary_text()),
        ]),
        cursor_col,
    }
}

#[cfg(test)]
mod tests {
    use super::build_palette_input_line;

    #[test]
    fn build_palette_input_line_handles_cjk_cursor_and_horizontal_scrolling() {
        let ascii = build_palette_input_line("goto-page 2", 4, 20);
        assert_eq!(ascii.cursor_col, 7);
        assert_eq!(ascii.line.spans[1].content, "goto-page 2");

        // CJK chars have display width 2; cursor at char index 2 lands at col 3 (prompt) + 4 = 7.
        let cjk = build_palette_input_line("検索ワード", 2, 20);
        assert_eq!(cjk.cursor_col, 7);
        assert_eq!(cjk.line.spans[1].content, "検索ワード");

        // When scrolled horizontally in a narrow box, cursor at end stays inside bounds.
        let scrolled = build_palette_input_line("あいうえおかき", 7, 10);
        assert!(scrolled.cursor_col < 10);
        assert!(scrolled.line.spans[1].content.contains('き'));
    }
}
