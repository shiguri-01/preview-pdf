use crate::keymap::{ShortcutKey, normalize_key_event};
use crate::pdf::{LinkTarget, PdfDocument, PdfRect};
use crate::render::highlight::{HighlightSpan, HighlightStyle, PageHighlight};
use crate::render::scene::{CropRect, PageSlotSpec, SlotList};
use crate::viewport::PageIndex;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use std::sync::Arc;

#[derive(Debug)]
pub struct Hint {
    label: String,
    pub target: LinkTarget,
    pub page: PageIndex,
    pub annotation: PdfRect,
    rect: PdfRect,
    badge: PdfRect,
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
pub struct HintSession {
    hints: Vec<Hint>,
    previous: Option<ShortcutKey>,
}

pub enum HintInput {
    Ignored,
    Narrowed,
    Cancelled,
    Selected(Hint),
}

impl HintSession {
    pub fn new(
        doc: &PdfDocument,
        slots: &SlotList,
        trigger: Option<ShortcutKey>,
    ) -> Result<Self, &'static str> {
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
                        badge: rect,
                        rect,
                        target: link.target,
                        label: String::new(),
                    });
                }
            }
        }
        assign_labels(&mut hints, trigger);
        for slot in slots.as_slice().into_iter().flatten() {
            if !place_labels(slot, &mut hints) {
                return Err("zoom in to show link hints");
            }
        }
        if hints.is_empty() {
            return Err("no visible links");
        }
        Ok(Self {
            hints,
            previous: trigger,
        })
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> HintInput {
        if key.code == KeyCode::Esc {
            return HintInput::Cancelled;
        }
        if key.kind != KeyEventKind::Press
            || self
                .previous
                .is_some_and(|previous| normalize_key_event(key) == Some(previous))
        {
            return HintInput::Ignored;
        }
        let KeyCode::Char(c) = key.code else {
            return HintInput::Cancelled;
        };
        if !key.modifiers.is_empty() {
            return HintInput::Cancelled;
        }
        self.previous = Some(ShortcutKey::char(c));
        self.hints.retain_mut(|hint| {
            if !hint.label.starts_with(c) {
                return false;
            }
            hint.label.remove(0);
            true
        });
        // Equal-length labels make a complete match unambiguous.
        match self.hints.first() {
            None => HintInput::Cancelled,
            Some(first) if first.label.is_empty() => HintInput::Selected(self.hints.swap_remove(0)),
            Some(_) => HintInput::Narrowed,
        }
    }

    pub fn paint(&self, slot: &mut PageSlotSpec) {
        paint(slot, &self.hints);
    }
}

// A held key can arrive as ordinary presses. Each position excludes the
// preceding key, including the shortcut that opened the hints.
fn assign_labels(hints: &mut [Hint], trigger: Option<ShortcutKey>) {
    const KEYS: &str = "asdfghjklqwertyuiopzxcvbnm";
    let first = KEYS
        .chars()
        .filter(|&c| Some(ShortcutKey::char(c)) != trigger)
        .collect::<Vec<_>>();
    let radix = KEYS.len() - 1;
    let mut stride = 1;
    while hints.len().saturating_sub(1) / stride >= first.len() {
        stride *= radix;
    }
    for (index, hint) in hints.iter_mut().enumerate() {
        let mut step = stride;
        let mut c = first[index / step];
        hint.label.push(c);
        while step > 1 {
            step /= radix;
            c = KEYS
                .chars()
                .filter(|&next| next != c)
                .nth(index / step % radix)
                .expect("digit fits reduced alphabet");
            hint.label.push(c);
        }
    }
}

// Keep the natural anchor whenever possible. Search nearby columns first
// so adjacent lines can share the margin without obscuring each other.
fn place_labels(slot: &PageSlotSpec, hints: &mut [Hint]) -> bool {
    let (v, sx, sy) = visible(slot);
    let (width, height) = slot.display_size;
    let mut placed: Vec<(u32, u32)> = Vec::new();
    for hint in hints.iter_mut().filter(|h| h.page == slot.page) {
        let w = 16 * hint.label.len() as u32 + 4;
        let h = 20;
        if width < w || height < h {
            return false;
        }
        let r = hint.rect;
        let left = ((r.x0 - v.x0) / sx).round() as u32;
        let top = (((r.y0 + r.y1) * 0.5 - v.y0) / sy - 10.).round() as u32;
        let x = left.saturating_sub(w).min(width - w);
        let y = top.min(height - h);
        let Some((x, y)) = label_position(&placed, (x, y), (w, h), (width, height)) else {
            return false;
        };
        placed.insert(placed.partition_point(|&(px, _)| px < x), (x, y));
        hint.badge = PdfRect {
            x0: v.x0 + x as f32 * sx,
            y0: v.y0 + y as f32 * sy,
            x1: v.x0 + (x + w) as f32 * sx,
            y1: v.y0 + (y + h) as f32 * sy,
        };
    }
    true
}

