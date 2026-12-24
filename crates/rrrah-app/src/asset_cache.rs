//! Single unified RAM + optional disk-swap cache across RAW mosaics, prepared
//! rasters, and 3D models.
//!
//! Replaces the three parallel cache/swap/pin stacks with one
//! `rrrah_cache::TieredCache<UnifiedKey, UnifiedAsset>` so visible-pin handoff
//! and LRU pressure eviction operate globally across every asset family.

use std::{
    io::{Read, Write},
    path::Path,
};

use rrrah_cache::{
    CacheKey, CacheLimits, ImageSwapCache, ImageSwapConfig, SwapPayload, SwapPayloadError, TieredCache,
};
use rrrah_core::{BufferError, DecodedMosaic, DecodedRaster, MemoryBudget};

use crate::{RasterDisplayKey, model_asset};

const MAGIC_MOSAIC: &[u8; 8] = b"RRUMOS01";
const MAGIC_RASTER: &[u8; 8] = b"RRURAS01";
const MAGIC_MODEL: &[u8; 8] = b"RRUMOD01";

/// Unified cache key covering sensor RAW mosaics, prepared rasters, and 3D models.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum UnifiedKey {
    Mosaic(CacheKey),
    Raster(RasterDisplayKey),
    Model(model_asset::Key),
}

/// Unified cache value holding any displayable asset family.
#[derive(Debug, Clone)]
pub(crate) enum UnifiedAsset {
    Mosaic(DecodedMosaic),
    Raster(DecodedRaster),
    Model(model_asset::ModelAsset),
}

impl UnifiedAsset {
    pub(crate) fn into_mosaic(self) -> Option<DecodedMosaic> {
        match self {
            Self::Mosaic(m) => Some(m),
            _ => None,
        }
    }

    pub(crate) fn into_raster(self) -> Option<DecodedRaster> {
        match self {
            Self::Raster(r) => Some(r),
            _ => None,
        }
    }

    pub(crate) fn into_model(self) -> Option<model_asset::ModelAsset> {
        match self {
            Self::Model(m) => Some(m),
            _ => None,
        }
    }
}

impl SwapPayload for UnifiedAsset {
    fn pending_clone(&self) -> Option<Self> {
        match self {
            Self::Mosaic(m) => m.pending_clone().map(Self::Mosaic),
            Self::Raster(r) => r.pending_clone().map(Self::Raster),
            Self::Model(m) => m.pending_clone().map(Self::Model),
        }
    }

    fn capacity_bytes(&self) -> u64 {
        match self {
            Self::Mosaic(m) => SwapPayload::capacity_bytes(m),
            Self::Raster(r) => SwapPayload::capacity_bytes(r),
            Self::Model(m) => SwapPayload::capacity_bytes(m),
        }
    }

    fn minimum_restore_weight(&self) -> Option<u64> {
        match self {
            Self::Mosaic(m) => m.minimum_restore_weight(),
            Self::Raster(r) => r.minimum_restore_weight(),
            Self::Model(m) => m.minimum_restore_weight(),
        }
    }

    fn payload_len(&self) -> std::io::Result<u64> {
        let inner = match self {
            Self::Mosaic(m) => m.payload_len()?,
            Self::Raster(r) => r.payload_len()?,
            Self::Model(m) => m.payload_len()?,
        };
        inner
            .checked_add(8)
            .ok_or_else(|| std::io::Error::other("unified swap payload length overflow"))
    }

    fn write_payload(&self, writer: &mut impl Write) -> std::io::Result<()> {
        match self {
            Self::Mosaic(m) => {
                writer.write_all(MAGIC_MOSAIC)?;
                m.write_payload(writer)
            }
            Self::Raster(r) => {
                writer.write_all(MAGIC_RASTER)?;
                r.write_payload(writer)
            }
            Self::Model(m) => {
                writer.write_all(MAGIC_MODEL)?;
                m.write_payload(writer)
            }
        }
    }

    fn read_payload(
        reader: &mut impl Read,
        bytes: u64,
        budget: &MemoryBudget,
    ) -> Result<Self, SwapPayloadError> {
        if bytes < 8 {
            return Err(SwapPayloadError::Invalid(std::io::Error::other(
                "short unified swap payload",
            )));
        }
        let mut magic = [0u8; 8];
        reader.read_exact(&mut magic).map_err(SwapPayloadError::Invalid)?;
        let inner_bytes = bytes - 8;
        match &magic {
            MAGIC_MOSAIC => DecodedMosaic::read_payload(reader, inner_bytes, budget).map(Self::Mosaic),
            MAGIC_RASTER => DecodedRaster::read_payload(reader, inner_bytes, budget).map(Self::Raster),
            MAGIC_MODEL => {
                model_asset::ModelAsset::read_payload(reader, inner_bytes, budget).map(Self::Model)
            }
            _ => Err(SwapPayloadError::Invalid(std::io::Error::other(
                "unknown unified swap payload magic",
            ))),
        }
    }
}

/// Global single-owner RAM + swap cache shared by RAW, Raster, and Model loads.
#[derive(Debug)]
pub(crate) struct UnifiedAssetCache {
    inner: TieredCache<UnifiedKey, UnifiedAsset>,
}

