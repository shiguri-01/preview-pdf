use ratatui_image::protocol::StatefulProtocol;

use crate::backend::RgbaFrame;
use crate::cache::{BudgetedLruCache, CacheLimits};
use crate::render::cache::RenderedPageKey;

use super::traits::{PanOffset, Viewport};

pub(crate) const L2_MAX_ENTRIES: usize = 96;
pub(crate) const L2_MEMORY_BUDGET_BYTES: usize = 64 * 1024 * 1024;

pub(crate) enum TerminalFrameState {
    PendingFrame(RgbaFrame),
    Encoding,
    Ready(Box<StatefulProtocol>),
    Failed,
}

pub(crate) struct TerminalFrameEntry {
    state: TerminalFrameState,
}

impl TerminalFrameEntry {
    #[cfg(test)]
    pub(crate) fn state(&self) -> &TerminalFrameState {
        &self.state
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TerminalFrameKey {
    pub(crate) rendered_page: RenderedPageKey,
    pub(crate) viewport: Viewport,
    pub(crate) pan: PanOffset,
    pub(crate) overlay_stamp: u64,
}

pub(crate) struct TerminalFrameCache {
    entries: BudgetedLruCache<TerminalFrameKey, TerminalFrameEntry>,
}

impl Default for TerminalFrameCache {
    fn default() -> Self {
        Self::new(L2_MAX_ENTRIES, L2_MEMORY_BUDGET_BYTES)
    }
}

impl TerminalFrameCache {
    pub(crate) fn new(max_entries: usize, memory_budget_bytes: usize) -> Self {
        Self {
            entries: BudgetedLruCache::new(CacheLimits::new(max_entries, memory_budget_bytes)),
        }
    }

    pub(crate) fn lookup_mut(&mut self, key: &TerminalFrameKey) -> Option<&mut TerminalFrameEntry> {
        self.entries.get_mut(key)
    }

    pub(crate) fn cached_mut(&mut self, key: &TerminalFrameKey) -> Option<&mut TerminalFrameEntry> {
        self.entries.peek_mut(key)
    }

    pub(crate) fn insert_protected(
        &mut self,
        key: TerminalFrameKey,
        frame: RgbaFrame,
        approx_bytes: usize,
        allow_single_oversize: bool,
        protected_keys: &[TerminalFrameKey],
    ) -> bool {
        let protected_keys = protected_keys
            .iter()
            .copied()
            .filter(|protected| *protected != key)
            .collect::<Vec<_>>();
        if !allow_single_oversize
            && self.entries.memory_bytes() > self.entries.memory_budget_bytes()
            && self.entries.peek(&key).is_none()
        {
            return false;
        }

        // Keep visible ready frames resident while swapping in an oversize current
        // entry. If the cache is configured for a single entry, honor that cap.
        let protected_keys = if self.entries.max_entries() > 1 {
            protected_keys.as_slice()
        } else {
            &[]
        };
        self.entries.insert_protected(
            key,
            TerminalFrameEntry {
                state: TerminalFrameState::PendingFrame(frame),
            },
            approx_bytes,
            allow_single_oversize,
            protected_keys,
        )
    }

    pub(crate) fn hit_rate(&self) -> f64 {
        self.entries.hit_rate()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn memory_bytes(&self) -> usize {
        self.entries.memory_bytes()
    }

    pub(crate) fn has_pending_work(&self) -> bool {
        self.entries
            .any(|entry| state_has_pending_work(&entry.state))
    }

    pub(crate) fn set_state(&mut self, key: &TerminalFrameKey, state: TerminalFrameState) -> bool {
        self.replace_state(key, state).is_some()
    }

    pub(crate) fn replace_state(
        &mut self,
        key: &TerminalFrameKey,
        state: TerminalFrameState,
    ) -> Option<TerminalFrameState> {
        let entry = self.entries.peek_mut(key)?;
        Some(std::mem::replace(&mut entry.state, state))
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn remove(&mut self, key: &TerminalFrameKey) -> bool {
        self.entries.remove(key)
    }
}

fn state_has_pending_work(state: &TerminalFrameState) -> bool {
    matches!(
        state,
        TerminalFrameState::PendingFrame(_) | TerminalFrameState::Encoding
    )
}

#[cfg(test)]
mod tests {
    use crate::backend::RgbaFrame;

    use super::*;

    fn frame() -> RgbaFrame {
        RgbaFrame {
            width: 4,
            height: 4,
            pixels: vec![200; 4 * 4 * 4].into(),
        }
    }

    fn key(page: usize) -> TerminalFrameKey {
        TerminalFrameKey {
            rendered_page: RenderedPageKey::new(1, page, 1.0),
            viewport: Viewport {
                x: 0,
                y: 0,
                width: 80,
                height: 24,
            },
            pan: PanOffset::default(),
            overlay_stamp: 0,
        }
    }

    #[test]
    fn has_pending_work_tracks_entry_lifecycle() {
        let mut cache = TerminalFrameCache::new(1, 64);
        let first = key(0);
        let second = key(1);

        assert!(cache.insert_protected(first, frame(), 16, false, &[]));
        assert!(cache.has_pending_work());

        assert!(cache.set_state(&first, TerminalFrameState::Failed));
        assert!(!cache.has_pending_work());

        assert!(cache.set_state(&first, TerminalFrameState::Encoding));
        assert!(cache.has_pending_work());

        assert!(cache.remove(&first));
        assert!(!cache.has_pending_work());

        assert!(cache.insert_protected(first, frame(), 16, false, &[]));
        assert!(cache.insert_protected(second, frame(), 16, false, &[]));
        assert!(cache.cached_mut(&first).is_none());
        assert!(cache.has_pending_work());

        cache.clear();
        assert!(!cache.has_pending_work());
    }

    #[test]
    fn oversize_insert_with_protected_keys_keeps_visible_entries() {
        let budget = 32;
        let mut cache = TerminalFrameCache::new(8, budget);
        let left_visible = key(0);
        let right_visible = key(1);
        let oversize = key(2);
        let _ = cache.insert_protected(left_visible, frame(), 16, false, &[]);
        let _ = cache.insert_protected(right_visible, frame(), 16, false, &[]);

        let inserted =
            cache.insert_protected(oversize, frame(), 64, true, &[left_visible, right_visible]);
        assert!(inserted);
        assert!(cache.cached_mut(&left_visible).is_some());
        assert!(cache.cached_mut(&right_visible).is_some());
        assert!(cache.cached_mut(&oversize).is_some());
        assert_eq!(cache.len(), 3);
        assert!(cache.memory_bytes() > budget);
    }

    #[test]
    fn oversize_insert_ignores_protected_keys_when_max_entries_is_one() {
        let mut cache = TerminalFrameCache::new(1, 32);
        let visible = key(0);
        let oversize = key(1);
        let _ = cache.insert_protected(visible, frame(), 16, false, &[]);

        let inserted = cache.insert_protected(oversize, frame(), 64, true, &[visible]);
        assert!(inserted);
        assert!(cache.cached_mut(&visible).is_none());
        assert!(cache.cached_mut(&oversize).is_some());
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn non_oversize_insert_does_not_evict_single_oversize_entry() {
        let mut cache = TerminalFrameCache::new(8, 32);
        let oversize = key(1);
        let prefetch = key(2);

        assert!(cache.insert_protected(oversize, frame(), 64, true, &[]));
        assert_eq!(cache.len(), 1);
        assert!(cache.cached_mut(&oversize).is_some());

        let inserted_prefetch = cache.insert_protected(prefetch, frame(), 16, false, &[]);
        assert!(!inserted_prefetch);
        assert_eq!(cache.len(), 1);
        assert!(cache.cached_mut(&oversize).is_some());
        assert!(cache.cached_mut(&prefetch).is_none());
    }
}