fn label_position(
    placed: &[(u32, u32)],
    (x, y): (u32, u32),
    (w, h): (u32, u32),
    (width, height): (u32, u32),
) -> Option<(u32, u32)> {
    if placed
        .iter()
        .all(|&(px, py)| x.abs_diff(px) >= w || y.abs_diff(py) >= h)
    {
        return Some((x, y));
    }
    // A nearest free row either contains the anchor or touches another label.
    let mut rows = vec![y];
    for &(_, py) in placed {
        rows.extend([py.saturating_sub(h), (py + h).min(height - h)]);
    }
    rows.sort_unstable_by_key(|&row| (row.abs_diff(y), row));
    rows.dedup();
    let mut best: Option<(u32, u32, u32)> = None;
    for row in rows {
        let cost = row.abs_diff(y) * 2;
        if best.is_some_and(|(score, _, _)| score <= cost) {
            break;
        }
        let mut start = 0;
        // Labels are sorted by x. The right edge closes the last gap.
        for end in placed
            .iter()
            .filter(|(_, py)| py.abs_diff(row) < h)
            .map(|&(px, _)| px)
            .chain([width])
        {
            if end >= start + w {
                let col = x.clamp(start, end - w);
                let candidate = (cost + col.abs_diff(x), col, row);
                best = Some(best.map_or(candidate, |b| b.min(candidate)));
            }
            start = end + w;
        }
    }
    best.map(|(_, x, y)| (x, y))
}

fn paint(slot: &mut PageSlotSpec, hints: &[Hint]) {
    let (_, sx, _) = visible(slot);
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
        let badge = hint.badge;
        backgrounds.push(badge);
        for (i, c) in hint.label.bytes().enumerate() {
            let x0 = badge.x0 + (2 + 16 * i) as f32 * sx;
            ink.push(HighlightSpan {
                style: HighlightStyle::HintGlyph(c.to_ascii_uppercase()),
                rects: vec![PdfRect {
                    x0,
                    y0: badge.y0,
                    x1: x0 + 16. * sx,
                    y1: badge.y1,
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

#[test]
fn adjacent_links_have_separate_labels() {
    use crate::terminal::HorizontalAlign;
    use crate::viewport::QuantizedScale;
    let page = PageIndex(0);
    let mut slot = PageSlotSpec {
        page,
        target_rect: Default::default(),
        display_size: (120, 100),
        source_crop: CropRect::Full,
        scale: QuantizedScale::from_f32(1.),
        align: HorizontalAlign::Center,
        page_pt: (120., 100.),
        highlights: None,
    };
    let hints = [("a", 10.), ("s", 21.), ("d", 32.)].map(|(label, y)| {
        let rect = PdfRect {
            x0: 5.,
            y0: y,
            x1: 90.,
            y1: y + 10.,
        };
        Hint {
            page,
            rect,
            annotation: rect,
            badge: rect,
            target: LinkTarget::Page(1),
            label: label.into(),
        }
    });
    let mut hints = Vec::from(hints);
    assert!(place_labels(&slot, &mut hints));
    paint(&mut slot, &hints);
    let hl = slot.highlights.expect("visible labels");
    let labels: Vec<_> = hl
        .spans
        .iter()
        .filter(|s| matches!(s.style, HighlightStyle::HintGlyph(_)))
        .flat_map(|s| &s.rects)
        .collect();
    assert_eq!(labels.len(), 3);
    for (i, a) in labels.iter().enumerate() {
        for b in &labels[i + 1..] {
            assert!(a.x1 <= b.x0 || b.x1 <= a.x0 || a.y1 <= b.y0 || b.y1 <= a.y0);
        }
    }
}
