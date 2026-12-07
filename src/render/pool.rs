use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ratatui_image::picker::Picker;

use crate::error::AppResult;
use crate::pdf::{DocEpoch, PdfDocument, PdfRect, RgbaFrame};
use crate::search::PageHighlight;
use crate::terminal::{EncodedSlot, HorizontalAlign, PixelSource, encode_slot_protocol};

use super::cache::{RasterKey, SlotEncodeKey};
use super::scene::CropRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkClass {
    CriticalCurrent,
    GuardReverse,
    DirectionalLead,
}

impl WorkClass {
    pub const fn rank(self) -> u8 {
        match self {
            Self::CriticalCurrent => 4,
            Self::GuardReverse => 3,
            Self::DirectionalLead => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PriorityMeta {
    rank: u8,
    generation: u64,
    seq: u64,
}

impl Ord for PriorityMeta {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank
            .cmp(&other.rank)
            .then_with(|| self.generation.cmp(&other.generation))
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl PartialOrd for PriorityMeta {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct HeapItem<K> {
    priority: PriorityMeta,
    key: K,
}

impl<K: Eq> Ord for HeapItem<K> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority.cmp(&other.priority)
    }
}

impl<K: Eq> PartialOrd for HeapItem<K> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<K: Eq> PartialEq for HeapItem<K> {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority
    }
}

impl<K: Eq> Eq for HeapItem<K> {}

struct UpsertQueue<K: Eq + Hash + Clone, T> {
    entries: HashMap<K, (PriorityMeta, T)>,
    heap: BinaryHeap<HeapItem<K>>,
    next_seq: u64,
    closed: bool,
}

impl<K: Eq + Hash + Clone, T> UpsertQueue<K, T> {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            heap: BinaryHeap::new(),
            next_seq: 0,
            closed: false,
        }
    }

    fn push_upsert(&mut self, key: K, rank: u8, generation: u64, payload: T) {
        self.next_seq += 1;
        let meta = PriorityMeta {
            rank,
            generation,
            seq: self.next_seq,
        };
        if let Some((existing_meta, existing_payload)) = self.entries.get_mut(&key) {
            if (rank, generation) >= (existing_meta.rank, existing_meta.generation) {
                *existing_meta = meta;
                *existing_payload = payload;
                self.heap.push(HeapItem {
                    priority: meta,
                    key,
                });
            }
            return;
        }
        self.entries.insert(key.clone(), (meta, payload));
        self.heap.push(HeapItem {
            priority: meta,
            key,
        });
    }

    fn pop(&mut self) -> Option<(K, T)> {
        while let Some(item) = self.heap.pop() {
            if let Some((meta, _)) = self.entries.get(&item.key)
                && *meta == item.priority
            {
                let (_, payload) = self.entries.remove(&item.key).expect("checked entry");
                return Some((item.key, payload));
            }
        }
        None
    }

    fn retain_keys(&mut self, mut keep: impl FnMut(&K) -> bool) -> usize {
        let before = self.entries.len();
        self.entries.retain(|k, _| keep(k));
        before.saturating_sub(self.entries.len())
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

// --- Raster Pool ---

#[derive(Clone)]
pub struct RasterTask {
    pub doc: Arc<PdfDocument>,
    pub key: RasterKey,
    pub class: WorkClass,
    pub generation: u64,
    pub enqueued_at: Instant,
}

pub struct RasterComplete {
    pub key: RasterKey,
    pub result: AppResult<Arc<RgbaFrame>>,
    pub queue_wait: Duration,
    pub elapsed: Duration,
}

pub trait RenderWorkerSink: Send + Sync + 'static {
    fn on_raster_complete(&self, event: RasterComplete);
    fn on_encode_complete(&self, event: EncodeComplete);
}

pub struct RasterPool {
    shared: Arc<(Mutex<UpsertQueue<RasterKey, RasterTask>>, Condvar)>,
    threads: Vec<JoinHandle<()>>,
}

impl RasterPool {
    pub fn spawn(worker_threads: usize, sink: Arc<dyn RenderWorkerSink>) -> Self {
        let count = worker_threads.max(1);
        let shared = Arc::new((Mutex::new(UpsertQueue::new()), Condvar::new()));
        let mut threads = Vec::with_capacity(count);
        for idx in 0..count {
            let shared_ref = Arc::clone(&shared);
            let sink_ref = Arc::clone(&sink);
            let handle = thread::Builder::new()
                .name(format!("pvf-raster-{idx}"))
                .spawn(move || raster_worker_loop(shared_ref, sink_ref))
                .expect("raster worker thread should spawn");
            threads.push(handle);
        }
        Self { shared, threads }
    }

