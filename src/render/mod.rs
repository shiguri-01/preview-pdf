pub mod cache;
pub mod pool;
pub mod scene;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Clear;

use crate::metrics::PerfStats;
use crate::pdf::{DocEpoch, PdfDocument, RgbaFrame};
use crate::terminal::{DrawSlotParams, GraphicsBlitter, GraphicsContext, ImageOcclusion};
use crate::ui::{draw_error_overlay, draw_loading_overlay};
use crate::viewer::Viewer;
use crate::viewport::{PageIndex, PanOffset, VisiblePages};

use cache::{L1RasterCache, L2EncodeCache, L2Entry, RasterEntry, RasterKey, SlotEncodeKey};
use pool::{
    EncodeComplete, EncodePool, EncodeTask, RasterComplete, RasterPool, RasterTask,
    RenderWorkerSink, WorkClass,
};
use scene::{PageSlotSpec, RenderScene, SceneRequest, compute_scene};

const PREFETCH_BASE_DEPTH: usize = 1;
const PREFETCH_STREAK_DEPTH: usize = 3;
const PREFETCH_GUARD_DEPTH: usize = 1;
const PREFETCH_DISPATCH_BUDGET: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavDirection {
    Forward,
    Backward,
}

#[derive(Debug)]
struct NavState {
    generation: u64,
    last_view_revision: u64,
    last_page: PageIndex,
    direction: Option<NavDirection>,
    streak: usize,
}

impl NavState {
    fn new(initial_page: PageIndex, initial_revision: u64) -> Self {
        Self {
            generation: 1,
            last_view_revision: initial_revision,
            last_page: initial_page,
            direction: None,
            streak: 0,
        }
    }

    fn sync(&mut self, viewer: &Viewer) -> bool {
        if viewer.view_revision == self.last_view_revision {
            return false;
        }
        self.last_view_revision = viewer.view_revision;
        self.generation += 1;

        let new_page = viewer.viewport.page();
        if new_page != self.last_page {
            let dir = if new_page > self.last_page {
                NavDirection::Forward
            } else {
                NavDirection::Backward
            };
            if self.direction == Some(dir) {
                self.streak = self.streak.saturating_add(1);
            } else {
                self.direction = Some(dir);
                self.streak = 1;
            }
            self.last_page = new_page;
        } else {
            self.direction = None;
            self.streak = 0;
        }
        true
    }
}

