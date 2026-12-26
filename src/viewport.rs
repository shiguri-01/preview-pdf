use ratatui::layout::Rect;

pub use crate::pdf::MAX_RENDER_PIXELS;

pub const ZOOM_MIN: f32 = 0.25;
pub const ZOOM_MAX: f32 = 4.0;
const SCALE_QUANTUM_F64: f64 = 0.05;
const SCALE_QUANTUM_MILLI: u32 = 50;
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
    pub cells_x: u32,
    pub cells_y: u32,
}

impl PanOffset {
    pub fn clamp_to_pixel_bounds(self, max_x_px: u32, max_y_px: u32, cell_px: (u16, u16)) -> Self {
        Self {
            cells_x: self.cells_x.min(max_pan_cells(max_x_px, cell_px.0)),
            cells_y: self.cells_y.min(max_pan_cells(max_y_px, cell_px.1)),
        }
    }

    pub fn pixel_origin(self, max_x_px: u32, max_y_px: u32, cell_px: (u16, u16)) -> (u32, u32) {
        (
            pan_cell_origin_px(self.cells_x, cell_px.0, max_x_px),
            pan_cell_origin_px(self.cells_y, cell_px.1, max_y_px),
        )
    }
}

fn max_pan_cells(max_px: u32, cell_px: u16) -> u32 {
    max_px / u32::from(cell_px.max(1))
}

fn pan_cell_origin_px(cells: u32, cell_px: u16, max_px: u32) -> u32 {
    cells.saturating_mul(u32::from(cell_px.max(1))).min(max_px)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QuantizedScale(u32);

impl QuantizedScale {
    pub fn from_f32(scale: f32) -> Self {
        Self::quantize(f64::from(scale), f64::round)
    }

    fn ceil_from_f64(scale: f64) -> Self {
        Self::quantize(scale, |steps| (steps - 1e-4).ceil())
    }

    fn floor_from_f64(scale: f64) -> Self {
        Self::quantize(scale, f64::floor)
    }

    fn quantize(scale: f64, round_steps: impl FnOnce(f64) -> f64) -> Self {
        if !scale.is_finite() || scale <= 0.0 {
            return Self(1000);
        }
        let steps = round_steps(scale / SCALE_QUANTUM_F64)
            .clamp(1.0, f64::from(u32::MAX / SCALE_QUANTUM_MILLI)) as u32;
        Self(steps.saturating_mul(SCALE_QUANTUM_MILLI))
    }

    pub fn as_f32(self) -> f32 {
        self.0 as f32 / 1000.0
    }
}

pub fn clamp_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return 1.0;
    }
    let clamped = zoom.clamp(ZOOM_MIN, ZOOM_MAX);
    if zoom_eq(clamped, 1.0) { 1.0 } else { clamped }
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

fn slot_pixel_bounds(slot_area: Rect, cell_px: (u16, u16)) -> (u32, u32) {
    (
        u32::from(slot_area.width.max(1)).saturating_mul(u32::from(cell_px.0.max(1))),
        u32::from(slot_area.height.max(1)).saturating_mul(u32::from(cell_px.1.max(1))),
    )
}

fn valid_page_pt(page_pt: (f32, f32)) -> Option<(f64, f64)> {
    (page_pt.0.is_finite() && page_pt.1.is_finite() && page_pt.0 > 0.0 && page_pt.1 > 0.0)
        .then_some((f64::from(page_pt.0), f64::from(page_pt.1)))
}

fn fit_page_pixels(slot_area: Rect, cell_px: (u16, u16), page_pt: (f32, f32)) -> (u32, u32) {
    let (max_w, max_h) = slot_pixel_bounds(slot_area, cell_px);
    let (page_w, page_h) = valid_page_pt(page_pt).unwrap_or((
        f64::from(DEFAULT_PAGE_SIZE_PT.0),
        f64::from(DEFAULT_PAGE_SIZE_PT.1),
    ));

    if f64::from(max_w) * page_h <= f64::from(max_h) * page_w {
        let h = (f64::from(max_w) * page_h / page_w).round() as u32;
        (max_w.max(1), h.clamp(1, max_h.max(1)))
    } else {
        let w = (f64::from(max_h) * page_w / page_h).round() as u32;
        (w.clamp(1, max_w.max(1)), max_h.max(1))
    }
}

