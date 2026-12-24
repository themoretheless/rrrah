//! Paged GPU tile residency, page-table indirection, and persistent staging
//! ring for rendering RAW mosaics strictly below the full-frame atlas budget.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use thiserror::Error;

use crate::ViewParameters;

/// Sentinel stored in the GPU `page_table` buffer for tiles that are not
/// currently resident in any physical `D2Array` layer.
pub const INVALID_TILE_SLOT: u32 = u32::MAX;

/// Minimum segment count for the persistent upload staging ring.
pub const MIN_STAGING_RING_SEGMENTS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileCoord {
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    Free,
    Resident {
        tile: TileCoord,
        generation: u64,
        slot_generation: u64,
        pinned: bool,
        protected: bool,
        access_tick: u64,
        last_submission: u64,
    },
    EvictPending {
        retire_submission: u64,
        slot_generation: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagingSegmentState {
    Free,
    Reserved,
    Submitted { submission_id: u64 },
    DeviceLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FenceProgress {
    pub completed_submission: u64,
    pub retired_staging_segments: usize,
    pub retired_slots: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagedMosaicPlan {
    pub tile_size: u32,
    pub tile_halo: u32,
    pub texture_extent: u32,
    pub tile_grid: [u32; 2],
    pub logical_tile_count: u32,
    pub slot_capacity: u32,
    pub full_frame_atlas_bytes: u64,
    pub resident_pool_bytes: u64,
    pub page_table_bytes: u64,
    pub staging_ring_bytes: u64,
    pub staging_segments: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResidencyStepStats {
    pub visible_tiles: usize,
    pub uploaded_tiles: usize,
    pub cache_hits: usize,
    pub evicted_tiles: usize,
    pub resident_slots: usize,
    pub slot_capacity: u32,
    pub resident_bytes: u64,
    pub staging_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResidencySnapshot {
    pub slot_capacity: u32,
    pub resident_slots: usize,
    pub evict_pending_slots: usize,
    pub pinned_slots: usize,
    pub staging_segments: usize,
    pub free_staging_segments: usize,
    pub resident_bytes: u64,
    pub staging_bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub stale_drops: u64,
    pub device_lost: bool,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ResidencyError {
    #[error("invalid paged tile grid")]
    InvalidGrid,
    #[error("GPU budget too small for paged residency: need {required} bytes, have {available} bytes")]
    BudgetTooSmall { required: u64, available: u64 },
    #[error("all {slot_capacity} residency slots are pinned ({pinned} pinned)")]
    PoolExhausted { slot_capacity: u32, pinned: usize },
    #[error("evicted slot is awaiting GPU submission fence {retire_submission}")]
    AwaitingFence { retire_submission: u64 },
    #[error("all {segments} staging ring segments are in use")]
    StagingRingBusy { segments: usize },
    #[error("stale residency generation {requested} < current {current}")]
    StaleGeneration { requested: u64, current: u64 },
    #[error("tile ({tile:?}) is outside grid {grid:?}")]
    TileOutOfBounds { tile: TileCoord, grid: [u32; 2] },
    #[error("tile payload has {actual} samples, expected {expected}")]
    TileSampleCountMismatch { expected: usize, actual: usize },
    #[error("RAW renderer is not in paged residency mode")]
    NotPagedMode,
    #[error("GPU residency state invalidated by device loss")]
    DeviceLost,
}

/// Persistent upload staging ring with explicit fence-gated segment reuse.
#[derive(Debug)]
pub struct StagingRing {
    segments: Vec<StagingSegmentState>,
    row_pitch: u32,
    segment_bytes: u64,
    total_bytes: u64,
    next_submission: u64,
    completed: Arc<AtomicU64>,
    device_lost: bool,
}

impl StagingRing {
    pub fn new(segment_count: usize, texture_extent: u32) -> Result<Self, ResidencyError> {
        if segment_count < MIN_STAGING_RING_SEGMENTS || texture_extent == 0 {
            return Err(ResidencyError::InvalidGrid);
        }
        let row_bytes = u64::from(texture_extent)
            .checked_mul(2)
            .ok_or(ResidencyError::InvalidGrid)?;
        let align = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let row_pitch_u64 = row_bytes
            .div_ceil(align)
            .checked_mul(align)
            .ok_or(ResidencyError::InvalidGrid)?;
        let row_pitch = u32::try_from(row_pitch_u64).map_err(|_| ResidencyError::InvalidGrid)?;
        let segment_bytes = row_pitch_u64
            .checked_mul(u64::from(texture_extent))
            .ok_or(ResidencyError::InvalidGrid)?;
        let total_bytes = segment_bytes
            .checked_mul(segment_count as u64)
            .ok_or(ResidencyError::InvalidGrid)?;
        Ok(Self {
            segments: vec![StagingSegmentState::Free; segment_count],
            row_pitch,
            segment_bytes,
            total_bytes,
            next_submission: 1,
            completed: Arc::new(AtomicU64::new(0)),
            device_lost: false,
        })
    }

    #[must_use]
    pub const fn row_pitch(&self) -> u32 {
        self.row_pitch
    }

    #[must_use]
    pub const fn segment_bytes(&self) -> u64 {
        self.segment_bytes
    }

    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    #[must_use]
    pub fn free_count(&self) -> usize {
        self.segments
            .iter()
            .filter(|state| matches!(state, StagingSegmentState::Free))
            .count()
    }

    #[must_use]
    pub fn completed_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.completed)
    }

    #[must_use]
    pub fn completed_submission(&self) -> u64 {
        self.completed.load(Ordering::Acquire)
    }

    pub fn try_reserve(&mut self) -> Result<(usize, u64), ResidencyError> {
        if self.device_lost {
            return Err(ResidencyError::DeviceLost);
        }
        let Some((idx, state)) = self
            .segments
            .iter_mut()
            .enumerate()
            .find(|(_, state)| matches!(state, StagingSegmentState::Free))
        else {
            return Err(ResidencyError::StagingRingBusy {
                segments: self.segments.len(),
            });
        };
        *state = StagingSegmentState::Reserved;
        Ok((idx, idx as u64 * self.segment_bytes))
    }

    pub fn release_reserved(&mut self, idx: usize) {
        if let Some(state) = self.segments.get_mut(idx)
            && matches!(state, StagingSegmentState::Reserved)
        {
            *state = StagingSegmentState::Free;
        }
    }

    pub fn next_submission_id(&mut self) -> u64 {
        let id = self.next_submission;
        self.next_submission = self.next_submission.saturating_add(1);
        id
    }

    pub fn mark_submitted(&mut self, idx: usize, submission_id: u64) {
        if let Some(state) = self.segments.get_mut(idx)
            && !self.device_lost
        {
            *state = StagingSegmentState::Submitted { submission_id };
        }
    }

    pub fn retire_completed(&mut self) -> usize {
        if self.device_lost {
            return 0;
        }
        let completed = self.completed_submission();
        let mut retired = 0_usize;
        for state in &mut self.segments {
            if let StagingSegmentState::Submitted { submission_id } = *state
                && submission_id <= completed
            {
                *state = StagingSegmentState::Free;
                retired += 1;
            }
        }
        retired
    }

    pub fn mark_device_lost(&mut self) {
        self.device_lost = true;
        self.segments.fill(StagingSegmentState::DeviceLost);
    }

    #[must_use]
    pub const fn is_device_lost(&self) -> bool {
        self.device_lost
    }
}

/// Fixed-capacity logical-to-physical tile page table with probation/protected
/// LRU eviction, visible-tile pinning, and fence-before-reuse protection.
#[derive(Debug)]
pub struct TileResidencyTable {
    grid: [u32; 2],
    slots: Vec<SlotState>,
    page_table: Vec<u32>,
    tile_to_slot: HashMap<TileCoord, u32>,
    current_generation: u64,
    next_slot_generation: u64,
    tick: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    stale_drops: u64,
    device_lost: bool,
}

impl TileResidencyTable {
    pub fn new(grid: [u32; 2], slot_count: u32) -> Result<Self, ResidencyError> {
        let logical = usize::try_from(
            u64::from(grid[0])
                .checked_mul(u64::from(grid[1]))
                .ok_or(ResidencyError::InvalidGrid)?,
        )
        .map_err(|_| ResidencyError::InvalidGrid)?;
        if grid[0] == 0 || grid[1] == 0 || slot_count == 0 {
            return Err(ResidencyError::InvalidGrid);
        }
        let slots_len = usize::try_from(slot_count).map_err(|_| ResidencyError::InvalidGrid)?;
        Ok(Self {
            grid,
            slots: vec![SlotState::Free; slots_len],
            page_table: vec![INVALID_TILE_SLOT; logical],
            tile_to_slot: HashMap::new(),
            current_generation: 0,
            next_slot_generation: 1,
            tick: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            stale_drops: 0,
            device_lost: false,
        })
    }

    #[must_use]
    pub const fn grid(&self) -> [u32; 2] {
        self.grid
    }

    #[must_use]
    pub fn slot_capacity(&self) -> u32 {
        self.slots.len() as u32
    }

    #[must_use]
    pub fn page_table(&self) -> &[u32] {
        &self.page_table
    }

    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.tile_to_slot.len()
    }

    #[must_use]
    pub fn evict_pending_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| matches!(slot, SlotState::EvictPending { .. }))
            .count()
    }

    #[must_use]
    pub fn pinned_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| matches!(slot, SlotState::Resident { pinned: true, .. }))
            .count()
    }

    #[must_use]
    pub fn slot_state(&self, slot: u32) -> Option<SlotState> {
        self.slots.get(slot as usize).copied()
    }

    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    #[must_use]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    #[must_use]
    pub const fn evictions(&self) -> u64 {
        self.evictions
    }

    #[must_use]
    pub const fn stale_drops(&self) -> u64 {
        self.stale_drops
    }

    #[must_use]
    pub const fn is_device_lost(&self) -> bool {
        self.device_lost
    }

    fn logical_index(&self, tile: TileCoord) -> Result<usize, ResidencyError> {
        if tile.x >= self.grid[0] || tile.y >= self.grid[1] {
            return Err(ResidencyError::TileOutOfBounds {
                tile,
                grid: self.grid,
            });
        }
        Ok((tile.y * self.grid[0] + tile.x) as usize)
    }

    pub fn begin_generation(&mut self, generation: u64) -> Result<(), ResidencyError> {
        if self.device_lost {
            return Err(ResidencyError::DeviceLost);
        }
        if generation < self.current_generation {
            self.stale_drops = self.stale_drops.saturating_add(1);
            return Err(ResidencyError::StaleGeneration {
                requested: generation,
                current: self.current_generation,
            });
        }
        if generation > self.current_generation {
            self.current_generation = generation;
            for slot in &mut self.slots {
                if let SlotState::Resident { pinned, .. } = slot {
                    *pinned = false;
                }
            }
        }
        Ok(())
    }

    pub fn set_pinned(&mut self, visible: &[TileCoord]) {
        let visible_set: HashSet<TileCoord> = visible.iter().copied().collect();
        for slot in &mut self.slots {
            if let SlotState::Resident { tile, pinned, .. } = slot {
                *pinned = visible_set.contains(tile);
            }
        }
    }

    pub fn lookup_and_touch(&mut self, tile: TileCoord) -> Option<u32> {
        let slot_idx = *self.tile_to_slot.get(&tile)?;
        if let Some(SlotState::Resident {
            protected,
            access_tick,
            ..
        }) = self.slots.get_mut(slot_idx as usize)
        {
            self.tick = self.tick.saturating_add(1);
            *protected = true;
            *access_tick = self.tick;
            self.hits = self.hits.saturating_add(1);
            Some(slot_idx)
        } else {
            None
        }
    }

    pub fn retire_completed(&mut self, completed_submission: u64) -> usize {
        if self.device_lost {
            return 0;
        }
        let mut retired = 0_usize;
        for slot in &mut self.slots {
            if let SlotState::EvictPending {
                retire_submission, ..
            } = *slot
                && retire_submission <= completed_submission
            {
                *slot = SlotState::Free;
                retired += 1;
            }
        }
        retired
    }

    pub fn acquire_slot(
        &mut self,
        tile: TileCoord,
        generation: u64,
        submission_id: u64,
        completed_submission: u64,
        viewport_center: TileCoord,
    ) -> Result<(u32, bool), ResidencyError> {
        if self.device_lost {
            return Err(ResidencyError::DeviceLost);
        }
        let logical = self.logical_index(tile)?;
        self.begin_generation(generation)?;
        self.retire_completed(completed_submission);

        if let Some(&existing_slot) = self.tile_to_slot.get(&tile) {
            if let Some(SlotState::Resident {
                generation: slot_gen,
                pinned,
                protected,
                access_tick,
                last_submission,
                ..
            }) = self.slots.get_mut(existing_slot as usize)
            {
                self.tick = self.tick.saturating_add(1);
                *slot_gen = generation;
                *pinned = true;
                *protected = true;
                *access_tick = self.tick;
                *last_submission = submission_id;
                return Ok((existing_slot, false));
            }
        }

        self.misses = self.misses.saturating_add(1);

        let (slot_idx, evicted) =
            if let Some(free_idx) = self.slots.iter().position(|slot| matches!(slot, SlotState::Free)) {
                (free_idx, false)
            } else {
                let mut best: Option<(usize, bool, u64)> = None;
                let now = self.tick;
                for (idx, state) in self.slots.iter().enumerate() {
                    if let SlotState::Resident {
                        tile: victim_tile,
                        pinned: false,
                        protected,
                        access_tick,
                        ..
                    } = *state
                    {
                        let age = now.saturating_sub(access_tick);
                        let dist = u64::from(manhattan(victim_tile, viewport_center));
                        let score = age.saturating_mul(4).saturating_add(dist.saturating_mul(2));
                        let replace = match best {
                            None => true,
                            Some((_, best_protected, best_score)) => {
                                if protected != best_protected {
                                    !protected
                                } else {
                                    score > best_score
                                }
                            }
                        };
                        if replace {
                            best = Some((idx, protected, score));
                        }
                    }
                }
                let Some((victim_idx, _, _)) = best else {
                    return Err(ResidencyError::PoolExhausted {
                        slot_capacity: self.slot_capacity(),
                        pinned: self.pinned_count(),
                    });
                };
                let SlotState::Resident {
                    tile: victim_tile,
                    slot_generation,
                    last_submission,
                    ..
                } = self.slots[victim_idx]
                else {
                    unreachable!("best victim is guaranteed resident and unpinned");
                };
                let victim_logical = (victim_tile.y * self.grid[0] + victim_tile.x) as usize;
                self.page_table[victim_logical] = INVALID_TILE_SLOT;
                self.tile_to_slot.remove(&victim_tile);
                self.evictions = self.evictions.saturating_add(1);

                if last_submission > completed_submission {
                    self.slots[victim_idx] = SlotState::EvictPending {
                        retire_submission: last_submission,
                        slot_generation,
                    };
                    return Err(ResidencyError::AwaitingFence {
                        retire_submission: last_submission,
                    });
                }
                (victim_idx, true)
            };

        let slot_generation = self.next_slot_generation;
        self.next_slot_generation = self.next_slot_generation.saturating_add(1);
        self.tick = self.tick.saturating_add(1);
        self.slots[slot_idx] = SlotState::Resident {
            tile,
            generation,
            slot_generation,
            pinned: true,
            protected: false,
            access_tick: self.tick,
            last_submission: submission_id,
        };
        let slot_u32 = slot_idx as u32;
        self.page_table[logical] = slot_u32;
        self.tile_to_slot.insert(tile, slot_u32);
        Ok((slot_u32, evicted))
    }

    pub fn mark_slot_submission(&mut self, slot: u32, submission_id: u64) {
        if let Some(SlotState::Resident { last_submission, .. }) = self.slots.get_mut(slot as usize) {
            *last_submission = submission_id;
        }
    }

    pub fn mark_device_lost(&mut self) {
        self.device_lost = true;
        self.page_table.fill(INVALID_TILE_SLOT);
        self.tile_to_slot.clear();
        self.slots.fill(SlotState::Free);
    }
}