    pub fn enqueue(&self, task: RasterTask) {
        let (lock, cv) = &*self.shared;
        let mut q = lock.lock().expect("raster queue lock");
        q.push_upsert(task.key, task.class.rank(), task.generation, task);
        cv.notify_one();
    }

    pub fn prune_stale_prefetch(
        &self,
        current_epoch: DocEpoch,
        current_generation: u64,
    ) -> Vec<RasterKey> {
        let (lock, _) = &*self.shared;
        let mut q = lock.lock().expect("raster queue lock");
        let mut removed = Vec::new();
        q.entries.retain(|key, (_, task)| {
            let keep = task.doc.epoch() == current_epoch
                && (!matches!(task.class, WorkClass::DirectionalLead)
                    || task.generation >= current_generation);
            if !keep {
                removed.push(*key);
            }
            keep
        });
        removed
    }

    pub fn queue_depth(&self) -> usize {
        self.shared.0.lock().expect("raster queue lock").len()
    }
}

impl Drop for RasterPool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        lock.lock().expect("raster queue lock").closed = true;
        cv.notify_all();
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn raster_worker_loop(
    shared: Arc<(Mutex<UpsertQueue<RasterKey, RasterTask>>, Condvar)>,
    sink: Arc<dyn RenderWorkerSink>,
) {
    let mut next_task: Option<RasterTask> = None;

    loop {
        let first_task = match next_task.take() {
            Some(task) => task,
            None => {
                let (lock, cv) = &*shared;
                let mut q = lock.lock().expect("raster queue lock");
                loop {
                    if q.closed {
                        return;
                    }
                    if let Some((_, task)) = q.pop() {
                        break task;
                    }
                    q = cv.wait(q).expect("raster queue condvar");
                }
            }
        };

        let active_doc = Arc::clone(&first_task.doc);
        let active_epoch = active_doc.epoch();
        let mut render_ctx = active_doc.render_context();
        let mut pending_task = Some(first_task);

        while let Some(task) = pending_task.take() {
            let started = Instant::now();
            let result = render_ctx
                .render_page(task.key.page.get(), task.key.scale.as_f32())
                .map(Arc::new);
            sink.on_raster_complete(RasterComplete {
                key: task.key,
                result,
                queue_wait: started.saturating_duration_since(task.enqueued_at),
                elapsed: started.elapsed(),
            });

            let (lock, cv) = &*shared;
            let mut q = lock.lock().expect("raster queue lock");
            loop {
                if q.closed {
                    return;
                }
                if let Some((_, next)) = q.pop() {
                    if next.doc.epoch() == active_epoch {
                        pending_task = Some(next);
                    } else {
                        next_task = Some(next);
                    }
                    break;
                }
                q = cv.wait(q).expect("raster queue condvar");
            }
        }
    }
}

// --- Encode Pool ---

#[derive(Clone)]
pub struct EncodeTask {
    pub key: SlotEncodeKey,
    pub frame: Arc<RgbaFrame>,
    pub page_pt: (f32, f32),
    pub highlights: Option<Arc<PageHighlight>>,
    pub picker: Arc<Picker>,
    pub cell_px: (u16, u16),
    pub align: HorizontalAlign,
    pub allow_upscale: bool,
    pub class: WorkClass,
    pub generation: u64,
    pub enqueued_at: Instant,
}

pub struct EncodeComplete {
    pub key: SlotEncodeKey,
    pub result: AppResult<EncodedSlot>,
    pub queue_wait: Duration,
    pub elapsed: Duration,
}

pub struct EncodePool {
    current_q: Arc<(Mutex<UpsertQueue<SlotEncodeKey, EncodeTask>>, Condvar)>,
    bg_q: Arc<(Mutex<UpsertQueue<SlotEncodeKey, EncodeTask>>, Condvar)>,
    threads: Vec<JoinHandle<()>>,
}

impl EncodePool {
    pub fn spawn(bg_workers: usize, sink: Arc<dyn RenderWorkerSink>) -> Self {
        let bg_count = bg_workers.max(1);
        let current_q = Arc::new((Mutex::new(UpsertQueue::new()), Condvar::new()));
        let bg_q = Arc::new((Mutex::new(UpsertQueue::new()), Condvar::new()));

        let mut threads = Vec::with_capacity(1 + bg_count);
        let t_cur = thread::Builder::new()
            .name("pvf-encode-current".to_string())
            .spawn({
                let q = Arc::clone(&current_q);
                let s = Arc::clone(&sink);
                move || encode_worker_loop(q, s)
            })
            .expect("encode current thread should spawn");
        threads.push(t_cur);

        for idx in 0..bg_count {
            let t_bg = thread::Builder::new()
                .name(format!("pvf-encode-bg-{idx}"))
                .spawn({
                    let q = Arc::clone(&bg_q);
                    let s = Arc::clone(&sink);
                    move || encode_worker_loop(q, s)
                })
                .expect("encode bg thread should spawn");
            threads.push(t_bg);
        }

        Self {
            current_q,
            bg_q,
            threads,
        }
    }