pub fn compute_display_pixels(
    slot_area: Rect,
    cell_px: (u16, u16),
    page_pt: (f32, f32),
    zoom: f32,
) -> (u32, u32) {
    let (fit_w, fit_h) = fit_page_pixels(slot_area, cell_px, page_pt);
    let zoom = clamp_zoom(zoom);
    if zoom_eq(zoom, 1.0) {
        return (fit_w, fit_h);
    }
    let z = f64::from(zoom);
    let w = (f64::from(fit_w) * z)
        .round()
        .clamp(1.0, f64::from(u32::MAX)) as u32;
    let h = (f64::from(fit_h) * z)
        .round()
        .clamp(1.0, f64::from(u32::MAX)) as u32;
    (w, h)
}

pub fn compute_target_scale(
    slot_area: Rect,
    cell_px: (u16, u16),
    page_pt: (f32, f32),
    zoom: f32,
    max_base_render_scale: f32,
) -> QuantizedScale {
    let Some((page_w, page_h)) = valid_page_pt(page_pt) else {
        return QuantizedScale::from_f32(MIN_BASE_RENDER_SCALE);
    };

    let (viewport_w_px, viewport_h_px) = slot_pixel_bounds(slot_area, cell_px);
    let fit_scale = (f64::from(viewport_w_px) / page_w).min(f64::from(viewport_h_px) / page_h);
    if !fit_scale.is_finite() || fit_scale <= 0.0 {
        return QuantizedScale::from_f32(MIN_BASE_RENDER_SCALE);
    }

    let zoom = f64::from(clamp_zoom(zoom));
    let effective_max_base = f64::from(max_base_render_scale.max(MIN_BASE_RENDER_SCALE));
    let max_render_scale = effective_max_base * zoom.max(1.0);
    let desired = (fit_scale * zoom).clamp(f64::from(MIN_BASE_RENDER_SCALE), max_render_scale);
    let raw_budget_max = (f64::from(MAX_RENDER_PIXELS) / (page_w * page_h)).sqrt();
    let ceiled = QuantizedScale::ceil_from_f64(desired);
    let cap = QuantizedScale::floor_from_f64(max_render_scale.min(raw_budget_max));
    ceiled.min(cap)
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

    fn all_in(self, other: Self) -> bool {
        other.contains(self.anchor)
            && self
                .trailing
                .is_none_or(|trailing| other.contains(trailing))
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
    page: PageIndex,
    layout: LayoutMode,
    spread_direction: SpreadDirection,
    spread_cover: SpreadCover,
    zoom: f32,
    pan: PanOffset,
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
    pub fn new(
        page: PageIndex,
        layout: LayoutMode,
        spread_direction: SpreadDirection,
        spread_cover: SpreadCover,
        zoom: f32,
        page_count: usize,
    ) -> Self {
        let mut state = Self {
            page: PageIndex(0),
            layout,
            spread_direction,
            spread_cover,
            zoom: clamp_zoom(zoom),
            pan: PanOffset::default(),
        };
        state.page = state.normalize_page(page, page_count);
        state
    }

    pub const fn page(&self) -> PageIndex {
        self.page
    }

    pub const fn zoom(&self) -> f32 {
        self.zoom
    }

    pub const fn pan(&self) -> PanOffset {
        self.pan
    }

    fn normalize_page(&self, page: PageIndex, page_count: usize) -> PageIndex {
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

    pub fn set_page(&mut self, page: PageIndex, page_count: usize) -> bool {
        let normalized = self.normalize_page(page, page_count);
        if normalized == self.page {
            return false;
        }
        self.page = normalized;
        self.pan = PanOffset::default();
        true
    }

    pub fn reconcile_page_count(&mut self, old_page_count: usize, new_page_count: usize) {
        let prev_visible = self.visible_pages(old_page_count);
        self.page = self.normalize_page(self.page, new_page_count);
        let next_visible = self.visible_pages(new_page_count);
        if !prev_visible.all_in(next_visible) {
            self.pan = PanOffset::default();
        }
    }

    pub fn set_layout_single(&mut self, page_count: usize) -> bool {
        let prev = (self.layout, self.page);
        self.layout = LayoutMode::Single;
        self.page = self.normalize_page(self.page, page_count);
        let changed = prev != (self.layout, self.page);
        if changed {
            self.pan = PanOffset::default();
        }
        changed
    }

    pub fn set_layout_spread(
        &mut self,
        direction: Option<SpreadDirection>,
        cover: Option<SpreadCover>,
        page_count: usize,
    ) -> bool {
        let prev = (
            self.layout,
            self.spread_direction,
            self.spread_cover,
            self.page,
        );
        self.layout = LayoutMode::Spread;
        if let Some(dir) = direction {
            self.spread_direction = dir;
        }
        if let Some(cov) = cover {
            self.spread_cover = cov;
        }
        self.page = self.normalize_page(self.page, page_count);
        let changed = prev
            != (
                self.layout,
                self.spread_direction,
                self.spread_cover,
                self.page,
            );
        if changed {
            self.pan = PanOffset::default();
        }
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

    pub fn pan_by(&mut self, dx: i32, dy: i32) -> bool {
        if self.zoom <= 1.0 {
            self.pan = PanOffset::default();
            return false;
        }
        let next = PanOffset {
            cells_x: self.pan.cells_x.saturating_add_signed(dx),
            cells_y: self.pan.cells_y.saturating_add_signed(dy),
        };
        if next == self.pan {
            return false;
        }
        self.pan = next;
        true
    }

    pub fn reconcile_pan(&mut self, effective_pan: PanOffset) {
        self.pan = if self.zoom <= 1.0 {
            PanOffset::default()
        } else {
            effective_pan
        };
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::{
        LayoutMode, PageIndex, PanOffset, SpreadCover, SpreadDirection, ViewportState, clamp_zoom,
        compute_display_pixels, compute_target_scale,
    };

    #[test]
    fn clamp_zoom_normalizes_near_unit_zoom_to_exact_one() {
        assert_eq!(clamp_zoom(1.0002), 1.0);
        assert_eq!(clamp_zoom(0.9998), 1.0);
        assert_eq!(clamp_zoom(1.1), 1.1);
    }

    #[test]
    fn compute_display_pixels_fills_constraining_axis_at_unit_zoom_and_scales_proportionally() {
        // Height-limited portrait page in a wide slot.
        let fit = compute_display_pixels(Rect::new(0, 0, 120, 60), (10, 20), (500.0, 660.0), 1.0);
        assert_eq!(fit.1, 1200);
        assert!(fit.0 < 1200);

        // Width-limited landscape page in a narrow slot.
        let wide = compute_display_pixels(Rect::new(0, 0, 60, 60), (10, 20), (800.0, 400.0), 1.0);
        assert_eq!(wide.0, 600);
        assert_eq!(wide.1, 300);

        // Zoom out and zoom in scale proportionally from the 1.0x fit dimensions.
        let half = compute_display_pixels(Rect::new(0, 0, 120, 60), (10, 20), (500.0, 660.0), 0.5);
        assert_eq!(half.1, 600);
        let double =
            compute_display_pixels(Rect::new(0, 0, 120, 60), (10, 20), (500.0, 660.0), 2.0);
        assert_eq!(double.1, 2400);
    }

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

        // Non-quantum max_render_scale (2.5 * 1.25 = 3.125) floors rather than exceeding the cap.
        let capped = compute_target_scale(
            Rect::new(0, 0, 240, 80),
            (10, 20),
            (200.0, 200.0),
            1.25,
            2.5,
        );
        assert!(capped.as_f32() <= 3.125);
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

    #[test]
    fn reconcile_page_count_keeps_pan_iff_all_visible_pages_remain() {
        let panned = PanOffset {
            cells_x: 12,
            cells_y: 8,
        };
        for layout in [LayoutMode::Single, LayoutMode::Spread] {
            for dir in [SpreadDirection::Ltr, SpreadDirection::Rtl] {
                for cover in [SpreadCover::Paired, SpreadCover::Cover] {
                    for old_count in 1..=6 {
                        for new_count in 1..=6 {
                            for start in 0..old_count {
                                let mut state = ViewportState::new(
                                    PageIndex(start),
                                    layout,
                                    dir,
                                    cover,
                                    2.0,
                                    old_count,
                                );
                                assert!(state.pan_by(12, 8));
                                let before = state.visible_pages(old_count);

                                state.reconcile_page_count(old_count, new_count);
                                let after = state.visible_pages(new_count);

                                assert!(after.anchor.get() < new_count);
                                assert!(after.trailing.is_none_or(|p| p.get() < new_count));

                                let all_remained = [Some(before.anchor), before.trailing]
                                    .into_iter()
                                    .flatten()
                                    .all(|page| after.contains(page));
                                let expected_pan = if all_remained {
                                    panned
                                } else {
                                    PanOffset::default()
                                };
                                assert_eq!(
                                    state.pan(),
                                    expected_pan,
                                    "layout={layout:?} dir={dir:?} cover={cover:?} {old_count}->{new_count} start={start}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn viewport_transitions_maintain_pan_invariants() {
        let panned = PanOffset {
            cells_x: 12,
            cells_y: 8,
        };

        // Layout transitions reset pan iff configuration or page changes.
        for layout in [LayoutMode::Single, LayoutMode::Spread] {
            for dir in [SpreadDirection::Ltr, SpreadDirection::Rtl] {
                for cover in [SpreadCover::Paired, SpreadCover::Cover] {
                    for page_count in 1..=4 {
                        for start in 0..page_count {
                            let mut to_single = ViewportState::new(
                                PageIndex(start),
                                layout,
                                dir,
                                cover,
                                2.0,
                                page_count,
                            );
                            to_single.pan_by(12, 8);
                            let changed = to_single.set_layout_single(page_count);
                            assert_eq!(changed, layout != LayoutMode::Single);
                            assert_eq!(
                                to_single.pan(),
                                if changed {
                                    PanOffset::default()
                                } else {
                                    panned
                                }
                            );

                            for next_dir in
                                [None, Some(SpreadDirection::Ltr), Some(SpreadDirection::Rtl)]
                            {
                                for next_cover in
                                    [None, Some(SpreadCover::Paired), Some(SpreadCover::Cover)]
                                {
                                    let mut to_spread = ViewportState::new(
                                        PageIndex(start),
                                        layout,
                                        dir,
                                        cover,
                                        2.0,
                                        page_count,
                                    );
                                    to_spread.pan_by(12, 8);
                                    let changed = to_spread
                                        .set_layout_spread(next_dir, next_cover, page_count);
                                    let expected_changed = layout != LayoutMode::Spread
                                        || next_dir.is_some_and(|d| d != dir)
                                        || next_cover.is_some_and(|c| c != cover);
                                    assert_eq!(changed, expected_changed);
                                    assert_eq!(
                                        to_spread.pan(),
                                        if changed {
                                            PanOffset::default()
                                        } else {
                                            panned
                                        }
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // Page navigation resets pan iff the normalized page changes.
        let mut state = ViewportState::new(
            PageIndex(2),
            LayoutMode::Single,
            SpreadDirection::Ltr,
            SpreadCover::Paired,
            2.0,
            4,
        );
        assert!(state.pan_by(12, 8));
        assert!(!state.set_page(PageIndex(2), 4));
        assert_eq!(state.pan(), panned);
        assert!(state.set_page(PageIndex(0), 4));
        assert_eq!(state.pan(), PanOffset::default());

        // Zoom <= 1.0 resets pan and disables panning; zoom > 1.0 preserves pan.
        assert!(!state.pan_by(0, 0));
        assert!(state.pan_by(12, 8));
        assert!(state.set_zoom(3.0));
        assert_eq!(state.pan(), panned);
        assert!(state.set_zoom(1.0));
        assert_eq!(state.pan(), PanOffset::default());
        assert!(!state.pan_by(10, 5));
        state.reconcile_pan(panned);
        assert_eq!(state.pan(), PanOffset::default());
    }
}