impl UnifiedAssetCache {
    pub(crate) fn new(
        swap_parent: Option<&Path>,
        no_cache: bool,
        limits: CacheLimits,
        swap_config: Option<ImageSwapConfig>,
        managed_budget: Option<&MemoryBudget>,
    ) -> Self {
        let effective_limits = if no_cache { CacheLimits::bytes(0) } else { limits };
        let mut inner = TieredCache::new(effective_limits);
        if !no_cache && let (Some(parent), Some(config)) = (swap_parent, swap_config) {
            let restore = managed_budget.map_or_else(
                || MemoryBudget::new(config.restore_bytes),
                |root| root.child(config.restore_bytes),
            );
            let queue = MemoryBudget::new(config.queue_bytes);
            match std::fs::create_dir_all(parent)
                .and_then(|()| ImageSwapCache::new_with_budgets(parent, config, queue, restore))
            {
                Ok(swap) => inner.enable_swap(swap),
                Err(error) => log::warn!("unified swap unavailable: {error}"),
            }
        }
        Self { inner }
    }

    pub(crate) fn has_budget(&self) -> bool {
        self.inner.capacity() > 0 || self.inner.swap().is_some()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.len()
    }

    #[cfg(test)]
    pub(crate) fn resident_bytes(&self) -> u64 {
        self.inner.resident_weight()
    }

    pub(crate) fn swap(&self) -> Option<&ImageSwapCache<UnifiedKey, UnifiedAsset>> {
        self.inner.swap()
    }

    pub(crate) fn swap_restore_budget(&self) -> Option<&MemoryBudget> {
        self.inner.swap().map(ImageSwapCache::restore_budget)
    }

    pub(crate) fn region_store(&self) -> Option<rrrah_swap::SwapStore> {
        self.inner.region_store()
    }

    pub(crate) fn shutdown_swap(&self) {
        self.inner.shutdown_swap();
    }

    pub(crate) fn spill_expired(&mut self) -> usize {
        self.inner.spill_expired()
    }

    /// Evicts the single globally oldest unpinned, unleased entry across RAW,
    /// Raster, and Model without queuing a spill write.
    pub(crate) fn release_lru_unpinned(&mut self) -> bool {
        self.inner.release_lru_unpinned()
    }

    pub(crate) fn can_admit_key_by_count(&mut self, key: &UnifiedKey) -> bool {
        self.inner.can_admit_key_by_count(key)
    }

    pub(crate) fn can_admit_key_by_minimum_weight(&mut self, key: &UnifiedKey, minimum: u64) -> bool {
        self.inner.can_admit_key_by_minimum_weight(key, minimum)
    }

    pub(crate) fn get_lease(&mut self, key: &UnifiedKey) -> Option<rrrah_cache::CacheLease<UnifiedAsset>> {
        self.inner.get_lease(key)
    }

    pub(crate) fn insert(&mut self, key: UnifiedKey, asset: UnifiedAsset) -> bool {
        self.inner.insert(key, asset)
    }

    pub(crate) fn insert_visible(&mut self, key: UnifiedKey, asset: UnifiedAsset) -> bool {
        self.inner.insert_visible(key, asset)
    }

    pub(crate) fn mark_visible(&mut self, key: &UnifiedKey) {
        self.inner.mark_visible(key);
    }