fn manhattan(a: TileCoord, b: TileCoord) -> u32 {
    a.x.abs_diff(b.x).saturating_add(a.y.abs_diff(b.y))
}

fn inverse_orientation(uv: [f32; 2], orientation: u32) -> [f32; 2] {
    match orientation {
        1 => [1.0 - uv[0], uv[1]],
        2 => [1.0 - uv[0], 1.0 - uv[1]],
        3 => [uv[0], 1.0 - uv[1]],
        4 => [uv[1], uv[0]],
        5 => [uv[1], 1.0 - uv[0]],
        6 => [1.0 - uv[1], 1.0 - uv[0]],
        7 => [1.0 - uv[1], uv[0]],
        _ => uv,
    }
}

/// Computes the visible logical tiles for `view` mirroring `raw_view.wgsl::fs_main`
/// geometry, sorted by Manhattan distance from the viewport center tile.
#[must_use]
pub fn visible_tiles_for_view(
    raw_size: [u32; 2],
    crop: rrrah_core::Rect,
    orientation: u32,
    tile_size: u32,
    tile_grid: [u32; 2],
    view: ViewParameters,
) -> (Vec<TileCoord>, TileCoord) {
    if raw_size[0] == 0
        || raw_size[1] == 0
        || crop.width == 0
        || crop.height == 0
        || tile_size == 0
        || tile_grid[0] == 0
        || tile_grid[1] == 0
    {
        return (Vec::new(), TileCoord { x: 0, y: 0 });
    }
    let viewport = [view.viewport[0].max(1.0), view.viewport[1].max(1.0)];
    let swaps = orientation >= 4;
    let oriented_size = if swaps {
        [crop.height as f32, crop.width as f32]
    } else {
        [crop.width as f32, crop.height as f32]
    };
    let available = [(viewport[0] - 32.0).max(1.0), (viewport[1] - 32.0).max(1.0)];
    let fit_scale = (available[0] / oriented_size[0]).min(available[1] / oriented_size[1]);
    let zoom = if view.zoom.is_finite() {
        view.zoom.clamp(0.02, 128.0)
    } else {
        1.0
    };
    let scale = (fit_scale * zoom).max(1e-6);
    let display_size = [oriented_size[0] * scale, oriented_size[1] * scale];
    let pan = [
        if view.pan[0].is_finite() { view.pan[0] } else { 0.0 },
        if view.pan[1].is_finite() { view.pan[1] } else { 0.0 },
    ];
    let image_center = [0.5 * viewport[0] + pan[0], 0.5 * viewport[1] + pan[1]];

    let u0 = ((0.0 - image_center[0]) / display_size[0] + 0.5).clamp(0.0, 1.0);
    let u1 = ((viewport[0] - image_center[0]) / display_size[0] + 0.5).clamp(0.0, 1.0);
    let v0 = ((0.0 - image_center[1]) / display_size[1] + 0.5).clamp(0.0, 1.0);
    let v1 = ((viewport[1] - image_center[1]) / display_size[1] + 0.5).clamp(0.0, 1.0);

    if u1 <= u0 || v1 <= v0 {
        return (Vec::new(), TileCoord { x: 0, y: 0 });
    }

    let mut raw_min_x = f32::INFINITY;
    let mut raw_min_y = f32::INFINITY;
    let mut raw_max_x = f32::NEG_INFINITY;
    let mut raw_max_y = f32::NEG_INFINITY;
    for corner in [[u0, v0], [u1, v0], [u0, v1], [u1, v1]] {
        let raw_uv = inverse_orientation(corner, orientation);
        let rx = crop.x as f32 + raw_uv[0] * crop.width as f32 - 0.5;
        let ry = crop.y as f32 + raw_uv[1] * crop.height as f32 - 0.5;
        raw_min_x = raw_min_x.min(rx);
        raw_min_y = raw_min_y.min(ry);
        raw_max_x = raw_max_x.max(rx);
        raw_max_y = raw_max_y.max(ry);
    }

    let footprint = (1.0 / scale).max(1.0);
    let margin = if footprint >= 2.0 {
        footprint.ceil() + 2.0
    } else {
        1.0
    };
    let max_x = (raw_size[0] - 1) as f32;
    let max_y = (raw_size[1] - 1) as f32;
    let rx0 = (raw_min_x - margin).clamp(0.0, max_x).floor() as u32;
    let ry0 = (raw_min_y - margin).clamp(0.0, max_y).floor() as u32;
    let rx1 = (raw_max_x + margin).clamp(0.0, max_x).ceil() as u32;
    let ry1 = (raw_max_y + margin).clamp(0.0, max_y).ceil() as u32;

    let tx0 = (rx0 / tile_size).min(tile_grid[0] - 1);
    let ty0 = (ry0 / tile_size).min(tile_grid[1] - 1);
    let tx1 = (rx1 / tile_size).min(tile_grid[0] - 1);
    let ty1 = (ry1 / tile_size).min(tile_grid[1] - 1);

    let center_raw = inverse_orientation([(u0 + u1) * 0.5, (v0 + v1) * 0.5], orientation);
    let cx = (crop.x as f32 + center_raw[0] * crop.width as f32 - 0.5).clamp(0.0, max_x) as u32;
    let cy = (crop.y as f32 + center_raw[1] * crop.height as f32 - 0.5).clamp(0.0, max_y) as u32;
    let center = TileCoord {
        x: (cx / tile_size).min(tile_grid[0] - 1),
        y: (cy / tile_size).min(tile_grid[1] - 1),
    };

    let mut tiles = Vec::with_capacity(((ty1 - ty0 + 1) * (tx1 - tx0 + 1)) as usize);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            tiles.push(TileCoord { x: tx, y: ty });
        }
    }
    tiles.sort_by_key(|tile| (manhattan(*tile, center), tile.y, tile.x));
    (tiles, center)
}

