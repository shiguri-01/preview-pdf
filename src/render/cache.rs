use std::num::NonZeroU64;
use std::sync::Arc;

use ratatui::layout::Rect;

use crate::cache::{BudgetedLruCache, CacheLimits};
use crate::pdf::{DocEpoch, RgbaFrame};
use crate::terminal::graphics::EncodedSlot;
use crate::viewport::{PageIndex, QuantizedScale};

use super::scene::{CropRect, RenderQuality};

pub const L1_MAX_ENTRIES: usize = 128;
pub const L1_MEMORY_BUDGET_BYTES: usize = 512 * 1024 * 1024;
pub const L2_MAX_ENTRIES: usize = 96;
pub const L2_MEMORY_BUDGET_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RasterKey {
    pub epoch: DocEpoch,
    pub page: PageIndex,
    pub scale: QuantizedScale,
}

#[derive(Debug, Clone)]
pub enum RasterEntry {
    Ready(Arc<RgbaFrame>),
    Failed(Arc<str>),
}

pub struct L1RasterCache {
    inner: BudgetedLruCache<RasterKey, RasterEntry>,
}

impl Default for L1RasterCache {
    fn default() -> Self {
        Self {
            inner: BudgetedLruCache::new(CacheLimits::new(L1_MAX_ENTRIES, L1_MEMORY_BUDGET_BYTES)),
        }
    }
}

impl L1RasterCache {
    pub fn get(&mut self, key: &RasterKey) -> Option<&RasterEntry> {
        self.inner.get(key)
    }

    pub fn peek(&self, key: &RasterKey) -> Option<&RasterEntry> {
        self.inner.peek(key)
    }

    pub fn insert_ready(&mut self, key: RasterKey, frame: Arc<RgbaFrame>) -> bool {
        let cost = frame.byte_len().max(1);
        self.inner
            .insert(key, RasterEntry::Ready(frame), cost, true)
    }

    pub fn insert_failed(&mut self, key: RasterKey, message: impl Into<Arc<str>>) {
        let _ = self
            .inner
            .insert(key, RasterEntry::Failed(message.into()), 128, false);
    }

    pub fn remove_epoch(&mut self, epoch: DocEpoch) {
        self.inner.remove_where(|k, _| k.epoch == epoch);
    }

    pub fn hit_rate(&self) -> f64 {
        self.inner.hit_rate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotEncodeKey {
    pub epoch: DocEpoch,
    pub page: PageIndex,
    pub scale: QuantizedScale,
    pub quality: RenderQuality,
    pub target_rect: Rect,
    pub source_crop: CropRect,
    pub highlight_stamp: Option<NonZeroU64>,
}

pub enum L2Entry {
    Ready(EncodedSlot),
    Failed,
}

pub struct L2EncodeCache {
    inner: BudgetedLruCache<SlotEncodeKey, L2Entry>,
}

impl Default for L2EncodeCache {
    fn default() -> Self {
        Self {
            inner: BudgetedLruCache::new(CacheLimits::new(L2_MAX_ENTRIES, L2_MEMORY_BUDGET_BYTES)),
        }
    }
}

impl L2EncodeCache {
    pub fn get(&mut self, key: &SlotEncodeKey) -> Option<&L2Entry> {
        self.inner.get(key)
    }

    pub fn peek(&self, key: &SlotEncodeKey) -> Option<&L2Entry> {
        self.inner.peek(key)
    }

    pub fn insert_ready(
        &mut self,
        key: SlotEncodeKey,
        slot: EncodedSlot,
        protected: &[SlotEncodeKey],
    ) {
        let cost = slot.cost_bytes.max(1);
        self.insert_with_fallback(key, L2Entry::Ready(slot), cost, true, protected);
    }

    pub fn insert_failed(&mut self, key: SlotEncodeKey, protected: &[SlotEncodeKey]) {
        self.insert_with_fallback(key, L2Entry::Failed, 64, false, protected);
    }

    fn insert_with_fallback(
        &mut self,
        key: SlotEncodeKey,
        entry: L2Entry,
        cost: usize,
        allow_single_oversize: bool,
        protected: &[SlotEncodeKey],
    ) {
        let effective_protected =
            if self
                .inner
                .can_admit_protected(&key, cost, allow_single_oversize, protected)
            {
                protected
            } else {
                &[]
            };
        let _ = self.inner.insert_protected(
            key,
            entry,
            cost,
            allow_single_oversize,
            effective_protected,
        );
    }

    pub fn remove_epoch(&mut self, epoch: DocEpoch) {
        self.inner.remove_where(|k, _| k.epoch == epoch);
    }

    pub fn hit_rate(&self) -> f64 {
        self.inner.hit_rate()
    }
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, RgbaImage};
    use ratatui::layout::{Rect, Size};
    use ratatui_image::Resize;

    use crate::pdf::DocEpoch;
    use crate::render::scene::{CropRect, RenderQuality};
    use crate::terminal::{EncodedSlot, GraphicsContext};
    use crate::viewport::{PageIndex, QuantizedScale};

    use super::{L2_MEMORY_BUDGET_BYTES, L2EncodeCache, L2Entry, SlotEncodeKey};

    fn dummy_slot(cost_bytes: usize) -> EncodedSlot {
        let picker = GraphicsContext::headless_halfblocks().picker_for_quality(false);
        let protocol = picker
            .new_protocol(
                DynamicImage::ImageRgba8(RgbaImage::new(1, 1)),
                Size::new(10, 10),
                Resize::Fit(None),
            )
            .expect("dummy protocol should encode");
        EncodedSlot {
            protocol,
            fit_area: Rect::new(0, 0, 10, 10),
            cost_bytes,
        }
    }

    fn slot_key(page: usize) -> SlotEncodeKey {
        SlotEncodeKey {
            epoch: DocEpoch(1),
            page: PageIndex::new(page),
            scale: QuantizedScale::from_f32(1.0),
            quality: RenderQuality::Full,
            target_rect: Rect::new(0, 0, 10, 10),
            source_crop: CropRect::Full,
            highlight_stamp: None,
        }
    }

    #[test]
    fn insert_ready_falls_back_when_protected_slots_exhaust_budget() {
        let mut cache = L2EncodeCache::default();
        let half_plus = L2_MEMORY_BUDGET_BYTES / 2 + 1024;
        let p0 = slot_key(0);
        let p1 = slot_key(1);
        let next = slot_key(2);

        cache.insert_ready(p0, dummy_slot(half_plus), &[]);
        cache.insert_ready(p1, dummy_slot(half_plus / 2), &[p0]);
        cache.insert_ready(next, dummy_slot(half_plus), &[p0, p1]);

        assert!(matches!(cache.peek(&next), Some(L2Entry::Ready(_))));
    }
}