#[derive(Debug, Clone, Copy)]
struct PrefetchStep {
    page: PageIndex,
    class: WorkClass,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderFailure {
    pub epoch: DocEpoch,
    pub page: PageIndex,
    pub message: String,
}

pub struct PreparedScene {
    pub scene: RenderScene,
    pub all_ready: bool,
    pub any_pending: bool,
    pub any_failed: bool,
    pub failure: Option<RenderFailure>,
}

pub struct RenderEngine {
    l1: L1RasterCache,
    l2: L2EncodeCache,
    raster_pool: RasterPool,
    encode_pool: EncodePool,
    raster_in_flight: HashMap<RasterKey, WorkClass>,
    encode_in_flight: HashMap<SlotEncodeKey, WorkClass>,
    blitter: GraphicsBlitter<SlotEncodeKey>,
    graphics: GraphicsContext,
    nav: NavState,
    prefetch_plan: Vec<PrefetchStep>,
    prefetch_due: bool,
    last_ready_slots: [Option<SlotEncodeKey>; 2],
    pub has_ever_drawn_image: bool,
    pub perf: PerfStats,
}

impl RenderEngine {
    pub fn new(
        worker_threads: usize,
        graphics: GraphicsContext,
        sink: Arc<dyn RenderWorkerSink>,
        viewer: &Viewer,
    ) -> Self {
        let encode_bg_workers = (worker_threads / 2).clamp(1, 3);
        Self {
            l1: L1RasterCache::default(),
            l2: L2EncodeCache::default(),
            raster_pool: RasterPool::spawn(worker_threads, Arc::clone(&sink)),
            encode_pool: EncodePool::spawn(encode_bg_workers, sink),
            raster_in_flight: HashMap::new(),
            encode_in_flight: HashMap::new(),
            blitter: GraphicsBlitter::default(),
            graphics,
            nav: NavState::new(viewer.viewport.page(), viewer.view_revision),
            prefetch_plan: Vec::new(),
            prefetch_due: true,
            last_ready_slots: [None, None],
            has_ever_drawn_image: false,
            perf: PerfStats::default(),
        }
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn is_busy(&self) -> bool {
        !self.raster_in_flight.is_empty() || !self.encode_in_flight.is_empty()
    }

    pub fn has_prefetch_pending(&self) -> bool {
        self.prefetch_due && !self.prefetch_plan.is_empty()
    }

    fn prune_stale_raster_prefetch(&mut self, epoch: DocEpoch) {
        let canceled = self
            .raster_pool
            .prune_stale_prefetch(epoch, self.nav.generation);
        for key in &canceled {
            self.raster_in_flight.remove(key);
        }
        self.perf.add_render_canceled(canceled.len());
        self.perf.set_render_in_flight(self.raster_in_flight.len());
        self.perf.set_queue_depth(self.raster_pool.queue_depth());
    }

    pub fn on_document_reloaded(&mut self, old_epoch: DocEpoch, viewer: &Viewer) {
        self.l1.remove_epoch(old_epoch);
        self.l2.remove_epoch(old_epoch);
        self.prune_stale_raster_prefetch(viewer.doc.epoch());
        let canceled_e = self.encode_pool.prune_epoch(viewer.doc.epoch());
        self.perf.add_encode_canceled(canceled_e);
        self.raster_in_flight
            .retain(|k, _| k.epoch == viewer.doc.epoch());
        self.encode_in_flight
            .retain(|k, _| k.epoch == viewer.doc.epoch());
        self.last_ready_slots = [None, None];
        self.blitter.reset_for_redraw();
        self.nav.sync(viewer);
        self.rebuild_prefetch_plan(viewer);
    }

    pub fn on_raster_complete(
        &mut self,
        event: RasterComplete,
        current_epoch: DocEpoch,
        visible: VisiblePages,
    ) -> bool {
        self.raster_in_flight.remove(&event.key);
        self.perf.record_render(event.elapsed);
        self.perf.record_render_queue_wait(event.queue_wait);
        self.perf.set_render_in_flight(self.raster_in_flight.len());
        self.perf.set_queue_depth(self.raster_pool.queue_depth());

        if event.key.epoch != current_epoch {
            return false;
        }
        let needs_redraw = match event.result {
            Ok(frame) => {
                self.l1.insert_ready(event.key, frame);
                if self
                    .prefetch_plan
                    .iter()
                    .any(|step| step.page == event.key.page)
                {
                    self.prefetch_due = true;
                }
                false
            }
            Err(err) => {
                self.l1.insert_failed(event.key, err.to_string());
                visible.contains(event.key.page)
            }
        };
        self.perf.set_l1_hit_rate(self.l1.hit_rate());
        needs_redraw
    }

    pub fn on_encode_complete(
        &mut self,
        event: EncodeComplete,
        current_epoch: DocEpoch,
        visible: VisiblePages,
    ) -> bool {
        self.encode_in_flight.remove(&event.key);
        self.perf.record_convert(event.elapsed);
        self.perf.record_encode_queue_wait(event.queue_wait);
        self.perf.set_encode_in_flight(self.encode_in_flight.len());
        self.perf
            .set_encode_queue_depth(self.encode_pool.queue_depth());

        if event.key.epoch != current_epoch {
            return false;
        }
        let protected: Vec<SlotEncodeKey> = self.last_ready_slots.into_iter().flatten().collect();
        match event.result {
            Ok(slot) => {
                self.l2.insert_ready(event.key, slot, &protected);
            }
            Err(_) => {
                self.l2.insert_failed(event.key, &protected);
            }
        }
        self.perf.set_l2_hit_rate(self.l2.hit_rate());
        visible.contains(event.key.page)
    }

    pub fn invalidate_text_overlay(&mut self) {
        self.blitter.occlusion = ImageOcclusion::ModalOrReset;
    }

    pub fn text_hint_cells(&self) -> Option<(u16, u16)> {
        (self.graphics.picker().protocol_type() == ratatui_image::picker::ProtocolType::Halfblocks)
            .then(|| self.graphics.cell_px())
    }

    pub fn current_scene(&self, viewer: &Viewer, viewer_area: Rect) -> RenderScene {
        let cell_px = self.graphics.cell_px();
        let max_scale = self.graphics.max_base_render_scale();
        compute_scene(&SceneRequest {
            doc: &viewer.doc,
            viewport_state: &viewer.viewport,
            target_page: viewer.viewport.page(),
            viewer_area,
            cell_px,
            max_base_render_scale: max_scale,
            search: viewer.search_state(),
            pan: viewer.viewport.pan(),
        })
    }
    pub fn prepare_and_dispatch(
        &mut self,
        viewer: &Viewer,
        viewer_area: Rect,
        interactive: bool,
    ) -> PreparedScene {
        if self.nav.sync(viewer) {
            self.prune_stale_raster_prefetch(viewer.doc.epoch());
            self.rebuild_prefetch_plan(viewer);
        }

        let mut scene = self.current_scene(viewer, viewer_area);
        if let crate::hints::Hints::Active(hints) = &viewer.hints
            && self.text_hint_cells().is_none()
        {
            for slot in scene.slots.iter_mut() {
                crate::hints::paint(slot, hints);
            }
        }
        let mut all_ready = true;
        let mut any_pending = false;
        let mut any_failed = false;
        let mut failure: Option<RenderFailure> = None;

        for slot_opt in scene.slots.as_slice() {
            let Some(slot) = slot_opt else {
                continue;
            };
            let enc_key = slot.encode_key(&viewer.doc);
            match self.l2.peek(&enc_key) {
                Some(L2Entry::Ready(_)) => continue,
                Some(L2Entry::Failed) => {
                    all_ready = false;
                    any_failed = true;
                    continue;
                }
                None => {}
            }

            all_ready = false;
            let rkey = slot.raster_key(&viewer.doc);
            match self.l1.get(&rkey).cloned() {
                Some(RasterEntry::Ready(frame)) => {
                    any_pending = true;
                    self.enqueue_encode(enc_key, frame, slot, WorkClass::CriticalCurrent);
                }
                Some(RasterEntry::Failed(msg)) => {
                    any_failed = true;
                    if failure.is_none() {
                        failure = Some(RenderFailure {
                            epoch: viewer.doc.epoch(),
                            page: slot.page,
                            message: msg.to_string(),
                        });
                    }
                }
                None => {
                    any_pending = true;
                    self.enqueue_raster(&viewer.doc, rkey, WorkClass::CriticalCurrent);
                }
            }
        }

        if all_ready && !interactive && self.prefetch_due {
            self.dispatch_prefetch_batch(viewer, viewer_area, scene.effective_pan);
        }

        self.perf.set_l1_hit_rate(self.l1.hit_rate());
        self.perf.set_l2_hit_rate(self.l2.hit_rate());
        self.perf.set_render_in_flight(self.raster_in_flight.len());
        self.perf.set_encode_in_flight(self.encode_in_flight.len());

        PreparedScene {
            scene,
            all_ready,
            any_pending,
            any_failed,
            failure,
        }
    }

    pub fn draw_scene(
        &mut self,
        frame: &mut Frame<'_>,
        viewer_area: Rect,
        doc_epoch: DocEpoch,
        prepared: &PreparedScene,
        occluded: bool,
    ) {
        if occluded {
            self.blitter.preserve_drawn_slots(frame, viewer_area);
            self.blitter.occlusion = ImageOcclusion::ModalOrReset;
            return;
        }

        #[derive(Clone, Copy)]
        struct SlotCandidate {
            key: SlotEncodeKey,
            fit_area: Rect,
            target_rect: Rect,
            is_current: bool,
        }

        let mut selections: [Option<SlotCandidate>; 2] = [None, None];
        for (slot_idx, slot_opt) in prepared.scene.slots.as_slice().iter().enumerate() {
            let Some(slot) = slot_opt else {
                continue;
            };
            let key = slot.encode_key_for_epoch(doc_epoch);
            let candidate = if let Some(L2Entry::Ready(encoded)) = self.l2.peek(&key) {
                Some(SlotCandidate {
                    key,
                    fit_area: encoded.fit_area,
                    target_rect: slot.target_rect,
                    is_current: true,
                })
            } else if let Some(prev_key) = self.last_ready_slots[slot_idx]
                && prev_key != key
                && prev_key.target_rect == slot.target_rect
                && let Some(L2Entry::Ready(encoded)) = self.l2.peek(&prev_key)
                && encoded.fit_area.intersection(viewer_area) == encoded.fit_area
            {
                Some(SlotCandidate {
                    key: prev_key,
                    fit_area: encoded.fit_area,
                    target_rect: slot.target_rect,
                    is_current: false,
                })
            } else {
                None
            };
            selections[slot_idx] = candidate;
        }

        let any_current = selections.iter().flatten().any(|sel| sel.is_current);
        let will_draw_status_overlay =
            prepared.any_failed || (prepared.any_pending && !any_current);

        if will_draw_status_overlay {
            if self.blitter.occlusion == ImageOcclusion::ModalOrReset {
                if viewer_area.width > 0 && viewer_area.height > 0 {
                    frame.render_widget(Clear, viewer_area);
                }
                self.blitter.clear_drawn_tracking();
            } else {
                self.blitter.preserve_drawn_slots(frame, viewer_area);
            }

            let label = prepared.scene.visible_pages.format_target();
            if prepared.any_failed {
                draw_error_overlay(frame, viewer_area, &label);
            } else {
                draw_loading_overlay(frame, viewer_area, &label);
            }
            self.blitter.occlusion = ImageOcclusion::StatusOverlay;
            return;
        }

        let force_redraw = self.blitter.occlusion != ImageOcclusion::None;
        if force_redraw && viewer_area.width > 0 && viewer_area.height > 0 {
            frame.render_widget(Clear, viewer_area);
        }
        for rect in &prepared.scene.clear_rects {
            let clipped = rect.intersection(viewer_area);
            if clipped.width > 0 && clipped.height > 0 {
                frame.render_widget(Clear, clipped);
            }
        }
        self.blitter
            .clear_vacated_slots(frame, prepared.scene.slots.len(), viewer_area);

        let planned = selections.map(|sel| sel.map(|s| (s.key, s.fit_area, s.target_rect)));
        self.blitter
            .prepare_slot_clears(frame, viewer_area, force_redraw, planned);

        let mut drew_current = false;
        for (slot_idx, selection) in selections.into_iter().enumerate() {
            let Some(sel) = selection else {
                continue;
            };
            if self.try_draw_l2(frame, slot_idx, sel.key, force_redraw) && sel.is_current {
                self.last_ready_slots[slot_idx] = Some(sel.key);
                drew_current = true;
            }
        }

        if drew_current {
            self.has_ever_drawn_image = true;
        }
        self.blitter.occlusion = ImageOcclusion::None;
    }

    fn try_draw_l2(
        &mut self,
        frame: &mut Frame<'_>,
        slot_idx: usize,
        key: SlotEncodeKey,
        force_redraw: bool,
    ) -> bool {
        let Some(L2Entry::Ready(encoded)) = self.l2.get(&key) else {
            return false;
        };
        let blit_start = Instant::now();
        self.blitter.draw_slot(
            frame,
            encoded,
            DrawSlotParams {
                slot_index: slot_idx,
                key,
                force_redraw,
            },
        );
        self.perf.record_blit(blit_start.elapsed());
        true
    }

    fn enqueue_raster(&mut self, doc: &Arc<PdfDocument>, key: RasterKey, class: WorkClass) -> bool {
        if !claim_in_flight(&mut self.raster_in_flight, key, class) {
            return false;
        }
        self.raster_pool.enqueue(RasterTask {
            doc: Arc::clone(doc),
            key,
            class,
            generation: self.nav.generation,
            enqueued_at: Instant::now(),
        });
        true
    }

    fn enqueue_encode(
        &mut self,
        key: SlotEncodeKey,
        frame: Arc<RgbaFrame>,
        slot: &PageSlotSpec,
        class: WorkClass,
    ) -> bool {
        if !claim_in_flight(&mut self.encode_in_flight, key, class) {
            return false;
        }
        self.encode_pool.enqueue(EncodeTask {
            key,
            frame,
            page_pt: slot.page_pt,
            highlights: slot.highlights.clone(),
            picker: self.graphics.picker(),
            align: slot.align,
            class,
            generation: self.nav.generation,
            enqueued_at: Instant::now(),
        });
        true
    }

    fn rebuild_prefetch_plan(&mut self, viewer: &Viewer) {
        self.prefetch_plan.clear();
        self.prefetch_due = true;
        let page_count = viewer.doc.page_count();
        let lead_depth = if self.nav.streak >= 2 {
            PREFETCH_STREAK_DEPTH
        } else {
            PREFETCH_BASE_DEPTH
        };

        let (lead_forward, guard_forward) = match self.nav.direction {
            Some(NavDirection::Backward) => (false, true),
            _ => (true, false),
        };

        let mut seen = HashSet::new();
        seen.insert(viewer.viewport.page());

        let mut cursor = viewer.viewport.page();
        for _ in 0..lead_depth {
            let next = if lead_forward {
                viewer.viewport.next_page(cursor, page_count)
            } else {
                viewer.viewport.prev_page(cursor, page_count)
            };
            if !seen.insert(next) {
                break;
            }
            self.prefetch_plan.push(PrefetchStep {
                page: next,
                class: WorkClass::DirectionalLead,
            });
            cursor = next;
        }

        let mut guard_cursor = viewer.viewport.page();
        for _ in 0..PREFETCH_GUARD_DEPTH {
            let next = if guard_forward {
                viewer.viewport.next_page(guard_cursor, page_count)
            } else {
                viewer.viewport.prev_page(guard_cursor, page_count)
            };
            if !seen.insert(next) {
                break;
            }
            self.prefetch_plan.push(PrefetchStep {
                page: next,
                class: WorkClass::GuardReverse,
            });
            guard_cursor = next;
        }
    }

    fn dispatch_prefetch_batch(
        &mut self,
        viewer: &Viewer,
        viewer_area: Rect,
        effective_pan: PanOffset,
    ) {
        let cell_px = self.graphics.cell_px();
        let max_scale = self.graphics.max_base_render_scale();
        let mut dispatched = 0usize;

        for idx in 0..self.prefetch_plan.len() {
            if dispatched >= PREFETCH_DISPATCH_BUDGET {
                break;
            }
            let step = self.prefetch_plan[idx];
            let scene = compute_scene(&SceneRequest {
                doc: &viewer.doc,
                viewport_state: &viewer.viewport,
                target_page: step.page,
                viewer_area,
                cell_px,
                max_base_render_scale: max_scale,
                search: viewer.search_state(),
                pan: effective_pan,
            });

            for slot in scene.slots.as_slice().into_iter().flatten() {
                if dispatched >= PREFETCH_DISPATCH_BUDGET {
                    break;
                }
                let enc_key = slot.encode_key(&viewer.doc);
                if self.l2.peek(&enc_key).is_some() {
                    continue;
                }
                let rkey = slot.raster_key(&viewer.doc);
                if let Some(RasterEntry::Ready(frame)) = self.l1.peek(&rkey).cloned() {
                    if self.enqueue_encode(enc_key, frame, slot, step.class) {
                        dispatched += 1;
                    }
                } else if self.l1.peek(&rkey).is_none()
                    && self.enqueue_raster(&viewer.doc, rkey, step.class)
                {
                    dispatched += 1;
                }
            }
        }
        self.prefetch_due = dispatched >= PREFETCH_DISPATCH_BUDGET;
    }
}

fn claim_in_flight<K: Eq + std::hash::Hash>(
    map: &mut HashMap<K, WorkClass>,
    key: K,
    class: WorkClass,
) -> bool {
    match map.entry(key) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(class);
            true
        }
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            if entry.get().rank() < class.rank() {
                entry.insert(class);
                true
            } else {
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Rect, Size};
    use ratatui::widgets::{Clear, Paragraph};
    use ratatui_image::picker::ProtocolType;