#[derive(Debug)]
pub(crate) struct GpuPagedState {
    pub(crate) table: TileResidencyTable,
    pub(crate) staging: StagingRing,
    pub(crate) staging_buffer: wgpu::Buffer,
    pub(crate) page_table_buffer: wgpu::Buffer,
    pub(crate) _black_grid_buffer: Option<wgpu::Buffer>,
    pub(crate) tile_size: u32,
    pub(crate) tile_halo: u32,
    pub(crate) texture_extent: u32,
    pub(crate) raw_size: [u32; 2],
    pub(crate) crop: rrrah_core::Rect,
    pub(crate) orientation_code: u32,
    pub(crate) gpu_reservation: Option<Arc<rrrah_core::Reservation>>,
    pub(crate) staging_reservation: Option<Arc<rrrah_core::Reservation>>,
    pub(crate) resident_bytes: u64,
    pub(crate) staging_bytes: u64,
}

impl GpuPagedState {
    pub(crate) fn snapshot(&self) -> ResidencySnapshot {
        ResidencySnapshot {
            slot_capacity: self.table.slot_capacity(),
            resident_slots: self.table.resident_count(),
            evict_pending_slots: self.table.evict_pending_count(),
            pinned_slots: self.table.pinned_count(),
            staging_segments: self.staging.segment_count(),
            free_staging_segments: self.staging.free_count(),
            resident_bytes: self.resident_bytes,
            staging_bytes: self.staging_bytes,
            hits: self.table.hits(),
            misses: self.table.misses(),
            evictions: self.table.evictions(),
            stale_drops: self.table.stale_drops(),
            device_lost: self.table.is_device_lost() || self.staging.is_device_lost(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_ring_transitions_backpressure_and_device_loss() {
        let mut ring = StagingRing::new(3, 260).unwrap();
        assert_eq!(ring.row_pitch(), 768);
        assert_eq!(ring.segment_bytes(), 768 * 260);
        assert_eq!(ring.total_bytes(), 3 * 768 * 260);
        assert_eq!(ring.free_count(), 3);

        let (s0, o0) = ring.try_reserve().unwrap();
        let (s1, o1) = ring.try_reserve().unwrap();
        let (s2, o2) = ring.try_reserve().unwrap();
        assert_eq!((s0, s1, s2), (0, 1, 2));
        assert_eq!(o1 - o0, ring.segment_bytes());
        assert_eq!(o2 - o1, ring.segment_bytes());
        assert_eq!(
            ring.try_reserve().unwrap_err(),
            ResidencyError::StagingRingBusy { segments: 3 }
        );

        let sub1 = ring.next_submission_id();
        let sub2 = ring.next_submission_id();
        ring.mark_submitted(s0, sub1);
        ring.mark_submitted(s1, sub2);
        ring.release_reserved(s2);
        assert_eq!(ring.free_count(), 1);

        ring.completed_handle().store(sub1, Ordering::Release);
        assert_eq!(ring.retire_completed(), 1);
        assert_eq!(ring.free_count(), 2);

        ring.mark_device_lost();
        assert!(ring.is_device_lost());
        assert_eq!(ring.try_reserve().unwrap_err(), ResidencyError::DeviceLost);
    }

    #[test]
    fn residency_table_evicts_probation_protects_pinned_and_enforces_fence_before_reuse() {
        let mut table = TileResidencyTable::new([4, 4], 4).unwrap();
        let center = TileCoord { x: 0, y: 0 };
        table.begin_generation(1).unwrap();

        // Fill all 4 slots with submission IDs 1..=4.
        let mut slots = Vec::new();
        for i in 0..4_u32 {
            let tile = TileCoord { x: i, y: 0 };
            let (slot, evicted) = table.acquire_slot(tile, 1, u64::from(i + 1), 0, center).unwrap();
            assert!(!evicted);
            slots.push(slot);
        }
        assert_eq!(table.resident_count(), 4);

        // Stale generation is rejected and counted.
        assert_eq!(
            table.begin_generation(0).unwrap_err(),
            ResidencyError::StaleGeneration {
                requested: 0,
                current: 1
            }
        );
        assert_eq!(table.stale_drops(), 1);

        // All 4 slots are pinned -> pool exhausted.
        assert_eq!(
            table
                .acquire_slot(TileCoord { x: 0, y: 1 }, 1, 5, 4, center)
                .unwrap_err(),
            ResidencyError::PoolExhausted {
                slot_capacity: 4,
                pinned: 4
            }
        );

        // Touch (0,0) so it becomes protected; unpin (0,0) and (1,0).
        assert_eq!(table.lookup_and_touch(TileCoord { x: 0, y: 0 }), Some(slots[0]));
        table.begin_generation(2).unwrap();
        table.set_pinned(&[TileCoord { x: 2, y: 0 }, TileCoord { x: 3, y: 0 }]);

        // Eviction must pick probation (1,0) over protected (0,0), and refuse
        // reuse until its submission fence (2) completes.
        assert_eq!(
            table
                .acquire_slot(TileCoord { x: 0, y: 1 }, 2, 5, 1, center)
                .unwrap_err(),
            ResidencyError::AwaitingFence { retire_submission: 2 }
        );
        assert_eq!(table.evict_pending_count(), 1);
        assert_eq!(table.page_table()[1], INVALID_TILE_SLOT);
        assert_eq!(table.page_table()[0], slots[0]);

        // Once fence 2 completes, the evicted slot becomes Free and is reused.
        assert_eq!(table.retire_completed(2), 1);
        let (reused, evicted) = table
            .acquire_slot(TileCoord { x: 0, y: 1 }, 2, 5, 2, center)
            .unwrap();
        assert!(!evicted);
        assert_eq!(reused, slots[1]);
        assert_eq!(table.page_table()[4], reused);

        // Device loss clears page table and rejects subsequent admissions.
        table.mark_device_lost();
        assert!(table.page_table().iter().all(|&entry| entry == INVALID_TILE_SLOT));
        assert_eq!(
            table
                .acquire_slot(TileCoord { x: 0, y: 0 }, 3, 6, 6, center)
                .unwrap_err(),
            ResidencyError::DeviceLost
        );
    }

    #[test]
    fn visible_tiles_for_view_subsets_zoomed_frame_and_covers_all_orientations() {
        let raw_size = [1024, 1024];
        let crop = rrrah_core::Rect::new(0, 0, 1024, 1024);
        let grid = [4, 4];
        let center_view = ViewParameters {
            viewport: [256.0, 256.0],
            pan: [0.0, 0.0],
            zoom: 4.0,
            exposure_stops: 0.0,
        };
        let (tiles, _) = visible_tiles_for_view(raw_size, crop, 0, 256, grid, center_view);
        assert!(!tiles.is_empty());
        assert!(tiles.len() < 16, "expected strict subset, got {}", tiles.len());

        let panned_view = ViewParameters {
            pan: [320.0, 260.0],
            ..center_view
        };
        let (panned_tiles, _) = visible_tiles_for_view(raw_size, crop, 0, 256, grid, panned_view);
        assert_ne!(tiles, panned_tiles);
        assert!(panned_tiles.contains(&TileCoord { x: 0, y: 0 }));

        for orientation in 0..=7 {
            let (orient_tiles, center) =
                visible_tiles_for_view(raw_size, crop, orientation, 256, grid, panned_view);
            assert!(!orient_tiles.is_empty(), "orientation {orientation}");
            assert!(center.x < grid[0] && center.y < grid[1]);
            for tile in orient_tiles {
                assert!(
                    tile.x < grid[0] && tile.y < grid[1],
                    "orientation {orientation}: {tile:?}"
                );
            }
        }
    }
}
