mod document;
mod encoding;
mod outline;
#[cfg(test)]
pub(crate) mod test_support;
mod text;

use std::sync::Arc;

pub use document::{DocEpoch, PdfDocument};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
}

impl RgbaFrame {
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }

    pub fn to_pixels_vec(&self) -> Vec<u8> {
        self.pixels.to_vec()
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

impl TextPage {
    #[cfg(test)]
    pub fn plain_text(&self) -> String {
        self.glyphs.iter().map(|glyph| glyph.ch).collect()
    }
}
