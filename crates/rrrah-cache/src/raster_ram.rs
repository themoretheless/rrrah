//! Format-independent cache of decoded/prepared rasters.
//! Callers must include source identity, subimage and display transforms in K.
use crate::TieredCache;
use rrrah_core::DecodedRaster;
use rrrah_memory::{CacheLease, CacheLimits};
use std::hash::Hash;

#[derive(Debug)]
pub struct RasterRamCache<K> {
    inner: TieredCache<K, DecodedRaster>,
}

impl<K: Clone + Eq + Hash + Send + 'static> RasterRamCache<K> {
    pub fn new(limits: CacheLimits) -> Self {
        Self {
            inner: TieredCache::new(limits),
        }
    }

    /// Transfers expired, unleased and unpinned entries to the bounded swap queue.
    /// Returns removed membership count; queued writes may still be refused or pending.
    pub fn spill_expired(&mut self) -> usize {
        self.inner.spill_expired()
    }

    pub fn get(&mut self, key: &K) -> Option<DecodedRaster> {
        self.inner.get(key)
    }

    /// Resident-only lease; protects the complete raster, including its ICC profile.
    pub fn get_lease(&mut self, key: &K) -> Option<CacheLease<DecodedRaster>> {
        self.inner.get_lease(key)
    }

    /// Acquires the visible resident only when it shares the supplied frame's
    /// pixel allocation. Failed foreground admission must not lease the old frame.
    pub fn get_visible_lease_for(&mut self, raster: &DecodedRaster) -> Option<CacheLease<DecodedRaster>> {
        self.inner.visible_lease_matching(|lease| {
            let shared = match (lease.pixels(), raster.pixels()) {
                (rrrah_core::RasterPixels::Rgba8(a), rrrah_core::RasterPixels::Rgba8(b)) => a.ptr_eq(b),
                (rrrah_core::RasterPixels::Rgba16(a), rrrah_core::RasterPixels::Rgba16(b)) => a.ptr_eq(b),
                (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) => {
                    a.ptr_eq(b)
                }
                _ => false,
            };
            shared
                && lease.width() == raster.width()
                && lease.height() == raster.height()
                && lease.pixel_aspect() == raster.pixel_aspect()
                && lease.color_space() == raster.color_space()
                && lease.alpha_association() == raster.alpha_association()
        })
    }

    /// Updates limits atomically while retaining visible-frame protection.
    /// Returned victims retain their memory credit until their last owner drops.
    pub fn set_limits(&mut self, limits: CacheLimits) -> Option<Vec<(K, DecodedRaster)>> {
        self.inner.set_limits(limits)
    }

    /// Applies limits and offers victims to the bounded swap queue.
    /// Success means policy acceptance, not persistence; refused writes drop.
    pub fn set_limits_and_spill(&mut self, limits: CacheLimits) -> bool {
        self.inner.set_limits_and_spill(limits)
    }

    pub fn enable_swap(&mut self, swap: crate::RasterSwapCache<K>) {
        self.inner.enable_swap(swap);
    }

    pub fn swap(&self) -> Option<&crate::RasterSwapCache<K>> {
        self.inner.swap()
    }

    /// Loader-thread lookup; memory pressure releases only unpinned RAM entries.
    /// Pressure victims are not queued for spill, so they can release memory.
    pub fn get_with_cancel(&mut self, key: &K, cancelled: impl FnMut() -> bool) -> Option<DecodedRaster> {
        self.inner.get_with_cancel(key, cancelled)
    }

    /// Speculative restores do not transfer the visible pin to a neighbour.
    pub fn get_background_with_cancel(
        &mut self,
        key: &K,
        cancelled: impl FnMut() -> bool,
    ) -> Option<DecodedRaster> {
        self.inner.get_background_with_cancel(key, cancelled)
    }

    /// Background lookup preserving memory-admission errors for speculative callers.
    /// Ready RAM hits still precede swap admission; cancellation returns no frame.
    pub fn try_get_background_with_cancel(
        &mut self,
        key: &K,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Option<DecodedRaster>, rrrah_memory::BufferError> {
        self.inner.try_get_background_with_cancel(key, cancelled)
    }

    /// Releases one unpinned LRU frame; external owners may retain its memory.
    pub fn release_lru_unpinned(&mut self) -> bool {
        self.inner.release_lru_unpinned()
    }

    /// Count-only preflight for a cache miss; does not reserve bytes or evict frames.
    pub fn can_admit_key_by_count(&mut self, key: &K) -> bool {
        self.inner.can_admit_key_by_count(key)
    }

    /// Non-evicting count/byte preflight for a lower bound on the raster weight.
    pub fn can_admit_key_by_minimum_weight(&mut self, key: &K, minimum: u64) -> bool {
        self.inner.can_admit_key_by_minimum_weight(key, minimum)
    }

    pub fn resident_bytes(&self) -> u64 {
        self.inner.resident_weight()
    }

    pub fn len(&self) -> usize {
        self.inner.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Background admission preserves the current visible frame.
    pub fn insert(&mut self, key: K, raster: DecodedRaster) -> bool {
        self.inner.insert(key, raster)
    }

    pub fn mark_visible(&mut self, key: K) {
        self.inner.mark_visible(&key);
    }

    /// Releases the active visible pin when transitioning to a RAW or Model view.
    pub fn clear_visible(&mut self) {
        self.inner.clear_visible();
    }

    /// Allows transition at count one; failed admission restores the old pin.
    pub fn insert_visible(&mut self, key: K, raster: DecodedRaster) -> bool {
        self.inner.insert_visible(key, raster)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rrrah_core::{RasterColorSpace, RasterPixels};
    use std::sync::Arc;
    fn raster() -> DecodedRaster {
        DecodedRaster::new(
            1,
            1,
            RasterPixels::Rgba32Float(Arc::new(vec![-0., 0.125, 128., 1.]).into()),
            RasterColorSpace::LinearSrgb,
        )
        .unwrap()
    }

    // RR-0023 control: the pre-change production operation, not an alternative cache.
    fn baseline_insert<K: Clone + Eq + Hash + Send + 'static>(
        cache: &mut RasterRamCache<K>,
        key: K,
        raster: DecodedRaster,
    ) -> bool {
        cache.spill_expired();
        let weight = raster.capacity_bytes();
        let visible = cache.inner.visible.as_ref() == Some(&key);
        let (admitted, evicted) = match cache.inner.entries.insert(key.clone(), raster, weight) {
            Ok(victims) => (true, victims),
            Err(_) => (false, Vec::new()),
        };
        if let Some(swap) = &cache.inner.swap {
            for (key, frame) in evicted {
                swap.enqueue(key, frame);
            }
        }
        if !admitted {
            return false;
        }
        if visible {
            cache.inner.entries.pin(&key);
        }
        true
    }
    // RR-0023 rejected performance hypothesis: retained only for reproducible experiments.
    fn experimental_insert<K: Clone + Eq + Hash + Send + 'static>(
        cache: &mut RasterRamCache<K>,
        key: K,
        raster: DecodedRaster,
    ) -> bool {
        cache.spill_expired();
        let weight = raster.capacity_bytes();
        let visible = cache.inner.visible.as_ref() == Some(&key);
        let (admitted, evicted) = match cache.inner.entries.insert(key, raster, weight) {
            Ok(victims) => (true, victims),
            Err(_) => (false, Vec::new()),
        };
        if let Some(swap) = &cache.inner.swap {
            for (key, frame) in evicted {
                swap.enqueue(key, frame);
            }
        }
        if !admitted {
            return false;
        }
        if visible && let Some(key) = cache.inner.visible.as_ref() {
            cache.inner.entries.pin(key);
        }
        true
    }
    #[test]
    fn experimental_move_key_keeps_visible_pin_and_last_owner_credit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Debug)]
        struct Key(u64, Arc<AtomicUsize>);
        impl Clone for Key {
            fn clone(&self) -> Self {
                self.1.fetch_add(1, Ordering::Relaxed);
                Self(self.0, Arc::clone(&self.1))
            }
        }
        impl PartialEq for Key {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }
        impl Eq for Key {}
        impl Hash for Key {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.0.hash(state);
            }
        }
        for visible in [false, true] {
            let budget = rrrah_core::MemoryBudget::new(16);
            let frame = raster().try_manage_pixels(&budget).unwrap();
            let old_clones = Arc::new(AtomicUsize::new(0));
            let new_clones = Arc::new(AtomicUsize::new(0));
            let mut baseline = RasterRamCache::new(CacheLimits::bytes(32));
            let mut candidate = RasterRamCache::new(CacheLimits::bytes(32));
            if visible {
                baseline.mark_visible(Key(1, old_clones.clone()));
                candidate.mark_visible(Key(1, new_clones.clone()));
            }
            assert!(baseline_insert(
                &mut baseline,
                Key(1, old_clones.clone()),
                frame.clone()
            ));
            assert!(experimental_insert(
                &mut candidate,
                Key(1, new_clones.clone()),
                frame.clone()
            ));
            assert_eq!(
                old_clones.load(Ordering::Relaxed),
                new_clones.load(Ordering::Relaxed) + 1
            );
            for id in [2, 3] {
                assert!(baseline_insert(
                    &mut baseline,
                    Key(id, old_clones.clone()),
                    frame.clone()
                ));
                assert!(experimental_insert(
                    &mut candidate,
                    Key(id, new_clones.clone()),
                    frame.clone()
                ));
            }
            assert_eq!(baseline.get(&Key(1, old_clones)).is_some(), visible);
            assert_eq!(candidate.get(&Key(1, new_clones)).is_some(), visible);
            assert_eq!(baseline.resident_bytes(), candidate.resident_bytes());
            drop(baseline);
            drop(candidate);
            assert_eq!(budget.used(), 16);
            drop(frame);
            assert_eq!(budget.used(), 0);
        }
    }
    #[test]
    #[ignore = "manual paired actual RasterRamCache operation probe for RR-0023"]
    fn path_key_insert_ab_probe() {
        use std::{hint::black_box, path::PathBuf, time::Instant};
        const COUNT: usize = 20_000;
        fn batch(candidate: bool) -> u128 {
            let budget = rrrah_core::MemoryBudget::new(16);
            let frame = raster().try_manage_pixels(&budget).unwrap();
            let keys: Vec<PathBuf> = (0..COUNT)
                .map(|i| PathBuf::from(format!("/{:02}/{}", i % 32, "a".repeat(512))))
                .collect();
            let mut cache = RasterRamCache::new(CacheLimits::bytes(128));
            let now = Instant::now();
            for key in keys {
                let admitted = if candidate {
                    experimental_insert(black_box(&mut cache), black_box(key), black_box(frame.clone()))
                } else {
                    baseline_insert(black_box(&mut cache), black_box(key), black_box(frame.clone()))
                };
                assert!(admitted);
            }
            let ns = now.elapsed().as_nanos();
            let last = PathBuf::from(format!("/{:02}/{}", (COUNT - 1) % 32, "a".repeat(512)));
            let restored = cache.get(&last).unwrap();
            assert_eq!(cache.len(), 8);
            assert_eq!(cache.resident_bytes(), 128);
            let (RasterPixels::Rgba32Float(actual), RasterPixels::Rgba32Float(expected)) =
                (restored.pixels(), frame.pixels())
            else {
                panic!("float raster expected")
            };
            assert!(actual.ptr_eq(expected));
            drop(restored);
            drop(cache);
            assert_eq!(budget.used(), 16); // Last external owner retains the shared allocation.
            drop(frame);
            assert_eq!(budget.used(), 0);
            ns
        }
        for _ in 0..3 {
            batch(false);
            batch(true);
        }
        for pair in 0..10 {
            let (baseline_ns, candidate_ns) = if pair % 2 == 0 {
                (batch(false), batch(true))
            } else {
                let candidate = batch(true);
                (batch(false), candidate)
            };
            eprintln!(
                "RR0023_AB {{\"pair\":{pair},\"baseline_ns\":{baseline_ns},\"candidate_ns\":{candidate_ns},\"puts\":{COUNT}}}"
            );
        }
    }
    #[test]
    fn typed_background_restore_distinguishes_miss_pressure_cancel_and_retry() {
        let root = rrrah_core::MemoryBudget::new(128);
        let directory = tempfile::tempdir().unwrap();
        let swap = crate::RasterSwapCache::new_with_budgets(
            directory.path(),
            crate::ImageSwapConfig {
                limits: CacheLimits::bytes(4096),
                queue_bytes: 16,
                queue_count: 1,
                restore_bytes: 128,
            },
            rrrah_core::MemoryBudget::new(16),
            root.clone(),
        )
        .unwrap();
        swap.enqueue(1u8, raster().try_manage_pixels(&root).unwrap());
        swap.wait_idle().unwrap();
        assert_eq!(root.used(), 0);
        let mut cache = RasterRamCache::new(CacheLimits::bytes(16));
        cache.enable_swap(swap);
        assert!(
            cache
                .try_get_background_with_cancel(&2, || false)
                .unwrap()
                .is_none()
        );
        let pressure = root.try_reserve(128).unwrap();
        assert!(matches!(
            cache.try_get_background_with_cancel(&1, || false),
            Err(rrrah_memory::BufferError::Capacity { .. })
        ));
        assert!(cache.get_background_with_cancel(&1, || false).is_none()); // Existing Option contract.
        drop(pressure);
        assert!(
            cache
                .try_get_background_with_cancel(&1, || root.used() > 0)
                .unwrap()
                .is_none()
        );
        assert_eq!(root.used(), 0);
        let frame = cache
            .try_get_background_with_cancel(&1, || false)
            .unwrap()
            .unwrap();
        let RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert_eq!(
            values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            [-0.0f32, 0.125, 128., 1.].map(f32::to_bits)
        );
        let reads = cache.swap().unwrap().stats().reads;
        let pressure = root.try_reserve(root.available_bytes()).unwrap();
        let hit = cache
            .try_get_background_with_cancel(&1, || false)
            .unwrap()
            .unwrap();
        assert_eq!(cache.swap().unwrap().stats().reads, reads);
        drop(hit);
        drop(pressure);
        assert_eq!(cache.swap().unwrap().stats().errors, 0);
        drop(frame);
        drop(cache);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn cancellation_after_ram_hit_does_not_return_a_stale_owner() {
        let root = rrrah_core::MemoryBudget::new(64);
        let mut cache = RasterRamCache::new(CacheLimits::bytes(64));
        assert!(cache.insert_visible(2u64, raster().try_manage_pixels(&root).unwrap()));
        let mut polls = 0;
        assert!(
            cache
                .get_with_cancel(&2, || {
                    polls += 1;
                    polls == 2
                })
                .is_none()
        );
        assert_eq!(polls, 2);
        assert_eq!(cache.inner.visible, Some(2));
        assert_eq!(cache.len(), 1);
        assert_eq!(root.used(), 16);
        drop(cache);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn cancellation_after_swap_read_preserves_visible_pin_and_retry() {
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_core::MemoryBudget::new(128);
        let mut cache = RasterRamCache::new(CacheLimits::bytes(64));
        cache.enable_swap(
            crate::RasterSwapCache::new_with_budgets(
                parent.path(),
                crate::ImageSwapConfig {
                    limits: CacheLimits::bytes(4096),
                    queue_bytes: 64,
                    queue_count: 2,
                    restore_bytes: 64,
                },
                rrrah_core::MemoryBudget::new(64),
                root.clone(),
            )
            .unwrap(),
        );
        assert!(cache.insert_visible(2u64, raster().try_manage_pixels(&root).unwrap()));
        cache
            .swap()
            .unwrap()
            .enqueue(1, raster().try_manage_pixels(&root).unwrap());
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(root.used(), 16);
        let mut stream_polls = 0;
        drop(
            cache
                .swap()
                .unwrap()
                .try_get(&1, || {
                    stream_polls += 1;
                    false
                })
                .unwrap()
                .unwrap(),
        );
        assert_eq!(root.used(), 16);
        // RAM lookup adds an entry check and a final publication check to the
        // unchanged swap-read checkpoints. Cancel at that final boundary.
        let target = stream_polls + 2;
        let mut polls = 0;
        assert!(
            cache
                .get_with_cancel(&1, || {
                    polls += 1;
                    polls == target
                })
                .is_none()
        );
        assert_eq!(polls, target);
        assert_eq!(cache.inner.visible, Some(2));
        assert_eq!(cache.len(), 1);
        assert_eq!(root.used(), 16);
        assert_eq!(cache.swap().unwrap().stats().errors, 0);
        let restored = cache.get_with_cancel(&1, || false).unwrap();
        assert_eq!(cache.inner.visible, Some(1));
        let RasterPixels::Rgba32Float(values) = restored.pixels() else {
            panic!()
        };
        assert_eq!(
            values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            [-0.0f32, 0.125, 128.0, 1.0].map(f32::to_bits)
        );
        drop(restored);
        drop(cache);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn expired_hdr_raster_spills_before_new_admission() {
        let parent = tempfile::tempdir().unwrap();
        let mut cache = RasterRamCache::new(CacheLimits {
            max_bytes: 64,
            max_entries: Some(2),
            ttl: Some(std::time::Duration::ZERO),
        });
        cache.enable_swap(
            crate::RasterSwapCache::new_with_budgets(
                parent.path(),
                crate::ImageSwapConfig {
                    limits: CacheLimits::bytes(4096),
                    queue_bytes: 128,
                    queue_count: 2,
                    restore_bytes: 128,
                },
                rrrah_memory::MemoryBudget::new(128),
                rrrah_memory::MemoryBudget::new(128),
            )
            .unwrap(),
        );
        let original = raster();
        assert!(cache.insert(1, original.clone()));
        assert!(cache.insert(2, raster()));
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(cache.swap().unwrap().stats().writes, 1);
        assert!(cache.set_limits_and_spill(CacheLimits::bytes(64)));
        let restored = cache.get(&1).unwrap();
        let RasterPixels::Rgba32Float(values) = restored.pixels() else {
            panic!()
        };
        let RasterPixels::Rgba32Float(expected) = original.pixels() else {
            panic!()
        };
        assert_eq!(
            values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert_eq!(restored.color_space(), original.color_space());
    }
    #[test]
    fn hdr_icc_leases_preserve_capacity_and_spill_after_last_release() {
        let parent = tempfile::tempdir().unwrap();
        let budget = rrrah_core::MemoryBudget::new(128);
        let profiled = || {
            DecodedRaster::new(
                1,
                1,
                RasterPixels::Rgba32Float(Arc::new(vec![-0.0, 2.0, -0.5, 1.0]).into()),
                RasterColorSpace::Icc(vec![7, 8, 9]),
            )
            .unwrap()
            .try_manage_pixels(&budget)
            .unwrap()
        };
        let mut cache = RasterRamCache::new(CacheLimits::bytes(38));
        cache.enable_swap(
            crate::RasterSwapCache::new_with_budgets(
                parent.path(),
                crate::ImageSwapConfig {
                    limits: CacheLimits::bytes(4096),
                    queue_bytes: 64,
                    queue_count: 2,
                    restore_bytes: 128,
                },
                budget.clone(),
                budget.clone(),
            )
            .unwrap(),
        );
        assert!(cache.insert_visible(1, profiled()));
        let lease = cache.get_lease(&1).unwrap();
        let second = lease.clone();
        assert!(cache.insert_visible(2, profiled()));
        assert_eq!(budget.used(), 38);
        assert!(!cache.set_limits_and_spill(CacheLimits::bytes(19)));
        assert!(!cache.insert(1, profiled()));
        assert!(!cache.release_lru_unpinned());
        drop(lease);
        assert!(!cache.set_limits_and_spill(CacheLimits::bytes(19)));
        let bits = match second.pixels() {
            RasterPixels::Rgba32Float(v) => v.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            _ => panic!(),
        };
        drop(second);
        assert!(cache.set_limits_and_spill(CacheLimits::bytes(19)));
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(budget.used(), 19);
        assert_eq!(cache.swap().unwrap().stats().writes, 1);
        let restored = cache.get_background_with_cancel(&1, || false).unwrap();
        assert_eq!(restored.color_space(), &RasterColorSpace::Icc(vec![7, 8, 9]));
        match restored.pixels() {
            RasterPixels::Rgba32Float(v) => {
                assert_eq!(v.iter().map(|x| x.to_bits()).collect::<Vec<_>>(), bits)
            }
            _ => panic!(),
        }
        assert_eq!(cache.len(), 1);
        assert_eq!(budget.used(), 38);
        drop(restored);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn icc_weighted_admission_preserves_visible_and_external_owners() {
        for limits in [
            CacheLimits::bytes(19),
            CacheLimits {
                max_bytes: 38,
                max_entries: Some(1),
                ttl: None,
            },
        ] {
            let budget = rrrah_core::MemoryBudget::new(128);
            let profiled = |length| {
                DecodedRaster::new(
                    1,
                    1,
                    RasterPixels::Rgba32Float(Arc::new(vec![4.0, 2.0, -0.5, 1.0]).into()),
                    RasterColorSpace::Icc(vec![7; length]),
                )
                .unwrap()
                .try_manage_pixels(&budget)
                .unwrap()
            };
            let mut cache = RasterRamCache::new(limits);
            assert!(cache.insert_visible(1, profiled(3)));
            let held = cache.get(&1).unwrap();
            assert_eq!(cache.resident_bytes(), 19);
            assert_eq!(budget.used(), 19);
            assert!(!cache.insert_visible(2, profiled(40)));
            assert!(
                !cache.insert(3, profiled(3)),
                "failed transition must restore visible pin"
            );
            assert!(cache.get(&1).is_some());
            assert_eq!(budget.used(), 19);
            assert!(cache.insert_visible(2, profiled(3)));
            assert!(cache.get(&1).is_none());
            assert_eq!(cache.resident_bytes(), 19);
            assert_eq!(budget.used(), 38, "external owner keeps complete old allocation");
            drop(cache);
            assert_eq!(budget.used(), 19);
            drop(held);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn expired_icc_entry_releases_cache_owner_but_keeps_external_credit() {
        let budget = rrrah_core::MemoryBudget::new(19);
        let source = DecodedRaster::new(
            1,
            1,
            RasterPixels::Rgba32Float(Arc::new(vec![4.0, 2.0, -0.5, 1.0]).into()),
            RasterColorSpace::Icc(vec![1, 2, 3]),
        )
        .unwrap()
        .try_manage_pixels(&budget)
        .unwrap();
        let mut cache = RasterRamCache::new(CacheLimits {
            max_bytes: 19,
            max_entries: Some(1),
            ttl: Some(std::time::Duration::ZERO),
        });
        assert!(cache.insert(1, source.clone()));
        assert!(cache.get(&1).is_none());
        assert_eq!(cache.resident_bytes(), 0);
        assert_eq!(budget.used(), 19);
        drop(source);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn visible_transition_preserves_hdr_bits_and_external_owners() {
        let original = raster();
        let mut cache = RasterRamCache::new(CacheLimits {
            max_bytes: 16,
            max_entries: Some(1),
            ttl: None,
        });
        assert!(cache.insert_visible(1, original.clone()));
        let held = cache.get(&1).unwrap();
        assert!(!cache.insert(2, raster()));
        assert!(cache.insert_visible(2, raster()));
        assert!(cache.get(&1).is_none());
        let RasterPixels::Rgba32Float(values) = held.pixels() else {
            panic!()
        };
        let RasterPixels::Rgba32Float(expected) = original.pixels() else {
            panic!()
        };
        assert!(values.ptr_eq(expected));
        assert_eq!(
            values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert_eq!(cache.resident_bytes(), 16);
    }
    #[test]
    fn failed_visible_admission_restores_pin_and_zero_limits_refuse_hits() {
        let mut cache = RasterRamCache::new(CacheLimits::bytes(16));
        assert!(cache.insert_visible(1, raster()));
        let large = DecodedRaster::new(
            2,
            1,
            RasterPixels::Rgba32Float(Arc::new(vec![1.; 8]).into()),
            RasterColorSpace::LinearSrgb,
        )
        .unwrap();
        assert!(!cache.insert_visible(2, large.clone()));
        assert!(cache.get_visible_lease_for(&large).is_none());
        let current = cache.get(&1).unwrap();
        assert!(cache.get_visible_lease_for(&current).is_some());
        assert!(!cache.insert(3, raster()));
        assert!(cache.get(&1).is_some());
        let mut zero = RasterRamCache::new(CacheLimits {
            max_bytes: 16,
            max_entries: Some(0),
            ttl: None,
        });
        assert!(!zero.insert_visible(1, raster()));
        assert!(zero.is_empty());
        let mut expired = RasterRamCache::new(CacheLimits {
            max_bytes: 16,
            max_entries: None,
            ttl: Some(std::time::Duration::ZERO),
        });
        assert!(expired.insert_visible(1, raster()));
        assert!(expired.get(&1).is_none());
    }
}

#[cfg(test)]
mod managed_policy_tests {
    use super::*;
    use rrrah_core::{MemoryBudget, RasterColorSpace, RasterPixels};
    use std::{sync::Arc, time::Duration};
    fn managed(budget: &MemoryBudget) -> DecodedRaster {
        let mut pixels = Vec::with_capacity(16);
        pixels.extend([4.0f32, -0.0, 2.0, 1.0]);
        DecodedRaster::new(
            1,
            1,
            RasterPixels::Rgba32Float(Arc::new(pixels).into()),
            RasterColorSpace::LinearSrgb,
        )
        .unwrap()
        .try_manage_pixels(budget)
        .unwrap()
    }
    #[test]
    fn nonzero_ttl_tightening_swap_pressure_and_reverse_restore_preserve_lease() {
        use std::time::Instant;
        let root = MemoryBudget::new(512);
        let directory = tempfile::tempdir().unwrap();
        let swap = crate::RasterSwapCache::<u8>::new_with_budgets(
            directory.path(),
            crate::ImageSwapConfig {
                limits: CacheLimits {
                    max_bytes: 4096,
                    max_entries: Some(1),
                    ttl: None,
                },
                queue_bytes: 64,
                queue_count: 1,
                restore_bytes: 64,
            },
            MemoryBudget::new(64),
            root.clone(),
        )
        .unwrap();
        let mut cache = RasterRamCache::new(CacheLimits {
            max_bytes: 128,
            max_entries: Some(2),
            ttl: Some(Duration::from_millis(100)),
        });
        cache.enable_swap(swap);
        assert!(cache.insert_visible(1, managed(&root)));
        assert!(cache.insert(2, managed(&root)));
        let lease = cache.get_lease(&2).unwrap();
        let tight = CacheLimits {
            max_bytes: 64,
            max_entries: Some(1),
            ttl: None,
        };
        assert!(!cache.set_limits_and_spill(tight));
        let deadline = Instant::now() + Duration::from_secs(2);
        while cache.get_lease(&2).is_some() {
            assert!(Instant::now() < deadline, "nonzero TTL did not expire");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((cache.len(), cache.resident_bytes(), root.used()), (2, 128, 128));
        assert!(!cache.can_admit_key_by_count(&3));
        assert!(!cache.can_admit_key_by_minimum_weight(&3, 4));
        assert_eq!(cache.spill_expired(), 0); // Both protections survive expiry.
        cache.mark_visible(3);
        assert_eq!(cache.spill_expired(), 1);
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!((cache.len(), root.used()), (1, 64));
        assert!(cache.set_limits_and_spill(tight));
        let pressure = root.try_reserve(root.limit() - root.used()).unwrap();
        assert!(cache.get_background_with_cancel(&1, || false).is_none());
        assert_eq!(cache.resident_bytes(), 64);
        drop(pressure);
        let restored = cache.get_background_with_cancel(&1, || false).unwrap();
        // A direct restore may be returned transiently when protected resident
        // count/bytes refuse its RAM membership. It must not displace the lease.
        assert_eq!((cache.len(), cache.resident_bytes()), (1, 64));
        assert_eq!(root.used(), 64 + restored.capacity_bytes());
        let expected = [
            4.0f32.to_bits(),
            (-0.0f32).to_bits(),
            2.0f32.to_bits(),
            1.0f32.to_bits(),
        ];
        for frame in [&*lease, &restored] {
            let RasterPixels::Rgba32Float(pixels) = frame.pixels() else {
                panic!()
            };
            assert_eq!(pixels.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), expected);
        }
        drop(restored);
        drop(lease);
        assert_eq!(cache.spill_expired(), 1);
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!((cache.len(), root.used()), (0, 0));
        let usage = cache.swap().unwrap().disk_usage().unwrap();
        assert_eq!(usage.objects, 1);
        assert!(usage.bytes <= 4096);
        assert!(cache.get_background_with_cancel(&1, || false).is_none()); // Disk count-one victim.
        let reverse = cache.get_background_with_cancel(&2, || false).unwrap();
        let RasterPixels::Rgba32Float(values) = reverse.pixels() else {
            panic!()
        };
        assert_eq!(values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), expected);
        assert_eq!(cache.swap().unwrap().stats().errors, 0);
        drop(reverse);
        drop(cache);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn combined_limit_update_is_atomic_across_visible_pin_lease_and_ttl() {
        let budget = MemoryBudget::new(128);
        let mut cache = RasterRamCache::new(CacheLimits {
            max_bytes: 128,
            max_entries: Some(2),
            ttl: None,
        });
        assert!(cache.insert(1u8, managed(&budget)));
        let lease = cache.get_lease(&1).unwrap();
        assert!(cache.insert_visible(2, managed(&budget)));
        let tightened = CacheLimits {
            max_bytes: 64,
            max_entries: Some(1),
            ttl: Some(Duration::ZERO),
        };
        assert!(!cache.set_limits_and_spill(tightened));
        // Failed admission must not apply even the TTL part of the new policy.
        assert!(cache.get(&1).is_some());
        assert!(cache.get(&2).is_some());
        assert_eq!(
            (cache.len(), cache.resident_bytes(), budget.used()),
            (2, 128, 128)
        );
        drop(lease);
        assert!(cache.set_limits_and_spill(tightened));
        assert_eq!((cache.len(), cache.resident_bytes(), budget.used()), (1, 64, 64));
        assert!(cache.get(&1).is_none());
        // Existing entries keep their insertion deadlines when TTL is changed.
        assert!(cache.get(&2).is_some());
        assert!(cache.insert_visible(2, managed(&budget)));
        // Replacement uses the accepted new TTL and cannot be freshly looked up.
        assert!(cache.get(&2).is_none());
        assert_eq!(cache.spill_expired(), 0); // Visible allocation remains protected.
        cache.mark_visible(3);
        assert_eq!(cache.spill_expired(), 1);
        assert_eq!((cache.len(), cache.resident_bytes(), budget.used()), (0, 0, 0));
    }
    #[test]
    fn byte_and_count_eviction_preserve_external_managed_owners() {
        for limits in [
            CacheLimits {
                max_bytes: 64,
                max_entries: None,
                ttl: None,
            },
            CacheLimits {
                max_bytes: 128,
                max_entries: Some(1),
                ttl: None,
            },
        ] {
            let budget = MemoryBudget::new(128);
            let mut cache = RasterRamCache::new(limits);
            assert!(cache.insert(1, managed(&budget)));
            let held = cache.get(&1).unwrap();
            assert_eq!(held.pixel_capacity_bytes(), 64); // four initialized samples, sixteen allocated
            assert!(cache.insert(2, managed(&budget)));
            assert_eq!(cache.len(), 1);
            assert!(cache.get(&1).is_none());
            assert_eq!(cache.resident_bytes(), 64);
            assert_eq!(budget.used(), 128); // victim still held outside the cache
            let RasterPixels::Rgba32Float(values) = held.pixels() else {
                panic!()
            };
            assert_eq!(values[1].to_bits(), (-0.0f32).to_bits());
            drop(cache);
            assert_eq!(budget.used(), 64);
            drop(held);
            assert_eq!(budget.used(), 0);
        }
    }
    #[test]
    fn expired_visible_buffer_keeps_reservation_until_unpinned_and_last_owner_drops() {
        let budget = MemoryBudget::new(64);
        let frame = managed(&budget);
        let held = frame.clone();
        let mut cache = RasterRamCache::new(CacheLimits {
            max_bytes: 64,
            max_entries: Some(1),
            ttl: Some(Duration::ZERO),
        });
        assert!(cache.insert_visible(1, frame));
        assert!(cache.get(&1).is_none());
        assert!(!cache.release_lru_unpinned());
        assert_eq!(budget.used(), 64);
        assert_eq!(cache.len(), 1);
        cache.mark_visible(2);
        assert!(cache.release_lru_unpinned());
        assert!(cache.is_empty());
        assert_eq!(budget.used(), 64);
        drop(cache);
        assert_eq!(budget.used(), 64);
        drop(held);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod aspect_lease_tests {
    use super::*;
    #[test]
    fn visible_lease_requires_matching_geometry_even_for_shared_pixels() {
        let root = rrrah_core::MemoryBudget::new(4);
        let frame = DecodedRaster::new(
            1,
            1,
            rrrah_core::RasterPixels::Rgba8(std::sync::Arc::new(vec![1, 2, 3, 255]).into()),
            rrrah_core::RasterColorSpace::Srgb,
        )
        .unwrap()
        .with_pixel_aspect(Some(2.0))
        .unwrap()
        .try_manage_pixels(&root)
        .unwrap();
        let mut cache = RasterRamCache::new(CacheLimits::bytes(4));
        assert!(cache.insert_visible(1u8, frame.clone()));
        let altered = frame.clone().with_pixel_aspect(Some(1.0)).unwrap();
        assert!(cache.get_visible_lease_for(&altered).is_none());
        let lease = cache.get_visible_lease_for(&frame).unwrap();
        assert_eq!(lease.pixel_aspect(), Some(2.0));
        drop(altered);
        drop(frame);
        drop(cache);
        assert_eq!(root.used(), 4);
        drop(lease);
        assert_eq!(root.used(), 0);
    }
}
