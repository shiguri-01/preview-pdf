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
use crate::terminal::{EncodedSlot, HorizontalAlign, RgbaPixels, encode_slot_protocol};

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

fn wait_pop<K: Eq + Hash + Clone, T>(shared: &(Mutex<UpsertQueue<K, T>>, Condvar)) -> Option<T> {
    let (lock, cv) = shared;
    let mut q = lock.lock().expect("worker queue lock");
    loop {
        if q.closed {
            return None;
        }
        if let Some((_, task)) = q.pop() {
            return Some(task);
        }
        q = cv.wait(q).expect("worker queue condvar");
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
    let mut next_task = wait_pop(&shared);

    while let Some(first_task) = next_task.take() {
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

            let Some(next) = wait_pop(&shared) else {
                return;
            };
            if next.doc.epoch() == active_epoch {
                pending_task = Some(next);
            } else {
                next_task = Some(next);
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
    pub align: HorizontalAlign,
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
            push_encode_task(&self.current_q, task);
            return;
        }
        push_encode_task(&self.bg_q, task);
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

fn push_encode_task(
    queue: &(Mutex<UpsertQueue<SlotEncodeKey, EncodeTask>>, Condvar),
    task: EncodeTask,
) {
    let (lock, cv) = queue;
    let mut q = lock.lock().expect("encode queue lock");
    q.push_upsert(task.key, task.class.rank(), task.generation, task);
    cv.notify_one();
}

fn encode_worker_loop(
    shared: Arc<(Mutex<UpsertQueue<SlotEncodeKey, EncodeTask>>, Condvar)>,
    sink: Arc<dyn RenderWorkerSink>,
) {
    while let Some(task) = wait_pop(&shared) {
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
    let source = prepare_encode_pixels(task)?;
    encode_slot_protocol(
        &task.picker,
        source,
        task.key.target_rect,
        task.key.display_size,
        task.align,
    )
}

fn prepare_encode_pixels<'a>(task: &'a EncodeTask) -> AppResult<RgbaPixels<'a>> {
    let frame = &task.frame;
    let active_highlights = task
        .highlights
        .as_deref()
        .filter(|hl| !hl.spans.is_empty() && task.page_pt.0 > 0.0 && task.page_pt.1 > 0.0);
    let window = CropWindow::from_crop(frame, task.key.source_crop, task.key.display_size);

    if window.is_full_frame(frame) && active_highlights.is_none() {
        return Ok(RgbaPixels::borrowed(
            frame.width,
            frame.height,
            &frame.pixels,
        ));
    }

    if let Some(hl) = active_highlights
        && hl.spans.iter().any(|s| {
            matches!(
                s.style,
                crate::search::highlight::HighlightStyle::HintGlyph(_)
            )
        })
    {
        // Composite hints at display resolution so the page resampler never filters their edges.
        let (width, height) = task.key.display_size;
        let (origin_x, origin_y, pw, ph) = match task.key.source_crop {
            CropRect::Full => (0, 0, width, height),
            CropRect::Region {
                x,
                y,
                page_width,
                page_height,
            } => (x, y, page_width, page_height),
        };
        let source = if window.is_full_frame(frame) {
            RgbaPixels::borrowed(frame.width, frame.height, &frame.pixels)
        } else {
            RgbaPixels::owned(window.out_w, window.out_h, window.crop_pixels(frame))
        };
        let mut pixels = crate::terminal::graphics::resize_rgba_to(source, width, height)?;
        HighlightCanvas {
            pixels: &mut pixels,
            width,
            height,
            origin_x,
            origin_y,
            scale_x: pw as f32 / task.page_pt.0,
            scale_y: ph as f32 / task.page_pt.1,
        }
        .draw(hl);
        return Ok(RgbaPixels::owned(width, height, pixels));
    }
    let mut pixels = if window.is_full_frame(frame) {
        frame.pixels.clone()
    } else {
        window.crop_pixels(frame)
    };
    if let Some(hl) = active_highlights {
        HighlightCanvas::new(&mut pixels, &window, frame, task.page_pt).draw(hl);
    }
    Ok(RgbaPixels::owned(window.out_w, window.out_h, pixels))
}

struct CropWindow {
    origin_x: u32,
    origin_y: u32,
    copy_w: u32,
    copy_h: u32,
    out_w: u32,
    out_h: u32,
}

impl CropWindow {
    fn from_crop(frame: &RgbaFrame, crop: CropRect, display_size: (u32, u32)) -> Self {
        match crop {
            CropRect::Full => Self {
                origin_x: 0,
                origin_y: 0,
                copy_w: frame.width,
                copy_h: frame.height,
                out_w: frame.width,
                out_h: frame.height,
            },
            CropRect::Region {
                x,
                y,
                page_width,
                page_height,
            } => {
                let disp_w = page_width.max(1);
                let disp_h = page_height.max(1);
                let rast_w = frame.width.max(1);
                let rast_h = frame.height.max(1);
                let scale_coord = |coord: u32, src_extent: u32, dst_extent: u32| -> u32 {
                    let num = u64::from(coord)
                        .saturating_mul(u64::from(dst_extent))
                        .saturating_add(u64::from(src_extent) / 2);
                    (num / u64::from(src_extent)).min(u64::from(dst_extent)) as u32
                };
                let origin_x = scale_coord(x, disp_w, rast_w).min(rast_w.saturating_sub(1));
                let origin_y = scale_coord(y, disp_h, rast_h).min(rast_h.saturating_sub(1));
                let x1 = scale_coord(x.saturating_add(display_size.0).min(disp_w), disp_w, rast_w)
                    .max(origin_x.saturating_add(1))
                    .min(rast_w);
                let y1 = scale_coord(y.saturating_add(display_size.1).min(disp_h), disp_h, rast_h)
                    .max(origin_y.saturating_add(1))
                    .min(rast_h);
                let copy_w = x1
                    .saturating_sub(origin_x)
                    .min(frame.width.saturating_sub(origin_x));
                let copy_h = y1
                    .saturating_sub(origin_y)
                    .min(frame.height.saturating_sub(origin_y));
                Self {
                    origin_x,
                    origin_y,
                    copy_w,
                    copy_h,
                    out_w: copy_w.max(1),
                    out_h: copy_h.max(1),
                }
            }
        }
    }

    fn is_full_frame(&self, frame: &RgbaFrame) -> bool {
        self.origin_x == 0
            && self.origin_y == 0
            && self.out_w == frame.width
            && self.out_h == frame.height
    }

    fn crop_pixels(&self, frame: &RgbaFrame) -> Vec<u8> {
        let mut pixels = vec![255u8; self.out_w as usize * self.out_h as usize * 4];
        if self.copy_w > 0 && self.copy_h > 0 {
            let src_stride = frame.width as usize * 4;
            let dst_stride = self.out_w as usize * 4;
            let row_bytes = self.copy_w as usize * 4;
            for row in 0..self.copy_h as usize {
                let src_start =
                    (self.origin_y as usize + row) * src_stride + self.origin_x as usize * 4;
                let dst_start = row * dst_stride;
                pixels[dst_start..dst_start + row_bytes]
                    .copy_from_slice(&frame.pixels[src_start..src_start + row_bytes]);
            }
        }
        pixels
    }
}

struct HighlightCanvas<'a> {
    pixels: &'a mut [u8],
    width: u32,
    height: u32,
    origin_x: u32,
    origin_y: u32,
    scale_x: f32,
    scale_y: f32,
}

impl<'a> HighlightCanvas<'a> {
    fn new(
        pixels: &'a mut [u8],
        window: &CropWindow,
        frame: &RgbaFrame,
        page_pt: (f32, f32),
    ) -> Self {
        Self {
            pixels,
            width: window.out_w,
            height: window.out_h,
            origin_x: window.origin_x,
            origin_y: window.origin_y,
            scale_x: frame.width as f32 / page_pt.0,
            scale_y: frame.height as f32 / page_pt.1,
        }
    }

    fn draw(&mut self, highlights: &PageHighlight) {
        for span in &highlights.spans {
            for rect in &span.rects {
                self.draw_rect(*rect, span.style);
            }
        }
    }

    fn draw_rect(&mut self, rect: PdfRect, style: crate::search::highlight::HighlightStyle) {
        use crate::search::highlight::HighlightStyle;
        let x0 = ((rect.x0 * self.scale_x).floor() - self.origin_x as f32)
            .clamp(0.0, self.width as f32) as usize;
        let y0 = ((rect.y0 * self.scale_y).floor() - self.origin_y as f32)
            .clamp(0.0, self.height as f32) as usize;
        let x1 = ((rect.x1 * self.scale_x).ceil() - self.origin_x as f32)
            .clamp(0.0, self.width as f32) as usize;
        let y1 = ((rect.y1 * self.scale_y).ceil() - self.origin_y as f32)
            .clamp(0.0, self.height as f32) as usize;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let fill = match style {
            HighlightStyle::Fill(fill) => fill,
            HighlightStyle::HintGlyph(letter) => {
                let left = (rect.x0 * self.scale_x).round() as i64 - i64::from(self.origin_x);
                let top = (rect.y0 * self.scale_y).round() as i64 - i64::from(self.origin_y);
                for (i, &alpha) in crate::hints::glyph(letter).iter().enumerate() {
                    let x = left + (i % 16) as i64;
                    let y = top + (i / 16) as i64;
                    if !(0..i64::from(self.width)).contains(&x)
                        || !(0..i64::from(self.height)).contains(&y)
                    {
                        continue;
                    }
                    let offset = (y as usize * self.width as usize + x as usize) * 4;
                    let a = u16::from(alpha);
                    for (channel, ink) in self.pixels[offset..offset + 3]
                        .iter_mut()
                        .zip([22u16, 22, 26])
                    {
                        *channel = ((u16::from(*channel) * (255 - a) + ink * a) / 255) as u8;
                    }
                }
                return;
            }
        };
        let alpha = u16::from(fill[3]);
        let inv_alpha = 255 - alpha;
        let pre_r = u16::from(fill[0]) * alpha;
        let pre_g = u16::from(fill[1]) * alpha;
        let pre_b = u16::from(fill[2]) * alpha;
        let stride = self.width as usize * 4;
        let row_bytes = (x1 - x0) * 4;
        for y in y0..y1 {
            let row_start = y * stride + x0 * 4;
            for px in self.pixels[row_start..row_start + row_bytes]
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

        use crate::pdf::RgbaFrame;
        use crate::render::scene::CropRect;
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
        let picker = GraphicsContext::headless_halfblocks().picker();
        let frame = Arc::new(RgbaFrame {
            width: 4,
            height: 4,
            pixels: vec![255u8; 4 * 4 * 4],
        });
        let key_for = |page| SlotEncodeKey {
            epoch: crate::pdf::DocEpoch(1),
            page: PageIndex::new(page),
            scale: QuantizedScale::from_f32(1.0),
            target_rect: Rect::new(0, 0, 10, 10),
            display_size: (100, 200),
            source_crop: CropRect::Full,
            highlight_stamp: None,
        };
        let task_for = |page, class| EncodeTask {
            key: key_for(page),
            frame: Arc::clone(&frame),
            page_pt: (100.0, 100.0),
            highlights: None,
            picker: picker.clone(),
            align: HorizontalAlign::Center,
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

    #[test]
    fn prepare_encode_pixels_maps_display_crop_and_aligns_highlights_across_scales() {
        use std::num::NonZeroU64;

        use ratatui::layout::Rect;

        use crate::pdf::{PdfRect, RgbaFrame};
        use crate::render::scene::CropRect;
        use crate::search::PageHighlight;
        use crate::search::highlight::{HighlightSpan, HighlightStyle};
        use crate::terminal::{GraphicsContext, HorizontalAlign};

        use super::{EncodeTask, SlotEncodeKey, prepare_encode_pixels};

        let picker = GraphicsContext::headless_halfblocks().picker();
        // Raster frame is 100x200 for a 100x200 pt page (scale_x = 1.0, scale_y = 1.0).
        // Fill white, except mark a distinct blue pixel at raster (60, 120).
        let (rw, rh) = (100u32, 200u32);
        let mut pixels = vec![255u8; (rw * rh * 4) as usize];
        let mark_idx = ((120 * rw + 60) * 4) as usize;
        pixels[mark_idx..mark_idx + 4].copy_from_slice(&[0, 0, 255, 255]);
        let frame = Arc::new(RgbaFrame {
            width: rw,
            height: rh,
            pixels,
        });

        let highlight = Arc::new(PageHighlight {
            page: PageIndex::new(0),
            stamp: NonZeroU64::new(1).expect("non-zero stamp"),
            spans: vec![HighlightSpan {
                rects: vec![PdfRect {
                    x0: 70.0,
                    y0: 140.0,
                    x1: 80.0,
                    y1: 150.0,
                }],
                style: HighlightStyle::Fill([255, 0, 0, 255]),
            }],
        });

        // Display larger than raster (200x400 display for 100x200 raster), cropping the
        // bottom-right display quadrant (100..200, 200..400) -> raster (50..100, 100..200).
        let upscaled_task = EncodeTask {
            key: SlotEncodeKey {
                epoch: crate::pdf::DocEpoch(1),
                page: PageIndex::new(0),
                scale: QuantizedScale::from_f32(1.0),
                target_rect: Rect::new(0, 0, 20, 20),
                display_size: (100, 200),
                source_crop: CropRect::Region {
                    x: 100,
                    y: 200,
                    page_width: 200,
                    page_height: 400,
                },
                highlight_stamp: Some(highlight.stamp),
            },
            frame: Arc::clone(&frame),
            page_pt: (100.0, 200.0),
            highlights: Some(Arc::clone(&highlight)),
            picker: Arc::clone(&picker),
            align: HorizontalAlign::Center,
            class: WorkClass::CriticalCurrent,
            generation: 1,
            enqueued_at: Instant::now(),
        };
        let out = prepare_encode_pixels(&upscaled_task).expect("prepare display pixels");
        assert_eq!((out.width, out.height), (50, 100));
        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * out.width + x) * 4) as usize;
            [
                out.pixels[i],
                out.pixels[i + 1],
                out.pixels[i + 2],
                out.pixels[i + 3],
            ]
        };
        assert_eq!(px(10, 20), [0, 0, 255, 255]);
        assert_eq!(px(25, 45), [255, 0, 0, 255]);
        assert_eq!(px(19, 45), [255, 255, 255, 255]);

        // Display smaller than raster (50x100 display for 100x200 raster), cropping the
        // bottom-right display quadrant (25..50, 50..100) -> raster (50..100, 100..200).
        let downscaled_task = EncodeTask {
            key: SlotEncodeKey {
                display_size: (25, 50),
                source_crop: CropRect::Region {
                    x: 25,
                    y: 50,
                    page_width: 50,
                    page_height: 100,
                },
                ..upscaled_task.key
            },
            ..upscaled_task
        };
        let out_down = prepare_encode_pixels(&downscaled_task).expect("prepare display pixels");
        assert_eq!((out_down.width, out_down.height), (50, 100));
        let px_down = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * out_down.width + x) * 4) as usize;
            [
                out_down.pixels[i],
                out_down.pixels[i + 1],
                out_down.pixels[i + 2],
                out_down.pixels[i + 3],
            ]
        };
        assert_eq!(px_down(10, 20), [0, 0, 255, 255]);
        assert_eq!(px_down(25, 45), [255, 0, 0, 255]);

        // The same 16x20 display glyph must be identical at different PDF raster scales.
        let render_hint = |scale: u32| {
            let mut task = EncodeTask {
                frame: Arc::new(RgbaFrame {
                    width: 50 * scale,
                    height: 100 * scale,
                    pixels: vec![255; (50 * 100 * 4 * scale * scale) as usize],
                }),
                picker: Arc::clone(&picker),
                highlights: PageHighlight::from_spans(
                    PageIndex::new(0),
                    vec![HighlightSpan {
                        rects: vec![PdfRect {
                            x0: 58.5,
                            y0: 120.5,
                            x1: 90.5,
                            y1: 160.5,
                        }],
                        style: HighlightStyle::HintGlyph(b'W'),
                    }],
                )
                .map(Arc::new),
                ..downscaled_task
            };
            task.key.highlight_stamp = task.highlights.as_ref().map(|h| h.stamp);
            let pixels = prepare_encode_pixels(&task).expect("prepare display pixels");
            crate::terminal::graphics::resize_rgba_to(pixels, 25, 50).expect("display pixels")
        };
        let native = render_hint(1);
        let enlarged = render_hint(2);
        assert!(native.iter().any(|&v| v < 40));
        assert_eq!(
            native
                .iter()
                .zip(enlarged)
                .filter(|(a, b)| **a != *b)
                .count(),
            0
        );
    }
}
