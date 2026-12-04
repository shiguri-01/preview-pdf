use std::time::Duration;
#[cfg(test)]
use std::time::Instant;

use crate::backend::{PdfBackend, RgbaFrame};
#[cfg(test)]
use crate::error::{AppError, AppResult};
use crate::metrics::PerfStats;
use crate::presenter::ImagePresenter;
use crate::render::cache::{RenderedPageCache, RenderedPageKey};
use crate::render::scheduler::{NavIntent, RenderScheduler, RenderTask, build_prefetch_plan};
#[cfg(test)]
use crate::work::WorkClass;

mod prepare;
mod spread_canvas;

pub(crate) use prepare::{
    CachePrepareResult, FramePrepareOptions, PageSlotPrepareRequest, PrefetchEncodeRequest,
    SpreadCanvasPrepareRequest,
};
#[derive(Debug, Default)]
pub struct RenderRuntime {
    pub l1_cache: RenderedPageCache,
    pub scheduler: RenderScheduler,
    pub perf_stats: PerfStats,
}

impl RenderRuntime {
    pub fn schedule_navigation(
        &mut self,
        backend: &dyn PdfBackend,
        cursor: usize,
        nav_intent: NavIntent,
        scale: f32,
    ) {
        let canceled = self.scheduler.cancel_obsolete(nav_intent, scale);
        self.perf_stats.add_canceled_tasks(canceled);

        let tasks = build_prefetch_plan(
            cursor,
            nav_intent,
            backend.page_count(),
            backend.doc_id(),
            scale,
        );
        self.enqueue_prefetch_tasks(tasks);
    }

    pub fn reset_prefetch(
        &mut self,
        backend: &dyn PdfBackend,
        cursor: usize,
        nav_intent: NavIntent,
        scale: f32,
    ) {
        let canceled = self.scheduler.clear();
        self.perf_stats.add_canceled_tasks(canceled);

        let tasks = build_prefetch_plan(
            cursor,
            nav_intent,
            backend.page_count(),
            backend.doc_id(),
            scale,
        );
        self.enqueue_prefetch_tasks(tasks);
    }

    #[cfg(test)]
    pub fn run_next_prefetch(&mut self, backend: &dyn PdfBackend) -> AppResult<Option<RenderTask>> {
        let Some(task) = self.scheduler.next_task() else {
            self.sync_queue_depth();
            return Ok(None);
        };

        let _ = self.resolve_task_frame(backend, &task)?;
        self.sync_queue_depth();
        Ok(Some(task))
    }

    pub fn pop_next_prefetch_task(&mut self) -> Option<RenderTask> {
        let task = self.scheduler.next_task();
        self.sync_queue_depth();
        task
    }

    pub fn has_prefetch_work(&self) -> bool {
        !self.scheduler.is_empty()
    }

    pub fn has_cached_frame(&self, key: &RenderedPageKey) -> bool {
        self.l1_cache.contains(key)
    }

    pub fn ingest_rendered_frame(
        &mut self,
        key: RenderedPageKey,
        frame: RgbaFrame,
        elapsed: Duration,
        allow_single_oversize: bool,
    ) {
        self.perf_stats.record_render(elapsed);
        let _ = self.l1_cache.insert(key, frame, allow_single_oversize);
        self.perf_stats.set_l1_hit_rate(self.l1_cache.hit_rate());
    }

    pub fn set_queue_depth_with_inflight(&mut self, inflight: usize) {
        self.perf_stats.set_queue_depth(self.scheduler.len());
        self.perf_stats.set_render_in_flight(inflight);
    }

    fn enqueue_prefetch_tasks(&mut self, tasks: Vec<RenderTask>) {
        for task in tasks {
            self.scheduler.enqueue(task);
        }
        self.sync_queue_depth();
    }

