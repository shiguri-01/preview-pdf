mod destination;
mod document;
mod encoding;
mod links;
mod outline;
#[cfg(test)]
pub(crate) mod test_support;
mod text;

pub use document::{DocEpoch, InputSource, PdfDocument};

pub const MAX_RENDER_PIXELS: f32 = 16_000_000.0;

pub fn clamp_scale_to_pixel_budget(scale: f32, page_pt: (f32, f32)) -> f32 {
    let (page_w, page_h) = page_pt;
    let area = f64::from(page_w) * f64::from(page_h);
    if !area.is_finite() || area <= 0.0 {
        return scale;
    }
    let max_scale = (f64::from(MAX_RENDER_PIXELS) / area).sqrt() as f32;
    if max_scale.is_finite() && max_scale > 0.0 {
        scale.min(max_scale)
    } else {
        scale
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaFrame {
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineNode {
    pub title: String,
    pub page: usize,
    pub children: Vec<OutlineNode>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl PdfRect {
    pub fn width(self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextGlyph {
    pub ch: char,
    pub bbox: Option<PdfRect>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextPage {
    pub width_pt: f32,
    pub height_pt: f32,
    pub glyphs: Vec<TextGlyph>,
    pub dropped_glyphs: usize,
}

#[derive(Clone, Debug)]
pub enum LinkTarget {
    Page(usize),
    Url(String),
}
#[derive(Clone, Debug)]
pub struct Link {
    pub rect: PdfRect,
    pub target: LinkTarget,
}
