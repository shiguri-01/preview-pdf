use std::sync::Arc;

use ratatui::layout::Rect;

use crate::pdf::{DocEpoch, PdfDocument, PdfRect};
use crate::render::highlight::PageHighlight;
use crate::search::SearchState;
use crate::terminal::HorizontalAlign;
use crate::viewport::{
    DEFAULT_PAGE_SIZE_PT, LayoutMode, PageIndex, PanOffset, QuantizedScale, SPREAD_GAP_CELLS,
    ViewportState, VisiblePages, clamp_zoom, compute_display_pixels, compute_target_scale,
};

use super::cache::{RasterKey, SlotEncodeKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CropRect {
    Full,
    /// Sub-region of a zoomed page in display pixels; the cropped width and height are given by
    /// the accompanying `display_size`.
    Region {
        x: u32,
        y: u32,
        page_width: u32,
        page_height: u32,
    },
}

impl CropRect {
    /// Crop origin and full page size, both in display pixels.
    pub fn display_geometry(self, display_size: (u32, u32)) -> ((u32, u32), (u32, u32)) {
        match self {
            Self::Full => ((0, 0), display_size),
            Self::Region {
                x,
                y,
                page_width,
                page_height,
            } => ((x, y), (page_width, page_height)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PageSlotSpec {
    pub page: PageIndex,
    pub target_rect: Rect,
    pub display_size: (u32, u32),
    pub source_crop: CropRect,
    pub scale: QuantizedScale,
    pub align: HorizontalAlign,
    pub page_pt: (f32, f32),
    pub highlights: Option<Arc<PageHighlight>>,
}

impl PageSlotSpec {
    pub fn points_per_pixel(&self) -> (f32, f32) {
        let (_, (w, h)) = self.source_crop.display_geometry(self.display_size);
        (
            self.page_pt.0 / w.max(1) as f32,
            self.page_pt.1 / h.max(1) as f32,
        )
    }

    pub fn visible_rect(&self) -> PdfRect {
        let ((x, y), _) = self.source_crop.display_geometry(self.display_size);
        let (w, h) = self.display_size;
        let (sx, sy) = self.points_per_pixel();
        PdfRect {
            x0: x as f32 * sx,
            y0: y as f32 * sy,
            x1: (x + w) as f32 * sx,
            y1: (y + h) as f32 * sy,
        }
    }

    pub fn raster_key(&self, doc: &PdfDocument) -> RasterKey {
        RasterKey {
            epoch: doc.epoch(),
            page: self.page,
            scale: self.scale,
        }
    }

    pub fn encode_key(&self, doc: &PdfDocument) -> SlotEncodeKey {
        self.encode_key_for_epoch(doc.epoch())
    }

    pub fn encode_key_for_epoch(&self, epoch: DocEpoch) -> SlotEncodeKey {
        SlotEncodeKey {
            epoch,
            page: self.page,
            scale: self.scale,
            target_rect: self.target_rect,
            display_size: self.display_size,
            source_crop: self.source_crop,
            highlight_stamp: self.highlights.as_ref().map(|h| h.stamp),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SlotList {
    items: [Option<PageSlotSpec>; 2],
    len: usize,
}

impl SlotList {
    pub fn push(&mut self, slot: PageSlotSpec) {
        if self.len < 2 {
            self.items[self.len] = Some(slot);
            self.len += 1;
        }
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut PageSlotSpec> {
        self.items.iter_mut().flatten()
    }
    pub fn as_slice(&self) -> [Option<&PageSlotSpec>; 2] {
        [self.items[0].as_ref(), self.items[1].as_ref()]
    }

    pub fn len(&self) -> usize {
        self.len
    }
}

#[derive(Debug, Clone)]
pub struct RenderScene {
    pub presentation: LayoutMode,
    pub visible_pages: VisiblePages,
    pub slots: SlotList,
    pub effective_pan: PanOffset,
    pub clear_rects: Vec<Rect>,
}

pub struct SceneRequest<'a> {
    pub doc: &'a PdfDocument,
    pub viewport_state: &'a ViewportState,
    pub target_page: PageIndex,
    pub viewer_area: Rect,
    pub cell_px: (u16, u16),
    pub max_base_render_scale: f32,
    pub search: &'a SearchState,
    pub pan: PanOffset,
}

pub fn compute_scene(req: &SceneRequest<'_>) -> RenderScene {
    let viewer_area = Rect::new(
        req.viewer_area.x,
        req.viewer_area.y,
        req.viewer_area.width.max(1),
        req.viewer_area.height.max(1),
    );
    let visible_pages = req
        .viewport_state
        .visible_pages_for(req.target_page, req.doc.page_count());
    let presentation = req.viewport_state.presentation_for(visible_pages);
    let enable_crop = clamp_zoom(req.viewport_state.zoom()) > 1.0;

    match presentation {
        LayoutMode::Single => compute_single_scene(req, visible_pages, viewer_area, enable_crop),
        LayoutMode::Spread => compute_spread_scene(req, visible_pages, viewer_area, enable_crop),
    }
}

fn compute_single_scene(
    req: &SceneRequest<'_>,
    visible_pages: VisiblePages,
    viewer_area: Rect,
    enable_crop: bool,
) -> RenderScene {
    let &SceneRequest {
        doc,
        viewport_state,
        cell_px,
        max_base_render_scale,
        search,
        pan,
        ..
    } = req;
    let page = visible_pages.anchor;
    let page_pt = doc
        .page_dimensions(page.get())
        .unwrap_or(DEFAULT_PAGE_SIZE_PT);
    let scale = compute_target_scale(
        viewer_area,
        cell_px,
        page_pt,
        viewport_state.zoom(),
        max_base_render_scale,
    );

    let display_dims = compute_display_pixels(viewer_area, cell_px, page_pt, viewport_state.zoom());
    let (effective_pan, display_size, source_crop) = if enable_crop {
        let vp_w_px = u32::from(viewer_area.width).saturating_mul(u32::from(cell_px.0.max(1)));
        let vp_h_px = u32::from(viewer_area.height).saturating_mul(u32::from(cell_px.1.max(1)));
        let max_x = display_dims.0.saturating_sub(vp_w_px);
        let max_y = display_dims.1.saturating_sub(vp_h_px);
        let clamped = pan.clamp_to_pixel_bounds(max_x, max_y, cell_px);
        let (ox, oy) = clamped.pixel_origin(max_x, max_y, cell_px);
        let copy_w = vp_w_px.min(display_dims.0.saturating_sub(ox)).max(1);
        let copy_h = vp_h_px.min(display_dims.1.saturating_sub(oy)).max(1);
        let crop = display_crop((ox, oy, copy_w, copy_h), display_dims);
        (clamped, (copy_w, copy_h), crop)
    } else {
        (PanOffset::default(), display_dims, CropRect::Full)
    };

    let highlights = search.highlight_for_page(page).map(Arc::new);

    let mut slots = SlotList::default();
    slots.push(PageSlotSpec {
        page,
        target_rect: viewer_area,
        display_size,
        source_crop,
        scale,
        align: HorizontalAlign::Center,
        page_pt,
        highlights,
    });

    RenderScene {
        presentation: LayoutMode::Single,
        visible_pages,
        slots,
        effective_pan,
        clear_rects: Vec::new(),
    }
}

fn compute_spread_scene(
    req: &SceneRequest<'_>,
    visible_pages: VisiblePages,
    viewer_area: Rect,
    enable_crop: bool,
) -> RenderScene {
    let &SceneRequest {
        doc,
        viewport_state,
        cell_px,
        max_base_render_scale,
        search,
        pan,
        ..
    } = req;
    let (left_area, gap_area, right_area) = split_spread_areas(viewer_area, SPREAD_GAP_CELLS);
    let scale_for_page = |page_pt: (f32, f32)| {
        compute_target_scale(
            left_area,
            cell_px,
            page_pt,
            viewport_state.zoom(),
            max_base_render_scale,
        )
    };

    let side_specs = [
        (visible_pages.left, left_area, HorizontalAlign::End),
        (visible_pages.right, right_area, HorizontalAlign::Start),
    ];

    if !enable_crop {
        let mut slots = SlotList::default();
        let mut clear_rects = Vec::new();
        if gap_area.width > 0 && gap_area.height > 0 {
            clear_rects.push(gap_area);
        }
        for (maybe_page, area, align) in side_specs {
            if area.width == 0 || area.height == 0 {
                continue;
            }
            let Some(page) = maybe_page else {
                clear_rects.push(area);
                continue;
            };
            let page_pt = doc
                .page_dimensions(page.get())
                .unwrap_or(DEFAULT_PAGE_SIZE_PT);
            let scale = scale_for_page(page_pt);
            let display_size =
                compute_display_pixels(left_area, cell_px, page_pt, viewport_state.zoom());
            let highlights = search.highlight_for_page(page).map(Arc::new);
            slots.push(PageSlotSpec {
                page,
                target_rect: area,
                display_size,
                source_crop: CropRect::Full,
                scale,
                align,
                page_pt,
                highlights,
            });
        }
        return RenderScene {
            presentation: LayoutMode::Spread,
            visible_pages,
            slots,
            effective_pan: PanOffset::default(),
            clear_rects,
        };
    }

    // Zoomed spread canvas shared pan space (in display pixels)
    let side_dim = |p: PageIndex| {
        let pt = doc.page_dimensions(p.get()).unwrap_or(DEFAULT_PAGE_SIZE_PT);
        let scale = scale_for_page(pt);
        let display_dims = compute_display_pixels(left_area, cell_px, pt, viewport_state.zoom());
        (p, pt, scale, display_dims)
    };
    let left_dims = visible_pages.left.map(side_dim);
    let right_dims = visible_pages.right.map(side_dim);

    let (canvas_w, canvas_h, left_offset_x, right_offset_x) = match (left_dims, right_dims) {
        (Some((_, _, _, (lw, lh))), Some((_, _, _, (rw, rh)))) => {
            let gap_px = u32::from(SPREAD_GAP_CELLS).saturating_mul(u32::from(cell_px.0.max(1)));
            (
                lw.saturating_add(gap_px).saturating_add(rw),
                lh.max(rh),
                0u32,
                lw.saturating_add(gap_px),
            )
        }
        (Some((_, _, _, (w, h))), None) | (None, Some((_, _, _, (w, h)))) => (w, h, 0u32, 0u32),
        (None, None) => (1, 1, 0u32, 0u32),
    };

    let vp_w_px = u32::from(viewer_area.width).saturating_mul(u32::from(cell_px.0.max(1)));
    let vp_h_px = u32::from(viewer_area.height).saturating_mul(u32::from(cell_px.1.max(1)));
    let max_x = canvas_w.saturating_sub(vp_w_px);
    let max_y = canvas_h.saturating_sub(vp_h_px);
    let effective_pan = pan.clamp_to_pixel_bounds(max_x, max_y, cell_px);
    let (view_x, view_y) = effective_pan.pixel_origin(max_x, max_y, cell_px);
    let canvas_origin_x = vp_w_px.saturating_sub(canvas_w) / 2;
    let canvas_origin_y = vp_h_px.saturating_sub(canvas_h) / 2;

    let mut slots = SlotList::default();
    let mut rendered_areas: [Option<Rect>; 2] = [None, None];

    for (slot_i, (info, page_offset_x)) in
        [(left_dims, left_offset_x), (right_dims, right_offset_x)]
            .into_iter()
            .enumerate()
    {
        let Some((page, page_pt, scale, (pw, ph))) = info else {
            continue;
        };
        let page_origin_x = canvas_origin_x.saturating_add(page_offset_x);
        let page_origin_y = canvas_origin_y.saturating_add(canvas_h.saturating_sub(ph) / 2);
        let x0 = page_origin_x.max(view_x);
        let y0 = page_origin_y.max(view_y);
        let x1 = page_origin_x
            .saturating_add(pw)
            .min(view_x.saturating_add(vp_w_px));
        let y1 = page_origin_y
            .saturating_add(ph)
            .min(view_y.saturating_add(vp_h_px));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let crop_x = x0.saturating_sub(page_origin_x);
        let crop_y = y0.saturating_sub(page_origin_y);
        let crop_w = x1 - x0;
        let crop_h = y1 - y0;
        let render_x = viewer_area
            .x
            .saturating_add(px_to_cells_floor(x0 - view_x, cell_px.0));
        let render_y = viewer_area
            .y
            .saturating_add(px_to_cells_floor(y0 - view_y, cell_px.1));
        let render_area = Rect::new(
            render_x,
            render_y,
            px_to_cells_ceil(crop_w, cell_px.0).min(viewer_area.right().saturating_sub(render_x)),
            px_to_cells_ceil(crop_h, cell_px.1).min(viewer_area.bottom().saturating_sub(render_y)),
        );
        if render_area.width == 0 || render_area.height == 0 {
            continue;
        }
        rendered_areas[slot_i] = Some(render_area);
        let source_crop = display_crop((crop_x, crop_y, crop_w, crop_h), (pw, ph));
        slots.push(PageSlotSpec {
            page,
            target_rect: render_area,
            display_size: (crop_w, crop_h),
            source_crop,
            scale,
            align: HorizontalAlign::Center,
            page_pt,
            highlights: search.highlight_for_page(page).map(Arc::new),
        });
    }

    let clear_rects = compute_moving_gap_clears(viewer_area, rendered_areas);
    RenderScene {
        presentation: LayoutMode::Spread,
        visible_pages,
        slots,
        effective_pan,
        clear_rects,
    }
}

fn compute_moving_gap_clears(viewer_area: Rect, areas: [Option<Rect>; 2]) -> Vec<Rect> {
    let mut clears = Vec::new();
    let mut push_x_strip = |x0: u16, x1: u16| {
        if x1 > x0 {
            clears.push(Rect::new(x0, viewer_area.y, x1 - x0, viewer_area.height));
        }
    };
    match (areas[0], areas[1]) {
        (Some(left), Some(right)) => {
            push_x_strip(viewer_area.x, left.x);
            push_x_strip(left.right(), right.x);
            push_x_strip(right.right(), viewer_area.right());
        }
        (Some(solo), None) | (None, Some(solo)) => {
            push_x_strip(viewer_area.x, solo.x);
            push_x_strip(solo.right(), viewer_area.right());
        }
        (None, None) => clears.push(viewer_area),
    }
    clears
}

pub fn split_spread_areas(area: Rect, gap_cells: u16) -> (Rect, Rect, Rect) {
    let gap = gap_cells.min(area.width);
    let content = area.width.saturating_sub(gap);
    let left_w = content / 2;
    let right_w = content.saturating_sub(left_w);
    let gap_x = area.x.saturating_add(left_w);
    let right_x = gap_x.saturating_add(gap);
    (
        Rect::new(area.x, area.y, left_w, area.height),
        Rect::new(gap_x, area.y, gap, area.height),
        Rect::new(right_x, area.y, right_w, area.height),
    )
}

fn display_crop(crop: (u32, u32, u32, u32), display_dims: (u32, u32)) -> CropRect {
    let (x, y, w, h) = crop;
    let (page_width, page_height) = display_dims;
    if x == 0 && y == 0 && w >= page_width && h >= page_height {
        CropRect::Full
    } else {
        CropRect::Region {
            x,
            y,
            page_width: page_width.max(1),
            page_height: page_height.max(1),
        }
    }
}

fn px_to_cells_floor(px: u32, cell_px: u16) -> u16 {
    (px / u32::from(cell_px.max(1))).min(u32::from(u16::MAX)) as u16
}

fn px_to_cells_ceil(px: u32, cell_px: u16) -> u16 {
    let c = u32::from(cell_px.max(1));
    px.saturating_add(c.saturating_sub(1))
        .saturating_div(c)
        .min(u32::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use crate::pdf::MAX_RENDER_PIXELS;
    use crate::pdf::test_support::{doc_from_page_sizes, doc_from_text_pages};
    use crate::search::SearchState;
    use crate::terminal::HorizontalAlign;
    use crate::viewport::{
        LayoutMode, PageIndex, PanOffset, QuantizedScale, SpreadCover, SpreadDirection,
        ViewportState,
    };

    use super::{CropRect, SceneRequest, compute_scene};

    fn estimated_dims(page_pt: (f32, f32), scale: QuantizedScale) -> (u32, u32) {
        let s = scale.as_f32();
        (
            (page_pt.0 * s).round().max(1.0) as u32,
            (page_pt.1 * s).round().max(1.0) as u32,
        )
    }

    #[test]
    fn compute_scene_zoomed_single_crops_and_clamps_pan() {
        let doc = doc_from_text_pages(&["Alpha"]);
        let search = SearchState::default();
        let viewer_area = Rect::new(0, 0, 80, 24);
        let full_vp = ViewportState::new(
            PageIndex::new(0),
            LayoutMode::Single,
            SpreadDirection::Ltr,
            SpreadCover::Paired,
            3.0,
            doc.page_count(),
        );

        let zoomed = compute_scene(&SceneRequest {
            doc: &doc,
            viewport_state: &full_vp,
            target_page: PageIndex::new(0),
            viewer_area,
            cell_px: (10, 20),
            max_base_render_scale: 2.5,
            search: &search,
            pan: PanOffset {
                cells_x: 10_000,
                cells_y: 10_000,
            },
        });

        let slot = zoomed.slots.as_slice()[0].expect("single slot present");
        assert!(matches!(slot.source_crop, CropRect::Region { .. }));
        assert!(zoomed.effective_pan.cells_x < 10_000);
        assert!(zoomed.effective_pan.cells_y < 10_000);

        let unzoomed = compute_scene(&SceneRequest {
            doc: &doc,
            viewport_state: &ViewportState::default(),
            target_page: PageIndex::new(0),
            viewer_area,
            cell_px: (10, 20),
            max_base_render_scale: 2.5,
            search: &search,
            pan: zoomed.effective_pan,
        });
        let unzoomed_slot = unzoomed.slots.as_slice()[0].expect("unzoomed slot present");
        assert_eq!(unzoomed_slot.source_crop, CropRect::Full);
        assert_eq!(unzoomed.effective_pan, PanOffset::default());
        assert_eq!(unzoomed_slot.display_size, (480, 480));
    }

    #[test]
    fn compute_scene_spread_splits_areas_and_marks_missing_side_for_clear() {
        let doc = doc_from_text_pages(&["One", "Two", "Three"]);
        let search = SearchState::default();
        let viewer_area = Rect::new(0, 0, 100, 28);

        let rtl_vp = ViewportState::new(
            PageIndex::new(0),
            LayoutMode::Spread,
            SpreadDirection::Rtl,
            SpreadCover::Paired,
            1.0,
            doc.page_count(),
        );
        let paired = compute_scene(&SceneRequest {
            doc: &doc,
            viewport_state: &rtl_vp,
            target_page: PageIndex::new(0),
            viewer_area,
            cell_px: (10, 20),
            max_base_render_scale: 2.5,
            search: &search,
            pan: PanOffset::default(),
        });
        assert_eq!(paired.presentation, LayoutMode::Spread);
        assert_eq!(paired.slots.len(), 2);
        let left = paired.slots.as_slice()[0].expect("left slot");
        let right = paired.slots.as_slice()[1].expect("right slot");
        assert_eq!(left.page, PageIndex::new(1));
        assert_eq!(right.page, PageIndex::new(0));
        assert_eq!(left.align, HorizontalAlign::End);
        assert_eq!(right.align, HorizontalAlign::Start);
        assert!(left.target_rect.right() < right.target_rect.x);
        assert_eq!(paired.clear_rects.len(), 1);

        // On an odd total page count, trailing page in LTR leaves right slot empty and cleared.
        let ltr_vp = ViewportState::new(
            PageIndex::new(0),
            LayoutMode::Spread,
            SpreadDirection::Ltr,
            SpreadCover::Paired,
            1.0,
            doc.page_count(),
        );
        let odd_tail = compute_scene(&SceneRequest {
            doc: &doc,
            viewport_state: &ltr_vp,
            target_page: PageIndex::new(2),
            viewer_area,
            cell_px: (10, 20),
            max_base_render_scale: 2.5,
            search: &search,
            pan: PanOffset::default(),
        });
        assert_eq!(odd_tail.slots.len(), 1);
        assert_eq!(
            odd_tail.slots.as_slice()[0].expect("left").page,
            PageIndex::new(2)
        );
        assert_eq!(odd_tail.clear_rects.len(), 2);

        // Narrow spread widths that leave an empty side skip zero-width slots.
        for narrow_width in [3u16, 4u16] {
            let narrow = compute_scene(&SceneRequest {
                doc: &doc,
                viewport_state: &ltr_vp,
                target_page: PageIndex::new(0),
                viewer_area: Rect::new(0, 0, narrow_width, 20),
                cell_px: (10, 20),
                max_base_render_scale: 2.5,
                search: &search,
                pan: PanOffset::default(),
            });
            for slot in narrow.slots.as_slice().into_iter().flatten() {
                assert!(
                    slot.target_rect.width > 0 && slot.target_rect.height > 0,
                    "narrow width {narrow_width} produced empty slot {:?}",
                    slot.target_rect
                );
            }
        }
    }

    #[test]
    fn compute_scene_spread_respects_pixel_budget_per_page_with_mixed_sizes() {
        let doc = doc_from_page_sizes(&[(300.0, 300.0), (12_000.0, 12_000.0)]);
        let search = SearchState::default();
        let viewer_area = Rect::new(0, 0, 120, 40);

        let unzoomed_vp = ViewportState::new(
            PageIndex::new(0),
            LayoutMode::Spread,
            SpreadDirection::Ltr,
            SpreadCover::Paired,
            1.0,
            doc.page_count(),
        );
        let unzoomed = compute_scene(&SceneRequest {
            doc: &doc,
            viewport_state: &unzoomed_vp,
            target_page: PageIndex::new(0),
            viewer_area,
            cell_px: (10, 20),
            max_base_render_scale: 2.5,
            search: &search,
            pan: PanOffset::default(),
        });
        assert_eq!(unzoomed.slots.len(), 2);
        let small = unzoomed.slots.as_slice()[0].expect("small left slot");
        let giant = unzoomed.slots.as_slice()[1].expect("giant right slot");
        assert!(small.scale.as_f32() >= 1.0);
        let (gw, gh) = estimated_dims(giant.page_pt, giant.scale);
        assert!(
            u64::from(gw) * u64::from(gh) <= MAX_RENDER_PIXELS as u64,
            "unzoomed giant page {gw}x{gh} exceeded pixel budget"
        );

        let mut zoomed_vp = unzoomed_vp;
        zoomed_vp.set_zoom(2.5);
        let left_panned = compute_scene(&SceneRequest {
            doc: &doc,
            viewport_state: &zoomed_vp,
            target_page: PageIndex::new(0),
            viewer_area,
            cell_px: (10, 20),
            max_base_render_scale: 2.5,
            search: &search,
            pan: PanOffset {
                cells_x: 0,
                cells_y: 110,
            },
        });
        let left_slot = left_panned
            .slots
            .as_slice()
            .into_iter()
            .flatten()
            .find(|s| s.page == PageIndex::new(0))
            .expect("small left slot visible after panning down");
        assert!(left_slot.scale.as_f32() >= 1.0);

        let right_panned = compute_scene(&SceneRequest {
            doc: &doc,
            viewport_state: &zoomed_vp,
            target_page: PageIndex::new(0),
            viewer_area,
            cell_px: (10, 20),
            max_base_render_scale: 2.5,
            search: &search,
            pan: PanOffset {
                cells_x: 150,
                cells_y: 0,
            },
        });
        let right_slot = right_panned
            .slots
            .as_slice()
            .into_iter()
            .flatten()
            .find(|s| s.page == PageIndex::new(1))
            .expect("giant right slot visible after panning right");
        let (zgw, zgh) = estimated_dims(right_slot.page_pt, right_slot.scale);
        assert!(
            u64::from(zgw) * u64::from(zgh) <= MAX_RENDER_PIXELS as u64,
            "zoomed giant page {zgw}x{zgh} exceeded pixel budget"
        );
    }

    #[test]
    fn compute_scene_zoomed_unpaired_spread_fits_occupied_page_in_ltr_and_rtl() {
        let doc = doc_from_text_pages(&["One", "Two", "Three"]);
        let search = SearchState::default();
        let viewer_area = Rect::new(0, 0, 100, 29);

        let scenes: Vec<_> = [SpreadDirection::Ltr, SpreadDirection::Rtl]
            .into_iter()
            .map(|dir| {
                let vp = ViewportState::new(
                    PageIndex::new(2),
                    LayoutMode::Spread,
                    dir,
                    SpreadCover::Paired,
                    4.0,
                    doc.page_count(),
                );
                let origin = compute_scene(&SceneRequest {
                    doc: &doc,
                    viewport_state: &vp,
                    target_page: PageIndex::new(2),
                    viewer_area,
                    cell_px: (8, 16),
                    max_base_render_scale: 2.5,
                    search: &search,
                    pan: PanOffset::default(),
                });
                let far_right = compute_scene(&SceneRequest {
                    doc: &doc,
                    viewport_state: &vp,
                    target_page: PageIndex::new(2),
                    viewer_area,
                    cell_px: (8, 16),
                    max_base_render_scale: 2.5,
                    search: &search,
                    pan: PanOffset {
                        cells_x: 10_000,
                        cells_y: 0,
                    },
                });
                (dir, origin, far_right)
            })
            .collect();

        for (dir, origin, far_right) in &scenes {
            assert_eq!(
                origin.slots.len(),
                1,
                "{dir:?}: unpaired spread at origin must render the occupied page"
            );
            assert_eq!(
                origin.slots.as_slice()[0].expect("slot").page,
                PageIndex::new(2)
            );
            assert_eq!(
                far_right.slots.len(),
                1,
                "{dir:?}: unpaired spread at right pan limit must stay on the occupied page"
            );
            assert_eq!(
                far_right.slots.as_slice()[0].expect("slot").page,
                PageIndex::new(2)
            );
        }

        assert_eq!(scenes[0].1.effective_pan, scenes[1].1.effective_pan);
        assert_eq!(scenes[0].2.effective_pan, scenes[1].2.effective_pan);
        assert_eq!(
            scenes[0].1.slots.as_slice()[0]
                .expect("ltr slot")
                .source_crop,
            scenes[1].1.slots.as_slice()[0]
                .expect("rtl slot")
                .source_crop
        );
    }
}