    #[cfg(test)]
    fn resolve_task_frame(
        &mut self,
        backend: &dyn PdfBackend,
        task: &RenderTask,
    ) -> AppResult<RgbaFrame> {
        if task.doc_id != backend.doc_id() {
            return Err(AppError::invalid_argument(
                "render task does not match active document",
            ));
        }

        let key = RenderedPageKey::new(task.doc_id, task.page, task.scale);
        if let Some(cached) = self.l1_cache.get_cloned(&key) {
            self.perf_stats.set_l1_hit_rate(self.l1_cache.hit_rate());
            return Ok(cached);
        }

        let render_start = Instant::now();
        let frame = backend.render_page(task.page, task.scale)?;
        self.perf_stats.record_render(render_start.elapsed());
        let allow_single_oversize = task.class == WorkClass::CriticalCurrent;
        let _ = self
            .l1_cache
            .insert(key, frame.clone(), allow_single_oversize);
        self.perf_stats.set_l1_hit_rate(self.l1_cache.hit_rate());
        Ok(frame)
    }

    fn sync_queue_depth(&mut self) {
        self.perf_stats.set_queue_depth(self.scheduler.len());
    }

    pub fn sync_presenter_metrics(&mut self, presenter: &dyn ImagePresenter) {
        if let Some(snapshot) = presenter.perf_snapshot() {
            self.perf_stats.absorb_presenter_metrics(&snapshot);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ratatui::layout::Rect;

    use super::*;
    use crate::backend::test_support::{build_pdf, unique_temp_path};
    use crate::backend::{HayroPdfBackend, OutlineNode, PdfRect};
    use crate::error::AppResult;
    use crate::highlight::{HighlightOverlaySnapshot, HighlightSpan, HighlightStyle};
    use crate::presenter::{
        ImagePresenter, PanOffset, PresenterCaps, PresenterFeedback, PresenterHorizontalAlign,
        PresenterRenderMode, PresenterRenderOutcome, PresenterRenderSlot, PresenterSlot, Viewport,
    };
    use crate::render::cache::RenderedPageKey;
    use crate::render::scheduler::NavDirection;

    use super::super::state::VisiblePageSlots;

    #[derive(Default)]
    struct TestPresenter {
        prefetch_calls: usize,
        prepared_viewports: Vec<Viewport>,
        prepared_frame_sizes: Vec<(u32, u32)>,
        prepared_slot_pages: Vec<Option<usize>>,
        last_prepare_pans: Vec<PanOffset>,
    }

    impl ImagePresenter for TestPresenter {
        fn prepare_slots(&mut self, slots: &[PresenterSlot<'_>]) -> AppResult<()> {
            self.prepared_slot_pages = slots
                .iter()
                .map(|slot| slot.cache_key.map(|key| key.page))
                .collect();
            self.last_prepare_pans = slots.iter().map(|slot| slot.pan).collect();
            for slot in slots {
                let Some(frame) = slot.frame else {
                    continue;
                };
                self.prepared_viewports.push(slot.viewport);
                self.prepared_frame_sizes.push((frame.width, frame.height));
            }
            Ok(())
        }

        fn render_slots(
            &mut self,
            _frame: &mut ratatui::Frame<'_>,
            _slots: &[PresenterRenderSlot],
        ) -> AppResult<PresenterRenderOutcome> {
            Ok(PresenterRenderOutcome {
                drew_image: true,
                feedback: PresenterFeedback::None,
                used_stale_fallback: false,
                slots: Vec::new(),
            })
        }

        fn capabilities(&self) -> PresenterCaps {
            PresenterCaps {
                backend_name: "test-presenter",
                supports_l2_cache: false,
                cell_px: None,
                preferred_max_render_scale: 2.5,
            }
        }

        fn prefetch_encode(
            &mut self,
            _cache_key: RenderedPageKey,
            _frame: &RgbaFrame,
            _viewport: Viewport,
            _pan: PanOffset,
            _overlay_stamp: u64,
            _class: WorkClass,
            _generation: u64,
        ) -> AppResult<()> {
            self.prefetch_calls += 1;
            Ok(())
        }
    }

    struct TwoPageRuntimeBackend;

    impl PdfBackend for TwoPageRuntimeBackend {
        fn path(&self) -> &std::path::Path {
            std::path::Path::new("two-page-runtime.pdf")
        }

        fn doc_id(&self) -> u64 {
            11
        }

        fn page_count(&self) -> usize {
            2
        }

        fn page_dimensions(&self, _page: usize) -> AppResult<(f32, f32)> {
            Ok((100.0, 100.0))
        }

        fn render_page(&self, _page: usize, _scale: f32) -> AppResult<RgbaFrame> {
            Err(AppError::unsupported("not needed in runtime test"))
        }

        fn extract_text_page(&self, _page: usize) -> AppResult<crate::backend::TextPage> {
            Err(AppError::unsupported("not needed in runtime test"))
        }

        fn extract_outline(&self) -> AppResult<Vec<OutlineNode>> {
            Err(AppError::unsupported("not needed in runtime test"))
        }
    }

    struct PageDimensionFailingBackend;

    impl PdfBackend for PageDimensionFailingBackend {
        fn path(&self) -> &std::path::Path {
            std::path::Path::new("page-dimension-failing.pdf")
        }

        fn doc_id(&self) -> u64 {
            7
        }

        fn page_count(&self) -> usize {
            1
        }

        fn page_dimensions(&self, _page: usize) -> AppResult<(f32, f32)> {
            Err(AppError::invalid_argument("page dimensions unavailable"))
        }

        fn render_page(&self, _page: usize, _scale: f32) -> AppResult<RgbaFrame> {
            Ok(RgbaFrame {
                width: 4,
                height: 4,
                pixels: vec![255; 64].into(),
            })
        }

        fn extract_text_page(&self, _page: usize) -> AppResult<crate::backend::TextPage> {
            Err(AppError::unsupported("not needed in runtime test"))
        }

        fn extract_outline(&self) -> AppResult<Vec<OutlineNode>> {
            Err(AppError::unsupported("not needed in runtime test"))
        }
    }

    fn prepare_spread_canvas(
        runtime: &mut RenderRuntime,
        backend: &TwoPageRuntimeBackend,
        presenter: &mut TestPresenter,
        viewport: Viewport,
        slots: VisiblePageSlots,
        pan: PanOffset,
        gap_px: u32,
    ) -> AppResult<Option<prepare::PreparedSpreadCanvas>> {
        match runtime.prepare_spread_canvas_from_cache(
            backend,
            SpreadCanvasPrepareRequest {
                viewport,
                visible_pages: slots,
                scale: 1.0,
                pan,
                cell_px: Some((10, 10)),
                overlay: &HighlightOverlaySnapshot::default(),
                gap_px,
            },
        )? {
            CachePrepareResult::Prepared(prepared) => {
                let slots = prepared.presenter_slots(1);
                presenter.prepare_slots(&slots)?;
                Ok(Some(prepared))
            }
            CachePrepareResult::Miss => Ok(None),
        }
    }

    fn prepare_page_slots(
        runtime: &mut RenderRuntime,
        backend: &TwoPageRuntimeBackend,
        presenter: &mut TestPresenter,
        page_slots: &[(Option<RenderedPageKey>, Viewport)],
        pan: PanOffset,
    ) -> AppResult<bool> {
        match runtime.prepare_page_slots_from_cache(
            backend,
            PageSlotPrepareRequest {
                page_slots,
                pan,
                options: FramePrepareOptions {
                    cell_px: Some((10, 10)),
                    crop: true,
                    overlay: &HighlightOverlaySnapshot::default(),
                },
            },
        )? {
            CachePrepareResult::Prepared(prepared) => {
                let slots = prepared.presenter_slots(1);
                presenter.prepare_slots(&slots)?;
                Ok(true)
            }
            CachePrepareResult::Miss => Ok(false),
        }
    }

    #[test]
    fn spread_canvas_slots_crop_from_shared_pan_coordinate_space() {
        let backend = TwoPageRuntimeBackend;
        let mut runtime = RenderRuntime::default();
        let mut presenter = TestPresenter::default();
        for page in 0..2 {
            runtime.l1_cache.insert(
                RenderedPageKey::new(backend.doc_id(), page, 1.0),
                RgbaFrame {
                    width: 100,
                    height: 50,
                    pixels: vec![page as u8; 100 * 50 * 4].into(),
                },
                false,
            );
        }

        let prepared = prepare_spread_canvas(
            &mut runtime,
            &backend,
            &mut presenter,
            Viewport {
                x: 0,
                y: 0,
                width: 10,
                height: 5,
            },
            VisiblePageSlots {
                anchor_page: 0,
                trailing_page: Some(1),
                left_page: Some(0),
                right_page: Some(1),
            },
            PanOffset {
                cells_x: 8,
                cells_y: 0,
            },
            20,
        )
        .expect("spread canvas prepare should pass")
        .expect("cached spread should prepare");

        assert_eq!(
            prepared.render_areas(),
            [Some(Rect::new(0, 0, 2, 5)), Some(Rect::new(4, 0, 6, 5))]
        );
        let render_slots = prepared.render_slots(PresenterRenderMode::Full);
        assert_eq!(
            render_slots[0].horizontal_align,
            PresenterHorizontalAlign::End
        );
        assert_eq!(
            render_slots[1].horizontal_align,
            PresenterHorizontalAlign::Start
        );
        assert_eq!(presenter.prepared_frame_sizes, vec![(20, 50), (60, 50)]);
        assert_eq!(presenter.prepared_viewports.len(), 2);
    }

    #[test]
    fn prepare_spread_canvas_prepares_cached_slot_and_keeps_missing_partner_pending() {
        let backend = TwoPageRuntimeBackend;
        let mut runtime = RenderRuntime::default();
        let mut presenter = TestPresenter::default();
        runtime.l1_cache.insert(
            RenderedPageKey::new(backend.doc_id(), 1, 1.0),
            RgbaFrame {
                width: 100,
                height: 100,
                pixels: vec![1; 100 * 100 * 4].into(),
            },
            false,
        );

        let prepared = prepare_spread_canvas(
            &mut runtime,
            &backend,
            &mut presenter,
            Viewport {
                x: 0,
                y: 0,
                width: 10,
                height: 5,
            },
            VisiblePageSlots {
                anchor_page: 0,
                trailing_page: Some(1),
                left_page: Some(0),
                right_page: Some(1),
            },
            PanOffset {
                cells_x: 8,
                cells_y: 0,
            },
            20,
        )
        .expect("spread canvas prepare should pass")
        .expect("right cached slot should prepare");

        assert_eq!(
            prepared.render_areas(),
            [Some(Rect::new(0, 0, 2, 5)), Some(Rect::new(4, 0, 6, 5))]
        );
        assert_eq!(presenter.prepared_slot_pages, vec![None, Some(1)]);
    }

    #[test]
    fn prepare_from_cache_returns_miss_when_no_visible_pages_are_cached() {
        let backend = TwoPageRuntimeBackend;
        let mut runtime = RenderRuntime::default();
        let mut presenter = TestPresenter::default();
        let pan = PanOffset {
            cells_x: -3,
            cells_y: -7,
        };

        let spread = prepare_spread_canvas(
            &mut runtime,
            &backend,
            &mut presenter,
            Viewport {
                x: 0,
                y: 0,
                width: 10,
                height: 5,
            },
            VisiblePageSlots {
                anchor_page: 0,
                trailing_page: Some(1),
                left_page: Some(0),
                right_page: Some(1),
            },
            pan,
            20,
        )
        .expect("spread canvas prepare should pass");
        assert!(spread.is_none());

        let page_slots = [(
            Some(RenderedPageKey::new(backend.doc_id(), 0, 1.0)),
            Viewport {
                x: 0,
                y: 0,
                width: 5,
                height: 5,
            },
        )];
        let prepared = prepare_page_slots(&mut runtime, &backend, &mut presenter, &page_slots, pan)
            .expect("page slot prepare should pass");
        assert!(!prepared);
        assert!(presenter.prepared_slot_pages.is_empty());
    }

    #[test]
    fn prepare_page_slots_clamps_pan_and_prepares_cached_slots() {
        let backend = TwoPageRuntimeBackend;
        let page_slots = [
            (
                Some(RenderedPageKey::new(backend.doc_id(), 0, 1.0)),
                Viewport {
                    x: 0,
                    y: 0,
                    width: 5,
                    height: 5,
                },
            ),
            (
                Some(RenderedPageKey::new(backend.doc_id(), 1, 1.0)),
                Viewport {
                    x: 5,
                    y: 0,
                    width: 5,
                    height: 5,
                },
            ),
        ];
        let pan = PanOffset {
            cells_x: -3,
            cells_y: -7,
        };

        for (cached_pages, expected_slots) in [
            (vec![0, 1], vec![Some(0), Some(1)]),
            (vec![1], vec![None, Some(1)]),
        ] {
            let mut runtime = RenderRuntime::default();
            let mut presenter = TestPresenter::default();
            for page in cached_pages {
                runtime.l1_cache.insert(
                    RenderedPageKey::new(backend.doc_id(), page, 1.0),
                    RgbaFrame {
                        width: 100,
                        height: 100,
                        pixels: vec![page as u8; 100 * 100 * 4].into(),
                    },
                    false,
                );
            }

            let prepared =
                prepare_page_slots(&mut runtime, &backend, &mut presenter, &page_slots, pan)
                    .expect("page slot prepare should pass");
            assert!(prepared);
            assert_eq!(
                presenter.last_prepare_pans,
                vec![PanOffset::default(), PanOffset::default()]
            );
            assert_eq!(presenter.prepared_slot_pages, expected_slots);
        }
    }

    #[test]
    fn schedule_navigation_updates_queue_and_cancellation_metrics() {
        let file = unique_temp_path("runtime_schedule.pdf");
        fs::write(&file, build_pdf(&["p1", "p2", "p3", "p4"])).expect("test pdf should be created");
        let backend = HayroPdfBackend::open(&file).expect("backend should open");

        let mut runtime = RenderRuntime::default();
        runtime.schedule_navigation(
            &backend,
            1,
            NavIntent {
                dir: NavDirection::Forward,
                streak: 6,
                generation: 1,
            },
            1.0,
        );
        assert!(runtime.scheduler.len() >= 4);
        assert_eq!(runtime.perf_stats.queue_depth, runtime.scheduler.len());

        let canceled_before = runtime.perf_stats.canceled_tasks;
        runtime.schedule_navigation(
            &backend,
            1,
            NavIntent {
                dir: NavDirection::Backward,
                streak: 2,
                generation: 2,
            },
            1.0,
        );
        assert!(runtime.perf_stats.canceled_tasks > canceled_before);
        assert_eq!(runtime.perf_stats.queue_depth, runtime.scheduler.len());

        fs::remove_file(&file).expect("test pdf should be removed");
    }

    #[test]
    fn prepare_from_cache_fails_when_overlay_page_dimensions_are_unavailable() {
        let backend = PageDimensionFailingBackend;
        let mut runtime = RenderRuntime::default();
        let key = RenderedPageKey::new(backend.doc_id(), 0, 1.0);
        runtime.l1_cache.insert(
            key,
            RgbaFrame {
                width: 4,
                height: 4,
                pixels: vec![255; 64].into(),
            },
            false,
        );
        let overlay = single_page_highlight_overlay();
        let viewport = Viewport {
            x: 0,
            y: 0,
            width: 80,
            height: 24,
        };

        let page_err = match runtime.prepare_page_slots_from_cache(
            &backend,
            PageSlotPrepareRequest {
                page_slots: &[(Some(key), viewport)],
                pan: PanOffset::default(),
                options: FramePrepareOptions {
                    cell_px: None,
                    crop: false,
                    overlay: &overlay,
                },
            },
        ) {
            Ok(_) => panic!("page slot prepare should fail when overlay geometry is unavailable"),
            Err(err) => err,
        };
        assert!(page_err.to_string().contains("page dimensions unavailable"));

        let spread_err = match runtime.prepare_spread_canvas_from_cache(
            &backend,
            SpreadCanvasPrepareRequest {
                viewport,
                visible_pages: VisiblePageSlots {
                    anchor_page: 0,
                    trailing_page: None,
                    left_page: Some(0),
                    right_page: None,
                },
                scale: 1.0,
                pan: PanOffset::default(),
                cell_px: None,
                overlay: &overlay,
                gap_px: 0,
            },
        ) {
            Ok(_) => panic!("spread prepare should fail when overlay geometry is unavailable"),
            Err(err) => err,
        };
        assert!(
            spread_err
                .to_string()
                .contains("page dimensions unavailable")
        );
    }

    #[test]
    fn run_next_prefetch_reduces_queue_depth() {
        let file = unique_temp_path("runtime_prefetch.pdf");
        fs::write(&file, build_pdf(&["a", "b", "c"])).expect("test pdf should be created");
        let backend = HayroPdfBackend::open(&file).expect("backend should open");

        let mut runtime = RenderRuntime::default();
        runtime.reset_prefetch(
            &backend,
            0,
            NavIntent {
                dir: NavDirection::Forward,
                streak: 3,
                generation: 1,
            },
            1.0,
        );
        let queued = runtime.scheduler.len();
        assert!(queued > 0);

        let task = runtime
            .run_next_prefetch(&backend)
            .expect("prefetch should run")
            .expect("task should exist");
        assert_eq!(task.doc_id, backend.doc_id());
        assert_eq!(runtime.perf_stats.queue_depth, queued - 1);

        fs::remove_file(&file).expect("test pdf should be removed");
    }

    #[test]
    fn prefetch_encode_from_cache_encodes_only_when_overlay_is_inactive() {
        let mut runtime = RenderRuntime::default();
        let key = RenderedPageKey::new(5, 2, 1.0);
        runtime.l1_cache.insert(
            key,
            RgbaFrame {
                width: 2,
                height: 2,
                pixels: vec![255; 16].into(),
            },
            false,
        );
        let viewport = Viewport {
            x: 0,
            y: 0,
            width: 80,
            height: 24,
        };

        for (overlay_stamp, expected_prefetched, expected_calls) in [(0, true, 1), (1, false, 0)] {
            let mut presenter = TestPresenter::default();
            let prefetched = runtime
                .try_prefetch_encode_from_cache(
                    &mut presenter,
                    PrefetchEncodeRequest {
                        viewport,
                        key,
                        pan: PanOffset::default(),
                        overlay_stamp,
                        cell_px: None,
                        crop: false,
                        class: WorkClass::DirectionalLead,
                        generation: 1,
                    },
                )
                .expect("prefetch from cache should succeed");
            assert_eq!(prefetched, expected_prefetched);
            assert_eq!(presenter.prefetch_calls, expected_calls);
        }
    }

    fn single_page_highlight_overlay() -> HighlightOverlaySnapshot {
        HighlightOverlaySnapshot::new(vec![HighlightSpan {
            page: 0,
            rects: vec![PdfRect {
                x0: 0.0,
                y0: 0.0,
                x1: 10.0,
                y1: 10.0,
            }],
            style: HighlightStyle::SEARCH_HIT,
        }])
    }
}
