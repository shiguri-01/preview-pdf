use std::num::NonZeroU64;
use std::sync::Arc;

use ratatui::layout::Rect;

use crate::pdf::PdfDocument;
use crate::search::{PageHighlight, SearchState};
use crate::terminal::HorizontalAlign;
use crate::viewport::{
    DEFAULT_PAGE_SIZE_PT, LayoutMode, PageIndex, PanOffset, QuantizedScale, SPREAD_GAP_CELLS,
    ViewportState, VisiblePages, compute_target_scale,
};

use super::cache::{RasterKey, SlotEncodeKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderQuality {
    Preview,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CropRect {
    Full,
    Region {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
}

#[derive(Debug, Clone)]
pub struct PageSlotSpec {
    pub page: PageIndex,
    pub target_rect: Rect,
    pub source_crop: CropRect,
    pub scale: QuantizedScale,
    pub quality: RenderQuality,
    pub align: HorizontalAlign,
    pub page_pt: (f32, f32),
    pub highlights: Option<Arc<PageHighlight>>,
}

impl PageSlotSpec {
    pub fn raster_key(&self, doc: &PdfDocument) -> RasterKey {
        RasterKey {
            epoch: doc.epoch(),
            page: self.page,
            scale: self.scale,
        }
    }

    pub fn encode_key(&self, doc: &PdfDocument) -> SlotEncodeKey {
        SlotEncodeKey {
            epoch: doc.epoch(),
            page: self.page,
            scale: self.scale,
            quality: self.quality,
            target_rect: self.target_rect,
            source_crop: self.source_crop,
            highlight_stamp: self.highlights.as_ref().map(|h| h.stamp),
        }
    }

    pub fn highlight_stamp(&self) -> Option<NonZeroU64> {
        self.highlights.as_ref().map(|h| h.stamp)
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
    pub quality: RenderQuality,
    pub pan: PanOffset,
}

pub fn compute_scene(
    req: &SceneRequest<'_>,
    frame_dims: &mut impl FnMut(RasterKey) -> Option<(u32, u32)>,
) -> RenderScene {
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
    let enable_crop = req.viewport_state.zoom > 1.0 && req.quality == RenderQuality::Full;

    match presentation {
        LayoutMode::Single => {
            compute_single_scene(req, visible_pages, viewer_area, enable_crop, frame_dims)
        }
        LayoutMode::Spread => {
            compute_spread_scene(req, visible_pages, viewer_area, enable_crop, frame_dims)
        }
    }
}

fn compute_single_scene(
    req: &SceneRequest<'_>,
    visible_pages: VisiblePages,
    viewer_area: Rect,
    enable_crop: bool,
    frame_dims: &mut impl FnMut(RasterKey) -> Option<(u32, u32)>,
) -> RenderScene {
    let &SceneRequest {
        doc,
        viewport_state,
        cell_px,
        max_base_render_scale,
        search,
        quality,
        pan,
        ..
    } = req;
    let page = visible_pages.anchor;
    let page_pt = doc
        .page_dimensions(page.get())
        .unwrap_or(DEFAULT_PAGE_SIZE_PT);
    let full_scale = compute_target_scale(
        viewer_area,
        cell_px,
        page_pt,
        viewport_state.zoom,
        max_base_render_scale,
    );
    let scale = match quality {
        RenderQuality::Full => full_scale,
        RenderQuality::Preview => QuantizedScale::from_f32(full_scale.as_f32() * 0.25),
    };

    let (effective_pan, source_crop) = if enable_crop {
        let dims = frame_dims(RasterKey {
            epoch: doc.epoch(),
            page,
            scale,
        })
        .unwrap_or_else(|| estimated_dims(page_pt, scale));
        let vp_w_px = u32::from(viewer_area.width).saturating_mul(u32::from(cell_px.0.max(1)));
        let vp_h_px = u32::from(viewer_area.height).saturating_mul(u32::from(cell_px.1.max(1)));
        let max_x = dims.0.saturating_sub(vp_w_px);
        let max_y = dims.1.saturating_sub(vp_h_px);
        let clamped = pan.clamp_to_pixel_bounds(max_x, max_y, cell_px);
        let (ox, oy) = clamped.pixel_origin(max_x, max_y, cell_px);
        let copy_w = vp_w_px.min(dims.0.saturating_sub(ox)).max(1);
        let copy_h = vp_h_px.min(dims.1.saturating_sub(oy)).max(1);
        let crop = if ox == 0 && oy == 0 && copy_w == dims.0 && copy_h == dims.1 {
            CropRect::Full
        } else {
            CropRect::Region {
                x: ox,
                y: oy,
                width: copy_w,
                height: copy_h,
            }
        };
        (clamped, crop)
    } else {
        (PanOffset::default(), CropRect::Full)
    };

    let highlights = match quality {
        RenderQuality::Full => search.highlight_for_page(page).map(Arc::new),
        RenderQuality::Preview => None,
    };

    let mut slots = SlotList::default();
    slots.push(PageSlotSpec {
        page,
        target_rect: viewer_area,
        source_crop,
        scale,
        quality,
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
    frame_dims: &mut impl FnMut(RasterKey) -> Option<(u32, u32)>,
) -> RenderScene {
    let &SceneRequest {
        doc,
        viewport_state,
        cell_px,
        max_base_render_scale,
        search,
        quality,
        pan,
        ..
    } = req;
    let (left_area, gap_area, right_area) = split_spread_areas(viewer_area, SPREAD_GAP_CELLS);
    let anchor_pt = doc
        .page_dimensions(visible_pages.anchor.get())
        .unwrap_or(DEFAULT_PAGE_SIZE_PT);
    let full_scale = compute_target_scale(
        left_area,
        cell_px,
        anchor_pt,
        viewport_state.zoom,
        max_base_render_scale,
    );
    let scale = match quality {
        RenderQuality::Full => full_scale,
        RenderQuality::Preview => QuantizedScale::from_f32(full_scale.as_f32() * 0.25),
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
            let Some(page) = maybe_page else {
                if area.width > 0 && area.height > 0 {
                    clear_rects.push(area);
                }
                continue;
            };
            let page_pt = doc
                .page_dimensions(page.get())
                .unwrap_or(DEFAULT_PAGE_SIZE_PT);
            let highlights = match quality {
                RenderQuality::Full => search.highlight_for_page(page).map(Arc::new),
                RenderQuality::Preview => None,
            };
            slots.push(PageSlotSpec {
                page,
                target_rect: area,
                source_crop: CropRect::Full,
                scale,
                quality,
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

    // Zoomed spread canvas shared pan space
    let left_dims = visible_pages.left.map(|p| {
        let pt = doc.page_dimensions(p.get()).unwrap_or(DEFAULT_PAGE_SIZE_PT);
        let dims = frame_dims(RasterKey {
            epoch: doc.epoch(),
            page: p,
            scale,
        })
        .unwrap_or_else(|| estimated_dims(pt, scale));
        (p, pt, dims)
    });
    let right_dims = visible_pages.right.map(|p| {
        let pt = doc.page_dimensions(p.get()).unwrap_or(DEFAULT_PAGE_SIZE_PT);
        let dims = frame_dims(RasterKey {
            epoch: doc.epoch(),
            page: p,
            scale,
        })
        .unwrap_or_else(|| estimated_dims(pt, scale));
        (p, pt, dims)
    });

    let lw = left_dims.or(right_dims).map(|(_, _, d)| d.0).unwrap_or(1);
    let rw = right_dims.or(left_dims).map(|(_, _, d)| d.0).unwrap_or(1);
    let lh = left_dims.or(right_dims).map(|(_, _, d)| d.1).unwrap_or(1);
    let rh = right_dims.or(left_dims).map(|(_, _, d)| d.1).unwrap_or(1);
    let gap_px = u32::from(SPREAD_GAP_CELLS).saturating_mul(u32::from(cell_px.0.max(1)));
    let canvas_w = lw.saturating_add(gap_px).saturating_add(rw);
    let canvas_h = lh.max(rh);

    let vp_w_px = u32::from(viewer_area.width).saturating_mul(u32::from(cell_px.0.max(1)));
    let vp_h_px = u32::from(viewer_area.height).saturating_mul(u32::from(cell_px.1.max(1)));
    let max_x = canvas_w.saturating_sub(vp_w_px);
    let max_y = canvas_h.saturating_sub(vp_h_px);
    let effective_pan = pan.clamp_to_pixel_bounds(max_x, max_y, cell_px);
    let (view_x, view_y) = effective_pan.pixel_origin(max_x, max_y, cell_px);

    let mut slots = SlotList::default();
    let mut rendered_areas: [Option<Rect>; 2] = [None, None];

    for (slot_i, (info, page_origin_x)) in
        [(left_dims, 0u32), (right_dims, lw.saturating_add(gap_px))]
            .into_iter()
            .enumerate()
    {
        let Some((page, page_pt, (pw, ph))) = info else {
            continue;
        };
        let page_origin_y = canvas_h.saturating_sub(ph) / 2;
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
        let render_area = Rect::new(
            viewer_area
                .x
                .saturating_add(px_to_cells_floor(x0 - view_x, cell_px.0)),
            viewer_area
                .y
                .saturating_add(px_to_cells_floor(y0 - view_y, cell_px.1)),
            px_to_cells_ceil(crop_w, cell_px.0).min(viewer_area.width),
            px_to_cells_ceil(crop_h, cell_px.1).min(viewer_area.height),
        );
        if render_area.width == 0 || render_area.height == 0 {
            continue;
        }
        rendered_areas[slot_i] = Some(render_area);
        slots.push(PageSlotSpec {
            page,
            target_rect: render_area,
            source_crop: CropRect::Region {
                x: crop_x,
                y: crop_y,
                width: crop_w,
                height: crop_h,
            },
            scale,
            quality,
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
    match (areas[0], areas[1]) {
        (Some(left), Some(right)) => {
            if right.x > left.right() {
                clears.push(Rect::new(
                    left.right(),
                    viewer_area.y,
                    right.x - left.right(),
                    viewer_area.height,
                ));
            }
        }
        (Some(left), None) => {
            if viewer_area.right() > left.right() {
                clears.push(Rect::new(
                    left.right(),
                    viewer_area.y,
                    viewer_area.right() - left.right(),
                    viewer_area.height,
                ));
            }
        }
        (None, Some(right)) => {
            if right.x > viewer_area.x {
                clears.push(Rect::new(
                    viewer_area.x,
                    viewer_area.y,
                    right.x - viewer_area.x,
                    viewer_area.height,
                ));
            }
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

fn estimated_dims(page_pt: (f32, f32), scale: QuantizedScale) -> (u32, u32) {
    let s = scale.as_f32();
    (
        (page_pt.0 * s).round().max(1.0) as u32,
        (page_pt.1 * s).round().max(1.0) as u32,
    )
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

    use crate::pdf::test_support::doc_from_text_pages;
    use crate::search::SearchState;
    use crate::terminal::HorizontalAlign;
    use crate::viewport::{
        LayoutMode, PageIndex, PanOffset, SpreadCover, SpreadDirection, ViewportState,
    };

    use super::{CropRect, RenderQuality, SceneRequest, compute_scene};

    #[test]
    fn compute_scene_zoomed_single_crops_and_clamps_pan() {
        let doc = doc_from_text_pages(&["Alpha"]);
        let search = SearchState::default();
        let viewer_area = Rect::new(0, 0, 80, 24);
        let full_vp = ViewportState {
            zoom: 3.0,
            ..ViewportState::default()
        };

        let full = compute_scene(
            &SceneRequest {
                doc: &doc,
                viewport_state: &full_vp,
                target_page: PageIndex::new(0),
                viewer_area,
                cell_px: (10, 20),
                max_base_render_scale: 2.5,
                search: &search,
                quality: RenderQuality::Full,
                pan: PanOffset {
                    cells_x: 10_000,
                    cells_y: 10_000,
                },
            },
            &mut |_| Some((2400, 2400)),
        );

        let slot = full.slots.as_slice()[0].expect("single slot present");
        assert!(matches!(slot.source_crop, CropRect::Region { .. }));
        assert!(full.effective_pan.cells_x < 10_000);
        assert!(full.effective_pan.cells_y < 10_000);

        let preview = compute_scene(
            &SceneRequest {
                doc: &doc,
                viewport_state: &full_vp,
                target_page: PageIndex::new(0),
                viewer_area,
                cell_px: (10, 20),
                max_base_render_scale: 2.5,
                search: &search,
                quality: RenderQuality::Preview,
                pan: full.effective_pan,
            },
            &mut |_| Some((2400, 2400)),
        );
        let preview_slot = preview.slots.as_slice()[0].expect("preview slot present");
        assert_eq!(preview_slot.source_crop, CropRect::Full);
        assert!(preview_slot.highlights.is_none());
    }

    #[test]
    fn compute_scene_spread_splits_areas_and_marks_missing_side_for_clear() {
        let doc = doc_from_text_pages(&["One", "Two", "Three"]);
        let search = SearchState::default();
        let viewer_area = Rect::new(0, 0, 100, 28);

        let rtl_vp = ViewportState {
            layout: LayoutMode::Spread,
            spread_direction: SpreadDirection::Rtl,
            spread_cover: SpreadCover::Paired,
            ..ViewportState::default()
        };
        let paired = compute_scene(
            &SceneRequest {
                doc: &doc,
                viewport_state: &rtl_vp,
                target_page: PageIndex::new(0),
                viewer_area,
                cell_px: (10, 20),
                max_base_render_scale: 2.5,
                search: &search,
                quality: RenderQuality::Full,
                pan: PanOffset::default(),
            },
            &mut |_| None,
        );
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
        let ltr_vp = ViewportState {
            layout: LayoutMode::Spread,
            spread_direction: SpreadDirection::Ltr,
            spread_cover: SpreadCover::Paired,
            ..ViewportState::default()
        };
        let odd_tail = compute_scene(
            &SceneRequest {
                doc: &doc,
                viewport_state: &ltr_vp,
                target_page: PageIndex::new(2),
                viewer_area,
                cell_px: (10, 20),
                max_base_render_scale: 2.5,
                search: &search,
                quality: RenderQuality::Full,
                pan: PanOffset::default(),
            },
            &mut |_| None,
        );
        assert_eq!(odd_tail.slots.len(), 1);
        assert_eq!(
            odd_tail.slots.as_slice()[0].expect("left").page,
            PageIndex::new(2)
        );
        assert_eq!(odd_tail.clear_rects.len(), 2);
    }
}