    pub fn enqueue(&self, task: EncodeTask) {
        if matches!(task.class, WorkClass::CriticalCurrent) {
            self.bg_q
                .0
                .lock()
                .expect("encode bg lock")
                .entries
                .remove(&task.key);
            let (lock, cv) = &*self.current_q;
            let mut q = lock.lock().expect("encode current lock");
            q.push_upsert(task.key, task.class.rank(), task.generation, task);
            cv.notify_one();
            return;
        }
        let (lock, cv) = &*self.bg_q;
        let mut q = lock.lock().expect("encode bg lock");
        q.push_upsert(task.key, task.class.rank(), task.generation, task);
        cv.notify_one();
    }

    pub fn prune_epoch(&self, current_epoch: DocEpoch) -> usize {
        let c1 = self
            .current_q
            .0
            .lock()
            .expect("encode current lock")
            .retain_keys(|k| k.epoch == current_epoch);
        let c2 = self
            .bg_q
            .0
            .lock()
            .expect("encode bg lock")
            .retain_keys(|k| k.epoch == current_epoch);
        c1 + c2
    }

    pub fn queue_depth(&self) -> usize {
        self.current_q.0.lock().expect("encode current lock").len()
            + self.bg_q.0.lock().expect("encode bg lock").len()
    }
}

impl Drop for EncodePool {
    fn drop(&mut self) {
        for pair in [&self.current_q, &self.bg_q] {
            pair.0.lock().expect("encode queue lock").closed = true;
            pair.1.notify_all();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn encode_worker_loop(
    shared: Arc<(Mutex<UpsertQueue<SlotEncodeKey, EncodeTask>>, Condvar)>,
    sink: Arc<dyn RenderWorkerSink>,
) {
    loop {
        let task = {
            let (lock, cv) = &*shared;
            let mut q = lock.lock().expect("encode queue lock");
            loop {
                if q.closed {
                    return;
                }
                if let Some((_, task)) = q.pop() {
                    break task;
                }
                q = cv.wait(q).expect("encode queue condvar");
            }
        };

        let started = Instant::now();
        let result = process_encode_task(&task);
        sink.on_encode_complete(EncodeComplete {
            key: task.key,
            result,
            queue_wait: started.saturating_duration_since(task.enqueued_at),
            elapsed: started.elapsed(),
        });
    }
}

fn process_encode_task(task: &EncodeTask) -> AppResult<EncodedSlot> {
    let active_highlights = task
        .highlights
        .as_deref()
        .filter(|hl| !hl.spans.is_empty() && task.page_pt.0 > 0.0 && task.page_pt.1 > 0.0);

    let frame = &task.frame;
    let source = match task.key.source_crop {
        CropRect::Region {
            x,
            y,
            width,
            height,
        } => {
            let origin_x = x.min(frame.width);
            let origin_y = y.min(frame.height);
            let copy_w = width.min(frame.width.saturating_sub(origin_x));
            let copy_h = height.min(frame.height.saturating_sub(origin_y));
            let out_w = copy_w.max(1);
            let out_h = copy_h.max(1);

            if origin_x == 0 && origin_y == 0 && out_w == frame.width && out_h == frame.height {
                full_frame_pixel_source(frame, active_highlights, task.page_pt)
            } else {
                let mut pixels =
                    crop_frame_pixels(frame, origin_x, origin_y, copy_w, copy_h, out_w, out_h);
                if let Some(hl) = active_highlights {
                    draw_highlights_into(
                        &mut pixels,
                        (out_w, out_h),
                        (origin_x, origin_y),
                        (frame.width, frame.height),
                        hl,
                        task.page_pt,
                    );
                }
                PixelSource::Owned {
                    width: out_w,
                    height: out_h,
                    pixels,
                }
            }
        }
        CropRect::Full => full_frame_pixel_source(frame, active_highlights, task.page_pt),
    };

    encode_slot_protocol(
        &task.picker,
        source,
        task.key.target_rect,
        task.cell_px,
        task.align,
        task.allow_upscale,
    )
}

fn full_frame_pixel_source<'a>(
    frame: &'a RgbaFrame,
    highlights: Option<&PageHighlight>,
    page_pt: (f32, f32),
) -> PixelSource<'a> {
    match highlights {
        Some(hl) => {
            let mut pixels = frame.pixels.clone();
            draw_highlights_into(
                &mut pixels,
                (frame.width, frame.height),
                (0, 0),
                (frame.width, frame.height),
                hl,
                page_pt,
            );
            PixelSource::Owned {
                width: frame.width,
                height: frame.height,
                pixels,
            }
        }
        None => PixelSource::Borrowed {
            width: frame.width,
            height: frame.height,
            pixels: &frame.pixels,
        },
    }
}

fn draw_highlights_into(
    pixels: &mut [u8],
    out_dims: (u32, u32),
    origin: (u32, u32),
    full_dims: (u32, u32),
    highlights: &PageHighlight,
    page_pt: (f32, f32),
) {
    for span in &highlights.spans {
        for rect in &span.rects {
            draw_highlight_rect(
                pixels,
                out_dims,
                origin,
                full_dims,
                *rect,
                page_pt,
                span.style.fill_rgba,
            );
        }
    }
}

fn draw_highlight_rect(
    pixels: &mut [u8],
    (out_w, out_h): (u32, u32),
    (origin_x, origin_y): (u32, u32),
    (frame_w, frame_h): (u32, u32),
    rect: PdfRect,
    page_pt: (f32, f32),
    fill: [u8; 4],
) {
    let sx = frame_w as f32 / page_pt.0;
    let sy = frame_h as f32 / page_pt.1;
    let x0 = ((rect.x0 * sx).floor() - origin_x as f32).clamp(0.0, out_w as f32) as usize;
    let y0 = ((rect.y0 * sy).floor() - origin_y as f32).clamp(0.0, out_h as f32) as usize;
    let x1 = ((rect.x1 * sx).ceil() - origin_x as f32).clamp(0.0, out_w as f32) as usize;
    let y1 = ((rect.y1 * sy).ceil() - origin_y as f32).clamp(0.0, out_h as f32) as usize;
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let alpha = u16::from(fill[3]);
    let inv_alpha = 255 - alpha;
    let pre_r = u16::from(fill[0]) * alpha;
    let pre_g = u16::from(fill[1]) * alpha;
    let pre_b = u16::from(fill[2]) * alpha;
    let stride = out_w as usize * 4;
    let row_bytes = (x1 - x0) * 4;
    for y in y0..y1 {
        let row_start = y * stride + x0 * 4;
        for px in pixels[row_start..row_start + row_bytes]
            .as_chunks_mut::<4>()
            .0
        {
            px[0] = ((u16::from(px[0]) * inv_alpha + pre_r) / 255) as u8;
            px[1] = ((u16::from(px[1]) * inv_alpha + pre_g) / 255) as u8;
            px[2] = ((u16::from(px[2]) * inv_alpha + pre_b) / 255) as u8;
            px[3] = 255;
        }
    }
}

fn crop_frame_pixels(
    frame: &RgbaFrame,
    origin_x: u32,
    origin_y: u32,
    copy_w: u32,
    copy_h: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let mut pixels = vec![255u8; out_w as usize * out_h as usize * 4];
    if copy_w > 0 && copy_h > 0 {
        let src_stride = frame.width as usize * 4;
        let dst_stride = out_w as usize * 4;
        let row_bytes = copy_w as usize * 4;
        for row in 0..copy_h as usize {
            let src_start = (origin_y as usize + row) * src_stride + origin_x as usize * 4;
            let dst_start = row * dst_stride;
            pixels[dst_start..dst_start + row_bytes]
                .copy_from_slice(&frame.pixels[src_start..src_start + row_bytes]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use crate::pdf::test_support::doc_from_text_pages;
    use crate::render::cache::RasterKey;
    use crate::viewport::{PageIndex, QuantizedScale};

    use super::{
        EncodeComplete, RasterComplete, RasterPool, RasterTask, RenderWorkerSink, UpsertQueue,
        WorkClass,
    };

    #[test]
    fn upsert_queue_orders_by_class_generation_and_deduplicates_higher_priority() {
        let mut q: UpsertQueue<&'static str, i32> = UpsertQueue::new();

        q.push_upsert("lead_old", WorkClass::DirectionalLead.rank(), 1, 10);
        q.push_upsert("guard", WorkClass::GuardReverse.rank(), 1, 20);
        q.push_upsert("lead_new", WorkClass::DirectionalLead.rank(), 2, 30);
        q.push_upsert("critical_first", WorkClass::CriticalCurrent.rank(), 1, 40);
        q.push_upsert("critical_second", WorkClass::CriticalCurrent.rank(), 1, 50);

        // Downgrading an existing key's priority is ignored; upgrading replaces it.
        q.push_upsert("critical_first", WorkClass::DirectionalLead.rank(), 99, 999);
        q.push_upsert("lead_old", WorkClass::CriticalCurrent.rank(), 2, 100);
        assert_eq!(q.len(), 5);

        assert_eq!(q.pop(), Some(("lead_old", 100)));
        assert_eq!(q.pop(), Some(("critical_first", 40)));
        assert_eq!(q.pop(), Some(("critical_second", 50)));
        assert_eq!(q.pop(), Some(("guard", 20)));
        assert_eq!(q.pop(), Some(("lead_new", 30)));
        assert_eq!(q.pop(), None);
    }

    struct PausedFirstTaskSink {
        tx: mpsc::Sender<RasterComplete>,
        pause_gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
    }

    impl RenderWorkerSink for PausedFirstTaskSink {
        fn on_raster_complete(&self, event: RasterComplete) {
            let _ = self.tx.send(event);
            let (lock, cv) = &*self.pause_gate;
            let mut state = lock.lock().expect("gate lock");
            if !state.0 {
                state.0 = true;
                cv.notify_all();
                while !state.1 {
                    state = cv.wait(state).expect("gate wait");
                }
            }
        }

        fn on_encode_complete(&self, _event: EncodeComplete) {}
    }

    fn make_task(
        doc: &Arc<crate::pdf::PdfDocument>,
        page: usize,
        class: WorkClass,
        generation: u64,
    ) -> RasterTask {
        RasterTask {
            doc: Arc::clone(doc),
            key: RasterKey {
                epoch: doc.epoch(),
                page: PageIndex::new(page),
                scale: QuantizedScale::from_f32(1.0),
            },
            class,
            generation,
            enqueued_at: Instant::now(),
        }
    }

    #[test]
    fn raster_pool_prunes_stale_prefetch_and_completes_valid_tasks() {
        let doc_current = doc_from_text_pages(&["One", "Two", "Three"]);
        let doc_stale = doc_from_text_pages(&["Stale"]);
        let (tx, rx) = mpsc::channel();
        let pause_gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let sink = Arc::new(PausedFirstTaskSink {
            tx,
            pause_gate: Arc::clone(&pause_gate),
        });
        let pool = RasterPool::spawn(1, sink);

        // First task occupies the worker and pauses inside on_raster_complete.
        pool.enqueue(make_task(&doc_current, 0, WorkClass::CriticalCurrent, 2));
        {
            let (lock, cv) = &*pause_gate;
            let mut state = lock.lock().expect("gate lock");
            while !state.0 {
                state = cv.wait(state).expect("gate wait first");
            }
        }

        // Queue tasks while the worker is paused so queue pruning sees them deterministically.
        let stale_key = make_task(&doc_stale, 0, WorkClass::CriticalCurrent, 10).key;
        let pruned_lead_key = make_task(&doc_current, 1, WorkClass::DirectionalLead, 1).key;
        pool.enqueue(make_task(&doc_stale, 0, WorkClass::CriticalCurrent, 10));
        pool.enqueue(make_task(&doc_current, 1, WorkClass::DirectionalLead, 1));
        pool.enqueue(make_task(&doc_current, 2, WorkClass::DirectionalLead, 2));
        assert_eq!(pool.queue_depth(), 3);

        let pruned = pool.prune_stale_prefetch(doc_current.epoch(), 2);
        assert_eq!(pruned.len(), 2);
        assert!(pruned.contains(&stale_key));
        assert!(pruned.contains(&pruned_lead_key));
        assert_eq!(pool.queue_depth(), 1);

        // Unblock the worker so the surviving task runs to completion.
        {
            let (lock, cv) = &*pause_gate;
            lock.lock().expect("gate lock").1 = true;
            cv.notify_all();
        }

        let first = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first completion");
        let second = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("surviving completion");
        assert!(first.result.is_ok());
        assert!(second.result.is_ok());
        assert_eq!(
            [first.key.page, second.key.page],
            [PageIndex::new(0), PageIndex::new(2)]
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn encode_pool_promotes_queued_background_task_to_current_queue() {
        use std::sync::mpsc;

        use ratatui::layout::Rect;
        use ratatui_image::picker::ProtocolType;

        use crate::pdf::RgbaFrame;
        use crate::render::scene::{CropRect, RenderQuality};
        use crate::terminal::{GraphicsContext, HorizontalAlign};

        use super::{EncodePool, EncodeTask, SlotEncodeKey};

        struct PausedEncodeSink {
            tx: mpsc::Sender<EncodeComplete>,
            gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
        }

        impl RenderWorkerSink for PausedEncodeSink {
            fn on_raster_complete(&self, _event: RasterComplete) {}

            fn on_encode_complete(&self, event: EncodeComplete) {
                let _ = self.tx.send(event);
                let (lock, cv) = &*self.gate;
                let mut state = lock.lock().expect("gate lock");
                if !state.0 {
                    state.0 = true;
                    cv.notify_all();
                    while !state.1 {
                        state = cv.wait(state).expect("gate wait");
                    }
                }
            }
        }

        let (tx, rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let pool = EncodePool::spawn(
            1,
            Arc::new(PausedEncodeSink {
                tx,
                gate: Arc::clone(&gate),
            }),
        );
        let picker = GraphicsContext::headless_for_protocol(ProtocolType::Halfblocks)
            .picker_for_quality(false);
        let frame = Arc::new(RgbaFrame {
            width: 4,
            height: 4,
            pixels: vec![255u8; 4 * 4 * 4],
        });
        let key_for = |page| SlotEncodeKey {
            epoch: crate::pdf::DocEpoch(1),
            page: PageIndex::new(page),
            scale: QuantizedScale::from_f32(1.0),
            quality: RenderQuality::Full,
            target_rect: Rect::new(0, 0, 10, 10),
            source_crop: CropRect::Full,
            highlight_stamp: None,
        };
        let task_for = |page, class| EncodeTask {
            key: key_for(page),
            frame: Arc::clone(&frame),
            page_pt: (100.0, 100.0),
            highlights: None,
            picker: picker.clone(),
            cell_px: (10, 20),
            align: HorizontalAlign::Center,
            allow_upscale: false,
            class,
            generation: 1,
            enqueued_at: Instant::now(),
        };

        // Block the bg worker on page 0 so page 1 stays queued in bg_q.
        pool.enqueue(task_for(0, WorkClass::DirectionalLead));
        {
            let (lock, cv) = &*gate;
            let mut state = lock.lock().expect("gate lock");
            while !state.0 {
                state = cv.wait(state).expect("wait bg worker pause");
            }
        }

        pool.enqueue(task_for(1, WorkClass::DirectionalLead));
        assert_eq!(pool.bg_q.0.lock().expect("bg lock").len(), 1);

        // Promoting page 1 to CriticalCurrent removes it from bg_q and runs it on current_q.
        pool.enqueue(task_for(1, WorkClass::CriticalCurrent));
        assert_eq!(pool.bg_q.0.lock().expect("bg lock").len(), 0);

        let promoted = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("initial bg complete");
        let second = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("promoted current complete");
        assert_eq!(
            [promoted.key.page, second.key.page],
            [PageIndex::new(0), PageIndex::new(1)]
        );

        {
            let (lock, cv) = &*gate;
            lock.lock().expect("gate lock").1 = true;
            cv.notify_all();
        }
        let _ = rx.recv_timeout(Duration::from_secs(2));
        assert!(rx.try_recv().is_err());
    }
}
