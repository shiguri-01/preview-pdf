use ratatui::layout::Rect;

pub use crate::pdf::MAX_RENDER_PIXELS;

pub const ZOOM_MIN: f32 = 0.25;
pub const ZOOM_MAX: f32 = 4.0;
pub const SCALE_QUANTUM: f32 = 0.05;
pub const MIN_BASE_RENDER_SCALE: f32 = 1.0;
pub const DEFAULT_PAGE_SIZE_PT: (f32, f32) = (612.0, 792.0);
pub const SPREAD_GAP_CELLS: u16 = 3;

const ZOOM_STEPS: [f32; 10] = [ZOOM_MIN, 0.5, 0.75, 1.0, 1.1, 1.25, 1.5, 2.0, 3.0, ZOOM_MAX];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PageIndex(pub usize);

impl PageIndex {
    pub const fn new(zero_based: usize) -> Self {
        Self(zero_based)
    }

    pub const fn get(self) -> usize {
        self.0
    }

    pub const fn display(self) -> usize {
        self.0 + 1
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    serde::Serialize,
    serde::Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    #[default]
    Single,
    Spread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpreadDirection {
    #[default]
    Ltr,
    Rtl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpreadCover {
    #[default]
    Paired,
    Cover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PanOffset {
    pub cells_x: i32,
    pub cells_y: i32,
}

impl PanOffset {
    pub fn clamp_to_pixel_bounds(self, max_x_px: u32, max_y_px: u32, cell_px: (u16, u16)) -> Self {
        Self {
            cells_x: self.cells_x.clamp(0, max_pan_cells(max_x_px, cell_px.0)),
            cells_y: self.cells_y.clamp(0, max_pan_cells(max_y_px, cell_px.1)),
        }
    }

    pub fn pixel_origin(self, max_x_px: u32, max_y_px: u32, cell_px: (u16, u16)) -> (u32, u32) {
        (
            pan_cell_origin_px(self.cells_x, cell_px.0, max_x_px),
            pan_cell_origin_px(self.cells_y, cell_px.1, max_y_px),
        )
    }
}

fn max_pan_cells(max_px: u32, cell_px: u16) -> i32 {
    (max_px / u32::from(cell_px.max(1))).min(i32::MAX as u32) as i32
}

fn pan_cell_origin_px(cells: i32, cell_px: u16, max_px: u32) -> u32 {
    u32::try_from(cells)
        .unwrap_or(0)
        .saturating_mul(u32::from(cell_px.max(1)))
        .min(max_px)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QuantizedScale(u32);

impl QuantizedScale {
    pub fn from_f32(scale: f32) -> Self {
        if !scale.is_finite() || scale <= 0.0 {
            return Self(milli_from_f32(MIN_BASE_RENDER_SCALE));
        }
        let quantized = ((scale / SCALE_QUANTUM).round() * SCALE_QUANTUM).max(SCALE_QUANTUM);
        Self(milli_from_f32(quantized))
    }

    pub fn as_f32(self) -> f32 {
        self.0 as f32 / 1000.0
    }
}

fn milli_from_f32(scale: f32) -> u32 {
    (scale.max(SCALE_QUANTUM) * 1000.0).round().max(1.0) as u32
}

pub fn clamp_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return 1.0;
    }
    zoom.clamp(ZOOM_MIN, ZOOM_MAX)
}

pub fn zoom_eq(left: f32, right: f32) -> bool {
    (left - right).abs() <= 0.0005
}

pub fn next_zoom_step(current: f32) -> f32 {
    ZOOM_STEPS
        .iter()
        .copied()
        .find(|step| *step > current + 0.0005)
        .unwrap_or(ZOOM_MAX)
}

pub fn prev_zoom_step(current: f32) -> f32 {
    ZOOM_STEPS
        .iter()
        .rev()
        .copied()
        .find(|step| *step < current - 0.0005)
        .unwrap_or(ZOOM_MIN)
}

pub fn compute_target_scale(
    slot_area: Rect,
    cell_px: (u16, u16),
    page_pt: (f32, f32),
    zoom: f32,
    max_base_render_scale: f32,
) -> QuantizedScale {
    let (page_w_pt, page_h_pt) = page_pt;
    if !page_w_pt.is_finite() || !page_h_pt.is_finite() || page_w_pt <= 0.0 || page_h_pt <= 0.0 {
        return QuantizedScale::from_f32(MIN_BASE_RENDER_SCALE);
    }

    let cell_w = f32::from(cell_px.0.max(1));
    let cell_h = f32::from(cell_px.1.max(1));
    let viewport_w_px = f32::from(slot_area.width.max(1)) * cell_w;
    let viewport_h_px = f32::from(slot_area.height.max(1)) * cell_h;
    let fit_scale = (viewport_w_px / page_w_pt).min(viewport_h_px / page_h_pt);
    if !fit_scale.is_finite() || fit_scale <= 0.0 {
        return QuantizedScale::from_f32(MIN_BASE_RENDER_SCALE);
    }

    let effective_max_base = max_base_render_scale.max(MIN_BASE_RENDER_SCALE);
    let base_scale = fit_scale.clamp(MIN_BASE_RENDER_SCALE, effective_max_base);
    let raw_budget_max = (f64::from(MAX_RENDER_PIXELS)
        / (f64::from(page_w_pt) * f64::from(page_h_pt)))
    .sqrt() as f32;
    let pixel_budget_max =
        ((raw_budget_max / SCALE_QUANTUM).floor() * SCALE_QUANTUM).max(SCALE_QUANTUM);
    let target = (clamp_zoom(zoom) * base_scale).min(pixel_budget_max);
    QuantizedScale::from_f32(target)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisiblePages {
    pub anchor: PageIndex,
    pub trailing: Option<PageIndex>,
    pub left: Option<PageIndex>,
    pub right: Option<PageIndex>,
}

impl VisiblePages {
    pub fn contains(self, page: PageIndex) -> bool {
        self.anchor == page || self.trailing == Some(page)
    }

    pub fn format_target(self) -> String {
        match self.trailing {
            Some(trailing) => format!("pp.{}-{}", self.anchor.display(), trailing.display()),
            None => format!("p.{}", self.anchor.display()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportState {
    pub page: PageIndex,
    pub layout: LayoutMode,
    pub spread_direction: SpreadDirection,
    pub spread_cover: SpreadCover,
    pub zoom: f32,
    pub pan: PanOffset,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            page: PageIndex(0),
            layout: LayoutMode::Single,
            spread_direction: SpreadDirection::Ltr,
            spread_cover: SpreadCover::Paired,
            zoom: 1.0,
            pan: PanOffset::default(),
        }
    }
}

impl ViewportState {
    pub fn normalize_page(&self, page: PageIndex, page_count: usize) -> PageIndex {
        if page_count == 0 {
            return PageIndex(0);
        }
        let clamped = page.get().min(page_count - 1);
        let normalized = match self.layout {
            LayoutMode::Single => clamped,
            LayoutMode::Spread => match self.spread_cover {
                SpreadCover::Paired => clamped.saturating_sub(clamped % 2),
                SpreadCover::Cover => {
                    if clamped == 0 {
                        0
                    } else {
                        clamped.saturating_sub((clamped - 1) % 2)
                    }
                }
            },
        };
        PageIndex(normalized)
    }

    pub fn normalize_current_page(&mut self, page_count: usize) -> bool {
        let normalized = self.normalize_page(self.page, page_count);
        let changed = normalized != self.page;
        self.page = normalized;
        changed
    }

    pub fn next_page(&self, from: PageIndex, page_count: usize) -> PageIndex {
        if page_count == 0 {
            return PageIndex(0);
        }
        let anchor = self.normalize_page(from, page_count).get();
        let next = match self.layout {
            LayoutMode::Single => (anchor + 1).min(page_count - 1),
            LayoutMode::Spread => {
                let candidate = if self.spread_cover == SpreadCover::Cover && anchor == 0 {
                    1
                } else {
                    anchor.saturating_add(2)
                };
                if candidate < page_count {
                    candidate
                } else {
                    anchor
                }
            }
        };
        PageIndex(next)
    }

    pub fn prev_page(&self, from: PageIndex, page_count: usize) -> PageIndex {
        if page_count == 0 {
            return PageIndex(0);
        }
        let anchor = self.normalize_page(from, page_count).get();
        let prev = match self.layout {
            LayoutMode::Single => anchor.saturating_sub(1),
            LayoutMode::Spread => {
                if self.spread_cover == SpreadCover::Cover && anchor == 1 {
                    0
                } else {
                    anchor.saturating_sub(2)
                }
            }
        };
        PageIndex(prev)
    }

    pub fn visible_pages(&self, page_count: usize) -> VisiblePages {
        self.visible_pages_for(self.page, page_count)
    }

    pub fn visible_pages_for(&self, page: PageIndex, page_count: usize) -> VisiblePages {
        if page_count == 0 {
            return VisiblePages {
                anchor: PageIndex(0),
                trailing: None,
                left: Some(PageIndex(0)),
                right: None,
            };
        }

        let anchor = self.normalize_page(page, page_count);
        if self.layout == LayoutMode::Single
            || (self.spread_cover == SpreadCover::Cover && anchor.get() == 0)
        {
            return VisiblePages {
                anchor,
                trailing: None,
                left: Some(anchor),
                right: None,
            };
        }

        let trailing = (anchor.get() + 1 < page_count).then_some(PageIndex(anchor.get() + 1));
        let (left, right) = match self.spread_direction {
            SpreadDirection::Ltr => (Some(anchor), trailing),
            SpreadDirection::Rtl => (trailing, Some(anchor)),
        };
        VisiblePages {
            anchor,
            trailing,
            left,
            right,
        }
    }

    pub fn presentation_for(&self, visible: VisiblePages) -> LayoutMode {
        match self.layout {
            LayoutMode::Single => LayoutMode::Single,
            LayoutMode::Spread
                if self.spread_cover == SpreadCover::Cover && visible.anchor.get() == 0 =>
            {
                LayoutMode::Single
            }
            LayoutMode::Spread => LayoutMode::Spread,
        }
    }

    pub fn set_zoom(&mut self, zoom: f32) -> bool {
        let clamped = clamp_zoom(zoom);
        if zoom_eq(self.zoom, clamped) {
            return false;
        }
        self.zoom = clamped;
        if self.zoom <= 1.0 {
            self.pan = PanOffset::default();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::{
        LayoutMode, PageIndex, SpreadCover, SpreadDirection, ViewportState, compute_target_scale,
    };

    #[test]
    fn compute_target_scale_is_monotonic_with_viewport_and_respects_budget() {
        let small =
            compute_target_scale(Rect::new(0, 0, 40, 20), (10, 20), (612.0, 792.0), 1.0, 2.5);
        let medium =
            compute_target_scale(Rect::new(0, 0, 120, 40), (10, 20), (612.0, 792.0), 1.0, 2.5);
        let large =
            compute_target_scale(Rect::new(0, 0, 240, 80), (10, 20), (612.0, 792.0), 1.0, 2.5);

        assert!(small <= medium);
        assert!(medium <= large);
        assert!(large.as_f32() <= 2.5);

        // Giant zoom on US Letter is capped by pixel budget instead of scaling to 10.0x (~194 MiB).
        let max_zoom =
            compute_target_scale(Rect::new(0, 0, 240, 80), (10, 20), (612.0, 792.0), 4.0, 2.5);
        assert!(max_zoom.as_f32() < 6.0);
    }

    #[test]
    fn spread_cover_presents_first_page_solo_and_pairs_afterward() {
        let state = ViewportState {
            layout: LayoutMode::Spread,
            spread_direction: SpreadDirection::Rtl,
            spread_cover: SpreadCover::Cover,
            ..ViewportState::default()
        };

        let cover = state.visible_pages_for(PageIndex(0), 8);
        assert_eq!(cover.trailing, None);
        assert_eq!(cover.left, Some(PageIndex(0)));
        assert_eq!(cover.right, None);
        assert_eq!(state.presentation_for(cover), LayoutMode::Single);

        let spread = state.visible_pages_for(PageIndex(1), 8);
        assert_eq!(spread.anchor, PageIndex(1));
        assert_eq!(spread.trailing, Some(PageIndex(2)));
        assert_eq!(spread.left, Some(PageIndex(2)));
        assert_eq!(spread.right, Some(PageIndex(1)));
        assert_eq!(state.presentation_for(spread), LayoutMode::Spread);
        assert_eq!(state.next_page(PageIndex(0), 8), PageIndex(1));
        assert_eq!(state.next_page(PageIndex(1), 8), PageIndex(3));
        assert_eq!(state.prev_page(PageIndex(3), 8), PageIndex(1));
        assert_eq!(state.prev_page(PageIndex(1), 8), PageIndex(0));
    }
}
