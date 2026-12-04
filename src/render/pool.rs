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
use crate::terminal::{EncodedSlot, HorizontalAlign, encode_slot_protocol};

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
        self.priority == other.priority && self.key == other.key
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

    pub fn prune_stale_prefetch(&self, current_epoch: DocEpoch, current_generation: u64) -> usize {
        let (lock, _) = &*self.shared;
        let mut q = lock.lock().expect("raster queue lock");
        let before = q.len();
        q.entries.retain(|_, (_, task)| {
            task.doc.epoch() == current_epoch
                && (!matches!(task.class, WorkClass::DirectionalLead)
                    || task.generation >= current_generation)
        });
        before.saturating_sub(q.len())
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
    loop {
        let first_task = {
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
        };

        let active_doc = Arc::clone(&first_task.doc);
        let active_epoch = active_doc.epoch();
        let mut render_ctx = active_doc.render_context();
        let mut pending_task = Some(first_task);

        while let Some(task) = pending_task.take() {
            if task.doc.epoch() != active_epoch {
                // Re-insert or switch doc context cleanly on next outer iteration
                let (lock, cv) = &*shared;
                let mut q = lock.lock().expect("raster queue lock");
                q.push_upsert(task.key, task.class.rank(), task.generation, task);
                cv.notify_one();
                break;
            }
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

            let (lock, _) = &*shared;
            let mut q = lock.lock().expect("raster queue lock");
            if q.closed {
                return;
            }
            if let Some((_, next)) = q.pop() {
                pending_task = Some(next);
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
    pub picker: Picker,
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
    pub fn spawn(sink: Arc<dyn RenderWorkerSink>) -> Self {
        let current_q = Arc::new((Mutex::new(UpsertQueue::new()), Condvar::new()));
        let bg_q = Arc::new((Mutex::new(UpsertQueue::new()), Condvar::new()));

        let t_cur = thread::Builder::new()
            .name("pvf-encode-current".to_string())
            .spawn({
                let q = Arc::clone(&current_q);
                let s = Arc::clone(&sink);
                move || encode_worker_loop(q, s)
            })
            .expect("encode current thread should spawn");
        let t_bg = thread::Builder::new()
            .name("pvf-encode-bg".to_string())
            .spawn({
                let q = Arc::clone(&bg_q);
                let s = Arc::clone(&sink);
                move || encode_worker_loop(q, s)
            })
            .expect("encode bg thread should spawn");

        Self {
            current_q,
            bg_q,
            threads: vec![t_cur, t_bg],
        }
    }

    pub fn enqueue(&self, task: EncodeTask) {
        let target = match task.class {
            WorkClass::CriticalCurrent => &self.current_q,
            _ => &self.bg_q,
        };
        let (lock, cv) = &**target;
        let mut q = lock.lock().expect("encode queue lock");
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
    let decorated = match &task.highlights {
        Some(hl) => apply_highlight_overlay(&task.frame, hl, task.page_pt),
        None => (*task.frame).clone(),
    };
    let cropped = match task.key.source_crop {
        CropRect::Full => decorated,
        CropRect::Region {
            x,
            y,
            width,
            height,
        } => crop_frame_region(&decorated, x, y, width, height),
    };
    encode_slot_protocol(
        &task.picker,
        cropped,
        task.key.target_rect,
        task.cell_px,
        task.align,
        task.allow_upscale,
    )
}

fn apply_highlight_overlay(
    frame: &RgbaFrame,
    highlights: &PageHighlight,
    page_pt: (f32, f32),
) -> RgbaFrame {
    if highlights.spans.is_empty() || page_pt.0 <= 0.0 || page_pt.1 <= 0.0 {
        return frame.clone();
    }
    let mut pixels = frame.to_pixels_vec();
    for span in &highlights.spans {
        for rect in &span.rects {
            draw_highlight_rect(
                &mut pixels,
                frame.width,
                frame.height,
                *rect,
                page_pt,
                span.style.fill_rgba,
            );
        }
    }
    RgbaFrame {
        width: frame.width,
        height: frame.height,
        pixels: Arc::from(pixels),
    }
}

fn draw_highlight_rect(
    pixels: &mut [u8],
    frame_w: u32,
    frame_h: u32,
    rect: PdfRect,
    page_pt: (f32, f32),
    fill: [u8; 4],
) {
    let sx = frame_w as f32 / page_pt.0;
    let sy = frame_h as f32 / page_pt.1;
    let x0 = (rect.x0 * sx).floor().clamp(0.0, frame_w as f32) as usize;
    let y0 = (rect.y0 * sy).floor().clamp(0.0, frame_h as f32) as usize;
    let x1 = (rect.x1 * sx).ceil().clamp(0.0, frame_w as f32) as usize;
    let y1 = (rect.y1 * sy).ceil().clamp(0.0, frame_h as f32) as usize;
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let alpha = u16::from(fill[3]);
    let inv_alpha = 255 - alpha;
    let stride = frame_w as usize * 4;
    for y in y0..y1 {
        let row_start = y * stride;
        for x in x0..x1 {
            let idx = row_start + x * 4;
            pixels[idx] =
                ((u16::from(pixels[idx]) * inv_alpha + u16::from(fill[0]) * alpha) / 255) as u8;
            pixels[idx + 1] =
                ((u16::from(pixels[idx + 1]) * inv_alpha + u16::from(fill[1]) * alpha) / 255) as u8;
            pixels[idx + 2] =
                ((u16::from(pixels[idx + 2]) * inv_alpha + u16::from(fill[2]) * alpha) / 255) as u8;
            pixels[idx + 3] = 255;
        }
    }
}

fn crop_frame_region(
    frame: &RgbaFrame,
    origin_x: u32,
    origin_y: u32,
    width: u32,
    height: u32,
) -> RgbaFrame {
    let origin_x = origin_x.min(frame.width);
    let origin_y = origin_y.min(frame.height);
    let copy_w = width.min(frame.width.saturating_sub(origin_x));
    let copy_h = height.min(frame.height.saturating_sub(origin_y));
    let out_w = copy_w.max(1);
    let out_h = copy_h.max(1);
    if origin_x == 0 && origin_y == 0 && out_w == frame.width && out_h == frame.height {
        return frame.clone();
    }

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
    RgbaFrame {
        width: out_w,
        height: out_h,
        pixels: Arc::from(pixels),
    }
}
