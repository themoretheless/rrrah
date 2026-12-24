//! Generic single-owner tiered RAM + optional disk-swap cache.
//!
//! Shared by `MosaicRamCache`, `RasterRamCache<K>`, and the application's
//! unified cross-pool `AssetCache` so admission, expiry spilling, visible-pin
//! protection, lease handoff, and pressure eviction live in one place.

use std::hash::Hash;

use rrrah_memory::{BufferError, CacheLease, CacheLimits, LeaseCache};
use rrrah_swap::SwapStore;

use crate::{ImageSwapCache, SwapPayload};

/// Byte/count/TTL-bounded LRU cache backed by an optional asynchronous swap tier.
#[derive(Debug)]
pub struct TieredCache<K, V> {
    pub(crate) entries: LeaseCache<K, V>,
    pub(crate) visible: Option<K>,
    pub(crate) swap: Option<ImageSwapCache<K, V>>,
}

impl<K: Clone + Eq + Hash + Send + 'static, V: Clone + SwapPayload> TieredCache<K, V> {
    pub fn new(limits: CacheLimits) -> Self {
        Self {
            entries: LeaseCache::new(limits),
            visible: None,
            swap: None,
        }
    }

    pub fn with_bytes(capacity_bytes: u64) -> Self {
        Self::new(CacheLimits::bytes(capacity_bytes))
    }

    pub fn capacity(&self) -> u64 {
        self.entries.capacity()
    }

    pub fn resident_weight(&self) -> u64 {
        self.entries.resident_weight()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn enable_swap(&mut self, swap: ImageSwapCache<K, V>) {
        self.swap = Some(swap);
    }

    pub fn swap(&self) -> Option<&ImageSwapCache<K, V>> {
        self.swap.as_ref()
    }

    pub fn region_store(&self) -> Option<SwapStore> {
        self.swap.as_ref().map(ImageSwapCache::region_store)
    }

    pub fn shutdown_swap(&self) {
        if let Some(swap) = &self.swap {
            swap.shutdown();
        }
    }

    /// Transfers expired, unleased and unpinned entries to the bounded swap queue.
    /// Returns removed membership count; queued writes may still be refused or pending.
    pub fn spill_expired(&mut self) -> usize {
        let victims = self.entries.drain_expired();
        let count = victims.len();
        if let Some(swap) = &self.swap {
            for (key, value) in victims {
                swap.enqueue(key, value);
            }
        }
        count
    }

    /// Updates limits atomically while retaining visible-frame protection.
    /// Returned victims retain their memory credit until their last owner drops.
    pub fn set_limits(&mut self, limits: CacheLimits) -> Option<Vec<(K, V)>> {
        self.entries.set_limits(limits)
    }

    /// Applies limits and offers victims to the bounded swap queue.
    /// Success means policy acceptance, not persistence; refused writes drop.
    pub fn set_limits_and_spill(&mut self, limits: CacheLimits) -> bool {
        let Some(victims) = self.set_limits(limits) else {
            return false;
        };
        if let Some(swap) = &self.swap {
            for (key, value) in victims {
                swap.enqueue(key, value);
            }
        }
        true
    }

    /// Count-only admission check without restoring or evicting entries.
    pub fn can_admit_key_by_count(&mut self, key: &K) -> bool {
        self.entries.can_admit_key_by_count(key)
    }

    /// Non-evicting count/byte preflight for a lower bound on the entry weight.
    pub fn can_admit_key_by_minimum_weight(&mut self, key: &K, minimum: u64) -> bool {
        self.entries.can_admit_key_by_minimum_weight(key, minimum)
    }

    /// RAM-only lookup without touching the swap tier.
    pub fn get_resident(&mut self, key: &K) -> Option<V> {
        self.spill_expired();
        self.entries.get_cloned(key)
    }

    /// Resident-only consumer lease; protects replacement and background eviction
    /// until the last lease drops, independently of the visible-frame pin.
    pub fn get_lease(&mut self, key: &K) -> Option<CacheLease<V>> {
        self.spill_expired();
        self.entries.get(key)
    }

    /// Look up an entry in RAM or swap, promoting it in recency.
    pub fn get(&mut self, key: &K) -> Option<V> {
        self.get_with_cancel(key, || false)
    }

    pub fn get_with_cancel(&mut self, key: &K, cancelled: impl FnMut() -> bool) -> Option<V> {
        self.try_get_mode(key, true, cancelled).ok().flatten()
    }

    /// Speculative restore preserves the visible pin and does not evict RAM
    /// entries to satisfy temporary allocation pressure.
    pub fn get_background_with_cancel(&mut self, key: &K, cancelled: impl FnMut() -> bool) -> Option<V> {
        self.try_get_mode(key, false, cancelled).ok().flatten()
    }

    /// Background lookup preserving allocation-admission failure separately from a miss.
    pub fn try_get_background_with_cancel(
        &mut self,
        key: &K,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Option<V>, BufferError> {
        self.try_get_mode(key, false, cancelled)
    }

    /// Retained speculative restore may reclaim unpinned neighbors after admission
    /// preflight, and returns its first lease without a second TTL-sensitive lookup.
    pub fn try_get_retained_with_cancel(
        &mut self,
        key: &K,
        default_minimum_weight: u64,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Option<CacheLease<V>>, BufferError> {
        if cancelled() {
            return Ok(None);
        }
        if let Some(lease) = self.get_lease(key) {
            return Ok((!cancelled()).then_some(lease));
        }
        let minimum = self
            .swap
            .as_ref()
            .and_then(|swap| swap.minimum_restore_weight(key))
            .unwrap_or(default_minimum_weight);
        if !self.can_admit_key_by_minimum_weight(key, minimum) {
            return Ok(None);
        }
        let mut fenced = false;
        loop {
            match self.try_get_background_with_cancel(key, &mut cancelled) {
                Ok(Some(_)) => return Ok(self.entries.get(key)),
                Err(error @ BufferError::Capacity { requested, limit, .. }) if requested <= limit => {
                    if cancelled() {
                        return Ok(None);
                    }
                    if self.release_lru_unpinned() {
                        continue;
                    }
                    if !fenced {
                        fenced = true;
                        if let Some(swap) = &self.swap {
                            if swap.wait_idle_with_cancel(&mut cancelled).unwrap_or(false) {
                                continue;
                            }
                        }
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
                Ok(None) => return Ok(None),
            }
        }
    }

    pub fn try_get_mode(
        &mut self,
        key: &K,
        visible: bool,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Option<V>, BufferError> {
        if cancelled() {
            return Ok(None);
        }
        self.spill_expired();
        if let Some(value) = self.entries.get_cloned(key) {
            return Ok((!cancelled()).then_some(value));
        }
        loop {
            let Some(swap) = self.swap.as_ref() else {
                return Ok(None);
            };
            match swap.try_get(key, &mut cancelled) {
                Ok(Some(value)) => {
                    if cancelled() {
                        return Ok(None);
                    }
                    if visible {
                        self.insert_visible(key.clone(), value.clone());
                    } else {
                        self.insert(key.clone(), value.clone());
                    }
                    return Ok(Some(value));
                }
                Err(error @ BufferError::Capacity { requested, limit, .. })
                    if visible && requested <= limit =>
                {
                    if cancelled() {
                        return Ok(None);
                    }
                    if !self.release_lru_unpinned() {
                        return Err(error);
                    }
                }
                Err(error) => return if cancelled() { Ok(None) } else { Err(error) },
                Ok(None) => return Ok(None),
            }
        }
    }

    /// Background admission preserves the current visible pin.
    pub fn insert(&mut self, key: K, value: V) -> bool {
        self.spill_expired();
        let weight = value.capacity_bytes();
        let is_visible = self.visible.as_ref() == Some(&key);
        let (admitted, evicted) = match self.entries.insert(key.clone(), value, weight) {
            Ok(victims) => (true, victims),
            Err(_) => (false, Vec::new()),
        };
        if let Some(swap) = &self.swap {
            for (victim_key, victim_value) in evicted {
                swap.enqueue(victim_key, victim_value);
            }
        }
        if admitted && is_visible {
            self.entries.pin(&key);
        }
        admitted
    }

    /// Foreground replacement may release the previous visible pin. Failed
    /// admission restores its pin and preserves the existing cache contents.
    pub fn insert_visible(&mut self, key: K, value: V) -> bool {
        let previous = self.visible.take();
        if let Some(old) = &previous {
            self.entries.unpin(old);
        }
        if self.insert(key.clone(), value) {
            self.entries.pin(&key);
            self.visible = Some(key);
            true
        } else {
            if let Some(old) = &previous {
                self.entries.pin(old);
            }
            self.visible = previous;
            false
        }
    }

    /// Pin `key` as the currently displayed entry and unpin the previous one.
    pub fn mark_visible(&mut self, key: &K) {
        if self.visible.as_ref() == Some(key) {
            self.entries.pin(key);
            return;
        }
        if let Some(previous) = self.visible.take() {
            self.entries.unpin(&previous);
        }
        self.visible = Some(key.clone());
        self.entries.pin(key);
    }

    /// Releases the active visible pin so the previously displayed entry can evict or expire.
    pub fn clear_visible(&mut self) {
        if let Some(previous) = self.visible.take() {
            self.entries.unpin(&previous);
            self.spill_expired();
        }
    }

    /// Drops one unpinned LRU entry for allocation admission pressure.
    /// Does not enqueue a spill, which would retain the very buffers being released.
    pub fn release_lru_unpinned(&mut self) -> bool {
        if let Some(swap) = &self.swap {
            swap.discard_pending_writes();
        }
        self.entries.take_lru().is_some()
    }

    pub fn visible_key(&self) -> Option<&K> {
        self.visible.as_ref()
    }

    /// Acquires a lease on the currently visible entry only when `matches` holds.
    pub fn visible_lease_matching(&mut self, matches: impl FnOnce(&V) -> bool) -> Option<CacheLease<V>> {
        let key = self.visible.clone()?;
        let lease = self.get_lease(&key)?;
        matches(&lease).then_some(lease)
    }

    /// Reconciles expired entries and exposes direct pin access when callers hold a key.
    pub fn pin(&mut self, key: &K) {
        self.entries.pin(key);
    }

    /// Unpins `key` directly without modifying `self.visible`.
    pub fn unpin(&mut self, key: &K) {
        self.entries.unpin(key);
    }

    /// Removes and returns the oldest unpinned, unleased entry (if any).
    pub fn take_lru(&mut self) -> Option<(K, V)> {
        self.entries.take_lru()
    }
}
