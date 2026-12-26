use crate::pdf::{LinkTarget, PdfDocument, PdfRect};
use crate::render::scene::{CropRect, PageSlotSpec, SlotList};
use crate::search::highlight::{HighlightSpan, HighlightStyle, PageHighlight};
use crate::viewport::PageIndex;
use font8x8::UnicodeFonts;
use std::sync::Arc;

#[derive(Default)]
pub enum Hints {
    #[default]
    Off,
    Requested,
    Active(Vec<Hint>),
}
pub struct Hint {
    pub label: String,
    pub target: LinkTarget,
    page: PageIndex,
    rect: PdfRect,
}

fn visible(slot: &PageSlotSpec) -> (PdfRect, f32, f32) {
    let (w, h) = slot.display_size;
    let (x, y, pw, ph) = match slot.source_crop {
        CropRect::Full => (0, 0, w, h),
        CropRect::Region {
            x,
            y,
            page_width,
            page_height,
        } => (x, y, page_width, page_height),
    };
    let sx = slot.page_pt.0 / pw.max(1) as f32;
    let sy = slot.page_pt.1 / ph.max(1) as f32;
    (
        PdfRect {
            x0: x as f32 * sx,
            y0: y as f32 * sy,
            x1: (x + w) as f32 * sx,
            y1: (y + h) as f32 * sy,
        },
        sx,
        sy,
    )
}
pub fn collect(doc: &PdfDocument, slots: &SlotList) -> Vec<Hint> {
    let mut hints = vec![];
    for slot in slots.as_slice().into_iter().flatten() {
        let (v, _, _) = visible(slot);
        let mut links = doc.links(slot.page.get());
        links.sort_by(|a, b| {
            a.rect
                .y0
                .total_cmp(&b.rect.y0)
                .then(a.rect.x0.total_cmp(&b.rect.x0))
        });
        for link in links {
            let r = link.rect;
            let rect = PdfRect {
                x0: r.x0.max(v.x0),
                y0: r.y0.max(v.y0),
                x1: r.x1.min(v.x1),
                y1: r.y1.min(v.y1),
            };
            if rect.width() > 0. && rect.height() > 0. {
                hints.push(Hint {
                    page: slot.page,
                    rect,
                    target: link.target,
                    label: String::new(),
                });
            }
        }
    }
    let keys = b"asdfghjklqwertyuiopzxcvbnm";
    let digits = hints
        .len()
        .saturating_sub(1)
        .checked_ilog(keys.len())
        .unwrap_or(0)
        + 1;
    for (mut i, hint) in hints.iter_mut().enumerate() {
        for _ in 0..digits {
            hint.label.insert(0, keys[i % keys.len()] as char);
            i /= keys.len();
        }
    }
    hints
}

pub fn paint(slot: &mut PageSlotSpec, hints: &[Hint]) {
    let (v, sx, sy) = visible(slot);
    let mut spans = slot
        .highlights
        .as_ref()
        .map(|h| h.spans.clone())
        .unwrap_or_default();
    let mut backgrounds = vec![];
    let mut ink = vec![];
    let mut links = vec![];
    for hint in hints.iter().filter(|h| h.page == slot.page) {
        let r = hint.rect;
        links.push(r);
        let w = (hint.label.len() * 16 + 4) as f32 * sx;
        let h = 20. * sy;
        let x = (r.x0 - w).max(v.x0).min((v.x1 - w).max(v.x0));
        let y = ((r.y0 + r.y1 - h) * 0.5)
            .max(v.y0)
            .min((v.y1 - h).max(v.y0));
        backgrounds.push(PdfRect {
            x0: x,
            y0: y,
            x1: x + w,
            y1: y + h,
        });
        for (i, c) in hint.label.chars().enumerate() {
            if let Some(glyph) = font8x8::BASIC_FONTS.get(c.to_ascii_uppercase()) {
                for (row, bits) in glyph.iter().enumerate() {
                    for col in 0..8 {
                        if bits & (1 << col) != 0 {
                            let x0 = x + (2 + 16 * i + 2 * col) as f32 * sx;
                            let y0 = y + (2 + 2 * row) as f32 * sy;
                            ink.push(PdfRect {
                                x0,
                                y0,
                                x1: x0 + 2. * sx,
                                y1: y0 + 2. * sy,
                            });
                        }
                    }
                }
            }
        }
    }
    for (rects, fill_rgba) in [
        (links, [255, 203, 45, 50]),
        (backgrounds, [255, 215, 58, 255]),
        (ink, [22, 22, 26, 255]),
    ] {
        if !rects.is_empty() {
            spans.push(HighlightSpan {
                rects,
                style: HighlightStyle { fill_rgba },
            });
        }
    }
    slot.highlights = PageHighlight::from_spans(slot.page, spans).map(Arc::new);
}

pub fn draw_text(
    frame: &mut ratatui::Frame<'_>,
    slots: &SlotList,
    hints: &[Hint],
    cell: (u16, u16),
) {
    use ratatui::style::{Color, Modifier, Style};
    let style = Style::default()
        .fg(Color::Black)
        .bg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    for slot in slots.as_slice().into_iter().flatten() {
        let (v, _, _) = visible(slot);
        let area = crate::terminal::graphics::aligned_fit_area(
            slot.display_size,
            (cell.0.into(), cell.1.into()),
            slot.target_rect,
            slot.align,
        );
        for hint in hints.iter().filter(|h| h.page == slot.page) {
            let r = hint.rect;
            let dx = ((r.x0 - v.x0) / v.width() * f32::from(area.width)) as u16;
            let dy = (((r.y0 + r.y1) * 0.5 - v.y0) / v.height() * f32::from(area.height)) as u16;
            let x = area.x + dx.saturating_sub(hint.label.len() as u16);
            let y = area.y + dy.min(area.height - 1);
            frame.buffer_mut().set_stringn(
                x,
                y,
                hint.label.to_ascii_uppercase(),
                usize::from(area.right() - x),
                style,
            );
        }
    }
}
