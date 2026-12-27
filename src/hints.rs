use crate::pdf::{LinkTarget, PdfDocument, PdfRect};
use crate::render::scene::{CropRect, PageSlotSpec, SlotList};
use crate::search::highlight::{HighlightSpan, HighlightStyle, PageHighlight};
use crate::viewport::PageIndex;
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
    annotation: PdfRect,
    rect: PdfRect,
}

impl Hint {
    pub fn link_text(&self, doc: &PdfDocument) -> String {
        let Ok(page) = doc
            .text_extract_context()
            .extract_text_page(self.page.get())
        else {
            return String::new();
        };
        let r = self.annotation;
        let mut glyphs = page
            .glyphs
            .into_iter()
            .filter_map(|g| {
                let b = g.bbox?;
                let x = (b.x0 + b.x1) * 0.5;
                let y = (b.y0 + b.y1) * 0.5;
                ((r.x0..=r.x1).contains(&x) && (r.y0..=r.y1).contains(&y) && !g.ch.is_control())
                    .then_some((b, g.ch))
            })
            .collect::<Vec<_>>();
        // A single-line TOC entry may store its title, leaders and page number out of order.
        let single_line = glyphs.iter().any(|(b, _)| b.height() > r.height() * 0.5);
        if single_line {
            glyphs.sort_by(|a, b| a.0.x0.total_cmp(&b.0.x0));
        }
        let mut text = String::new();
        let mut right = None;
        let space_width = glyphs
            .iter()
            .map(|(b, _)| b.height())
            .fold(0.0_f32, f32::max)
            * 0.32;
        for (b, ch) in glyphs {
            if right.is_some_and(|x| b.x0 - x > space_width) && !text.ends_with(' ') {
                text.push(' ');
            }
            right = Some(b.x1);
            text.push(ch);
        }
        if let Some((title, tail)) = text.split_once("...")
            && tail
                .chars()
                .all(|ch| ch == '.' || ch.is_whitespace() || ch.is_ascii_digit())
        {
            text = title.trim_end().to_string();
        }
        text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        text
    }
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
                    annotation: link.rect,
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
        for (i, c) in hint.label.bytes().enumerate() {
            let x0 = x + (2 + 16 * i) as f32 * sx;
            ink.push(HighlightSpan {
                style: HighlightStyle::HintGlyph(c.to_ascii_uppercase()),
                rects: vec![PdfRect {
                    x0,
                    y0: y,
                    x1: x0 + 16. * sx,
                    y1: y + h,
                }],
            });
        }
    }
    for (rects, fill_rgba) in [
        (links, [255, 203, 45, 50]),
        (backgrounds, [250, 211, 112, 255]),
    ] {
        if !rects.is_empty() {
            spans.push(HighlightSpan {
                rects,
                style: HighlightStyle::Fill(fill_rgba),
            });
        }
    }
    spans.extend(ink);
    slot.highlights = PageHighlight::from_spans(slot.page, spans).map(Arc::new);
}

// DM Mono Medium at 22 px, A–Z centered in 16 × 20 grayscale masks.
pub fn glyph(letter: u8) -> &'static [u8] {
    const MASKS: &[u8; 26 * 320] = include_bytes!("hints/dm-mono-medium-22.alpha");
    let start = usize::from(letter - b'A') * 320;
    &MASKS[start..start + 320]
}