    pub(crate) fn try_get_mode(
        &mut self,
        key: &UnifiedKey,
        visible: bool,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Option<UnifiedAsset>, BufferError> {
        self.inner.try_get_mode(key, visible, cancelled)
    }

    pub(crate) fn try_get_retained_with_cancel(
        &mut self,
        key: &UnifiedKey,
        default_minimum_weight: u64,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Option<rrrah_cache::CacheLease<UnifiedAsset>>, BufferError> {
        self.inner
            .try_get_retained_with_cancel(key, default_minimum_weight, cancelled)
    }

    // --- Typed RAW mosaic helpers ---

    pub(crate) fn get_mosaic_resident(&mut self, key: &CacheKey) -> Option<DecodedMosaic> {
        self.inner
            .get_resident(&UnifiedKey::Mosaic(*key))
            .and_then(UnifiedAsset::into_mosaic)
    }

    pub(crate) fn get_mosaic_with_cancel(
        &mut self,
        key: &CacheKey,
        cancelled: impl FnMut() -> bool,
    ) -> Option<DecodedMosaic> {
        self.inner
            .get_with_cancel(&UnifiedKey::Mosaic(*key), cancelled)
            .and_then(UnifiedAsset::into_mosaic)
    }

    pub(crate) fn get_mosaic_lease(
        &mut self,
        key: &CacheKey,
    ) -> Option<rrrah_cache::CacheLease<UnifiedAsset>> {
        self.inner.get_lease(&UnifiedKey::Mosaic(*key))
    }

    pub(crate) fn insert_mosaic(&mut self, key: CacheKey, mosaic: DecodedMosaic) -> bool {
        self.inner
            .insert(UnifiedKey::Mosaic(key), UnifiedAsset::Mosaic(mosaic))
    }

    pub(crate) fn insert_mosaic_visible(&mut self, key: CacheKey, mosaic: DecodedMosaic) -> bool {
        self.inner
            .insert_visible(UnifiedKey::Mosaic(key), UnifiedAsset::Mosaic(mosaic))
    }

    pub(crate) fn mark_mosaic_visible(&mut self, key: &CacheKey) {
        self.inner.mark_visible(&UnifiedKey::Mosaic(*key));
    }

    // --- Typed Raster helpers ---

    pub(crate) fn get_raster_visible_lease_for(
        &mut self,
        raster: &DecodedRaster,
    ) -> Option<rrrah_cache::CacheLease<UnifiedAsset>> {
        self.inner.visible_lease_matching(|asset| {
            let UnifiedAsset::Raster(lease) = asset else {
                return false;
            };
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

    // --- Typed Model helpers ---

    pub(crate) fn get_model_visible_lease_for(
        &mut self,
        model: &model_asset::ModelAsset,
    ) -> Option<rrrah_cache::CacheLease<UnifiedAsset>> {
        use crate::CachedModel;
        self.inner.visible_lease_matching(|asset| match asset {
            UnifiedAsset::Model(lease) => lease.shares_storage(model),
            _ => false,
        })
    }

    #[cfg(test)]
    pub(crate) fn enqueue_swap(&self, key: UnifiedKey, asset: UnifiedAsset) -> bool {
        if let Some(swap) = self.inner.swap() {
            swap.enqueue(key, asset);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(crate) fn visible_key(&self) -> Option<&UnifiedKey> {
        self.inner.visible_key()
    }

    pub(crate) fn model_prefetch_lease(
        &mut self,
        request: &rrrah_decode::DecodeRequest,
    ) -> Option<rrrah_cache::CacheLease<UnifiedAsset>> {
        let key = <model_asset::ModelAsset as crate::CachedModel>::cache_key(request)?;
        self.inner.get_lease(&UnifiedKey::Model(key))
    }

    pub(crate) fn image_source_kind_with_pressure(
        &mut self,
        request: &rrrah_decode::DecodeRequest,
    ) -> Result<rrrah_decode::ImageSourceKind, rrrah_decode::RasterDecodeError> {
        loop {
            let result = rrrah_decode::image_source_kind(request);
            if matches!(
                &result,
                Err(rrrah_decode::RasterDecodeError::Source(
                    rrrah_decode::DecodeError::Memory(error)
                )) if crate::retryable_memory_pressure(error)
            ) && self.release_lru_unpinned()
            {
                continue;
            }
            return result;
        }
    }

    pub(crate) fn load_model_with_lease(
        &mut self,
        resolve_key: impl FnOnce() -> Option<model_asset::Key>,
        visible: bool,
        require_retention: bool,
        handoff_lease: bool,
        mut decode: impl FnMut() -> Result<model_asset::ModelAsset, crate::ModelLoadError>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<
        (
            model_asset::ModelAsset,
            Option<rrrah_cache::CacheLease<UnifiedAsset>>,
        ),
        String,
    > {
        if cancelled() {
            return Err("model load cancelled".into());
        }
        let key = resolve_key().map(UnifiedKey::Model);
        self.spill_expired();
        let mut retained = None;
        if let Some(key) = &key {
            let resident = if handoff_lease {
                self.get_lease(key).and_then(|lease| {
                    let model = match &*lease {
                        UnifiedAsset::Model(m) => m.clone(),
                        _ => return None,
                    };
                    retained = Some(lease);
                    Some(model)
                })
            } else {
                self.inner.get_resident(key).and_then(UnifiedAsset::into_model)
            };
            if let Some(model) = resident {
                if cancelled() {
                    return Err("model load cancelled".into());
                }
                if visible {
                    self.mark_visible(key);
                }
                return Ok((model, retained));
            }
        }
        if require_retention
            && !visible
            && let Some(key) = &key
            && !self.can_admit_key_by_count(key)
        {
            return Err("model prefetch skipped: all count slots are protected".into());
        }
        if require_retention
            && !visible
            && let Some(key) = &key
            && !self.can_admit_key_by_minimum_weight(
                key,
                self.swap()
                    .and_then(|swap| swap.minimum_restore_weight(key))
                    .unwrap_or(1),
            )
        {
            return Err("model prefetch skipped: protected byte budget exhausted".into());
        }
        let mut restored = None;
        if let Some(key) = &key
            && self.inner.swap().is_some()
        {
            let mut waited_for_spills = false;
            loop {
                let attempt = self.inner.swap().map(|swap| swap.try_get(key, &mut cancelled));
                let Some(result) = attempt else {
                    break;
                };
                match result {
                    Ok(value) => {
                        restored = value.and_then(UnifiedAsset::into_model);
                        break;
                    }
                    Err(error) if visible && crate::retryable_memory_pressure(&error) => {
                        if cancelled() {
                            return Err("model load cancelled".into());
                        }
                        if !self.release_lru_unpinned() {
                            break;
                        }
                    }
                    Err(error)
                        if require_retention && !visible && crate::retryable_memory_pressure(&error) =>
                    {
                        if cancelled() {
                            return Err("model load cancelled".into());
                        }
                        if self.release_lru_unpinned() {
                            continue;
                        }
                        if !waited_for_spills && let Some(swap) = self.swap() {
                            waited_for_spills = true;
                            if swap.stats().queued_bytes == 0
                                || swap.wait_idle_with_cancel(&mut cancelled).unwrap_or(false)
                            {
                                continue;
                            }
                        }
                        return Err("model prefetch skipped: swap restore memory admission refused".into());
                    }
                    Err(_) => break,
                }
            }
        }
        if cancelled() {
            return Err("model load cancelled".into());
        }
        let retained_candidate = require_retention && key.is_some();
        let mut waited_for_cold_spills = false;
        let model = if let Some(model) = restored {
            model
        } else {
            loop {
                if cancelled() {
                    return Err("model load cancelled".into());
                }
                match decode() {
                    Ok(model) => break model,
                    Err(_) if cancelled() => return Err("model load cancelled".into()),
                    Err(error) if (visible || retained_candidate) && error.retryable_memory_pressure() => {
                        if self.release_lru_unpinned() {
                            continue;
                        }
                        if retained_candidate
                            && !waited_for_cold_spills
                            && let Some(swap) = self.swap()
                        {
                            waited_for_cold_spills = true;
                            if swap.stats().queued_bytes == 0
                                || swap.wait_idle_with_cancel(&mut cancelled).unwrap_or(false)
                            {
                                continue;
                            }
                        }
                        return Err(error.to_string());
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
        };
        if cancelled() {
            return Err("model load cancelled".into());
        }
        if let Some(key) = key {
            let value = UnifiedAsset::Model(model.clone());
            if !visible {
                let lease_key = handoff_lease.then(|| key.clone());
                self.insert(key, value);
                return Ok((model, lease_key.and_then(|k| self.get_lease(&k))));
            }
            self.insert_visible(key, value);
        }
        Ok((model, retained))
    }

    pub(crate) fn load_raster_with_lease(
        &mut self,
        request: &rrrah_decode::DecodeRequest,
        resolve_key: impl FnOnce() -> Option<RasterDisplayKey>,
        visible: bool,
        require_retention: bool,
        skip_unretained_swap: bool,
        handoff_lease: bool,
        mut load: impl FnMut() -> Result<(DecodedRaster, bool), crate::RasterLoadError>,
    ) -> Result<
        (DecodedRaster, bool, Option<rrrah_cache::CacheLease<UnifiedAsset>>),
        crate::RasterCacheLoadError,
    > {
        let cancelled = || {
            request
                .cancellation
                .as_ref()
                .is_some_and(rrrah_decode::GenerationToken::is_cancelled)
        };
        if cancelled() {
            return Err("raster load cancelled".into());
        }
        let key = resolve_key();
        let mut retained = None;
        let mut swap_weight_refused = false;
        let mut swap_memory_refused = false;
        if let Some(key) = &key {
            for assumed in [false, true] {
                let mut probe = key.clone();
                probe.6 = assumed;
                let unified_probe = UnifiedKey::Raster(probe);
                #[cfg(debug_assertions)]
                let qualification_reads = (visible
                    && crate::gpu_recovery_probe::traces_raster_cache(&request.path))
                .then(|| self.swap().map_or(0, |swap| swap.stats().reads));
                let hit = if visible {
                    self.try_get_mode(&unified_probe, true, cancelled)
                        .ok()
                        .flatten()
                        .and_then(UnifiedAsset::into_raster)
                } else if skip_unretained_swap {
                    if let Some(lease) = self.get_lease(&unified_probe) {
                        let frame = match &*lease {
                            UnifiedAsset::Raster(r) => r.clone(),
                            _ => continue,
                        };
                        if handoff_lease {
                            retained = Some(lease);
                        }
                        Some(frame)
                    } else {
                        let minimum = self
                            .swap()
                            .and_then(|swap| swap.minimum_restore_weight(&unified_probe))
                            .unwrap_or(4);
                        if self.can_admit_key_by_minimum_weight(&unified_probe, minimum) {
                            let mut waited_for_spills = false;
                            loop {
                                match self.try_get_mode(&unified_probe, false, cancelled) {
                                    Ok(val) => break val.and_then(UnifiedAsset::into_raster),
                                    Err(error) => {
                                        let retryable = crate::retryable_memory_pressure(&error);
                                        if retryable && !cancelled() && self.release_lru_unpinned() {
                                            continue;
                                        }
                                        if retryable
                                            && !waited_for_spills
                                            && !cancelled()
                                            && let Some(swap) = self.swap()
                                        {
                                            waited_for_spills = true;
                                            if swap.stats().queued_bytes == 0
                                                || swap.wait_idle_with_cancel(cancelled).unwrap_or(false)
                                            {
                                                continue;
                                            }
                                        }
                                        swap_memory_refused |= retryable;
                                        break None;
                                    }
                                }
                            }
                        } else {
                            swap_weight_refused = true;
                            None
                        }
                    }
                } else {
                    self.try_get_mode(&unified_probe, false, cancelled)
                        .ok()
                        .flatten()
                        .and_then(UnifiedAsset::into_raster)
                };
                if cancelled() {
                    return Err("raster load cancelled".into());
                }
                if let Some(raster) = hit {
                    #[cfg(debug_assertions)]
                    if let Some(before) = qualification_reads {
                        let after = self.swap().map_or(0, |swap| swap.stats().reads);
                        crate::gpu_recovery_probe::record_raster_cache_hit(&request.path, before, after);
                    }
                    if handoff_lease && retained.is_none() {
                        retained = self.get_lease(&unified_probe);
                    }
                    if visible {
                        self.mark_visible(&unified_probe);
                    }
                    return Ok((raster, assumed, retained));
                }
            }
        }
        if require_retention
            && !visible
            && let Some(key) = &key
        {
            let fits_count = [false, true].into_iter().any(|assumed| {
                let mut probe = key.clone();
                probe.6 = assumed;
                self.can_admit_key_by_count(&UnifiedKey::Raster(probe))
            });
            if !fits_count {
                return Err(crate::RasterCacheLoadError::ProtectedCount);
            }
        }
        if skip_unretained_swap
            && !visible
            && let Some(key) = &key
            && (swap_weight_refused
                || ![false, true].into_iter().any(|assumed| {
                    let mut probe = key.clone();
                    probe.6 = assumed;
                    self.can_admit_key_by_minimum_weight(&UnifiedKey::Raster(probe), 4)
                }))
        {
            return Err("raster prefetch skipped: protected byte budget exhausted".into());
        }
        if skip_unretained_swap && !visible && swap_memory_refused {
            if cancelled() {
                return Err("raster load cancelled".into());
            }
            return Err("raster prefetch skipped: swap restore memory admission refused".into());
        }
        let mut waited_for_cold_spills = false;
        let retained_candidate = require_retention && skip_unretained_swap && key.is_some();
        let (raster, assumed) = loop {
            if cancelled() {
                return Err("raster load cancelled".into());
            }
            match load() {
                Ok(result) => break result,
                Err(_) if cancelled() => return Err("raster load cancelled".into()),
                Err(error) if (visible || retained_candidate) && error.retryable_memory_pressure() => {
                    if self.release_lru_unpinned() {
                        continue;
                    }
                    if retained_candidate
                        && !waited_for_cold_spills
                        && let Some(swap) = self.swap()
                    {
                        waited_for_cold_spills = true;
                        if swap.stats().queued_bytes == 0
                            || swap.wait_idle_with_cancel(cancelled).unwrap_or(false)
                        {
                            continue;
                        }
                    }
                    return Err(crate::RasterCacheLoadError::MemoryPressure(error.to_string()));
                }
                Err(error) => return Err(crate::RasterCacheLoadError::Message(error.to_string())),
            }
        };
        if cancelled() {
            return Err("raster load cancelled".into());
        }
        if let Some(mut key) = key {
            key.6 = assumed;
            let unified_key = UnifiedKey::Raster(key);
            let lease_key = handoff_lease.then(|| unified_key.clone());
            let value = UnifiedAsset::Raster(raster.clone());
            if visible {
                self.insert_visible(unified_key, value);
            } else {
                self.insert(unified_key, value);
            }
            if let Some(k) = lease_key {
                retained = self.get_lease(&k);
            }
        }
        Ok((raster, assumed, retained))
    }

    pub(crate) fn reclaim_raw_prefetch_headroom(
        &mut self,
        budget: &MemoryBudget,
        required: u64,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<bool, String> {
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        if required > budget.limit() {
            return Ok(false);
        }
        let mut fenced = false;
        while budget.available_bytes() < required {
            if cancelled() {
                return Err("RAW prefetch cancelled".into());
            }
            if self.release_lru_unpinned() {
                continue;
            }
            if !fenced {
                fenced = true;
                if let Some(swap) = self.swap() {
                    if swap.wait_idle_with_cancel(&mut cancelled).unwrap_or(false) {
                        continue;
                    }
                }
            }
            return if cancelled() {
                Err("RAW prefetch cancelled".into())
            } else {
                Ok(false)
            };
        }
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        Ok(true)
    }

    pub(crate) fn preload_raw_with_lease(
        &mut self,
        request: &rrrah_decode::DecodeRequest,
        disk: &rrrah_cache::DiskMosaicCache,
        writer: Option<&crate::CacheWriter>,
        generation: u64,
        gate: &std::sync::Arc<crate::DecodeGate>,
    ) -> Result<(bool, Option<rrrah_cache::CacheLease<UnifiedAsset>>), String> {
        use rrrah_decode::RawDecoder;
        let cancelled = || {
            request
                .cancellation
                .as_ref()
                .is_some_and(rrrah_decode::GenerationToken::is_cancelled)
        };
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        let recipe = rrrah_decode::NativeRawDecoder
            .mosaic_recipe(request)
            .map_err(|e| e.to_string())?;
        let fingerprint = rrrah_cache::SourceFingerprint::from_path_with_cancel(&request.path, cancelled)
            .map_err(|e| e.to_string())?;
        let key = CacheKey::for_mosaic_recipe(&fingerprint, 0, recipe);
        let unified_key = UnifiedKey::Mosaic(key);
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        if let Some(lease) = self.get_lease(&unified_key) {
            if cancelled() {
                return Err("RAW prefetch cancelled".into());
            }
            return Ok((true, Some(lease)));
        }
        let minimum = self
            .swap()
            .and_then(|swap| swap.minimum_restore_weight(&unified_key))
            .unwrap_or(2);
        if !self.can_admit_key_by_minimum_weight(&unified_key, minimum) {
            return Ok((false, None));
        }
        match self.try_get_retained_with_cancel(&unified_key, 2, cancelled) {
            Ok(Some(lease)) => return Ok((true, Some(lease))),
            Err(error) if crate::retryable_memory_pressure(&error) => {
                if cancelled() {
                    return Err("RAW prefetch cancelled".into());
                }
                return Ok((false, None));
            }
            _ => {}
        }
        let Some(permit) = gate.acquire_prefetch(cancelled) else {
            return Err("RAW prefetch cancelled".into());
        };
        let budget = self
            .swap_restore_budget()
            .or(request.memory_budget.as_ref())
            .cloned();
        let mut fenced = false;
        let cached = loop {
            let cached = disk.load_with_cancel(key, budget.as_ref(), cancelled);
            if cancelled() {
                return Err("RAW prefetch cancelled".into());
            }
            if let Err(rrrah_cache::CacheError::Memory(BufferError::Capacity { requested, limit, .. })) =
                &cached
                && requested <= limit
                && self.can_admit_key_by_minimum_weight(&unified_key, *requested)
            {
                if self.release_lru_unpinned() {
                    continue;
                }
                if !fenced {
                    fenced = true;
                    if let Some(swap) = self.swap()
                        && swap.wait_idle_with_cancel(cancelled).unwrap_or(false)
                    {
                        continue;
                    }
                }
            }
            break cached;
        };
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        let (mosaic, decoded) = match cached {
            Ok(Some(hit)) => (hit.mosaic, false),
            Err(rrrah_cache::CacheError::Cancelled) => return Err("RAW prefetch cancelled".into()),
            Err(rrrah_cache::CacheError::Memory(_)) => return Ok((false, None)),
            _ => {
                if !crate::prefetch_source_fits(request)
                    && let Some(budget) = &request.memory_budget
                {
                    let source_bytes = std::fs::metadata(&request.path)
                        .map_err(|error| error.to_string())?
                        .len();
                    if !self.reclaim_raw_prefetch_headroom(budget, source_bytes, cancelled)? {
                        return Ok((false, None));
                    }
                }
                let mosaic = if recipe.decoder_backend_id() == rrrah_decode::NATIVE_CR3_BACKEND_ID {
                    let prepared = match rrrah_decode::NativeCr3Decoder.prepare(request) {
                        Ok(prepared) => prepared,
                        Err(rrrah_decode::DecodeError::Memory(_)) => return Ok((false, None)),
                        Err(error) => return Err(error.to_string()),
                    };
                    if !self.can_admit_key_by_minimum_weight(&unified_key, prepared.minimum_pixel_bytes()) {
                        return Ok((false, None));
                    }
                    if let Some(budget) = &request.memory_budget {
                        let sensor_bytes = prepared.minimum_pixel_bytes();
                        let working_bytes = sensor_bytes.checked_add(prepared.source_bytes() as u64);
                        if working_bytes.is_none_or(|bytes| bytes > budget.limit())
                            || !self.reclaim_raw_prefetch_headroom(budget, sensor_bytes, cancelled)?
                        {
                            return Ok((false, None));
                        }
                    }
                    prepared.decode().map_err(|error| error.to_string())?.mosaic
                } else {
                    rrrah_decode::NativeRawDecoder
                        .decode(request)
                        .map_err(|error| error.to_string())?
                        .mosaic
                };
                (mosaic, true)
            }
        };
        drop(permit);
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        let admitted = self.insert_mosaic(key, mosaic.clone());
        if decoded && let Some(writer) = writer {
            writer.submit(generation, key, mosaic);
        }
        let lease = admitted.then(|| self.get_mosaic_lease(&key)).flatten();
        Ok((admitted, lease))
    }

    pub(crate) fn preload_raster_with_lease(
        &mut self,
        request: &rrrah_decode::DecodeRequest,
        window: Option<rrrah_decode::ScalarWindow>,
        gate: &std::sync::Arc<crate::DecodeGate>,
    ) -> Result<
        (DecodedRaster, bool, Option<rrrah_cache::CacheLease<UnifiedAsset>>),
        crate::RasterCacheLoadError,
    > {
        self.load_raster_with_lease(
            request,
            || crate::raster_display_key(request, window),
            false,
            true,
            true,
            true,
            || {
                let cancelled = || {
                    request
                        .cancellation
                        .as_ref()
                        .is_some_and(rrrah_decode::GenerationToken::is_cancelled)
                };
                let Some(permit) = gate.acquire_prefetch(cancelled) else {
                    return Err("raster prefetch cancelled".into());
                };
                if let Some(budget) = &request.memory_budget
                    && let Ok(metadata) = std::fs::metadata(&request.path)
                    && metadata.len() > budget.available_bytes()
                {
                    return Err(crate::RasterLoadError::SourceHeadroom {
                        recoverable: metadata.len() <= budget.limit(),
                    });
                }
                let result = crate::load_raster_for_display_typed(request, window);
                drop(permit);
                result
            },
        )
    }

    pub(crate) fn preload_model_window(
        &mut self,
        request: &rrrah_decode::DecodeRequest,
        gate: &std::sync::Arc<crate::DecodeGate>,
        future_warm: &mut Vec<rrrah_cache::CacheLease<UnifiedAsset>>,
    ) -> Result<
        (
            model_asset::ModelAsset,
            Option<rrrah_cache::CacheLease<UnifiedAsset>>,
        ),
        String,
    > {
        let decode_fn =
            |req: &rrrah_decode::DecodeRequest| -> Result<model_asset::ModelAsset, crate::ModelLoadError> {
                let cancelled = || {
                    req.cancellation
                        .as_ref()
                        .is_some_and(rrrah_decode::GenerationToken::is_cancelled)
                };
                let Some(permit) = gate.acquire_prefetch(cancelled) else {
                    return Err("model prefetch cancelled".into());
                };
                if let Some(budget) = &req.memory_budget
                    && let Ok(metadata) = std::fs::metadata(&req.path)
                    && metadata.len() > budget.available_bytes()
                {
                    return Err(crate::ModelLoadError::SourceHeadroom {
                        recoverable: metadata.len() <= budget.limit(),
                    });
                }
                let model = model_asset::ModelAsset::decode(req);
                drop(permit);
                model
            };
        let cancelled = || {
            request
                .cancellation
                .as_ref()
                .is_some_and(rrrah_decode::GenerationToken::is_cancelled)
        };
        let mut result = self.load_model_with_lease(
            || <model_asset::ModelAsset as crate::CachedModel>::cache_key(request),
            false,
            true,
            true,
            || decode_fn(request),
            cancelled,
        );
        if result.is_err() && !future_warm.is_empty() {
            future_warm.clear();
            result = self.load_model_with_lease(
                || <model_asset::ModelAsset as crate::CachedModel>::cache_key(request),
                false,
                true,
                true,
                || decode_fn(request),
                cancelled,
            );
        }
        if let Ok((model, _)) = &result {
            use crate::CachedModel;
            future_warm.retain(|lease| match &**lease {
                UnifiedAsset::Model(m) => !m.shares_storage(model),
                _ => true,
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rrrah_core::{
        CfaColor, CfaPattern, LevelGrid, Orientation, Photometric, RasterColorSpace, RasterPixels,
        RawMetadata, WhiteLevel,
    };
    use rrrah_decode::DecodeRequest;

    use super::*;

    fn test_mosaic(pixels: usize, budget: &MemoryBudget) -> DecodedMosaic {
        let mosaic = DecodedMosaic::new(
            RawMetadata {
                make: "Test".into(),
                model: "Unified".into(),
                width: pixels as u32,
                height: 1,
                components_per_pixel: 1,
                bits_per_sample: 14,
                photometric: Photometric::Cfa,
                cfa: Some(CfaPattern {
                    width: 2,
                    height: 2,
                    cells: vec![CfaColor::Red, CfaColor::Green, CfaColor::Green, CfaColor::Blue],
                }),
                black_level: LevelGrid {
                    width: 1,
                    height: 1,
                    components: 1,
                    values: vec![0.0],
                },
                white_level: WhiteLevel(vec![16_383.0]),
                white_balance: [1.0, 1.0, 1.0, 1.0],
                xyz_to_camera: [[0.0; 3]; 4],
                active_area: None,
                crop_area: None,
                orientation: Orientation::Normal,
            },
            Arc::new(vec![7_u16; pixels]),
        )
        .unwrap();
        mosaic.try_manage_pixels(budget).unwrap()
    }

    fn test_raster(pixels: usize, budget: &MemoryBudget) -> DecodedRaster {
        DecodedRaster::new(
            pixels as u32,
            1,
            RasterPixels::Rgba8(Arc::new(vec![11_u8; pixels * 4]).into()),
            RasterColorSpace::Srgb,
        )
        .unwrap()
        .try_manage_pixels(budget)
        .unwrap()
    }

    fn raster_key(id: u8) -> UnifiedKey {
        UnifiedKey::Raster((
            std::path::PathBuf::from(format!("raster-{id}.png")),
            1,
            1,
            [id; 32],
            0,
            None,
            false,
            false,
            false,
            None,
            None,
            (None, None, None, None, false, None),
        ))
    }

    fn test_model(budget: &MemoryBudget) -> (UnifiedKey, model_asset::ModelAsset) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-triangle.off");
        let mut req = DecodeRequest::new(path);
        req.memory_budget = Some(budget.clone());
        let asset = model_asset::ModelAsset::decode(&req).unwrap();
        let key =
            UnifiedKey::Model(<model_asset::ModelAsset as crate::CachedModel>::cache_key(&req).unwrap());
        (key, asset)
    }

    fn mosaic_key(id: u8) -> CacheKey {
        CacheKey::for_mosaic(
            &rrrah_cache::SourceFingerprint {
                file_size: 1,
                modified_ns: 0,
                sampled_blake3: [id; 32],
            },
            0,
        )
    }

    #[test]
    fn unified_cache_evicts_globally_across_raw_raster_and_model_in_lru_order() {
        let budget = MemoryBudget::new(1024 * 1024);
        let mut cache = UnifiedAssetCache::new(
            None,
            false,
            CacheLimits {
                max_bytes: 1024 * 1024,
                max_entries: Some(2),
                ttl: None,
            },
            None,
            Some(&budget),
        );

        let raw_key = UnifiedKey::Mosaic(mosaic_key(1));
        let ras_key = raster_key(2);
        let (mod_key, mod_asset) = test_model(&budget);

        assert!(cache.insert(raw_key.clone(), UnifiedAsset::Mosaic(test_mosaic(8, &budget))));
        assert!(cache.insert(ras_key.clone(), UnifiedAsset::Raster(test_raster(4, &budget))));
        assert_eq!(cache.len(), 2);

        // Touch RAW so Raster becomes the globally oldest entry across pools.
        assert!(cache.get_mosaic_resident(&mosaic_key(1)).is_some());

        // Inserting a Model must evict Raster (not RAW) from the shared LRU.
        assert!(cache.insert(mod_key.clone(), UnifiedAsset::Model(mod_asset)));
        assert_eq!(cache.len(), 2);
        assert!(
            cache.get_lease(&raw_key).is_some(),
            "RAW was touched more recently"
        );
        assert!(
            cache.get_lease(&ras_key).is_none(),
            "oldest Raster should be evicted"
        );
        assert!(
            cache.get_lease(&mod_key).is_some(),
            "newly inserted Model stays resident"
        );

        drop(cache);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn visible_pin_automatically_releases_previous_asset_family() {
        let budget = MemoryBudget::new(1024 * 1024);
        let mut cache = UnifiedAssetCache::new(
            None,
            false,
            CacheLimits {
                max_bytes: 1024 * 1024,
                max_entries: Some(1),
                ttl: None,
            },
            None,
            Some(&budget),
        );

        let raw_key = UnifiedKey::Mosaic(mosaic_key(10));
        let ras_key = raster_key(20);
        let (mod_key, mod_asset) = test_model(&budget);

        assert!(cache.insert_mosaic_visible(mosaic_key(10), test_mosaic(4, &budget)));
        assert_eq!(cache.visible_key(), Some(&raw_key));

        // Transitioning RAW -> Raster at count=1 automatically unpins RAW and admits Raster.
        assert!(cache.insert_visible(ras_key.clone(), UnifiedAsset::Raster(test_raster(4, &budget))));
        assert_eq!(cache.visible_key(), Some(&ras_key));
        assert!(cache.get_lease(&raw_key).is_none());

        // Transitioning Raster -> Model automatically unpins Raster and admits Model.
        assert!(cache.insert_visible(mod_key.clone(), UnifiedAsset::Model(mod_asset)));
        assert_eq!(cache.visible_key(), Some(&mod_key));
        assert!(cache.get_lease(&ras_key).is_none());

        drop(cache);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn single_swap_worker_spills_and_restores_all_three_asset_families() {
        let budget = MemoryBudget::new(4 * 1024 * 1024);
        let swap_dir = tempfile::tempdir().unwrap();
        let mut cache = UnifiedAssetCache::new(
            Some(swap_dir.path()),
            false,
            CacheLimits {
                max_bytes: 4 * 1024 * 1024,
                max_entries: Some(1),
                ttl: None,
            },
            Some(ImageSwapConfig {
                limits: CacheLimits::bytes(4 * 1024 * 1024),
                queue_bytes: 4 * 1024 * 1024,
                queue_count: 4,
                restore_bytes: 4 * 1024 * 1024,
            }),
            Some(&budget),
        );

        let raw_key = UnifiedKey::Mosaic(mosaic_key(3));
        let ras_key = raster_key(4);
        let (mod_key, mod_asset) = test_model(&budget);

        let raw_val = UnifiedAsset::Mosaic(test_mosaic(8, &budget));
        let ras_val = UnifiedAsset::Raster(test_raster(4, &budget));
        let mod_val = UnifiedAsset::Model(mod_asset);

        assert!(cache.enqueue_swap(raw_key.clone(), raw_val));
        assert!(cache.enqueue_swap(ras_key.clone(), ras_val));
        assert!(cache.enqueue_swap(mod_key.clone(), mod_val));
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(budget.used(), 0);

        let raw_out = cache.try_get_mode(&raw_key, false, || false).unwrap().unwrap();
        assert!(matches!(raw_out, UnifiedAsset::Mosaic(_)));
        let ras_out = cache.try_get_mode(&ras_key, false, || false).unwrap().unwrap();
        assert!(matches!(ras_out, UnifiedAsset::Raster(_)));
        let mod_out = cache.try_get_mode(&mod_key, false, || false).unwrap().unwrap();
        assert!(matches!(mod_out, UnifiedAsset::Model(_)));

        assert_eq!(cache.swap().unwrap().stats().reads, 3);
        assert_eq!(cache.swap().unwrap().stats().errors, 0);

        drop((raw_out, ras_out, mod_out, cache));
        assert_eq!(budget.used(), 0);
    }
}
