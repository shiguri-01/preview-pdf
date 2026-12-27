use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;

use crate::pdf::PdfRect;
use crate::viewport::PageIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HighlightStyle {
    Fill([u8; 4]),
    HintGlyph(u8),
}

impl HighlightStyle {
    pub const SEARCH_HIT: Self = Self::Fill([255, 196, 79, 96]);
}

#[derive(Debug, Clone, PartialEq)]
pub struct HighlightSpan {
    pub rects: Vec<PdfRect>,
    pub style: HighlightStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PageHighlight {
    pub page: PageIndex,
    pub spans: Vec<HighlightSpan>,
    pub stamp: NonZeroU64,
}

impl PageHighlight {
    pub fn requires_display_resolution(&self) -> bool {
        self.spans
            .iter()
            .any(|s| matches!(s.style, HighlightStyle::HintGlyph(_)))
    }

    pub fn from_spans(page: PageIndex, spans: Vec<HighlightSpan>) -> Option<Self> {
        if spans.is_empty() {
            return None;
        }
        let stamp = compute_stamp(page, &spans);
        Some(Self { page, spans, stamp })
    }
}

fn compute_stamp(page: PageIndex, spans: &[HighlightSpan]) -> NonZeroU64 {
    let mut hasher = DefaultHasher::new();
    page.get().hash(&mut hasher);
    for span in spans {
        span.style.hash(&mut hasher);
        for rect in &span.rects {
            quantize(rect.x0).hash(&mut hasher);
            quantize(rect.y0).hash(&mut hasher);
            quantize(rect.x1).hash(&mut hasher);
            quantize(rect.y1).hash(&mut hasher);
        }
    }
    NonZeroU64::new(hasher.finish() | 1).expect("bitwise OR with 1 guarantees non-zero stamp")
}

fn quantize(value: f32) -> i32 {
    (value * 100.0).round() as i32
}
