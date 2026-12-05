use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::command::{COMMAND_SPECS, CommandId, HelpSection};
use crate::keymap::{Keymap, format_shortcut_key, format_shortcut_sequence};

use super::layout::centered_rect;
use super::{border, heading_text, primary_text, secondary_text};

pub fn draw_help_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    scroll_offset: usize,
    keymap: &Keymap,
) -> usize {
    if area.width == 0 || area.height == 0 {
        return 0;
    }

    let popup_width = area.width.min(72);
    let popup_height = area.height.clamp(10, 28);
    let popup = centered_rect(area, popup_width, popup_height);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .title(" Help ")
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(border());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return 0;
    }

    let content_area = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner)[1];
    if content_area.width == 0 || content_area.height == 0 {
        return 0;
    }

    let lines = build_help_lines(keymap);
    let max_scroll = max_help_scroll(&lines, content_area.width, content_area.height);
    let scroll = scroll_offset.min(max_scroll) as u16;
    let content = Paragraph::new(lines)
        .style(primary_text())
        .wrap(Wrap { trim: false })
        .alignment(Alignment::Left)
        .scroll((scroll, 0));

    frame.render_widget(content, content_area);
    max_scroll
}

fn build_help_lines(keymap: &Keymap) -> Vec<Line<'static>> {
    let mut lines = Vec::new();

    for section in HelpSection::ALL {
        let rows: Vec<Line<'static>> = COMMAND_SPECS
            .iter()
            .filter(|spec| spec.help_section == Some(section))
            .filter_map(|spec| {
                let mut keys: Vec<String> = Vec::new();
                for seq in keymap.keys_for_command(spec.id) {
                    let label = format_shortcut_sequence(&seq);
                    if !keys.contains(&label) {
                        keys.push(label);
                    }
                }
                if spec.id == CommandId::GotoPage {
                    for k in keymap.numeric_goto_keys() {
                        let label = format!("[count]{}", format_shortcut_key(k));
                        if !keys.contains(&label) {
                            keys.push(label);
                        }
                    }
                }
                if keys.is_empty() {
                    return None;
                }
                let key_col = format!("{:<15} ", keys.join("/"));
                Some(Line::from(vec![
                    Span::styled(key_col, primary_text()),
                    Span::styled(spec.title, secondary_text()),
                ]))
            })
            .collect();

        if rows.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(vec![Span::styled(
            section.title(),
            heading_text(),
        )]));
        lines.extend(rows);
    }

    lines
}

fn max_help_scroll(lines: &[Line<'_>], width: u16, height: u16) -> usize {
    let width = usize::from(width.max(1));
    let height = usize::from(height);
    let rendered_rows: usize = lines
        .iter()
        .map(|line| wrapped_line_rows(line, width))
        .sum();
    rendered_rows.saturating_sub(height)
}

fn wrapped_line_rows(line: &Line<'_>, max_width: usize) -> usize {
    let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    if plain.is_empty() {
        return 1;
    }
    let mut rows = 1usize;
    let mut col = 0usize;
    for word in plain.split_inclusive(char::is_whitespace) {
        let w = UnicodeWidthStr::width(word);
        if col > 0 && col + w > max_width {
            rows += 1;
            col = 0;
        }
        if w > max_width {
            let extra = (col + w).saturating_sub(1) / max_width;
            rows += extra;
            let rem = (col + w) % max_width;
            col = if rem == 0 { max_width } else { rem };
        } else {
            col += w;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use ratatui::text::Line;

    use crate::keymap::Keymap;

    use super::{build_help_lines, wrapped_line_rows};

    #[test]
    fn help_lines_separate_long_key_columns_and_wrap_exact_width_chunks() {
        let lines = build_help_lines(&Keymap::default());
        for line in &lines {
            if line.spans.len() == 2 {
                assert!(line.spans[0].content.ends_with(' '));
            }
        }

        // A 4-char word wrapped at max_width=4 fills row 1 cleanly without losing col=4.
        assert_eq!(wrapped_line_rows(&Line::from("abcd e"), 4), 2);
        // A word longer than max_width that ends on an exact boundary wraps the next word to row 3.
        assert_eq!(wrapped_line_rows(&Line::from("abcdefgh x"), 4), 3);
    }
}