    use crate::config::AppConfig;
    use crate::pdf::PdfDocument;
    use crate::pdf::test_support::doc_from_text_pages;
    use crate::search::{Search, SearchEvent, SearchEventSink};
    use crate::terminal::{GraphicsContext, ImageOcclusion};
    use crate::viewer::Viewer;
    use crate::viewport::{LayoutMode, PageIndex};

    use super::pool::{EncodeComplete, RasterComplete, RenderWorkerSink};
    use super::{PreparedScene, RenderEngine};

    struct IgnoreSearchEvents;

    impl SearchEventSink for IgnoreSearchEvents {
        fn send(&self, _: SearchEvent) {}
    }

    fn viewer_for_render(doc: &Arc<PdfDocument>, config: &AppConfig) -> Viewer {
        let search = Search::new(Arc::new(IgnoreSearchEvents));
        Viewer::new(Arc::clone(doc), config, search)
    }

    struct RecordingBackend {
        inner: TestBackend,
        emitted: Vec<(u16, u16, String)>,
    }

    impl RecordingBackend {
        fn new(width: u16, height: u16) -> Self {
            Self {
                inner: TestBackend::new(width, height),
                emitted: Vec::new(),
            }
        }
    }

    impl Backend for RecordingBackend {
        type Error = Infallible;

        fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.emitted.clear();
            let collected: Vec<(u16, u16, &'a Cell)> = content.collect();
            for (x, y, cell) in &collected {
                self.emitted.push((*x, *y, cell.symbol().to_string()));
            }
            self.inner.draw(collected.into_iter())
        }

        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor()
        }

        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.show_cursor()
        }

        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            self.inner.get_cursor_position()
        }

        fn set_cursor_position<P: Into<Position>>(
            &mut self,
            position: P,
        ) -> Result<(), Self::Error> {
            self.inner.set_cursor_position(position)
        }

        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear()
        }

        fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
            self.inner.clear_region(clear_type)
        }

        fn size(&self) -> Result<Size, Self::Error> {
            self.inner.size()
        }

        fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
            self.inner.window_size()
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            self.inner.flush()
        }
    }

    enum WorkerMsg {
        Raster(RasterComplete),
        Encode(EncodeComplete),
    }

    struct ChannelSink(mpsc::Sender<WorkerMsg>);

    impl RenderWorkerSink for ChannelSink {
        fn on_raster_complete(&self, event: RasterComplete) {
            let _ = self.0.send(WorkerMsg::Raster(event));
        }

        fn on_encode_complete(&self, event: EncodeComplete) {
            let _ = self.0.send(WorkerMsg::Encode(event));
        }
    }

    fn prepare_ready_scene(
        engine: &mut RenderEngine,
        viewer: &Viewer,
        viewer_area: Rect,
        rx: &mpsc::Receiver<WorkerMsg>,
    ) -> PreparedScene {
        let doc_epoch = viewer.doc.epoch();
        let visible = viewer.viewport.visible_pages(viewer.doc.page_count());
        loop {
            let prepared = engine.prepare_and_dispatch(viewer, viewer_area, false);
            if prepared.all_ready {
                return prepared;
            }
            match rx
                .recv_timeout(Duration::from_secs(5))
                .expect("render worker result")
            {
                WorkerMsg::Raster(ev) => {
                    engine.on_raster_complete(ev, doc_epoch, visible);
                }
                WorkerMsg::Encode(ev) => {
                    engine.on_encode_complete(ev, doc_epoch, visible);
                }
            }
        }
    }

    #[test]
    fn closing_overlay_reemits_image_and_clears_popup_cells_across_graphics_protocols() {
        for protocol in [
            ProtocolType::Sixel,
            ProtocolType::Iterm2,
            ProtocolType::Kitty,
        ] {
            let doc = doc_from_text_pages(&["Hello PDF"]);
            let doc_epoch = doc.epoch();
            let viewer = viewer_for_render(&doc, &AppConfig::default());
            let (tx, rx) = mpsc::channel();
            let graphics = GraphicsContext::headless_for_protocol(protocol);
            let mut engine = RenderEngine::new(1, graphics, Arc::new(ChannelSink(tx)), &viewer);

            let viewer_area = Rect::new(0, 0, 100, 29);
            let prepared = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);

            let mut terminal =
                Terminal::new(RecordingBackend::new(100, 30)).expect("test terminal init");

            // Frame 1: normal unoccluded page draw.
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &prepared, false);
                })
                .expect("frame 1");

            let image_top_left = terminal
                .backend()
                .inner
                .buffer()
                .area
                .positions()
                .find(|pos| terminal.backend().inner.buffer()[*pos].symbol() != " ")
                .map(|pos| (pos.x, pos.y))
                .expect("image anchor should be present in frame 1");

            // Centered command-palette-sized popup below image top row so the anchor row stays uncovered.
            let popup = Rect::new(14, image_top_left.1 + 2, 72, 20);
            let popup_wing = Rect::new(15, popup.y + 1, 20, 1);
            assert!(viewer_area.height >= popup.bottom());

            // Frame 2: palette/help overlay opens over the page.
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &prepared, true);
                    f.render_widget(Clear, popup);
                    f.render_widget(Paragraph::new("Command"), popup_wing);
                })
                .expect("frame 2");

            // Frame 3: overlay closes (<esc>); image must re-emit and popup cells must clear.
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &prepared, false);
                })
                .expect("frame 3");

            let emitted = &terminal.backend().emitted;
            assert!(
                emitted.iter().any(|(x, y, _)| (*x, *y) == image_top_left),
                "{protocol:?}: closing overlay did not re-emit image at {:?}",
                image_top_left
            );
            assert!(
                emitted
                    .iter()
                    .any(|(x, y, sym)| *x == popup_wing.x && *y == popup_wing.y && sym == " "),
                "{protocol:?}: closing overlay did not clear popup wing at ({}, {})",
                popup_wing.x,
                popup_wing.y
            );
        }
    }

    #[test]
    fn switching_from_spread_to_single_clears_retired_slot_across_graphics_protocols() {
        for protocol in [
            ProtocolType::Halfblocks,
            ProtocolType::Sixel,
            ProtocolType::Iterm2,
            ProtocolType::Kitty,
        ] {
            let doc = doc_from_text_pages(&["Page 1", "Page 2", "Page 3"]);
            let doc_epoch = doc.epoch();
            let config = AppConfig {
                initial_layout: LayoutMode::Spread,
                ..AppConfig::default()
            };
            let mut viewer = viewer_for_render(&doc, &config);
            let (tx, rx) = mpsc::channel();
            let graphics = GraphicsContext::headless_for_protocol(protocol);
            let mut engine = RenderEngine::new(1, graphics, Arc::new(ChannelSink(tx)), &viewer);

            let viewer_area = Rect::new(0, 0, 100, 29);
            let spread_paired = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
            assert_eq!(spread_paired.scene.slots.len(), 2);

            let mut terminal =
                Terminal::new(RecordingBackend::new(100, 30)).expect("test terminal init");

            // Frame 1: draw 2-page spread (pages 1 & 2).
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &spread_paired, false);
                })
                .expect("frame 1");

            let left_anchor = terminal
                .backend()
                .inner
                .buffer()
                .area
                .positions()
                .find(|pos| pos.x < 48 && terminal.backend().inner.buffer()[*pos].symbol() != " ")
                .map(|pos| (pos.x, pos.y))
                .expect("first spread slot anchor should appear in left half");
            let right_anchor = terminal
                .backend()
                .inner
                .buffer()
                .area
                .positions()
                .find(|pos| pos.x >= 50 && terminal.backend().inner.buffer()[*pos].symbol() != " ")
                .map(|pos| (pos.x, pos.y))
                .expect("second spread slot anchor should appear in right half");

            // Frame 2: advance to odd trailing page (page 3) so right spread slot is vacated.
            viewer
                .viewport
                .set_page(PageIndex::new(2), doc.page_count());
            let spread_odd_tail = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
            assert_eq!(spread_odd_tail.scene.slots.len(), 1);
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &spread_odd_tail, false);
                })
                .expect("frame 2");
            assert_eq!(
                terminal.backend().inner.buffer()[right_anchor].symbol(),
                " ",
                "{protocol:?}: vacated right spread slot anchor at {right_anchor:?} was not cleared"
            );
            assert!(
                terminal
                    .backend()
                    .emitted
                    .iter()
                    .any(|(x, y, sym)| (*x, *y) == right_anchor && sym == " "),
                "{protocol:?}: clearing space for vacated right slot at {right_anchor:?} was not emitted"
            );

            // Frame 3: return to 2-page spread, then Frame 4: switch to centered Single layout.
            viewer
                .viewport
                .set_page(PageIndex::new(0), doc.page_count());
            let spread_again = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
            assert_eq!(spread_again.scene.slots.len(), 2);
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &spread_again, false);
                })
                .expect("frame 3");

            viewer.viewport.set_layout_single(doc.page_count());
            let single_scene = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
            assert_eq!(single_scene.scene.slots.len(), 1);
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &single_scene, false);
                })
                .expect("frame 4");

            assert_eq!(
                terminal.backend().inner.buffer()[left_anchor].symbol(),
                " ",
                "{protocol:?}: retired left spread slot anchor at {left_anchor:?} was not cleared"
            );
            assert!(
                terminal
                    .backend()
                    .emitted
                    .iter()
                    .any(|(x, y, sym)| (*x, *y) == left_anchor && sym == " "),
                "{protocol:?}: clearing space for retired left slot at {left_anchor:?} was not emitted"
            );
            assert!(
                terminal
                    .backend()
                    .emitted
                    .iter()
                    .any(|(x, _, sym)| { *x > left_anchor.0 && *x < right_anchor.0 && sym != " " }),
                "{protocol:?}: centered single-page anchor should be emitted between {left_anchor:?} and {right_anchor:?}"
            );
        }
    }

    #[test]
    fn pruned_prefetch_keys_clear_in_flight_and_can_be_rendered_when_visited() {
        use std::sync::{Condvar, Mutex};
        use std::time::Instant;

        struct PausingSink {
            tx: mpsc::Sender<WorkerMsg>,
            pause_page: PageIndex,
            gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
        }

        impl RenderWorkerSink for PausingSink {
            fn on_raster_complete(&self, event: RasterComplete) {
                let page = event.key.page;
                let _ = self.tx.send(WorkerMsg::Raster(event));
                if page == self.pause_page {
                    let (lock, cv) = &*self.gate;
                    let mut state = lock.lock().expect("gate lock");
                    state.0 = true;
                    cv.notify_all();
                    while !state.1 {
                        state = cv.wait(state).expect("gate wait");
                    }
                }
            }

            fn on_encode_complete(&self, event: EncodeComplete) {
                let _ = self.tx.send(WorkerMsg::Encode(event));
            }
        }

        let doc = doc_from_text_pages(&["P1", "P2", "P3", "P4", "P5", "P6"]);
        let doc_epoch = doc.epoch();
        let mut viewer = viewer_for_render(&doc, &AppConfig::default());
        let (tx, rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let sink = Arc::new(PausingSink {
            tx,
            pause_page: PageIndex::new(3),
            gate: Arc::clone(&gate),
        });
        let graphics = GraphicsContext::headless_halfblocks();
        let mut engine = RenderEngine::new(1, graphics, sink, &viewer);
        let viewer_area = Rect::new(0, 0, 80, 24);

        // Render page 0, step 0 -> 1 -> 2 so streak >= 2 queues directional leads for pages 3, 4, 5.
        let _ = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
        viewer
            .viewport
            .set_page(PageIndex::new(1), doc.page_count());
        viewer.view_revision += 1;
        let _ = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
        viewer
            .viewport
            .set_page(PageIndex::new(2), doc.page_count());
        viewer.view_revision += 1;
        let _ = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);

        // Wait until the single raster worker pops page 3 (leaving pages 4 & 5 queued in raster_pool).
        {
            let (lock, cv) = &*gate;
            let mut state = lock.lock().expect("gate lock");
            while !state.0 {
                state = cv.wait(state).expect("wait for page 3 pause");
            }
        }

        // Jump back to page 0 while directional leads for pages 4 & 5 are still queued.
        viewer
            .viewport
            .set_page(PageIndex::new(0), doc.page_count());
        viewer.view_revision += 1;
        let _ = engine.prepare_and_dispatch(&viewer, viewer_area, false);

        // Unblock page 3 and drain all remaining queued work from workers.
        {
            let (lock, cv) = &*gate;
            lock.lock().expect("gate lock").1 = true;
            cv.notify_all();
        }
        let drain_deadline = Instant::now() + Duration::from_secs(2);
        let visible = viewer.viewport.visible_pages(doc.page_count());
        while engine.is_busy() && Instant::now() < drain_deadline {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(WorkerMsg::Raster(ev)) => {
                    engine.on_raster_complete(ev, doc_epoch, visible);
                }
                Ok(WorkerMsg::Encode(ev)) => {
                    engine.on_encode_complete(ev, doc_epoch, visible);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            !engine.is_busy(),
            "pruned prefetch tasks left raster_in_flight non-empty"
        );

        // Visiting previously-pruned page 4 must dispatch and complete rendering.
        viewer
            .viewport
            .set_page(PageIndex::new(4), doc.page_count());
        viewer.view_revision += 1;
        let page4 = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
        assert!(page4.all_ready);
    }

    #[test]
    fn zoomed_spread_left_pan_and_loading_overlay_preserve_and_reemit_images() {
        use ratatui::style::Color;

        let doc = doc_from_text_pages(&["LeftPage", "RightPage", "Empty"]);
        let doc_epoch = doc.epoch();
        let mut viewer = viewer_for_render(&doc, &AppConfig::default());
        viewer
            .viewport
            .set_layout_spread(None, None, doc.page_count());
        viewer.viewport.set_zoom(2.5);
        viewer.viewport.pan_by(30, 0);

        let (tx, rx) = mpsc::channel();
        let graphics = GraphicsContext::headless_halfblocks();
        let mut engine = RenderEngine::new(1, graphics, Arc::new(ChannelSink(tx)), &viewer);
        let viewer_area = Rect::new(0, 0, 80, 24);

        let prepared = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
        assert_eq!(prepared.scene.slots.len(), 2);
        let slot1_old_rect = prepared.scene.slots.as_slice()[1]
            .expect("slot 1 in frame 1")
            .target_rect;

        let mut terminal = Terminal::new(RecordingBackend::new(80, 25)).expect("test terminal");
        terminal
            .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &prepared, false))
            .expect("frame 1");

        // Pan left so slot 0 expands into columns previously occupied by slot 1.
        viewer.viewport.pan_by(-10, 0);
        viewer.view_revision += 1;
        let panned = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
        terminal
            .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &panned, false))
            .expect("frame 2");

        let slot0_rect = panned.scene.slots.as_slice()[0]
            .expect("slot 0")
            .target_rect;
        let overlap = slot0_rect.intersection(slot1_old_rect);
        assert!(
            overlap.width > 0 && overlap.height > 0,
            "expected slot0 {slot0_rect:?} to overlap old slot1 {slot1_old_rect:?}"
        );
        let buf = terminal.backend().inner.buffer();
        let all_overlap_cols_drawn = (overlap.left()..overlap.right()).all(|x| {
            (overlap.top()..overlap.bottom())
                .any(|y| buf[(x, y)].bg != Color::Reset || buf[(x, y)].symbol() != " ")
        });
        assert!(
            all_overlap_cols_drawn,
            "slot 1 pre-clear should not erase slot 0 overlap columns during left pan"
        );

        // Drawing loading overlay must mark the image occluded so stepping back re-emits it.
        viewer.viewport.set_layout_single(doc.page_count());
        viewer
            .viewport
            .set_page(PageIndex::new(2), doc.page_count());
        viewer.viewport.set_zoom(1.0);
        viewer.view_revision += 1;
        let pending = engine.prepare_and_dispatch(&viewer, viewer_area, false);
        assert!(pending.any_pending);
        terminal
            .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &pending, false))
            .expect("loading frame");
        assert_eq!(engine.blitter.occlusion, ImageOcclusion::StatusOverlay);
    }

    #[test]
    fn claim_in_flight_allows_priority_upgrade_and_deduplicates_lower_priority() {
        use std::collections::HashMap;

        use super::claim_in_flight;
        use super::pool::WorkClass;

        let mut in_flight: HashMap<u8, WorkClass> = HashMap::new();
        assert!(claim_in_flight(&mut in_flight, 1, WorkClass::GuardReverse));
        assert!(!claim_in_flight(
            &mut in_flight,
            1,
            WorkClass::DirectionalLead
        ));
        assert!(!claim_in_flight(&mut in_flight, 1, WorkClass::GuardReverse));
        assert!(claim_in_flight(
            &mut in_flight,
            1,
            WorkClass::CriticalCurrent
        ));
        assert!(!claim_in_flight(
            &mut in_flight,
            1,
            WorkClass::CriticalCurrent
        ));
    }

    #[test]
    fn consecutive_loading_overlays_preserve_image_without_reemitting_and_reemit_when_ready() {
        for protocol in [
            ProtocolType::Halfblocks,
            ProtocolType::Sixel,
            ProtocolType::Iterm2,
            ProtocolType::Kitty,
        ] {
            let doc = doc_from_text_pages(&["Page 1", "Page 2", "Page 3", "Page 4"]);
            let doc_epoch = doc.epoch();
            let config = AppConfig::default();
            let mut viewer = viewer_for_render(&doc, &config);
            let (tx, rx) = mpsc::channel();
            let graphics = GraphicsContext::headless_for_protocol(protocol);
            let mut engine = RenderEngine::new(1, graphics, Arc::new(ChannelSink(tx)), &viewer);

            let viewer_area = Rect::new(0, 0, 100, 29);
            let ready_p1 = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);

            let mut terminal =
                Terminal::new(RecordingBackend::new(100, 30)).expect("test terminal init");

            // Frame 1: draw p.1 ready so an image sits on screen.
            terminal
                .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &ready_p1, false))
                .expect("frame 1");

            let image_top_left = terminal
                .backend()
                .inner
                .buffer()
                .area
                .positions()
                .find(|pos| terminal.backend().inner.buffer()[*pos].symbol() != " ")
                .map(|pos| (pos.x, pos.y))
                .expect("frame 1 should emit image cell");

            let buffer_text = |term: &Terminal<RecordingBackend>| -> String {
                let buf = term.backend().inner.buffer();
                (0..viewer_area.height)
                    .map(|y| {
                        (0..viewer_area.width)
                            .map(|x| buf[(x, y)].symbol())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };

            // Frame 2: step to uncached p.2 -> "Loading p.2…" without re-emitting p.1.
            viewer
                .viewport
                .set_page(PageIndex::new(1), doc.page_count());
            let pending_p2 = engine.prepare_and_dispatch(&viewer, viewer_area, false);
            assert!(pending_p2.any_pending);
            terminal
                .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &pending_p2, false))
                .expect("frame 2");
            assert!(
                !terminal
                    .backend()
                    .emitted
                    .iter()
                    .any(|(x, y, _)| (*x, *y) == image_top_left),
                "{protocol:?}: frame 2 loading overlay should preserve image instead of re-emitting"
            );
            assert!(
                buffer_text(&terminal).contains("Loading p.2…"),
                "{protocol:?}: expected Loading p.2… in frame 2"
            );

            // Frame 3: rapidly step to uncached p.3 -> still must NOT re-emit stale p.1 underneath!
            viewer
                .viewport
                .set_page(PageIndex::new(2), doc.page_count());
            let pending_p3 = engine.prepare_and_dispatch(&viewer, viewer_area, false);
            assert!(pending_p3.any_pending);
            terminal
                .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &pending_p3, false))
                .expect("frame 3");
            assert!(
                !terminal
                    .backend()
                    .emitted
                    .iter()
                    .any(|(x, y, _)| (*x, *y) == image_top_left),
                "{protocol:?}: frame 3 consecutive loading overlay re-emitted stale image underneath"
            );
            assert!(
                buffer_text(&terminal).contains("Loading p.3…"),
                "{protocol:?}: expected Loading p.3… in frame 3"
            );

            // Frame 4: return to cached p.1 -> must clear Loading overlay and re-emit p.1.
            viewer
                .viewport
                .set_page(PageIndex::new(0), doc.page_count());
            let back_p1 = engine.prepare_and_dispatch(&viewer, viewer_area, false);
            terminal
                .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &back_p1, false))
                .expect("frame 4");
            assert!(
                terminal
                    .backend()
                    .emitted
                    .iter()
                    .any(|(x, y, sym)| (*x, *y) == image_top_left && sym != " "),
                "{protocol:?}: frame 4 returning to ready page must re-emit image"
            );
            if protocol == ProtocolType::Halfblocks {
                assert!(
                    !buffer_text(&terminal).contains("Loading"),
                    "{protocol:?}: Loading text lingered after ready draw in frame 4"
                );
            }

            // Frame 5 -> 6: modal popup (occluded=true) followed by pending p.4 clears popup before Loading p.4….
            let modal_wing = Rect::new(2, 2, 12, 1);
            terminal
                .draw(|f| {
                    engine.draw_scene(f, viewer_area, doc_epoch, &back_p1, true);
                    f.render_widget(Paragraph::new("ModalPopup"), modal_wing);
                })
                .expect("frame 5");
            assert!(buffer_text(&terminal).contains("ModalPopup"));

            viewer
                .viewport
                .set_page(PageIndex::new(3), doc.page_count());
            let pending_p4 = engine.prepare_and_dispatch(&viewer, viewer_area, false);
            assert!(pending_p4.any_pending);
            terminal
                .draw(|f| engine.draw_scene(f, viewer_area, doc_epoch, &pending_p4, false))
                .expect("frame 6");
            let text6 = buffer_text(&terminal);
            assert!(
                !text6.contains("ModalPopup"),
                "{protocol:?}: modal popup lingered behind frame 6 loading overlay"
            );
            assert!(
                text6.contains("Loading p.4…"),
                "{protocol:?}: expected Loading p.4… in frame 6"
            );
            assert!(
                !terminal
                    .backend()
                    .emitted
                    .iter()
                    .any(|(x, y, sym)| (*x, *y) == image_top_left && sym != " "),
                "{protocol:?}: frame 6 loading overlay after modal must not re-emit image"
            );
        }
    }

    #[test]
    fn unzoomed_page_fills_constraining_viewport_axis_across_graphics_protocols() {
        use crate::pdf::test_support::doc_from_page_sizes;

        use super::L2Entry;

        #[derive(Clone, Copy)]
        enum Axis {
            Height,
            Width,
        }

        for protocol in [
            ProtocolType::Halfblocks,
            ProtocolType::Sixel,
            ProtocolType::Iterm2,
            ProtocolType::Kitty,
        ] {
            // Portrait pages exceeding protocol raster caps (1.0 for Halfblocks, 2.5 for
            // Sixel/Kitty/iTerm2), a downward-quantizing case that would lose a row under
            // nearest-0.05 rounding (980 * 1.20 = 1176px -> 59/60 rows), a spread, and a
            // width-limited landscape page.
            let cases = [
                (
                    "tall-single-above-raster-cap",
                    LayoutMode::Single,
                    Axis::Height,
                    Rect::new(0, 0, 60, 30),
                    vec![(150.0, 200.0)],
                ),
                (
                    "tall-single-sixel-native",
                    LayoutMode::Single,
                    Axis::Height,
                    Rect::new(0, 0, 60, 30),
                    vec![(250.0, 330.0)],
                ),
                (
                    "downward-quantum-single",
                    LayoutMode::Single,
                    Axis::Height,
                    Rect::new(0, 0, 80, 60),
                    vec![(600.0, 980.0)],
                ),
                (
                    "tall-spread",
                    LayoutMode::Spread,
                    Axis::Height,
                    Rect::new(0, 0, 100, 30),
                    vec![(250.0, 330.0), (250.0, 330.0)],
                ),
                (
                    "wide-landscape-single",
                    LayoutMode::Single,
                    Axis::Width,
                    Rect::new(0, 0, 60, 40),
                    vec![(400.0, 150.0)],
                ),
            ];

            for (label, layout, axis, viewer_area, sizes) in cases {
                let doc = doc_from_page_sizes(&sizes);
                let config = AppConfig {
                    initial_layout: layout,
                    ..AppConfig::default()
                };
                let mut viewer = viewer_for_render(&doc, &config);
                let (tx, rx) = mpsc::channel();
                let graphics = GraphicsContext::headless_for_protocol(protocol);
                let max_base = graphics.max_base_render_scale();
                let cell_px = graphics.cell_px();
                let mut engine = RenderEngine::new(1, graphics, Arc::new(ChannelSink(tx)), &viewer);

                let prepared = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
                for slot in prepared.scene.slots.as_slice().into_iter().flatten() {
                    let key = slot.encode_key(&doc);
                    let Some(L2Entry::Ready(encoded)) = engine.l2.peek(&key) else {
                        panic!("{protocol:?} {label}: expected encoded slot ready");
                    };
                    match axis {
                        Axis::Height => {
                            assert_eq!(
                                encoded.fit_area.top(),
                                viewer_area.top(),
                                "{protocol:?} {label}: empty rows above image (fit_area={:?}, viewer={:?})",
                                encoded.fit_area,
                                viewer_area
                            );
                            assert_eq!(
                                encoded.fit_area.bottom(),
                                viewer_area.bottom(),
                                "{protocol:?} {label}: empty rows below image (fit_area={:?}, viewer={:?})",
                                encoded.fit_area,
                                viewer_area
                            );
                        }
                        Axis::Width => {
                            assert_eq!(
                                encoded.fit_area.left(),
                                viewer_area.left(),
                                "{protocol:?} {label}: empty cols left of image (fit_area={:?}, viewer={:?})",
                                encoded.fit_area,
                                viewer_area
                            );
                            assert_eq!(
                                encoded.fit_area.right(),
                                viewer_area.right(),
                                "{protocol:?} {label}: empty cols right of image (fit_area={:?}, viewer={:?})",
                                encoded.fit_area,
                                viewer_area
                            );
                        }
                    }

                    // When fit_scale is within max_base_render_scale, raster scale rounds upward
                    // rather than down below fit_scale.
                    let fit_scale = (f32::from(slot.target_rect.width) * f32::from(cell_px.0)
                        / slot.page_pt.0)
                        .min(
                            f32::from(slot.target_rect.height) * f32::from(cell_px.1)
                                / slot.page_pt.1,
                        );
                    if fit_scale <= max_base {
                        assert!(
                            slot.scale.as_f32() >= fit_scale - 1e-4,
                            "{protocol:?} {label}: raster scale {} fell below fit_scale {fit_scale}",
                            slot.scale.as_f32()
                        );
                    }
                }

                // Zooming out to 0.5x must shrink the image proportionally and center it.
                viewer.viewport.set_zoom(0.5);
                viewer.view_revision += 1;
                let zoomed_out = prepare_ready_scene(&mut engine, &viewer, viewer_area, &rx);
                for slot in zoomed_out.scene.slots.as_slice().into_iter().flatten() {
                    let key = slot.encode_key(&doc);
                    let Some(L2Entry::Ready(encoded)) = engine.l2.peek(&key) else {
                        panic!("{protocol:?} {label} 0.5x: expected encoded slot ready");
                    };
                    match axis {
                        Axis::Height => {
                            let expected_half = viewer_area.height / 2;
                            assert!(
                                encoded.fit_area.height.abs_diff(expected_half) <= 1,
                                "{protocol:?} {label} 0.5x: expected height near {expected_half}, got {:?}",
                                encoded.fit_area
                            );
                            assert!(
                                encoded.fit_area.top() > viewer_area.top()
                                    && encoded.fit_area.bottom() < viewer_area.bottom(),
                                "{protocol:?} {label} 0.5x: expected centered shrunk image, got {:?}",
                                encoded.fit_area
                            );
                        }
                        Axis::Width => {
                            let expected_half = viewer_area.width / 2;
                            assert!(
                                encoded.fit_area.width.abs_diff(expected_half) <= 1,
                                "{protocol:?} {label} 0.5x: expected width near {expected_half}, got {:?}",
                                encoded.fit_area
                            );
                            assert!(
                                encoded.fit_area.left() > viewer_area.left()
                                    && encoded.fit_area.right() < viewer_area.right(),
                                "{protocol:?} {label} 0.5x: expected centered shrunk image, got {:?}",
                                encoded.fit_area
                            );
                        }
                    }
                }
            }
        }
    }
}
