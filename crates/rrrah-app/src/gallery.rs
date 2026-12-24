#![allow(dead_code)]
//! Folder gallery model and bounded thumbnail scheduling.
//!
//! The gallery deliberately keeps filesystem work off the winit thread.  The
//! UI owns `GalleryModel`; a worker can consume `ThumbnailJob`s and publish
//! `ThumbnailReady` messages without touching wgpu resources.

use crate::{
    cache_telemetry::{CacheTelemetry, PrefetchPhase},
    decode_gate::DecodeGate,
};
use crossbeam_channel::{Receiver, Sender, bounded};
use rrrah_cache::{CacheKey, SourceFingerprint};
use rrrah_decode::{DecodeRequest, GenerationToken, NativeRawDecoder, RawDecoder};
use std::{
    collections::BinaryHeap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

pub const THUMB_EDGE: u32 = 256;
/// Number of neighbours decoded ahead/behind the current frame.
pub const PREFETCH_BEHIND: usize = 2;
pub const PREFETCH_AHEAD: usize = 5;
#[derive(Debug, Clone, Copy)]
pub struct PrefetchWindow {
    pub behind: usize,
    pub ahead: usize,
}
impl Default for PrefetchWindow {
    fn default() -> Self {
        Self {
            behind: PREFETCH_BEHIND,
            ahead: PREFETCH_AHEAD,
        }
    }
}
const RAW_PREFETCH_FOREGROUND: u8 = 1 << 0;
const RAW_PREFETCH_STORE_ADMITTED: u8 = 1 << 1;

/// Direction of the most recent gallery navigation. The prefetch window is
/// biased toward the direction of travel: backward navigation swaps the
/// behind/ahead extents so revisited frames are warmed first.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum NavDirection {
    #[default]
    None,
    Forward,
    Backward,
}

impl NavDirection {
    /// `(behind, ahead)` prefetch extents for this direction of travel.
    fn window(self, configured: PrefetchWindow) -> (usize, usize) {
        match self {
            Self::None | Self::Forward => (configured.behind, configured.ahead),
            Self::Backward => (configured.ahead, configured.behind),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryItem {
    pub path: PathBuf,
    pub thumbnail: Option<PathBuf>,
}

#[derive(Debug, Default)]
pub struct GalleryModel {
    pub items: Vec<GalleryItem>,
    pub selected: usize,
}

impl GalleryModel {
    pub fn replace_folder(&mut self, folder: &Path) {
        self.items = scan_folder(folder)
            .into_iter()
            .map(|path| GalleryItem {
                path,
                thumbnail: None,
            })
            .collect();
        self.selected = 0;
    }

    pub fn select(&mut self, index: usize) -> Option<&Path> {
        if index < self.items.len() {
            self.selected = index;
            return Some(&self.items[index].path);
        }
        None
    }

    /// Prioritized jobs: caller should enqueue these before distant items.
    pub fn jobs(&self, center: usize, radius: usize) -> impl Iterator<Item = ThumbnailJob> + '_ {
        let start = if center < self.items.len() {
            center.saturating_sub(radius)
        } else {
            self.items.len()
        };
        let end = center
            .saturating_add(radius)
            .saturating_add(1)
            .min(self.items.len());
        (start..end).map(|index| ThumbnailJob {
            index,
            source: self.items[index].path.clone(),
            edge: THUMB_EDGE,
        })
    }

    /// Ordered window used by the background prefetcher: current, two frames
    /// behind, then five ahead. This keeps navigation latency low while
    /// bounding work.
    pub fn prefetch_jobs(&self, center: usize) -> Vec<ThumbnailJob> {
        if center >= self.items.len() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(PREFETCH_BEHIND + PREFETCH_AHEAD + 1);
        if center < self.items.len() {
            out.push(ThumbnailJob {
                index: center,
                source: self.items[center].path.clone(),
                edge: THUMB_EDGE,
            });
        }
        for delta in 1..=PREFETCH_BEHIND {
            let Some(index) = center.checked_sub(delta) else {
                break;
            };
            out.push(ThumbnailJob {
                index,
                source: self.items[index].path.clone(),
                edge: THUMB_EDGE,
            });
        }
        for (index, item) in self
            .items
            .iter()
            .enumerate()
            .take((center.saturating_add(PREFETCH_AHEAD + 1)).min(self.items.len()))
            .skip(center.saturating_add(1))
        {
            out.push(ThumbnailJob {
                index,
                source: item.path.clone(),
                edge: THUMB_EDGE,
            });
        }
        out
    }

    /// Build a deterministic, de-duplicated prefetch plan.  The selected item
    /// is always first, followed by the two previous frames and then five
    /// following frames. The plan is bounded to eight jobs and carries a
    /// generation token so stale worker results can
    /// be discarded after a folder switch.
    pub fn prefetch_plan(&self, center: usize, generation: u64) -> Vec<PrefetchJob> {
        if center >= self.items.len() {
            return Vec::new();
        }
        let mut indices = Vec::with_capacity(PREFETCH_AHEAD + PREFETCH_BEHIND + 1);
        indices.push(center);
        for delta in 1..=PREFETCH_BEHIND {
            if let Some(index) = center.checked_sub(delta) {
                indices.push(index);
            }
        }
        for delta in 1..=PREFETCH_AHEAD {
            if let Some(index) = center.checked_add(delta).filter(|&i| i < self.items.len()) {
                indices.push(index);
            }
        }
        indices
            .into_iter()
            .map(|index| PrefetchJob {
                generation,
                priority: u8::from(index != center),
                thumbnail: ThumbnailJob {
                    index,
                    source: self.items[index].path.clone(),
                    edge: THUMB_EDGE,
                },
            })
            .collect()
    }
}

#[cfg(test)]
thread_local! {
    static PREFETCH_CAPACITY_PROBE: std::cell::RefCell<Option<(bool, Sender<(usize, usize, usize)>)>> = const { std::cell::RefCell::new(None) };
}
#[derive(Debug)]
struct RawPrefetchCommand {
    generation: u64,
    paths: Vec<PathBuf>,
}

/// A single low-priority full-RAW cache warmer.
///
/// It intentionally retains no decoded mosaics: each neighbour is decoded,
/// written to the existing atomic disk cache, and dropped. This keeps RAM
/// bounded even for 50+ MP files while making later foreground opens a cache
/// read. A new selection replaces pending work and invalidates the in-flight
/// result before it can be persisted.
pub struct RawPrefetcher {
    worker: Option<thread::JoinHandle<()>>,
    lifetime: Arc<AtomicU64>,
    tx: Sender<RawPrefetchCommand>,
    pending: Receiver<RawPrefetchCommand>,
    generation: Arc<AtomicU64>,
    state: Arc<AtomicU8>,
    decode_gate: Arc<DecodeGate>,
    telemetry: Arc<CacheTelemetry>,
    enabled: bool,
    window: PrefetchWindow,
}

struct RawStoreAdmission {
    state: Arc<AtomicU8>,
}

impl RawStoreAdmission {
    fn try_acquire(state: &Arc<AtomicU8>) -> Option<Self> {
        state
            .compare_exchange(
                0,
                RAW_PREFETCH_STORE_ADMITTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| Self {
                state: Arc::clone(state),
            })
    }
}

impl Drop for RawStoreAdmission {
    fn drop(&mut self) {
        self.state
            .fetch_and(!RAW_PREFETCH_STORE_ADMITTED, Ordering::Release);
    }
}

impl Drop for RawPrefetcher {
    fn drop(&mut self) {
        self.state.fetch_or(RAW_PREFETCH_FOREGROUND, Ordering::AcqRel);
        self.lifetime.fetch_add(1, Ordering::AcqRel);
        while self.pending.try_recv().is_ok() {}
        let (disconnected, _) = bounded(1);
        drop(std::mem::replace(&mut self.tx, disconnected));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl RawPrefetcher {
    #[cfg(test)]
    pub fn new(
        cache_root: Option<PathBuf>,
        no_cache: bool,
        decode_gate: Arc<DecodeGate>,
        telemetry: Arc<CacheTelemetry>,
        window: PrefetchWindow,
    ) -> Self {
        Self::with_limits(
            cache_root,
            no_cache,
            decode_gate,
            telemetry,
            window,
            rrrah_cache::CacheLimits::bytes(rrrah_cache::DEFAULT_MAX_DISK_CACHE_BYTES),
        )
    }
    #[cfg(test)]
    pub fn with_limits(
        cache_root: Option<PathBuf>,
        no_cache: bool,
        decode_gate: Arc<DecodeGate>,
        telemetry: Arc<CacheTelemetry>,
        window: PrefetchWindow,
        limits: rrrah_cache::CacheLimits,
    ) -> Self {
        Self::with_budget(cache_root, no_cache, decode_gate, telemetry, window, limits, None)
    }
    pub fn with_budget(
        cache_root: Option<PathBuf>,
        no_cache: bool,
        decode_gate: Arc<DecodeGate>,
        telemetry: Arc<CacheTelemetry>,
        window: PrefetchWindow,
        limits: rrrah_cache::CacheLimits,
        managed_budget: Option<rrrah_cache::MemoryBudget>,
    ) -> Self {
        #[cfg(test)]
        let capacity_probe = PREFETCH_CAPACITY_PROBE.with(|probe| probe.borrow().clone());
        let (tx, commands) = bounded::<RawPrefetchCommand>(1);
        let pending = commands.clone();
        let lifetime = Arc::new(AtomicU64::new(0));
        let worker_lifetime = GenerationToken::new(Arc::clone(&lifetime), 0);
        let generation = decode_gate.speculative_generation();
        let state = Arc::new(AtomicU8::new(0));
        let mut enabled = cache_root.is_some() && !no_cache;
        let mut worker = None;

        if let Some(cache_root) = cache_root.filter(|_| !no_cache) {
            let worker_generation = Arc::clone(&generation);
            let worker_state = Arc::clone(&state);
            let worker_gate = Arc::clone(&decode_gate);
            let worker_telemetry = Arc::clone(&telemetry);
            let spawn = thread::Builder::new()
                .name("rrrah-raw-prefetch".into())
                .spawn(move || {
                    let cache = rrrah_cache::DiskMosaicCache::with_max_bytes(cache_root, limits.max_bytes)
                        .with_max_entries(limits.max_entries)
                        .with_ttl(limits.ttl);
                    while let Ok(command) = commands.recv() {
                        let token = GenerationToken::new(Arc::clone(&worker_generation), command.generation)
                            .combine(&worker_lifetime);
                        let mut protected = Vec::new();
                        #[cfg(test)]
                        if let Some((eager, observer)) = &capacity_probe {
                            if *eager {
                                protected.try_reserve_exact(command.paths.len()).unwrap();
                            }
                            observer
                                .send((
                                    command.paths.len(),
                                    protected.capacity(),
                                    std::mem::size_of::<CacheKey>(),
                                ))
                                .unwrap();
                        }
                        let mut protected_keys = std::collections::HashSet::new();
                        let mut checked_paths = std::collections::HashSet::new();
                        // Do not let the lower-priority tail of this plan evict
                        // the neighbours we just warmed in a count-limited cache.
                        for path in command.paths {
                            // Count limits constrain retained neighbours, not attempts.
                            // A missing/failed closest file must not consume the slot
                            // intended for the next usable neighbour.
                            if protected.len() >= limits.max_entries.unwrap_or(usize::MAX) {
                                break;
                            }
                            worker_telemetry.set_prefetch_phase(command.generation, PrefetchPhase::Checking);
                            while worker_state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND != 0 {
                                if token.is_cancelled() {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(10));
                            }
                            if token.is_cancelled() {
                                break;
                            }
                            // Avoid hashing a large identical path again within one plan.
                            // Separate paths still resolve content identity independently.
                            if !checked_paths.insert(path.clone()) {
                                worker_telemetry.record_prefetch_skipped(command.generation);
                                continue;
                            }
                            let Ok(fingerprint) =
                                SourceFingerprint::from_path_with_cancel(&path, || token.is_cancelled())
                            else {
                                if token.is_cancelled() {
                                    break;
                                }
                                worker_telemetry.record_prefetch_failure(command.generation);
                                continue;
                            };
                            let mut recipe_request = DecodeRequest::new(&path);
                            recipe_request.cancellation = Some(token.clone());
                            match rrrah_decode::image_source_kind(&recipe_request) {
                                Ok(rrrah_decode::ImageSourceKind::Raster) => {
                                    worker_telemetry.record_prefetch_skipped(command.generation);
                                    continue;
                                }
                                Ok(rrrah_decode::ImageSourceKind::Sensor) => {}
                                Err(_) => {
                                    worker_telemetry.record_prefetch_failure(command.generation);
                                    continue;
                                }
                            }
                            recipe_request.memory_budget = managed_budget.clone();
                            let Ok(recipe) = NativeRawDecoder.mosaic_recipe(&recipe_request) else {
                                worker_telemetry.record_prefetch_failure(command.generation);
                                continue;
                            };
                            let key = CacheKey::for_mosaic_recipe(&fingerprint, 0, recipe);
                            // Repeated paths/recipes share membership, not count slots.
                            if protected_keys.contains(&key) {
                                worker_telemetry.record_prefetch_skipped(command.generation);
                                continue;
                            }
                            if cache.contains(key) {
                                // `contains` is only a presence probe. The HUD
                                // labels this PRESENT rather than HIT because
                                // checksum validation happens on foreground load.
                                worker_telemetry.record_prefetch_cached(command.generation);
                                protected_keys.insert(key);
                                protected.push(key);
                                continue;
                            }
                            let cancelled = || {
                                token.is_cancelled()
                                    || worker_state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND != 0
                            };
                            let Some(decode_permit) = worker_gate.acquire_prefetch(cancelled) else {
                                break;
                            };
                            // A foreground cache read may have populated this
                            // path while the speculative worker waited for the
                            // shared decoder permit.
                            if token.is_cancelled()
                                || worker_state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND != 0
                                || cache.contains(key)
                            {
                                if !token.is_cancelled()
                                    && worker_state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND == 0
                                {
                                    worker_telemetry.record_prefetch_cached(command.generation);
                                    protected_keys.insert(key);
                                    protected.push(key);
                                }
                                continue;
                            }
                            worker_telemetry.set_prefetch_phase(command.generation, PrefetchPhase::Decoding);
                            let mut request = recipe_request;
                            request.memory_budget = managed_budget.clone();
                            let Ok(output) = NativeRawDecoder.decode(&request) else {
                                worker_telemetry.record_prefetch_failure(command.generation);
                                continue;
                            };
                            // Atomic cache publication can include a slow
                            // fsync. It has separate admission below and must
                            // not make foreground wait for the decode permit.
                            drop(decode_permit);
                            let Some(_store_admission) = RawStoreAdmission::try_acquire(&worker_state) else {
                                continue;
                            };
                            if worker_state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND != 0
                                || token.is_cancelled()
                            {
                                continue;
                            }
                            worker_telemetry.set_prefetch_phase(command.generation, PrefetchPhase::Writing);
                            let mosaic_bytes = u64::try_from(output.mosaic.byte_len()).unwrap_or(u64::MAX);
                            match cache.store_with_cancel_preserving(key, &output.mosaic, &protected, || {
                                token.is_cancelled()
                                    || worker_state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND != 0
                            }) {
                                Ok(_) => {
                                    protected_keys.insert(key);
                                    protected.push(key);
                                    worker_telemetry.record_prefetch_stored(command.generation, mosaic_bytes);
                                    log::debug!("prefetched full RAW mosaic: {}", path.display());
                                }
                                Err(rrrah_cache::CacheError::Cancelled) => break,
                                Err(error) => {
                                    worker_telemetry.record_prefetch_failure(command.generation);
                                    let disk_pressure = error.is_disk_pressure();
                                    log::warn!(
                                        "RAW prefetch cache write failed for {}: {error}",
                                        path.display()
                                    );
                                    if disk_pressure {
                                        break;
                                    }
                                }
                            }
                        }
                        if !token.is_cancelled() {
                            match cache.usage() {
                                Ok(usage) => worker_telemetry.update_disk_usage(usage),
                                Err(_) => worker_telemetry.record_disk_scan_error(),
                            }
                            worker_telemetry.finish_prefetch(command.generation);
                        }
                    }
                });
            match spawn {
                Ok(handle) => worker = Some(handle),
                Err(error) => {
                    enabled = false;
                    telemetry.disable_prefetch();
                    log::warn!("failed to start RAW prefetch worker: {error}");
                }
            }
        }

        Self {
            worker,
            lifetime,
            tx,
            pending,
            generation,
            state,
            decode_gate,
            telemetry,
            enabled,
            window,
        }
    }

    /// Immediately invalidates queued/in-flight speculative work. Cancellation
    /// is checked before cache publication, so stale data is never admitted.
    pub fn begin_foreground(&self) {
        // Mark foreground first. A cache store must atomically acquire state
        // from zero, so no new speculative store can pass this point. A store
        // already admitted may finish; waiting for fsync here would stall UI.
        self.state.fetch_or(RAW_PREFETCH_FOREGROUND, Ordering::AcqRel);
        self.telemetry().pause_prefetch();
        self.generation.fetch_add(1, Ordering::AcqRel);
        while self.pending.try_recv().is_ok() {}
    }

    /// Resume background work after the selected frame is ready. Foreground
    /// write-back owns the current frame; this worker warms the configured
    /// neighbours without racing to decode the current frame twice.
    pub fn finish_foreground_and_submit(
        &self,
        gallery: &[PathBuf],
        selected: usize,
        direction: NavDirection,
    ) {
        self.decode_gate.defer_prefetch();
        if !self.enabled {
            self.telemetry().disable_prefetch();
            self.state.fetch_and(!RAW_PREFETCH_FOREGROUND, Ordering::Release);
            return;
        }
        if selected >= gallery.len() {
            // An empty plan supersedes old work just like a valid selection.
            // Cancel a command already taken by the worker and discard queued work.
            let generation = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            while self.pending.try_recv().is_ok() {}
            self.telemetry().begin_prefetch(generation, 0);
            self.telemetry().idle_prefetch();
            self.state.fetch_and(!RAW_PREFETCH_FOREGROUND, Ordering::Release);
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let paths = raw_neighbour_prefetch_paths(gallery, selected, direction, self.window);
        self.telemetry().begin_prefetch(generation, paths.len());
        while self.pending.try_recv().is_ok() {}
        if self
            .tx
            .try_send(RawPrefetchCommand { generation, paths })
            .is_err()
        {
            self.telemetry().record_prefetch_failure(generation);
        }
        // Publish the fresh generation and its bounded command before
        // allowing the worker to leave its foreground wait loop.
        self.state.fetch_and(!RAW_PREFETCH_FOREGROUND, Ordering::Release);
    }

    fn telemetry(&self) -> &CacheTelemetry {
        &self.telemetry
    }
}

#[cfg(test)]
fn raw_prefetch_paths(gallery: &[PathBuf], selected: usize, direction: NavDirection) -> Vec<PathBuf> {
    neighbour_prefetch_paths(gallery, selected, direction, PrefetchWindow::default())
}

pub fn neighbour_prefetch_paths(
    gallery: &[PathBuf],
    selected: usize,
    direction: NavDirection,
    window: PrefetchWindow,
) -> Vec<PathBuf> {
    neighbour_prefetch_iterator(gallery.len(), selected, direction, window)
        .map(|index| gallery[index].clone())
        .collect()
}

/// Shared ordering for neighbouring files and selected images inside a container.
pub fn neighbour_prefetch_indices(
    count: usize,
    selected: usize,
    direction: NavDirection,
    window: PrefetchWindow,
) -> Vec<usize> {
    neighbour_prefetch_iterator(count, selected, direction, window).collect()
}

/// Infer travel direction without mistaking an animation wrap for reverse seek.
pub fn container_prefetch_direction(
    count: usize,
    selected: usize,
    previous: Option<usize>,
    looping: bool,
) -> NavDirection {
    let Some(previous) = previous.filter(|&p| p < count && selected < count) else {
        return NavDirection::Forward;
    };
    if !looping {
        return if selected < previous {
            NavDirection::Backward
        } else {
            NavDirection::Forward
        };
    }
    let forward = if selected >= previous {
        selected - previous
    } else {
        count - (previous - selected)
    };
    let backward = if previous >= selected {
        previous - selected
    } else {
        count - (selected - previous)
    };
    if backward < forward {
        NavDirection::Backward
    } else {
        NavDirection::Forward
    }
}

pub struct ContainerPrefetchPlan {
    pub direction: NavDirection,
    pub cyclic: bool,
    pub indices: Vec<usize>,
}
/// Automatic requests carry exact repeat-phase information; manual requests
/// infer direction and use the source's declared total-play semantics.
pub fn container_prefetch_plan(
    count: usize,
    selected: usize,
    previous: Option<usize>,
    source_looping: bool,
    automatic_wrap: Option<bool>,
    window: PrefetchWindow,
) -> ContainerPrefetchPlan {
    let (direction, cyclic, indices) =
        container_prefetch_plan_lazy(count, selected, previous, source_looping, automatic_wrap, window);
    ContainerPrefetchPlan {
        direction,
        cyclic,
        indices: indices.collect(),
    }
}

/// Bounded-state production plan: do not allocate one job per selected frame.
pub fn container_prefetch_plan_lazy(
    count: usize,
    selected: usize,
    previous: Option<usize>,
    source_looping: bool,
    automatic_wrap: Option<bool>,
    window: PrefetchWindow,
) -> (NavDirection, bool, impl Iterator<Item = usize> + Send) {
    let cyclic = source_looping && automatic_wrap.unwrap_or(true);
    let direction = if automatic_wrap.is_some() {
        NavDirection::Forward
    } else {
        container_prefetch_direction(count, selected, previous, cyclic)
    };
    let wrapped = cyclic_neighbour_prefetch_iterator(count, selected, direction, window).take(if cyclic {
        usize::MAX
    } else {
        0
    });
    let linear = neighbour_prefetch_iterator(count, selected, direction, window).take(if cyclic {
        0
    } else {
        usize::MAX
    });
    (direction, cyclic, wrapped.chain(linear))
}

/// Stop the remaining same-container work once every count slot is protected.
/// A fresh navigation owns a fresh flag; failures of individual files do not set it.
pub fn container_prefetch_until_capacity(
    indices: impl Iterator<Item = usize>,
    exhausted: Arc<std::sync::atomic::AtomicBool>,
) -> impl Iterator<Item = usize> {
    indices.take_while(move |_| !exhausted.load(Ordering::Acquire))
}

pub fn cyclic_neighbour_prefetch_indices(
    count: usize,
    selected: usize,
    direction: NavDirection,
    window: PrefetchWindow,
) -> Vec<usize> {
    cyclic_neighbour_prefetch_iterator(count, selected, direction, window).collect()
}
fn cyclic_neighbour_prefetch_iterator(
    count: usize,
    selected: usize,
    direction: NavDirection,
    window: PrefetchWindow,
) -> impl Iterator<Item = usize> {
    let (behind, ahead) = direction.window(window);
    let available = if selected < count { count - 1 } else { 0 };
    let left_first = direction != NavDirection::Forward;
    let (first, second) = if left_first {
        (behind, ahead)
    } else {
        (ahead, behind)
    };
    let first = first.min(available);
    // Opposite offsets beyond this point already appeared in the first side.
    let second = second.min(available - first);
    let index = move |delta, left| {
        if left {
            if delta <= selected {
                selected - delta
            } else {
                count - (delta - selected)
            }
        } else {
            let distance_to_end = count - selected;
            if delta < distance_to_end {
                selected + delta
            } else {
                delta - distance_to_end
            }
        }
    };
    (1..=first)
        .map(move |delta| index(delta, left_first))
        .chain((1..=second).map(move |delta| index(delta, !left_first)))
}

fn raw_neighbour_prefetch_paths(
    gallery: &[PathBuf],
    selected: usize,
    direction: NavDirection,
    window: PrefetchWindow,
) -> Vec<PathBuf> {
    neighbour_prefetch_iterator(gallery.len(), selected, direction, window)
        .map(|index| &gallery[index])
        .filter(|path| rrrah_decode::is_supported_raw_path(path))
        .cloned()
        .collect()
}

fn neighbour_prefetch_iterator(
    count: usize,
    selected: usize,
    direction: NavDirection,
    window: PrefetchWindow,
) -> impl Iterator<Item = usize> {
    let (behind, ahead) = direction.window(window);
    let (behind, ahead) = if selected < count {
        (behind.min(selected), ahead.min(count - selected - 1))
    } else {
        (0, 0)
    };
    let first_left = direction != NavDirection::Forward;
    let (first, second) = if first_left {
        (behind, ahead)
    } else {
        (ahead, behind)
    };
    (1..=first)
        .map(move |delta| {
            if first_left {
                selected - delta
            } else {
                selected + delta
            }
        })
        .chain((1..=second).map(move |delta| {
            if first_left {
                selected + delta
            } else {
                selected - delta
            }
        }))
}

#[derive(Debug, Clone)]
pub struct PrefetchJob {
    pub generation: u64,
    /// Lower values must be serviced first by the worker queue.
    pub priority: u8,
    pub thumbnail: ThumbnailJob,
}

#[derive(Debug, Clone)]
pub struct ThumbnailJob {
    pub index: usize,
    pub source: PathBuf,
    pub edge: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceStamp {
    image: Option<rrrah_cache::SourceFingerprint>,
    palette: Option<rrrah_cache::SourceFingerprint>,
}
impl SourceStamp {
    /// Required source admission: rejects non-files before opening them and
    /// preserves the I/O diagnostic for the foreground failure event.
    pub fn try_read(path: &Path) -> Result<Self, rrrah_cache::CacheError> {
        Self::try_read_with_cancel(path, || false)
    }
    pub fn try_read_with_cancel(
        path: &Path,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Self, rrrah_cache::CacheError> {
        let image = Some(SourceFingerprint::from_path_with_cancel(path, &mut cancelled)?);
        let palette = if let Some(path) = rrrah_decode::wal_palette_path(path) {
            match SourceFingerprint::from_path_with_cancel(path, &mut cancelled) {
                Ok(stamp) => Some(stamp),
                Err(rrrah_cache::CacheError::Cancelled) => return Err(rrrah_cache::CacheError::Cancelled),
                Err(_) => None,
            }
        } else {
            None
        };
        if cancelled() {
            return Err(rrrah_cache::CacheError::Cancelled);
        }
        Ok(Self { image, palette })
    }
    pub fn is_readable(&self) -> bool {
        self.image.is_some()
    }
    pub fn read(path: &std::path::Path) -> Self {
        Self {
            image: rrrah_cache::SourceFingerprint::from_path(path).ok(),
            palette: rrrah_decode::wal_palette_path(path)
                .and_then(|p| rrrah_cache::SourceFingerprint::from_path(p).ok()),
        }
    }
}
#[derive(Debug, Clone)]
pub struct ThumbnailReady {
    pub source_stamp: SourceStamp,
    pub index: usize,
    /// CPU-side RGBA8 pixels; upload to a persistent texture atlas on UI side.
    pub width: u32,
    pub height: u32,
    pub pixels: rrrah_core::PixelBuffer<u8>,
}

/// Single background worker for thumbnail decoding. Submitting a new window
/// advances `generation`; stale jobs are discarded before and after decoding.
/// The bounded channel provides backpressure and prevents a large folder from
/// retaining thousands of pixel buffers.
pub struct Prefetcher {
    worker: Option<thread::JoinHandle<()>>,
    tx: Sender<(u64, ThumbnailJob)>,
    /// A receiver clone kept by the producer so a newer viewport can evict
    /// stale queued work before publishing its replacement window.
    pending: Receiver<(u64, ThumbnailJob)>,
    rx: Receiver<ThumbnailReady>,
    generation: Arc<AtomicU64>,
    /// Serializes generation changes with ready-result publication. Without
    /// this short critical section a worker could validate the old generation,
    /// lose the CPU immediately before `try_send`, and publish a stale result
    /// after `submit` had already drained the ready queue.
    publication: Arc<Mutex<()>>,
}

impl Prefetcher {
    pub fn new<F>(capacity: usize, loader: F) -> Self
    where
        F: Fn(ThumbnailJob) -> Option<ThumbnailReady> + Send + Sync + 'static,
    {
        Self::new_with_cancel(capacity, move |job, _| loader(job))
    }

    pub fn new_with_cancel<F>(capacity: usize, loader: F) -> Self
    where
        F: Fn(ThumbnailJob, GenerationToken) -> Option<ThumbnailReady> + Send + Sync + 'static,
    {
        let (tx, jobs) = bounded(capacity.max(1));
        let pending = jobs.clone();
        let (ready, rx) = bounded(capacity.max(1));
        let generation = Arc::new(AtomicU64::new(0));
        let current = Arc::clone(&generation);
        let publication = Arc::new(Mutex::new(()));
        let worker_publication = Arc::clone(&publication);
        let loader = Arc::new(loader);
        let worker = thread::spawn(move || {
            while let Ok((generation, job)) = jobs.recv() {
                if generation != current.load(Ordering::Acquire) {
                    continue;
                }
                if let Some(result) = loader(job, GenerationToken::new(Arc::clone(&current), generation)) {
                    let _publication = worker_publication
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if generation == current.load(Ordering::Acquire) {
                        let _ = ready.try_send(result);
                    }
                }
            }
        });
        Self {
            worker: Some(worker),
            tx,
            pending,
            rx,
            generation,
            publication,
        }
    }

    /// Cancel the previous window, replace its queued jobs, and enqueue at
    /// most `capacity` jobs from the newest viewport.
    pub fn submit(&self, jobs: impl IntoIterator<Item = ThumbnailJob>) {
        let _publication = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        while self.pending.try_recv().is_ok() {}
        // Results from the previous folder/viewport are just as stale as its
        // pending decode jobs. Draining here also frees the bounded pixel
        // buffers before the newest generation starts publishing.
        while self.rx.try_recv().is_ok() {}
        for job in jobs
            .into_iter()
            .take(self.tx.capacity().expect("bounded prefetch queue"))
        {
            if self.tx.try_send((generation, job)).is_err() {
                break;
            }
        }
    }

    pub fn try_recv(&self) -> Option<ThumbnailReady> {
        let _publication = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.rx.try_recv().ok()
    }
}

impl Drop for Prefetcher {
    fn drop(&mut self) {
        let _publication = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.generation.fetch_add(1, Ordering::AcqRel);
        while self.pending.try_recv().is_ok() {}
        while self.rx.try_recv().is_ok() {}
        // A finishing loader needs this lock to discard its cancelled result.
        drop(_publication);
        let (replacement, _) = bounded(1);
        drop(std::mem::replace(&mut self.tx, replacement));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub fn is_supported(path: &Path) -> bool {
    rrrah_decode::is_supported_image_path(path) || crate::app_model_path(path)
}

pub fn scan_folder(folder: &Path) -> Vec<PathBuf> {
    scan_folder_with_cancel(folder, &|| false).unwrap_or_default()
}

pub(crate) fn scan_folder_with_cancel(folder: &Path, cancelled: &dyn Fn() -> bool) -> Option<Vec<PathBuf>> {
    if cancelled() {
        return None;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Some(Vec::new());
    };
    let mut paths = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        if cancelled() {
            return None;
        }
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_file() && is_supported(&path) {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            paths.push((name, path));
        }
    }
    if cancelled() {
        return None;
    }
    paths.sort_unstable();
    if cancelled() {
        return None;
    }
    Some(paths.into_iter().map(|(_, path)| path).collect())
}

/// Keep only the first `limit` sorted paths while scanning, rather than retaining
/// the entire directory. The original path resolves case-folded name ties.
fn smallest_paths(paths: impl Iterator<Item = PathBuf>, limit: usize) -> Vec<PathBuf> {
    if limit == 0 {
        return Vec::new();
    }
    let mut kept = BinaryHeap::with_capacity(limit);
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let candidate = (name, path);
        if kept.len() < limit {
            kept.push(candidate);
        } else if kept.peek().is_some_and(|largest| &candidate < largest) {
            *kept.peek_mut().unwrap() = candidate;
        }
    }
    kept.into_sorted_vec().into_iter().map(|(_, path)| path).collect()
}

pub struct FolderPathsReady {
    pub generation: u64,
    pub folder: PathBuf,
    pub paths: Vec<PathBuf>,
}

pub struct FolderScanReady {
    /// Paths were already taken through the early publication API.
    pub paths_already_taken: bool,
    pub generation: u64,
    pub folder: PathBuf,
    pub paths: Vec<PathBuf>,
    pub tiles: Vec<FolderTile>,
    pub stale_thumbnails: Vec<crate::filmstrip_ui::CachedThumbSource>,
}

type FolderScanJob = (u64, PathBuf, Vec<crate::filmstrip_ui::CachedThumbSource>);

pub struct FolderScanner {
    tx: Option<Sender<FolderScanJob>>,
    pending: Receiver<FolderScanJob>,
    rx: Receiver<FolderScanReady>,
    paths_rx: Receiver<FolderPathsReady>,
    generation: Arc<AtomicU64>,
    publication: Arc<Mutex<()>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl FolderScanner {
    pub fn new() -> Self {
        Self::with_cancellable_source_reader(|path, cancelled| {
            SourceStamp::try_read_with_cancel(path, cancelled)
        })
    }
    #[cfg(test)]
    fn with_source_reader(reader: impl Fn(&Path) -> SourceStamp + Send + 'static) -> Self {
        Self::with_cancellable_source_reader(move |path, _| Ok(reader(path)))
    }
    fn with_cancellable_source_reader(
        reader: impl Fn(&Path, &dyn Fn() -> bool) -> Result<SourceStamp, rrrah_cache::CacheError> + Send + 'static,
    ) -> Self {
        Self::with_readers(reader, sibling_folder_tiles_with_cancel)
    }
    #[cfg(test)]
    pub(super) fn with_tile_reader(
        reader: impl Fn(&Path, &dyn Fn() -> bool) -> Vec<FolderTile> + Send + 'static,
    ) -> Self {
        Self::with_readers(
            |path, cancelled| SourceStamp::try_read_with_cancel(path, cancelled),
            reader,
        )
    }
    fn with_readers(
        reader: impl Fn(&Path, &dyn Fn() -> bool) -> Result<SourceStamp, rrrah_cache::CacheError> + Send + 'static,
        tile_reader: impl Fn(&Path, &dyn Fn() -> bool) -> Vec<FolderTile> + Send + 'static,
    ) -> Self {
        let (tx, jobs) = bounded::<FolderScanJob>(1);
        let pending = jobs.clone();
        let (ready, rx) = bounded(1);
        let (paths_ready, paths_rx) = bounded(1);
        let generation = Arc::new(AtomicU64::new(0));
        let current = generation.clone();
        let publication = Arc::new(Mutex::new(()));
        let worker_publication = publication.clone();
        let spawn = thread::Builder::new()
            .name("rrrah-folder-scan".into())
            .spawn(move || {
                while let Ok((generation, folder, cached)) = jobs.recv() {
                    let cancelled = || current.load(Ordering::Acquire) != generation;
                    let Some(paths) = scan_folder_with_cancel(&folder, &cancelled) else {
                        continue;
                    };
                    if cancelled() {
                        continue;
                    }
                    {
                        let _guard = worker_publication
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if cancelled() {
                            continue;
                        }
                        if paths_ready
                            .try_send(FolderPathsReady {
                                generation,
                                folder: folder.clone(),
                                paths,
                            })
                            .is_err()
                        {
                            continue;
                        }
                    }
                    if cancelled() {
                        continue;
                    }
                    let tiles = tile_reader(&folder, &cancelled);
                    let mut stale_thumbnails = Vec::new();
                    for snapshot in cached {
                        if cancelled() {
                            break;
                        }
                        let cover_changed = tiles
                            .iter()
                            .any(|tile| tile.folder == snapshot.folder && tile.cover != snapshot.source);
                        let changed = if cover_changed {
                            true
                        } else {
                            match reader(&snapshot.source, &cancelled) {
                                Ok(stamp) => stamp != snapshot.stamp,
                                Err(rrrah_cache::CacheError::Cancelled) => break,
                                Err(_) => true,
                            }
                        };
                        if changed {
                            stale_thumbnails.push(snapshot);
                        }
                    }
                    let _guard = worker_publication
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !cancelled() {
                        let _ = ready.try_send(FolderScanReady {
                            generation,
                            folder,
                            paths: Vec::new(),
                            paths_already_taken: true,
                            tiles,
                            stale_thumbnails,
                        });
                    }
                }
            });
        let thread = match spawn {
            Ok(handle) => Some(handle),
            Err(error) => {
                log::warn!("failed to start folder scan worker: {error}");
                None
            }
        };
        Self {
            tx: Some(tx),
            pending,
            rx,
            paths_rx,
            generation,
            publication,
            thread,
        }
    }
    #[cfg(test)]
    pub fn submit(&self, folder: PathBuf) -> u64 {
        self.submit_with_sources(folder, Vec::new())
    }
    pub fn submit_with_sources(
        &self,
        folder: PathBuf,
        cached: Vec<crate::filmstrip_ui::CachedThumbSource>,
    ) -> u64 {
        let _guard = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        while self.pending.try_recv().is_ok() {}
        while self.rx.try_recv().is_ok() {}
        while self.paths_rx.try_recv().is_ok() {}
        if let Some(tx) = &self.tx {
            let _ = tx.try_send((generation, folder, cached));
        }
        generation
    }
    pub fn try_recv(&self) -> Result<Option<FolderScanReady>, crossbeam_channel::TryRecvError> {
        let _guard = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.rx.try_recv() {
            Ok(mut ready) => {
                if ready.generation == self.generation.load(Ordering::Acquire) {
                    if let Ok(paths) = self.paths_rx.try_recv() {
                        if paths.generation == ready.generation {
                            ready.paths = paths.paths;
                            ready.paths_already_taken = false;
                        }
                    }
                }
                Ok(Some(ready))
            }
            Err(crossbeam_channel::TryRecvError::Empty) => Ok(None),
            Err(error) => Err(error),
        }
    }
    pub fn try_recv_paths(&self) -> Result<Option<FolderPathsReady>, crossbeam_channel::TryRecvError> {
        let _guard = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.paths_rx.try_recv() {
            Ok(ready) => Ok(Some(ready)),
            Err(crossbeam_channel::TryRecvError::Empty) => Ok(None),
            Err(error) => Err(error),
        }
    }
    #[cfg(test)]
    pub(super) fn has_ready(&self) -> bool {
        !self.rx.is_empty()
    }
}
impl Drop for FolderScanner {
    fn drop(&mut self) {
        {
            let _guard = self
                .publication
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.generation.fetch_add(1, Ordering::AcqRel);
            while self.pending.try_recv().is_ok() {}
            while self.rx.try_recv().is_ok() {}
            while self.paths_rx.try_recv().is_ok() {}
        }
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// One folder tile in the filmstrip: the directory plus its cover image (the
/// first supported file in deterministic name order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderTile {
    pub folder: PathBuf,
    pub cover: PathBuf,
}

/// Enumerate sibling directories of `folder` (including `folder` itself) that
/// contain at least one supported image. Deliberately cheap: one readdir of
/// the parent plus one readdir per subdirectory, no recursion, no symlink
/// following.
pub fn sibling_folder_tiles(folder: &Path) -> Vec<FolderTile> {
    sibling_folder_tiles_with_cancel(folder, &|| false)
}

fn sibling_folder_tiles_with_cancel(folder: &Path, cancelled: &dyn Fn() -> bool) -> Vec<FolderTile> {
    let Some(parent) = folder.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut tiles = entries
        .take_while(|_| !cancelled())
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            if !metadata.file_type().is_dir() {
                return None;
            }
            let cover = first_supported_image_with_cancel(&path, cancelled)?;
            Some(FolderTile { folder: path, cover })
        })
        .collect::<Vec<_>>();
    tiles.sort_by_cached_key(|tile| {
        tile.folder
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    });
    tiles
}

fn first_supported_image_with_cancel(folder: &Path, cancelled: &dyn Fn() -> bool) -> Option<PathBuf> {
    let candidates = std::fs::read_dir(folder)
        .ok()?
        .take_while(|_| !cancelled())
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            // DirEntry retains no-follow file type from enumeration on common
            // filesystems. Sources are still validated by the loading worker.
            if !is_supported(&path) {
                return None;
            }
            entry.file_type().ok()?.is_file().then_some(path)
        });
    smallest_paths(candidates, 1).pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eager_protected_plan_capacity_allocates_even_when_cache_count_is_zero() {
        let root = tempfile::tempdir().unwrap();
        for eager in [false, true] {
            let (observer, receive) = bounded(1);
            PREFETCH_CAPACITY_PROBE.with(|probe| *probe.borrow_mut() = Some((eager, observer)));
            let mut limits = rrrah_cache::CacheLimits::bytes(4096);
            limits.max_entries = Some(0);
            let budget = rrrah_cache::MemoryBudget::new(64);
            let worker = RawPrefetcher::with_budget(
                Some(root.path().join(if eager { "eager" } else { "current" })),
                false,
                Arc::new(DecodeGate::new()),
                Arc::new(CacheTelemetry::new(true, 4096)),
                PrefetchWindow { behind: 0, ahead: 1 },
                limits,
                Some(budget.clone()),
            );
            PREFETCH_CAPACITY_PROBE.with(|probe| *probe.borrow_mut() = None);
            worker
                .tx
                .send(RawPrefetchCommand {
                    generation: worker.generation.load(Ordering::Acquire),
                    paths: (0..4096)
                        .map(|i| PathBuf::from(format!("unused-{i}.dng")))
                        .collect(),
                })
                .unwrap();
            let (plan, capacity, stride) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(plan, 4096);
            assert_eq!(capacity, if eager { 4096 } else { 0 });
            drop(worker);
            assert_eq!(budget.used(), 0);
            eprintln!(
                "PREFETCH_EAGER_NEGATIVE eager={eager} cache_count_limit=0 plan={plan} capacity={capacity} requested_bytes={} final_managed=0",
                capacity * stride
            );
        }
    }
    #[test]
    #[ignore = "manual isolated APFS directory latency; explicit root/mode required"]
    fn cover_directory_probe() {
        let root = std::path::PathBuf::from(
            std::env::var_os("RRRAH_COVER_PROBE_ROOT").expect("explicit disposable fixture root"),
        );
        let baseline = std::env::var("RRRAH_COVER_PROBE_MODE").unwrap() == "baseline";
        let mut metadata_calls = 0;
        let start = std::time::Instant::now();
        let path = if baseline {
            smallest_paths(
                std::fs::read_dir(&root)
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter_map(|entry| {
                        let path = entry.path();
                        metadata_calls += 1;
                        let metadata = std::fs::symlink_metadata(&path).ok()?;
                        (metadata.file_type().is_file() && is_supported(&path)).then_some(path)
                    }),
                1,
            )
            .pop()
        } else {
            first_supported_image_with_cancel(&root, &|| false)
        };
        let elapsed = start.elapsed().as_nanos();
        assert_eq!(path.unwrap().file_name().unwrap(), "00000.png");
        eprintln!(
            "COVER_PROBE baseline={baseline} elapsed_ns={elapsed} explicit_metadata_calls={metadata_calls} selected_exact=true"
        );
    }

    #[test]
    #[cfg(unix)]
    fn cover_rescan_never_reuses_changed_missing_symlink_or_denied_source() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let a = folder.join("a.png");
        let b = folder.join("b.png");
        std::fs::write(&a, [1u8; 32]).unwrap();
        std::fs::write(&b, [2u8; 32]).unwrap();
        let scan = || first_supported_image_with_cancel(&folder, &|| false);
        assert_eq!(scan(), Some(a.clone()));
        let original = SourceStamp::try_read(&a).unwrap();
        // Same length replacement must invalidate the fingerprint, not just size.
        let replacement = folder.join("replacement");
        std::fs::write(&replacement, [3u8; 32]).unwrap();
        std::fs::rename(&replacement, &a).unwrap();
        assert_ne!(SourceStamp::try_read(&a).unwrap(), original);
        std::fs::remove_file(&a).unwrap();
        assert_eq!(scan(), Some(b.clone()));
        assert!(SourceStamp::try_read(&a).is_err());
        symlink(&b, &a).unwrap();
        assert_eq!(scan(), Some(b.clone()));
        std::fs::remove_file(&a).unwrap();
        symlink(folder.join("missing.png"), &a).unwrap();
        assert_eq!(scan(), Some(b.clone()));
        assert!(first_supported_image_with_cancel(&folder, &|| true).is_none());
        struct Restore(std::path::PathBuf, u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1)).unwrap();
            }
        }
        let _restore_file = Restore(b.clone(), 0o600);
        std::fs::set_permissions(&b, std::fs::Permissions::from_mode(0)).unwrap();
        assert!(
            matches!(std::fs::File::open(&b),Err(e) if e.kind()==std::io::ErrorKind::PermissionDenied),
            "test must really run without access; root bypass is not a pass"
        );
        assert!(SourceStamp::try_read(&b).is_err());
        let _restore_folder = Restore(folder.clone(), 0o700);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0)).unwrap();
        assert!(
            matches!(std::fs::read_dir(&folder),Err(e) if e.kind()==std::io::ErrorKind::PermissionDenied)
        );
        assert!(scan().is_none());
    }

    fn write_file(path: &std::path::Path) {
        std::fs::write(path, b"synthetic").expect("write test file");
    }

    #[test]
    fn huge_container_tail_stops_on_capacity_and_fresh_plan_resumes() {
        let full = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let window = PrefetchWindow {
            behind: 0,
            ahead: usize::MAX,
        };
        let (_, _, indices) = container_prefetch_plan_lazy(usize::MAX, 0, None, true, Some(true), window);
        let mut work = container_prefetch_until_capacity(indices, full.clone());
        assert_eq!(work.next(), Some(1));
        // A failed nearest decode leaves capacity available for the next neighbour.
        assert_eq!(work.next(), Some(2));
        full.store(true, Ordering::Release);
        assert_eq!(work.next(), None);
        assert_eq!(work.next(), None);
        let fresh = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_, _, indices) = container_prefetch_plan_lazy(usize::MAX, 4, None, true, Some(true), window);
        let mut work = container_prefetch_until_capacity(indices, fresh);
        assert_eq!(work.next(), Some(5));
    }

    #[test]
    fn huge_container_prefetch_plan_is_lazy_and_preserves_order() {
        let window = PrefetchWindow {
            behind: usize::MAX,
            ahead: usize::MAX,
        };
        let (_, cyclic, indices) =
            container_prefetch_plan_lazy(usize::MAX, 0, None, true, Some(true), window);
        assert!(cyclic);
        assert_eq!(indices.take(4).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        let (_, cyclic, indices) =
            container_prefetch_plan_lazy(usize::MAX, usize::MAX - 1, None, false, None, window);
        assert!(!cyclic);
        assert_eq!(
            indices.take(3).collect::<Vec<_>>(),
            vec![usize::MAX - 2, usize::MAX - 3, usize::MAX - 4]
        );
        for count in 0..12 {
            for selected in 0..=count {
                for looping in [false, true] {
                    for automatic in [None, Some(false), Some(true)] {
                        let eager =
                            container_prefetch_plan(count, selected, None, looping, automatic, window);
                        let (direction, cyclic, lazy) =
                            container_prefetch_plan_lazy(count, selected, None, looping, automatic, window);
                        assert_eq!(direction, eager.direction);
                        assert_eq!(cyclic, eager.cyclic);
                        assert_eq!(lazy.collect::<Vec<_>>(), eager.indices);
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "manual 100000 actual directory entries; enumeration without image decode"]
    fn folder_scan_retains_all_hundred_thousand_supported_files() {
        let directory = tempfile::tempdir().unwrap();
        for index in (0..100_000).rev() {
            std::fs::File::create(directory.path().join(format!("{index:06}.png"))).unwrap();
        }
        std::fs::File::create(directory.path().join("ignore.zzz")).unwrap();
        std::fs::create_dir(directory.path().join("directory.png")).unwrap();
        let start = std::time::Instant::now();
        let paths = scan_folder(directory.path());
        assert_eq!(paths.len(), 100_000);
        for (index, path) in paths.iter().enumerate() {
            assert_eq!(
                path.file_name().unwrap().to_str().unwrap(),
                format!("{index:06}.png")
            );
        }
        assert_eq!(paths.last().unwrap(), &directory.path().join("099999.png"));
        eprintln!(
            "100k directory enumeration: seconds={} retained=100000",
            start.elapsed().as_secs_f64()
        );
    }

    #[test]
    fn streaming_folder_limit_preserves_sorted_prefix_and_name_ties() {
        const MAX_ITEMS: usize = 10_000;
        let mut paths: Vec<_> = (0..MAX_ITEMS * 3)
            .rev()
            .map(|i| PathBuf::from(format!("{i:06}.CR3")))
            .collect();
        paths.extend([PathBuf::from("000001.cr3"), PathBuf::from("000001.Cr3")]);
        let actual = smallest_paths(paths.clone().into_iter(), MAX_ITEMS);
        paths.sort_by_key(|p| {
            (
                p.file_name().unwrap().to_string_lossy().to_ascii_lowercase(),
                p.clone(),
            )
        });
        paths.truncate(MAX_ITEMS);
        assert_eq!(actual, paths);
        assert_eq!(
            smallest_paths([PathBuf::from("z"), PathBuf::from("a")].into_iter(), 1),
            [PathBuf::from("a")]
        );
        assert!(smallest_paths(std::iter::empty(), MAX_ITEMS).is_empty());
        assert!(smallest_paths(std::iter::once(PathBuf::from("a")), 0).is_empty());
    }

    #[test]
    fn sibling_folder_tiles_lists_only_dirs_with_supported_images() {
        let root = tempfile::tempdir().expect("tempdir");
        let parent = root.path();
        for name in ["b-session", "a-session", "c-session"] {
            let dir = parent.join(name);
            std::fs::create_dir(&dir).expect("mkdir");
        }
        write_file(&parent.join("b-session").join("IMG_0002.CR3"));
        write_file(&parent.join("b-session").join("IMG_0001.DNG"));
        write_file(&parent.join("a-session").join("photo.dng"));
        // c-session has only unsupported files and must be skipped.
        write_file(&parent.join("c-session").join("notes.zzz"));
        write_file(&parent.join("loose-file.dng"));

        let tiles = sibling_folder_tiles(&parent.join("b-session"));
        let names: Vec<_> = tiles
            .iter()
            .map(|tile| tile.folder.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a-session", "b-session"], "sorted, supported-only");
        // Cover is the first supported image in deterministic name order.
        assert_eq!(
            tiles[1].cover.file_name().unwrap().to_string_lossy(),
            "IMG_0001.DNG"
        );
    }

    #[test]
    fn sibling_folder_tiles_ignores_symlinked_dirs() {
        let root = tempfile::tempdir().expect("tempdir");
        let parent = root.path();
        let real = parent.join("real");
        std::fs::create_dir(&real).expect("mkdir");
        write_file(&real.join("a.cr3"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real, parent.join("linked")).expect("symlink");
            let tiles = sibling_folder_tiles(&real);
            assert_eq!(tiles.len(), 1);
            assert_eq!(tiles[0].folder, real);
        }
        #[cfg(not(unix))]
        {
            assert_eq!(sibling_folder_tiles(&real).len(), 1);
        }
    }

    #[test]
    fn sibling_folder_tiles_handles_missing_parent_and_filesystem_root() {
        assert!(sibling_folder_tiles(Path::new("/definitely/missing/path")).is_empty());
        let root = std::path::Path::new("/");
        // parent of "/" is None.
        let _ = sibling_folder_tiles(root);
    }

    fn thumbnail_job(index: usize) -> ThumbnailJob {
        ThumbnailJob {
            index,
            source: PathBuf::from(format!("{index}.dng")),
            edge: THUMB_EDGE,
        }
    }

    fn thumbnail_ready(index: usize) -> ThumbnailReady {
        ThumbnailReady {
            source_stamp: SourceStamp::default(),
            index,
            width: 1,
            height: 1,
            pixels: Arc::new(vec![index as u8, 0, 0, 255]).into(),
        }
    }

    fn raw_prefetcher_without_worker() -> RawPrefetcher {
        let (tx, pending) = bounded(1);
        let decode_gate = Arc::new(DecodeGate::new());
        let telemetry = Arc::new(CacheTelemetry::new(true, 1024));
        RawPrefetcher {
            worker: None,
            lifetime: Arc::new(AtomicU64::new(0)),
            tx,
            pending,
            generation: decode_gate.speculative_generation(),
            state: Arc::new(AtomicU8::new(0)),
            decode_gate,
            telemetry,
            enabled: true,
            window: PrefetchWindow::default(),
        }
    }
    #[test]
    fn raw_prefetch_shutdown_joins_and_releases_worker_memory() {
        let mut prefetcher = raw_prefetcher_without_worker();
        let root = rrrah_cache::MemoryBudget::new(4096);
        let token = GenerationToken::new(Arc::clone(&prefetcher.lifetime), 0);
        let worker_root = root.clone();
        let (ready_tx, ready_rx) = bounded(1);
        let (done_tx, done_rx) = bounded(1);
        prefetcher.worker = Some(thread::spawn(move || {
            let credit = worker_root.try_reserve(4096).unwrap();
            ready_tx.send(()).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !token.is_cancelled() {
                assert!(std::time::Instant::now() < deadline);
                thread::yield_now();
            }
            // Model the codec's finite unwind after observing cancellation.
            thread::sleep(Duration::from_millis(20));
            drop(credit);
            done_tx.send(()).unwrap();
        }));
        ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(root.used(), 4096);
        drop(prefetcher);
        assert_eq!(done_rx.try_recv(), Ok(()));
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn raw_prefetch_shutdown_joins_real_idle_worker() {
        let root = tempfile::tempdir().unwrap();
        let prefetcher = RawPrefetcher::new(
            Some(root.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            Arc::new(CacheTelemetry::new(true, 1024)),
            PrefetchWindow::default(),
        );
        assert!(prefetcher.worker.is_some());
        drop(prefetcher);
    }

    #[test]
    fn raw_prefetch_shutdown_cancels_only_its_own_lifetime() {
        let worker = raw_prefetcher_without_worker();
        let generation = Arc::clone(&worker.generation);
        let pending = worker.pending.clone();
        worker.finish_foreground_and_submit(
            &[PathBuf::from("0.png"), PathBuf::from("1.cr3")],
            0,
            NavDirection::Forward,
        );
        let current = generation.load(Ordering::Acquire);
        let gate_token = GenerationToken::new(Arc::clone(&generation), current);
        let token = gate_token.combine(&GenerationToken::new(Arc::clone(&worker.lifetime), 0));
        assert!(!token.is_cancelled());
        let state = Arc::clone(&worker.state);
        drop(worker);
        assert!(token.is_cancelled());
        assert!(!gate_token.is_cancelled());
        assert_eq!(generation.load(Ordering::Acquire), current);
        assert!(matches!(
            pending.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ));
        assert!(RawStoreAdmission::try_acquire(&state).is_none());
    }

    #[test]
    fn source_stamp_cancel_never_publishes_partial_palette_identity() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("textures")).unwrap();
        std::fs::create_dir(root.path().join("pics")).unwrap();
        let source = root.path().join("textures/grid.wal");
        let palette = root.path().join("pics/colormap.pcx");
        std::fs::write(&source, b"source bytes").unwrap();
        std::fs::write(&palette, vec![23; 65537]).unwrap();
        for present in [true, false] {
            if !present {
                std::fs::remove_file(&palette).unwrap();
            }
            let expected = SourceStamp::read(&source);
            let mut checkpoints = 0;
            assert_eq!(
                SourceStamp::try_read_with_cancel(&source, || {
                    checkpoints += 1;
                    false
                })
                .unwrap(),
                expected
            );
            for stop in 1..=checkpoints {
                let mut calls = 0;
                assert!(
                    matches!(
                        SourceStamp::try_read_with_cancel(&source, || {
                            calls += 1;
                            calls == stop
                        }),
                        Err(rrrah_cache::CacheError::Cancelled)
                    ),
                    "present={present} stop={stop}"
                );
                assert_eq!(calls, stop);
            }
            assert_eq!(SourceStamp::try_read(&source).unwrap(), expected);
        }
        assert!(matches!(
            SourceStamp::try_read_with_cancel(&root.path().join("missing"), || true),
            Err(rrrah_cache::CacheError::Cancelled)
        ));
    }

    #[test]
    fn required_source_stamp_rejects_non_files_and_preserves_identity() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("image.png");
        std::fs::write(&file, b"source bytes").unwrap();
        assert_eq!(SourceStamp::try_read(&file).unwrap(), SourceStamp::read(&file));
        assert!(matches!(
            SourceStamp::try_read(root.path()),
            Err(rrrah_cache::CacheError::NotAFile(_))
        ));
        assert!(matches!(SourceStamp::try_read(&root.path().join("missing.png")),
            Err(rrrah_cache::CacheError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound));
        #[cfg(unix)]
        {
            let link = root.path().join("link.png");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(
                SourceStamp::try_read(&link).unwrap(),
                SourceStamp::try_read(&file).unwrap(),
                "CLI regular-file policy continues to follow a file symlink"
            );
            let socket = root.path().join("socket.png");
            let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            assert!(matches!(
                SourceStamp::try_read(&socket),
                Err(rrrah_cache::CacheError::NotAFile(_))
            ));
        }
    }

    #[test]
    fn required_source_stamp_keeps_external_palette_identity() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("textures")).unwrap();
        std::fs::create_dir(root.path().join("pics")).unwrap();
        let image = root.path().join("textures/grid.wal");
        let palette = root.path().join("pics/colormap.pcx");
        std::fs::write(&image, b"source").unwrap();
        std::fs::write(&palette, b"palette-one").unwrap();
        let stamp = SourceStamp::try_read(&image).unwrap();
        assert_eq!(stamp, SourceStamp::read(&image));
        std::fs::write(&palette, b"palette-two").unwrap();
        assert_ne!(stamp, SourceStamp::try_read(&image).unwrap());
        std::fs::remove_file(&palette).unwrap();
        assert_eq!(SourceStamp::try_read(&image).unwrap(), SourceStamp::read(&image));
    }

    #[test]
    fn early_paths_keep_thumbnail_validation_background_and_do_not_duplicate_the_path_vector() {
        let workspace = tempfile::tempdir().unwrap();
        let folder = workspace.path().join("images");
        std::fs::create_dir(&folder).unwrap();
        let source = folder.join("cover.png");
        write_file(&source);
        let stamp = SourceStamp::read(&source);
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let scanner = FolderScanner::with_source_reader(move |path| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            SourceStamp::read(path)
        });
        let generation = scanner.submit_with_sources(
            folder.clone(),
            vec![crate::filmstrip_ui::CachedThumbSource {
                folder: folder.clone(),
                source: source.clone(),
                stamp,
                id: rrrah_gpu::FilmstripTileId::from_raw_for_test(1),
            }],
        );
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        let early = scanner.try_recv_paths().unwrap();
        std::fs::write(&source, b"replacement source").unwrap();
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let ready = loop {
            if let Some(ready) = scanner.try_recv().unwrap() {
                break ready;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        };
        let early = early.expect("paths waited for thumbnail source validation");
        assert_eq!(early.generation, generation);
        assert_eq!(early.paths, std::slice::from_ref(&source));
        assert!(ready.paths_already_taken);
        assert!(ready.paths.is_empty());
        assert_eq!(ready.stale_thumbnails.len(), 1);
        assert_eq!(ready.stale_thumbnails[0].source, source);
        assert!(scanner.try_recv_paths().unwrap().is_none());
    }
    #[test]
    fn superseding_scan_discards_both_early_and_complete_old_generations() {
        let workspace = tempfile::tempdir().unwrap();
        let old = workspace.path().join("old");
        let latest = workspace.path().join("latest");
        std::fs::create_dir(&old).unwrap();
        std::fs::create_dir(&latest).unwrap();
        write_file(&old.join("old.png"));
        write_file(&latest.join("new.png"));
        let (started, observed) = bounded(1);
        let first = std::sync::atomic::AtomicBool::new(true);
        let scanner = FolderScanner::with_tile_reader(move |folder, cancelled| {
            if first.swap(false, Ordering::AcqRel) {
                started.send(()).unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !cancelled() {
                    assert!(std::time::Instant::now() < deadline);
                    thread::yield_now();
                }
                return Vec::new();
            }
            sibling_folder_tiles(folder)
        });
        scanner.submit(old);
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!scanner.paths_rx.is_empty());
        let generation = scanner.submit(latest.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let ready = loop {
            if let Some(ready) = scanner.try_recv().unwrap() {
                break ready;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        };
        assert_eq!(ready.generation, generation);
        assert_eq!(ready.paths, [latest.join("new.png")]);
        assert!(!ready.paths_already_taken);
        assert!(scanner.try_recv_paths().unwrap().is_none());
        assert!(scanner.try_recv().unwrap().is_none());
    }

    #[test]
    fn folder_scanner_reports_worker_disconnect_instead_of_waiting_forever() {
        let (tx, pending) = bounded(1);
        let (ready, rx) = bounded::<FolderScanReady>(1);
        drop(ready);
        let (paths_ready, paths_rx) = bounded(1);
        drop(paths_ready);
        let scanner = FolderScanner {
            tx: Some(tx),
            pending,
            rx,
            paths_rx,
            generation: Arc::new(AtomicU64::new(0)),
            publication: Arc::new(Mutex::new(())),
            thread: None,
        };
        scanner.submit(PathBuf::from("unavailable"));
        assert!(matches!(
            scanner.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn folder_source_read_observes_superseding_generation_and_publishes_only_latest() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("images");
        std::fs::create_dir(&folder).unwrap();
        let source = folder.join("cover.png");
        write_file(&source);
        let cached = vec![crate::filmstrip_ui::CachedThumbSource {
            folder: folder.clone(),
            source: source.clone(),
            stamp: SourceStamp::read(&source),
            id: rrrah_gpu::FilmstripTileId::from_raw_for_test(1),
        }];
        let (started, start_rx) = bounded(1);
        let (cancelled_tx, cancelled_rx) = bounded(1);
        let first = std::sync::atomic::AtomicBool::new(true);
        let scanner = FolderScanner::with_cancellable_source_reader(move |path, cancelled| {
            if first.swap(false, Ordering::AcqRel) {
                started.send(()).unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !cancelled() {
                    assert!(std::time::Instant::now() < deadline);
                    thread::yield_now();
                }
                cancelled_tx.send(()).unwrap();
                return Err(rrrah_cache::CacheError::Cancelled);
            }
            SourceStamp::try_read_with_cancel(path, cancelled)
        });
        scanner.submit_with_sources(folder.clone(), cached.clone());
        start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let generation = scanner.submit_with_sources(folder, cached);
        cancelled_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let ready = scanner.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(ready.generation, generation);
        assert!(ready.stale_thumbnails.is_empty());
        assert!(scanner.try_recv().unwrap().is_none());
    }

    #[test]
    fn folder_source_validation_is_background_and_stale_generations_are_discarded() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("images");
        std::fs::create_dir(&folder).unwrap();
        let source = folder.join("cover.png");
        write_file(&source);
        let stamp = SourceStamp::read(&source);
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let first = std::sync::atomic::AtomicBool::new(true);
        let scanner = FolderScanner::with_source_reader(move |path| {
            if first.swap(false, Ordering::AcqRel) {
                started.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            SourceStamp::read(path)
        });
        let cached = vec![crate::filmstrip_ui::CachedThumbSource {
            folder: folder.clone(),
            source: source.clone(),
            stamp,
            id: rrrah_gpu::FilmstripTileId::from_raw_for_test(1),
        }];
        scanner.submit_with_sources(folder.clone(), cached.clone());
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(scanner.try_recv().unwrap().is_none());
        std::fs::write(&source, b"replacement source").unwrap();
        let generation = scanner.submit_with_sources(folder, cached);
        assert!(scanner.pending.len() <= 1);
        release.send(()).unwrap();
        let ready = scanner.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(ready.generation, generation);
        assert_eq!(ready.stale_thumbnails.len(), 1);
        assert_eq!(ready.stale_thumbnails[0].source, source);
        assert!(scanner.try_recv().unwrap().is_none());
    }

    #[test]
    fn folder_scan_invalidates_a_new_cover_even_if_old_source_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("images");
        std::fs::create_dir(&folder).unwrap();
        let source = folder.join("z.png");
        write_file(&source);
        let stamp = SourceStamp::read(&source);
        write_file(&folder.join("a.png"));
        let scanner = FolderScanner::new();
        let generation = scanner.submit_with_sources(
            folder.clone(),
            vec![crate::filmstrip_ui::CachedThumbSource {
                folder: folder.clone(),
                source: source.clone(),
                stamp: stamp.clone(),
                id: rrrah_gpu::FilmstripTileId::from_raw_for_test(1),
            }],
        );
        let ready = scanner.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(ready.generation, generation);
        assert_eq!(ready.tiles[0].cover, folder.join("a.png"));
        assert_eq!(ready.stale_thumbnails.len(), 1);
        assert_eq!(SourceStamp::read(&source), stamp);
    }

    #[test]
    fn dropping_folder_scanner_cancels_generation_and_stops_idle_worker() {
        let scanner = FolderScanner::new();
        let generation = scanner.generation.clone();
        let ready = scanner.rx.clone();
        let paths = scanner.paths_rx.clone();
        let before = generation.load(Ordering::Acquire);
        drop(scanner);
        assert_eq!(generation.load(Ordering::Acquire), before + 1);
        assert!(matches!(
            ready.recv_timeout(Duration::from_secs(5)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
        assert!(matches!(
            paths.recv_timeout(Duration::from_secs(5)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn folder_scan_cancels_during_enumeration_without_partial_publication() {
        let directory = tempfile::tempdir().unwrap();
        for index in 0..100 {
            write_file(&directory.path().join(format!("{index}.png")));
        }
        let polls = std::cell::Cell::new(0);
        assert!(
            scan_folder_with_cancel(directory.path(), &|| {
                polls.set(polls.get() + 1);
                polls.get() >= 10
            })
            .is_none()
        );
        assert_eq!(polls.get(), 10);
        assert_eq!(scan_folder(directory.path()).len(), 100);
    }

    #[test]
    fn folder_scanner_replaces_pending_and_published_stale_folders() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let latest = root.path().join("latest");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&latest).unwrap();
        write_file(&first.join("old.png"));
        write_file(&latest.join("new.png"));
        let scanner = FolderScanner::new();
        for _ in 0..100 {
            scanner.submit(first.clone());
            scanner.submit(latest.clone());
            assert!(scanner.pending.len() <= 1);
        }
        let generation = scanner.submit(latest.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let result = loop {
            if let Some(result) = scanner.try_recv().unwrap() {
                break result;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "folder scanner did not finish"
            );
            std::thread::yield_now();
        };
        assert_eq!(result.generation, generation);
        assert_eq!(result.folder, latest);
        assert_eq!(result.paths, [result.folder.join("new.png")]);
        assert_eq!(result.tiles.len(), 2);
        // A ready previous result must also be drained by replacement.
        scanner.submit(first.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while scanner.rx.is_empty() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let generation = scanner.submit(latest.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let result = loop {
            if let Some(result) = scanner.try_recv().unwrap() {
                break result;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert_eq!(result.generation, generation);
        assert_eq!(result.folder, latest);
    }

    #[test]
    fn thumbnail_submit_evaluates_only_queue_capacity_from_large_lazy_source() {
        let evaluated = std::cell::Cell::new(0);
        let prefetcher = Prefetcher::new(4, |_| None);
        for _ in 0..1000 {
            evaluated.set(0);
            prefetcher.submit((0..100_000).map(|index| {
                evaluated.set(evaluated.get() + 1);
                assert!(evaluated.get() <= 4, "evaluated distant thumbnail jobs");
                ThumbnailJob {
                    index,
                    source: PathBuf::from(format!("{index}.png")),
                    edge: THUMB_EDGE,
                }
            }));
            assert_eq!(evaluated.get(), 4);
            assert!(prefetcher.pending.len() <= 4);
        }
    }

    #[test]
    fn large_gallery_rapid_jumps_keep_only_latest_bounded_prefetch_command() {
        let paths: Vec<_> = (0..100_000)
            .map(|index| PathBuf::from(format!("{index}.cr3")))
            .collect();
        let mut worker = raw_prefetcher_without_worker();
        worker.window = PrefetchWindow { behind: 2, ahead: 5 };
        let mut last_generation = 0;
        for step in 0..10_000usize {
            let selected = (step * 7919) % paths.len();
            let direction = if step % 2 == 0 {
                NavDirection::Forward
            } else {
                NavDirection::Backward
            };
            worker.begin_foreground();
            assert!(worker.pending.is_empty());
            worker.finish_foreground_and_submit(&paths, selected, direction);
            assert_eq!(worker.pending.len(), 1);
            // A second navigation arrives before a worker consumes the first.
            let latest = (selected + 37) % paths.len();
            worker.finish_foreground_and_submit(&paths, latest, direction);
            assert_eq!(worker.pending.len(), 1);
            let command = worker.pending.try_recv().unwrap();
            assert!(command.generation > last_generation);
            assert_eq!(command.generation, worker.generation.load(Ordering::Acquire));
            last_generation = command.generation;
            assert!(command.paths.len() <= 7);
            let expected_indices: Vec<_> = match direction {
                NavDirection::Forward => (1..=5)
                    .filter_map(|delta| latest.checked_add(delta).filter(|&x| x < paths.len()))
                    .chain((1..=2).filter_map(|delta| latest.checked_sub(delta)))
                    .collect(),
                NavDirection::Backward => (1..=5)
                    .filter_map(|delta| latest.checked_sub(delta))
                    .chain((1..=2).filter_map(|delta| latest.checked_add(delta).filter(|&x| x < paths.len())))
                    .collect(),
                NavDirection::None => unreachable!(),
            };
            assert_eq!(
                command.paths,
                expected_indices
                    .into_iter()
                    .map(|index| paths[index].clone())
                    .collect::<Vec<_>>()
            );
            assert!(!command.paths.contains(&paths[latest]));
            assert!(worker.pending.is_empty());
        }
    }

    #[test]
    fn mixed_gallery_submits_raw_neighbours_from_raster_or_model_selection() {
        let paths: Vec<_> = ["0.cr3", "1.png", "2.nef", "3.obj", "4.arw", "5.jpg"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let mut worker = raw_prefetcher_without_worker();
        worker.window = PrefetchWindow { behind: 1, ahead: 2 };
        worker.begin_foreground();
        worker.finish_foreground_and_submit(&paths, 1, NavDirection::Forward);
        assert_eq!(
            worker.pending.try_recv().unwrap().paths,
            [paths[2].clone(), paths[0].clone()]
        );
        worker.begin_foreground();
        worker.finish_foreground_and_submit(&paths, 3, NavDirection::Backward);
        assert_eq!(
            worker.pending.try_recv().unwrap().paths,
            [paths[2].clone(), paths[4].clone()]
        );
    }
    #[test]
    fn raw_worker_skips_rasters_even_with_raw_suffix_without_decoding_failure() {
        let directory = tempfile::tempdir().unwrap();
        let raster =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/pattern.tif");
        let renamed = directory.path().join("renamed.CR3");
        std::fs::copy(&raster, &renamed).unwrap();
        let rpf = directory.path().join("render.NEF");
        let mut bytes = vec![0u8; 744];
        for (at, value) in [
            (2, 1u16),
            (10, 1),
            (20, 3),
            (22, 1),
            (26, 0xfffd),
            (658, 32),
            (662, 32),
        ] {
            bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
        }
        bytes[400..413].copy_from_slice(b"3ds max : ( )");
        bytes[740..744].copy_from_slice(&744u32.to_be_bytes());
        for _ in 0..4 {
            bytes.extend(8u16.to_be_bytes());
            bytes.extend(0.5f32.to_bits().to_be_bytes());
            bytes.extend(1.0f32.to_bits().to_be_bytes());
        }
        std::fs::write(&rpf, bytes).unwrap();
        for source in [raster, renamed, rpf] {
            let budget = rrrah_cache::MemoryBudget::new(4096);
            let telemetry = Arc::new(CacheTelemetry::new(true, 4096));
            let worker = RawPrefetcher::with_budget(
                Some(directory.path().to_owned()),
                false,
                Arc::new(DecodeGate::new()),
                telemetry.clone(),
                PrefetchWindow { behind: 0, ahead: 1 },
                rrrah_cache::CacheLimits::bytes(4096),
                Some(budget.clone()),
            );
            let paths = [PathBuf::from("selected.png"), source];
            worker.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while telemetry.snapshot().prefetch_completed == 0 && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            let snapshot = telemetry.snapshot();
            assert_eq!(snapshot.prefetch_planned, 1);
            assert_eq!(snapshot.prefetch_completed, 1);
            assert_eq!(snapshot.prefetch_failures, 0);
            assert_eq!(snapshot.prefetch_stored, 0);
            assert_eq!(snapshot.prefetch_cached, 0);
            assert_eq!(budget.peak(), 0);
            assert_eq!(
                rrrah_cache::DiskMosaicCache::new(directory.path())
                    .usage()
                    .unwrap()
                    .entries,
                0
            );
        }
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn raster_selection_warms_real_raw_neighbour_without_nonraw_failures() {
        let directory = tempfile::tempdir().unwrap();
        let budget = rrrah_cache::MemoryBudget::new(128 * 1024 * 1024);
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let paths = vec![
            PathBuf::from("selected.png"),
            fixture.clone(),
            PathBuf::from("next.jpg"),
        ];
        let telemetry = Arc::new(CacheTelemetry::new(true, budget.limit()));
        let worker = RawPrefetcher::with_budget(
            Some(directory.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 0, ahead: 2 },
            rrrah_cache::CacheLimits::bytes(budget.limit()),
            Some(budget.clone()),
        );
        worker.begin_foreground();
        worker.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (telemetry.snapshot().prefetch_completed == 0 || budget.used() != 0)
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.prefetch_planned, 1);
        assert_eq!(snapshot.prefetch_completed, 1);
        assert_eq!(snapshot.prefetch_stored, 1);
        assert_eq!(snapshot.prefetch_failures, 0);
        assert_eq!(budget.used(), 0);
        let mut request = DecodeRequest::new(&fixture);
        request.memory_budget = Some(budget.clone());
        let key = CacheKey::for_mosaic_recipe(
            &SourceFingerprint::from_path(&fixture).unwrap(),
            0,
            NativeRawDecoder.mosaic_recipe(&request).unwrap(),
        );
        let cache = rrrah_cache::DiskMosaicCache::new(directory.path());
        let restored = cache.load_with_budget(key, &budget).unwrap().unwrap().mosaic;
        let native = NativeRawDecoder.decode(&request).unwrap().mosaic;
        assert_eq!(restored.metadata, native.metadata);
        assert_eq!(&*restored.pixels, &*native.pixels);
        drop(restored);
        drop(native);
        drop(worker);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    #[ignore = "requires pinned EOS 10D via RRRAH_CRW_SOURCE"]
    fn raster_selection_warms_real_crw_neighbour() {
        let directory = tempfile::tempdir().unwrap();
        let budget = rrrah_cache::MemoryBudget::new(128 * 1024 * 1024);
        let fixture = PathBuf::from(std::env::var("RRRAH_CRW_SOURCE").unwrap());
        let paths = vec![
            PathBuf::from("selected.png"),
            fixture.clone(),
            PathBuf::from("next.jpg"),
        ];
        let telemetry = Arc::new(CacheTelemetry::new(true, budget.limit()));
        let worker = RawPrefetcher::with_budget(
            Some(directory.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 0, ahead: 2 },
            rrrah_cache::CacheLimits::bytes(budget.limit()),
            Some(budget.clone()),
        );
        worker.begin_foreground();
        worker.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (telemetry.snapshot().prefetch_completed == 0 || budget.used() != 0)
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.prefetch_planned, 1);
        assert_eq!(snapshot.prefetch_completed, 1);
        assert_eq!(snapshot.prefetch_stored, 1);
        assert_eq!(snapshot.prefetch_failures, 0);
        assert_eq!(budget.used(), 0);
        let mut request = DecodeRequest::new(&fixture);
        request.memory_budget = Some(budget.clone());
        let key = CacheKey::for_mosaic_recipe(
            &SourceFingerprint::from_path(&fixture).unwrap(),
            0,
            NativeRawDecoder.mosaic_recipe(&request).unwrap(),
        );
        let cache = rrrah_cache::DiskMosaicCache::new(directory.path());
        let restored = cache.load_with_budget(key, &budget).unwrap().unwrap().mosaic;
        let native = NativeRawDecoder.decode(&request).unwrap().mosaic;
        assert_eq!(restored.metadata, native.metadata);
        assert_eq!(&*restored.pixels, &*native.pixels);
        drop(restored);
        drop(native);
        drop(worker);
        assert_eq!(budget.used(), 0);
    }

    fn recv_test<T>(rx: &Receiver<T>) -> T {
        rx.recv_timeout(Duration::from_secs(2))
            .expect("synchronized test worker did not make progress")
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn raw_prefetch_byte_limit_preserves_present_priority_neighbour() {
        let root = tempfile::tempdir().unwrap();
        let fixture_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests");
        let first = fixture_root.join("IMG_9043.CR3");
        let second = fixture_root.join("IMG_9074.CR3");
        let budget = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let mut request = DecodeRequest::new(&first);
        request.memory_budget = Some(budget.clone());
        let key = CacheKey::for_mosaic_recipe(
            &SourceFingerprint::from_path(&first).unwrap(),
            0,
            NativeRawDecoder.mosaic_recipe(&request).unwrap(),
        );
        let output = NativeRawDecoder.decode(&request).unwrap();
        let cache = rrrah_cache::DiskMosaicCache::new(root.path());
        let stored = cache.store(key, &output.mosaic).unwrap();
        let limit = std::fs::metadata(stored).unwrap().len();
        drop(output);
        assert_eq!(budget.used(), 0);
        let telemetry = Arc::new(CacheTelemetry::new(true, limit));
        let prefetcher = RawPrefetcher::with_budget(
            Some(root.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 0, ahead: 2 },
            rrrah_cache::CacheLimits::bytes(limit),
            Some(budget.clone()),
        );
        let paths = vec![root.path().join("selected.cr3"), first, second];
        prefetcher.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (telemetry.snapshot().prefetch_completed < 2 || budget.used() != 0)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(telemetry.snapshot().prefetch_completed, 2);
        assert_eq!(telemetry.snapshot().prefetch_stored, 0);
        assert_eq!(telemetry.snapshot().prefetch_failures, 1);
        assert!(cache.load_with_budget(key, &budget).unwrap().is_some());
        assert_eq!(cache.usage().unwrap().entries, 1);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    #[ignore = "requires external Sony DSC-F828 SRF fixture"]
    fn raw_prefetch_count_limit_counts_retained_neighbours_after_missing_file() {
        let root = tempfile::tempdir().unwrap();
        let fixture = PathBuf::from(std::env::var("RRRAH_SRF_SOURCE").unwrap());
        let budget = rrrah_cache::MemoryBudget::new(64 * 1024 * 1024);
        let telemetry = Arc::new(CacheTelemetry::new(true, 64 * 1024 * 1024));
        let mut limits = rrrah_cache::CacheLimits::bytes(64 * 1024 * 1024);
        limits.max_entries = Some(1);
        let prefetcher = RawPrefetcher::with_budget(
            Some(root.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 0, ahead: 2 },
            limits,
            Some(budget.clone()),
        );
        let paths = vec![
            root.path().join("selected.srf"),
            root.path().join("missing.srf"),
            fixture.clone(),
        ];
        prefetcher.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (telemetry.snapshot().prefetch_completed < 2 || budget.used() != 0)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(telemetry.snapshot().prefetch_failures, 1);
        assert_eq!(telemetry.snapshot().prefetch_stored, 1);
        assert_eq!(telemetry.snapshot().prefetch_completed, 2);
        let request = DecodeRequest::new(&fixture);
        let key = CacheKey::for_mosaic_recipe(
            &SourceFingerprint::from_path(&fixture).unwrap(),
            0,
            NativeRawDecoder.mosaic_recipe(&request).unwrap(),
        );
        let cache = rrrah_cache::DiskMosaicCache::new(root.path());
        let restored = cache.load_with_budget(key, &budget).unwrap().unwrap().mosaic;
        assert_eq!(
            restored.metadata.cfa.as_ref().unwrap().rgbe_quad().unwrap(),
            [3, 0, 2, 1]
        );
        drop(restored);
        assert_eq!(cache.usage().unwrap().entries, 1);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    #[ignore = "manual real EOS R8 navigation reversal qualification"]
    fn navigation_reversal_cancels_blocked_forward_and_warms_backward_raw() {
        qualify_navigation_reversal(None);
    }

    #[test]
    #[ignore = "requires real EOS R8 sources and actual Metal for worker navigation qualification"]
    fn navigation_reversal_worker_preserves_full_raw_metal_frames() {
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("RAW worker navigation adapter: {}", gpu.adapter_name());
        qualify_navigation_reversal(Some(&gpu));
    }

    #[test]
    #[ignore = "requires real RAW manifest and actual Metal"]
    fn mixed_camera_worker_prefetch_preserves_full_metal_frames() {
        let manifest = std::env::var("RRRAH_RAW_COLLECTION_MANIFEST").unwrap();
        let sources: Vec<_> = std::fs::read_to_string(manifest)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(PathBuf::from)
            .collect();
        assert!(sources.len() >= 2);
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("mixed RAW worker adapter: {}", gpu.adapter_name());
        let directory = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let reference_root = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let telemetry = Arc::new(CacheTelemetry::new(true, 128 * 1024 * 1024));
        let worker = RawPrefetcher::with_budget(
            Some(directory.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 1, ahead: 2 },
            rrrah_cache::CacheLimits {
                max_bytes: 128 * 1024 * 1024,
                max_entries: Some(1),
                ttl: None,
            },
            Some(root.clone()),
        );
        let cache = rrrah_cache::DiskMosaicCache::new(directory.path());
        let mut previous = None;
        for (index, source) in sources.iter().enumerate() {
            let mut request = DecodeRequest::new(source);
            request.memory_budget = Some(reference_root.clone());
            let key = CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(source).unwrap(),
                0,
                NativeRawDecoder.mosaic_recipe(&request).unwrap(),
            );
            let reference = NativeRawDecoder.decode(&request).unwrap().mosaic;
            worker.begin_foreground();
            let backward = index % 2 != 0;
            let paths = if backward {
                vec![source.clone(), PathBuf::from("selected.png")]
            } else {
                vec![PathBuf::from("selected.png"), source.clone()]
            };
            worker.finish_foreground_and_submit(
                &paths,
                if backward { 1 } else { 0 },
                if backward {
                    NavDirection::Backward
                } else {
                    NavDirection::Forward
                },
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while (telemetry.snapshot().prefetch_completed == 0 || root.used() != 0)
                && std::time::Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(1));
            }
            let snapshot = telemetry.snapshot();
            assert!(
                snapshot.prefetch_completed > 0,
                "worker timeout: {}",
                source.display()
            );
            assert_eq!(
                (
                    snapshot.prefetch_planned,
                    snapshot.prefetch_stored,
                    snapshot.prefetch_failures
                ),
                (1, 1, 0)
            );
            assert_eq!(root.used(), 0);
            assert_eq!(cache.usage().unwrap().entries, 1);
            if let Some(previous) = previous {
                assert!(
                    !cache.contains(previous),
                    "one-entry disk cap must evict previous camera"
                );
            }
            let restored = cache.load_with_budget(key, &root).unwrap().unwrap().mosaic;
            assert_eq!(restored.metadata, reference.metadata);
            assert_eq!(restored.pixels, reference.pixels);
            let full = [reference.metadata.width, reference.metadata.height];
            assert_eq!(
                gpu.render(&restored, full).pixels,
                gpu.render(&reference, full).pixels
            );
            let hdr = gpu.render_raw_half(&restored, full);
            assert_eq!(hdr.len(), full[0] as usize * full[1] as usize * 4);
            assert!(hdr.iter().all(|v| v & 0x7c00 != 0x7c00));
            assert_eq!(hdr, gpu.render_raw_half(&reference, full));
            eprintln!(
                "mixed RAW worker HDR: {}; {}x{}; every scene-linear binary16 component exact and finite",
                source.display(),
                full[0],
                full[1]
            );
            drop(restored);
            drop(reference);
            assert_eq!((root.used(), reference_root.used()), (0, 0));
            previous = Some(key);
            eprintln!(
                "mixed RAW worker: {} full={}x{}; original samples and frame exact; disk-count=1; root=0",
                source.display(),
                full[0],
                full[1]
            );
        }
    }

    #[test]
    #[ignore = "requires real RAW manifest and actual Metal"]
    fn multi_neighbor_raw_worker_preserves_metal_frames() {
        let manifest = std::env::var("RRRAH_RAW_COLLECTION_MANIFEST").unwrap();
        let paths: Vec<_> = std::fs::read_to_string(manifest)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(PathBuf::from)
            .collect();
        assert!(paths.len() >= 5);
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("multi RAW worker adapter: {}", gpu.adapter_name());
        let directory = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let reference_root = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let telemetry = Arc::new(CacheTelemetry::new(true, 256 * 1024 * 1024));
        let window = PrefetchWindow { behind: 1, ahead: 2 };
        let worker = RawPrefetcher::with_budget(
            Some(directory.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            window,
            rrrah_cache::CacheLimits {
                max_bytes: 256 * 1024 * 1024,
                max_entries: Some(3),
                ttl: None,
            },
            Some(root.clone()),
        );
        let cache = rrrah_cache::DiskMosaicCache::new(directory.path());
        let key = |path: &PathBuf| {
            CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(path).unwrap(),
                0,
                NativeRawDecoder.mosaic_recipe(&DecodeRequest::new(path)).unwrap(),
            )
        };
        for (direction, indexes) in [
            (NavDirection::Forward, [3usize, 4, 1]),
            (NavDirection::Backward, [1, 0, 3]),
        ] {
            assert_eq!(
                neighbour_prefetch_paths(&paths, 2, direction, window),
                indexes.map(|i| paths[i].clone())
            );
            worker.begin_foreground();
            worker.finish_foreground_and_submit(&paths, 2, direction);
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while (telemetry.snapshot().prefetch_completed < 3 || root.used() != 0)
                && std::time::Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(1));
            }
            let snapshot = telemetry.snapshot();
            assert_eq!(
                (
                    snapshot.prefetch_planned,
                    snapshot.prefetch_completed,
                    snapshot.prefetch_failures
                ),
                (3, 3, 0)
            );
            assert_eq!(root.used(), 0);
            assert_eq!(cache.usage().unwrap().entries, 3);
            assert!(
                !cache.contains(key(&paths[2])),
                "selected file must not be speculatively decoded"
            );
            for index in indexes {
                let restored = cache
                    .load_with_budget(key(&paths[index]), &root)
                    .unwrap()
                    .unwrap()
                    .mosaic;
                let mut request = DecodeRequest::new(&paths[index]);
                request.memory_budget = Some(reference_root.clone());
                let reference = NativeRawDecoder.decode(&request).unwrap().mosaic;
                assert_eq!(restored.metadata, reference.metadata);
                assert_eq!(restored.pixels, reference.pixels);
                assert_eq!(
                    gpu.render(&restored, [1920, 1080]).pixels,
                    gpu.render(&reference, [1920, 1080]).pixels
                );
                let full = [reference.metadata.width, reference.metadata.height];
                assert_eq!(
                    gpu.render(&restored, full).pixels,
                    gpu.render(&reference, full).pixels
                );
                let hdr = gpu.render_raw_half(&restored, full);
                assert_eq!(hdr.len(), full[0] as usize * full[1] as usize * 4);
                assert!(hdr.iter().all(|v| v & 0x7c00 != 0x7c00));
                assert_eq!(hdr, gpu.render_raw_half(&reference, full));
                eprintln!(
                    "multi RAW worker HDR: {}; {}x{}; every scene-linear binary16 component exact and finite",
                    paths[index].display(),
                    full[0],
                    full[1]
                );
                eprintln!(
                    "multi RAW full frame: {}x{}; samples/metadata and every Metal pixel exact; root_before_release={}",
                    full[0],
                    full[1],
                    root.used()
                );
                drop(restored);
                drop(reference);
                assert_eq!((root.used(), reference_root.used()), (0, 0));
                eprintln!(
                    "multi RAW worker: {} samples/metadata and 1920x1080 Metal frame exact; root=0",
                    paths[index].display()
                );
            }
            eprintln!("multi RAW worker: three neighbors complete; disk-count=3; failures=0");
        }
    }

    fn qualify_navigation_reversal(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        let directory = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let telemetry = Arc::new(CacheTelemetry::new(true, 128 * 1024 * 1024));
        let gate = Arc::new(DecodeGate::new());
        let ticket = gate.request_foreground();
        let worker = RawPrefetcher::with_budget(
            Some(directory.path().to_owned()),
            false,
            gate.clone(),
            telemetry.clone(),
            PrefetchWindow { behind: 0, ahead: 1 },
            rrrah_cache::CacheLimits {
                max_bytes: 128 * 1024 * 1024,
                max_entries: Some(1),
                ttl: None,
            },
            Some(root.clone()),
        );
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let paths = [
            repo.join("tests/IMG_9074.CR3"),
            PathBuf::from("selected.png"),
            repo.join("tests/IMG_9043.CR3"),
        ];
        worker.finish_foreground_and_submit(&paths, 1, NavDirection::Forward);
        let old = GenerationToken::new(
            gate.speculative_generation(),
            worker.generation.load(Ordering::Acquire),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while telemetry.snapshot().prefetch_phase != PrefetchPhase::Checking
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(telemetry.snapshot().prefetch_phase, PrefetchPhase::Checking);
        assert_eq!(root.used(), 0);
        worker.begin_foreground();
        assert!(old.is_cancelled());
        worker.finish_foreground_and_submit(&paths, 1, NavDirection::Backward);
        drop(ticket);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (telemetry.snapshot().prefetch_completed == 0 || root.used() != 0)
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(1));
        }
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.prefetch_planned, 1);
        assert_eq!(snapshot.prefetch_stored, 1);
        assert_eq!(snapshot.prefetch_failures, 0);
        assert!(snapshot.prefetch_completed > 0);
        assert_eq!(root.used(), 0);
        let key = |path: &PathBuf| {
            let request = DecodeRequest::new(path);
            CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(path).unwrap(),
                0,
                NativeRawDecoder.mosaic_recipe(&request).unwrap(),
            )
        };
        let cache = rrrah_cache::DiskMosaicCache::new(directory.path());
        assert!(
            !cache.contains(key(&paths[2])),
            "cancelled forward neighbour must not publish"
        );
        assert!(cache.contains(key(&paths[0])));
        assert_eq!(cache.usage().unwrap().entries, 1);
        let restored = cache
            .load_with_budget(key(&paths[0]), &root)
            .unwrap()
            .unwrap()
            .mosaic;
        let reference_root = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let mut request = DecodeRequest::new(&paths[0]);
        request.memory_budget = Some(reference_root.clone());
        let reference = NativeRawDecoder.decode(&request).unwrap().mosaic;
        assert_eq!(restored.pixels, reference.pixels);
        assert_eq!(restored.metadata, reference.metadata);
        if let Some(gpu) = gpu {
            let full = [reference.metadata.width, reference.metadata.height];
            for output in [[1920, 1080], full] {
                assert_eq!(
                    gpu.render(&restored, output).pixels,
                    gpu.render(&reference, output).pixels,
                    "actual background-prefetched RAW must preserve every Metal output pixel"
                );
                let hdr = gpu.render_raw_half(&restored, output);
                assert_eq!(hdr.len(), output[0] as usize * output[1] as usize * 4);
                assert!(hdr.iter().all(|v| v & 0x7c00 != 0x7c00));
                assert_eq!(
                    hdr,
                    gpu.render_raw_half(&reference, output),
                    "background-prefetched RAW must preserve every scene-linear binary16 component"
                );
                eprintln!(
                    "RAW worker HDR: {}x{}; all scene-linear binary16 components exact and finite",
                    output[0], output[1]
                );
                eprintln!(
                    "RAW worker navigation: {}x{} Metal frame exact",
                    output[0], output[1]
                );
            }
        }
        eprintln!(
            "reverse prefetch: {} samples exact; cancelled forward absent; one backward entry; peak={} final=0",
            restored.pixels.len(),
            root.peak()
        );
        drop(reference);
        drop(restored);
        assert_eq!(root.used(), 0);
        assert_eq!(reference_root.used(), 0);
        if let Some(gpu) = gpu {
            // Keep the same worker/cache alive while both real camera files
            // trade the sole disk-cache slot across further direction changes.
            for index in [2usize, 0] {
                worker.begin_foreground();
                worker.finish_foreground_and_submit(
                    &paths,
                    1,
                    if index == 2 {
                        NavDirection::Forward
                    } else {
                        NavDirection::Backward
                    },
                );
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while (telemetry.snapshot().prefetch_completed == 0 || root.used() != 0)
                    && std::time::Instant::now() < deadline
                {
                    thread::sleep(Duration::from_millis(1));
                }
                let snapshot = telemetry.snapshot();
                assert_eq!(
                    (
                        snapshot.prefetch_planned,
                        snapshot.prefetch_stored,
                        snapshot.prefetch_failures
                    ),
                    (1, 1, 0)
                );
                assert!(snapshot.prefetch_completed > 0);
                assert_eq!(cache.usage().unwrap().entries, 1);
                assert!(!cache.contains(key(&paths[2 - index])));
                let restored = cache
                    .load_with_budget(key(&paths[index]), &root)
                    .unwrap()
                    .unwrap()
                    .mosaic;
                let mut request = DecodeRequest::new(&paths[index]);
                request.memory_budget = Some(reference_root.clone());
                let reference = NativeRawDecoder.decode(&request).unwrap().mosaic;
                assert_eq!(restored.metadata, reference.metadata);
                assert_eq!(restored.pixels, reference.pixels);
                let full = [reference.metadata.width, reference.metadata.height];
                assert_eq!(
                    gpu.render(&restored, full).pixels,
                    gpu.render(&reference, full).pixels
                );
                let hdr = gpu.render_raw_half(&restored, full);
                assert_eq!(hdr.len(), full[0] as usize * full[1] as usize * 4);
                assert!(hdr.iter().all(|v| v & 0x7c00 != 0x7c00));
                assert_eq!(hdr, gpu.render_raw_half(&reference, full));
                eprintln!(
                    "RAW worker HDR: {}x{}; all scene-linear binary16 components exact and finite",
                    full[0], full[1]
                );
                drop(reference);
                drop(restored);
                assert_eq!((root.used(), reference_root.used()), (0, 0));
                eprintln!(
                    "RAW worker navigation: direction-index={index}; {}x{} frame and original samples exact; disk-count=1; final=0",
                    full[0], full[1]
                );
            }
        }
    }
    #[test]
    #[ignore = "requires authored EIP pair and local EOS R8 CR3"]
    fn eip_prefetch_restores_exact_sensor_and_fingerprints_complete_package() {
        let packages = [
            PathBuf::from(std::env::var("RRRAH_EIP_APP_FIRST").unwrap()),
            PathBuf::from(std::env::var("RRRAH_EIP_APP_SECOND").unwrap()),
        ];
        let first_fingerprint = SourceFingerprint::from_path(&packages[0]).unwrap();
        let second_fingerprint = SourceFingerprint::from_path(&packages[1]).unwrap();
        assert_eq!(first_fingerprint.file_size, second_fingerprint.file_size);
        assert_eq!(first_fingerprint.modified_ns, second_fingerprint.modified_ns);
        assert_ne!(
            first_fingerprint.sampled_blake3,
            second_fingerprint.sampled_blake3
        );
        let original = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let reference_root = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let mut reference_request = DecodeRequest::new(original);
        reference_request.memory_budget = Some(reference_root.clone());
        let reference = NativeRawDecoder.decode(&reference_request).unwrap().mosaic;
        let directory = tempfile::tempdir().unwrap();
        let budget = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let telemetry = Arc::new(CacheTelemetry::new(true, 128 * 1024 * 1024));
        let mut limits = rrrah_cache::CacheLimits::bytes(128 * 1024 * 1024);
        limits.max_entries = Some(1);
        let worker = RawPrefetcher::with_budget(
            Some(directory.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 1, ahead: 1 },
            limits,
            Some(budget.clone()),
        );
        let mut keys = Vec::new();
        for (index, package) in packages.iter().enumerate() {
            let mut request = DecodeRequest::new(package);
            request.memory_budget = Some(budget.clone());
            let key = CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(package).unwrap(),
                0,
                NativeRawDecoder.mosaic_recipe(&request).unwrap(),
            );
            keys.push(key);
            let paths = if index == 0 {
                vec![PathBuf::from("selected.eip"), package.clone()]
            } else {
                vec![package.clone(), PathBuf::from("selected.eip")]
            };
            worker.finish_foreground_and_submit(
                &paths,
                if index == 0 { 0 } else { 1 },
                if index == 0 {
                    NavDirection::Forward
                } else {
                    NavDirection::Backward
                },
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while telemetry.snapshot().prefetch_completed == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(telemetry.snapshot().prefetch_failures, 0);
            assert_eq!(telemetry.snapshot().prefetch_stored, 1);
            assert_eq!(budget.used(), 0);
            let cache = rrrah_cache::DiskMosaicCache::new(directory.path());
            assert_eq!(cache.usage().unwrap().entries, 1);
            let restored = cache.load_with_budget(key, &budget).unwrap().unwrap().mosaic;
            assert_eq!(restored.metadata, reference.metadata);
            assert_eq!(restored.pixels, reference.pixels);
            drop(restored);
            assert_eq!(budget.used(), 0);
        }
        assert_ne!(
            keys[0], keys[1],
            "different settings packages must not share a sensor cache key"
        );
        drop(worker);
        drop(reference);
        assert_eq!(reference_root.used(), 0);
        eprintln!(
            "EIP forward/backward preload: two complete-package keys, one disk entry, all sensor samples exact, managed peak={}, final=0",
            budget.peak()
        );
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn raw_prefetch_count_limit_preserves_highest_priority_neighbour() {
        let root = tempfile::tempdir().unwrap();
        let budget = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let telemetry = Arc::new(CacheTelemetry::new(true, 128 * 1024 * 1024));
        let mut limits = rrrah_cache::CacheLimits::bytes(128 * 1024 * 1024);
        limits.max_entries = Some(1);
        let prefetcher = RawPrefetcher::with_budget(
            Some(root.path().to_owned()),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 1, ahead: 2 },
            limits,
            Some(budget.clone()),
        );
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let paths = vec![
            root.path().join("missing-previous.cr3"),
            root.path().join("selected.cr3"),
            fixture.clone(),
            root.path().join("missing-distant.cr3"),
        ];
        prefetcher.finish_foreground_and_submit(&paths, 1, NavDirection::Forward);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while telemetry.snapshot().prefetch_completed == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(telemetry.snapshot().prefetch_completed > 0);
        assert_eq!(telemetry.snapshot().prefetch_stored, 1);
        assert_eq!(
            telemetry.snapshot().prefetch_failures,
            0,
            "lower-priority neighbours must not consume work after the count limit"
        );
        let request = DecodeRequest::new(&fixture);
        let key = CacheKey::for_mosaic_recipe(
            &SourceFingerprint::from_path(&fixture).unwrap(),
            0,
            NativeRawDecoder.mosaic_recipe(&request).unwrap(),
        );
        let cache = rrrah_cache::DiskMosaicCache::new(root.path());
        assert!(cache.contains(key));
        assert_eq!(cache.usage().unwrap().entries, 1);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn raw_prefetch_failed_nearest_does_not_consume_count_slot_in_either_direction() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let reference = NativeRawDecoder
            .decode(&DecodeRequest::new(&fixture))
            .unwrap()
            .mosaic;
        for direction in [NavDirection::Forward, NavDirection::Backward] {
            let root = tempfile::tempdir().unwrap();
            let broken = root.path().join("broken.cr3");
            std::fs::write(&broken, b"invalid CR3 payload").unwrap();
            let budget = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
            let telemetry = Arc::new(CacheTelemetry::new(true, 128 * 1024 * 1024));
            let limits = rrrah_cache::CacheLimits {
                max_bytes: 128 * 1024 * 1024,
                max_entries: Some(1),
                ttl: None,
            };
            let worker = RawPrefetcher::with_budget(
                Some(root.path().join("cache")),
                false,
                Arc::new(DecodeGate::new()),
                telemetry.clone(),
                PrefetchWindow { behind: 2, ahead: 2 },
                limits,
                Some(budget.clone()),
            );
            let mut paths = vec![root.path().join("selected.cr3"), broken, fixture.clone()];
            let selected = if direction == NavDirection::Backward {
                paths.reverse();
                2
            } else {
                0
            };
            worker.finish_foreground_and_submit(&paths, selected, direction);
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while telemetry.snapshot().prefetch_completed < 2 && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            let snapshot = telemetry.snapshot();
            assert_eq!(snapshot.prefetch_completed, 2);
            assert_eq!(snapshot.prefetch_failures, 1);
            assert_eq!(snapshot.prefetch_stored, 1);
            assert_eq!(budget.used(), 0);
            let key = CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(&fixture).unwrap(),
                0,
                NativeRawDecoder
                    .mosaic_recipe(&DecodeRequest::new(&fixture))
                    .unwrap(),
            );
            let cache = rrrah_cache::DiskMosaicCache::new(root.path().join("cache"));
            assert_eq!(cache.usage().unwrap().entries, 1);
            let restored = cache.load_with_budget(key, &budget).unwrap().unwrap().mosaic;
            assert_eq!(restored.pixels, reference.pixels);
            assert_eq!(restored.metadata, reference.metadata);
            drop(restored);
            assert_eq!(budget.used(), 0);
            drop(worker);
        }
        eprintln!(
            "RAW failed-nearest fallback: forward/backward; count=1; full original sensor and metadata exact; final=0"
        );
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn raw_prefetch_duplicate_source_does_not_consume_distinct_count_slot() {
        let root = tempfile::tempdir().unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let other = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9074.CR3");
        let copied = root.path().join("identical-content.cr3");
        std::fs::copy(&fixture, &copied).unwrap();
        let budget = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let telemetry = Arc::new(CacheTelemetry::new(true, 128 * 1024 * 1024));
        let worker = RawPrefetcher::with_budget(
            Some(root.path().join("cache")),
            false,
            Arc::new(DecodeGate::new()),
            telemetry.clone(),
            PrefetchWindow { behind: 0, ahead: 4 },
            rrrah_cache::CacheLimits {
                max_bytes: 128 * 1024 * 1024,
                max_entries: Some(2),
                ttl: None,
            },
            Some(budget.clone()),
        );
        worker.finish_foreground_and_submit(
            &[
                root.path().join("selected.cr3"),
                fixture.clone(),
                fixture.clone(),
                copied,
                other.clone(),
            ],
            0,
            NavDirection::Forward,
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while telemetry.snapshot().prefetch_phase != PrefetchPhase::Complete
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.prefetch_phase, PrefetchPhase::Complete);
        assert_eq!(snapshot.prefetch_failures, 0);
        assert_eq!(snapshot.prefetch_stored, 2);
        assert_eq!(snapshot.prefetch_completed, 4);
        let cache = rrrah_cache::DiskMosaicCache::new(root.path().join("cache"));
        assert_eq!(cache.usage().unwrap().entries, 2);
        for path in [&fixture, &other] {
            let request = DecodeRequest::new(path);
            let key = CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(path).unwrap(),
                0,
                NativeRawDecoder.mosaic_recipe(&request).unwrap(),
            );
            let restored = cache.load_with_budget(key, &budget).unwrap().unwrap().mosaic;
            let reference = NativeRawDecoder.decode(&request).unwrap().mosaic;
            assert_eq!(restored.pixels, reference.pixels);
            assert_eq!(restored.metadata, reference.metadata);
            drop(restored);
        }
        assert_eq!(budget.used(), 0);
        drop(worker);
        eprintln!(
            "RAW duplicate preload: four neighbours, duplicate path and duplicate content skipped; two unique full sensors and metadata exact; count=2; final=0"
        );
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn raw_prefetch_respects_shared_budget_and_recovers_after_release() {
        let root = tempfile::tempdir().unwrap();
        let budget = rrrah_cache::MemoryBudget::new(96 * 1024 * 1024);
        let held = budget.try_reserve(budget.limit()).unwrap();
        let gate = Arc::new(DecodeGate::new());
        let telemetry = Arc::new(CacheTelemetry::new(true, 128 * 1024 * 1024));
        let prefetcher = RawPrefetcher::with_budget(
            Some(root.path().to_owned()),
            false,
            gate,
            telemetry.clone(),
            PrefetchWindow { behind: 0, ahead: 1 },
            rrrah_cache::CacheLimits::bytes(128 * 1024 * 1024),
            Some(budget.clone()),
        );
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let paths = vec![PathBuf::from("selected.cr3"), fixture];
        prefetcher.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while telemetry.snapshot().prefetch_completed == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(telemetry.snapshot().prefetch_failures, 1);
        assert_eq!(
            rrrah_cache::DiskMosaicCache::new(root.path())
                .usage()
                .unwrap()
                .entries,
            0
        );
        assert_eq!(budget.used(), budget.limit());
        drop(held);
        prefetcher.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while (telemetry.snapshot().prefetch_stored == 0 || budget.used() != 0)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(telemetry.snapshot().prefetch_stored, 1);
        assert_eq!(
            rrrah_cache::DiskMosaicCache::new(root.path())
                .usage()
                .unwrap()
                .entries,
            1
        );
        assert_eq!(budget.used(), 0);
        assert!(budget.peak() <= budget.limit());
    }

    #[test]
    fn new_camera_formats_enter_gallery_and_directional_prefetch_window() {
        let directory = tempfile::tempdir().unwrap();
        let names = ["00.ERF", "01.kdc", "02.SRW", "03.3FR", "04.sr2"];
        for name in names {
            std::fs::write(directory.path().join(name), []).unwrap();
        }
        std::fs::write(directory.path().join("unsupported.zzz"), []).unwrap();
        std::fs::create_dir(directory.path().join("directory.3FR")).unwrap();
        let paths = scan_folder(directory.path());
        assert_eq!(paths, names.map(|name| directory.path().join(name)));
        let window = PrefetchWindow { behind: 1, ahead: 2 };
        assert_eq!(
            neighbour_prefetch_paths(&paths, 2, NavDirection::Forward, window),
            [paths[3].clone(), paths[4].clone(), paths[1].clone()]
        );
        assert_eq!(
            neighbour_prefetch_paths(&paths, 2, NavDirection::Backward, window),
            [paths[1].clone(), paths[0].clone(), paths[3].clone()]
        );
    }

    #[test]
    fn plain_text_candidates_enter_the_gallery() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("notes.txt"), b"hello").unwrap();
        // Markdown and source files are regular text candidates too.
        std::fs::write(directory.path().join("module.py"), b"print(1)").unwrap();
        std::fs::write(directory.path().join("image.png"), b"not a real png").unwrap();
        let paths = scan_folder(directory.path());
        assert_eq!(
            paths,
            [
                directory.path().join("image.png"),
                directory.path().join("module.py"),
                directory.path().join("notes.txt"),
            ]
        );
    }

    #[test]
    fn extension_filter_is_case_insensitive() {
        assert!(is_supported(Path::new("a.CR3")));
        for ext in ["CR2", "NEF", "ARW", "ORF", "PEF", "RW2", "RAF"] {
            assert!(is_supported(Path::new(&format!("a.{ext}"))));
        }
        assert!(is_supported(Path::new("a.DNG")));
        assert!(is_supported(Path::new("a.TIFF")));
        assert!(is_supported(Path::new("a.jpg")));
    }

    #[test]
    fn configured_raw_window_reaches_worker_and_is_clamped() {
        let paths: Vec<_> = (0..8).map(|i| PathBuf::from(format!("{i}.cr3"))).collect();
        let mut worker = raw_prefetcher_without_worker();
        worker.window = PrefetchWindow { behind: 1, ahead: 3 };
        worker.finish_foreground_and_submit(&paths, 3, NavDirection::Forward);
        let command = worker.pending.try_recv().unwrap();
        assert_eq!(
            command.paths,
            [
                paths[4].clone(),
                paths[5].clone(),
                paths[6].clone(),
                paths[2].clone()
            ]
        );
        worker.finish_foreground_and_submit(&paths, 3, NavDirection::Backward);
        assert_eq!(
            worker.pending.try_recv().unwrap().paths,
            [
                paths[2].clone(),
                paths[1].clone(),
                paths[0].clone(),
                paths[4].clone()
            ]
        );
        assert!(
            neighbour_prefetch_paths(
                &paths,
                3,
                NavDirection::Forward,
                PrefetchWindow { behind: 0, ahead: 0 }
            )
            .is_empty()
        );
        let all = neighbour_prefetch_paths(
            &paths,
            3,
            NavDirection::Forward,
            PrefetchWindow {
                behind: usize::MAX,
                ahead: usize::MAX,
            },
        );
        assert_eq!(all.len(), 7);
        assert!(!all.contains(&paths[3]));
        assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), 7);
    }
    #[test]
    fn neighbour_windows_match_distance_contract_for_every_small_gallery() {
        for len in 0..16 {
            let paths: Vec<_> = (0..len).map(|i| PathBuf::from(i.to_string())).collect();
            for selected in 0..=len {
                for behind in [0, 1, 3, usize::MAX] {
                    for ahead in [0, 2, 5, usize::MAX] {
                        for direction in [NavDirection::None, NavDirection::Forward, NavDirection::Backward] {
                            let actual = neighbour_prefetch_paths(
                                &paths,
                                selected,
                                direction,
                                PrefetchWindow { behind, ahead },
                            );
                            let mut expected = Vec::new();
                            if selected < len {
                                let (left, right) = if direction == NavDirection::Backward {
                                    (ahead, behind)
                                } else {
                                    (behind, ahead)
                                };
                                for index in 0..len {
                                    if (index < selected && selected - index <= left)
                                        || (index > selected && index - selected <= right)
                                    {
                                        expected.push(index);
                                    }
                                }
                                expected.sort_by_key(|&index| {
                                    let priority_side = if direction == NavDirection::Forward {
                                        index > selected
                                    } else {
                                        index < selected
                                    };
                                    (!priority_side, index.abs_diff(selected))
                                });
                            }
                            assert_eq!(
                                neighbour_prefetch_indices(
                                    len,
                                    selected,
                                    direction,
                                    PrefetchWindow { behind, ahead },
                                ),
                                expected
                            );
                            let expected: Vec<_> = expected.into_iter().map(|i| paths[i].clone()).collect();
                            assert_eq!(
                                actual, expected,
                                "len={len} selected={selected} behind={behind} ahead={ahead} direction={direction:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn jobs_are_bounded_around_selection() {
        let m = GalleryModel {
            items: (0..5)
                .map(|i| GalleryItem {
                    path: PathBuf::from(format!("{i}.cr3")),
                    thumbnail: None,
                })
                .collect(),
            ..GalleryModel::default()
        };
        let jobs = m.jobs(2, 1).collect::<Vec<_>>();
        assert_eq!(jobs.len(), 3);
        assert_eq!(jobs[0].index, 1);
        assert_eq!(
            m.jobs(2, usize::MAX).map(|job| job.index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );
        assert_eq!(m.jobs(usize::MAX, usize::MAX).count(), 0);
        assert_eq!(m.jobs(5, 1).count(), 0);
        assert_eq!(GalleryModel::default().jobs(0, usize::MAX).count(), 0);
        assert!(m.prefetch_jobs(5).is_empty());
        assert!(m.prefetch_jobs(usize::MAX).is_empty());
        assert!(GalleryModel::default().prefetch_jobs(1).is_empty());
    }

    #[test]
    fn prefetch_plan_is_forward_biased_and_bounded() {
        let m = GalleryModel {
            items: (0..20)
                .map(|i| GalleryItem {
                    path: PathBuf::from(format!("{i}.cr3")),
                    thumbnail: None,
                })
                .collect(),
            ..GalleryModel::default()
        };
        let plan = m.prefetch_plan(10, 42);
        assert_eq!(plan.len(), 8);
        assert_eq!(plan[0].thumbnail.index, 10);
        assert_eq!(plan[1].thumbnail.index, 9);
        assert_eq!(plan[2].thumbnail.index, 8);
        assert_eq!(plan[7].thumbnail.index, 15);
        assert!(plan.iter().all(|job| job.generation == 42));
        assert_eq!(
            plan.iter().map(|job| job.priority).collect::<Vec<_>>(),
            vec![0, 1, 1, 1, 1, 1, 1, 1]
        );
    }

    #[test]
    fn prefetch_plan_handles_edges_without_duplicates() {
        let m = GalleryModel {
            items: (0..3)
                .map(|i| GalleryItem {
                    path: PathBuf::from(format!("{i}.dng")),
                    thumbnail: None,
                })
                .collect(),
            ..GalleryModel::default()
        };
        let plan = m.prefetch_plan(0, 1);
        assert_eq!(
            plan.iter().map(|j| j.thumbnail.index).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    #[ignore = "paired resident path-plan microbenchmark; no file I/O"]
    fn directional_prefetch_iterator_paired_profile() {
        let paths: Vec<_> = (0..1024)
            .map(|i| PathBuf::from(format!("collection/{i:06}.png")))
            .collect();
        let mut rows = Vec::new();
        for (behind, ahead, iterations) in [(2, 5, 20000), (100, 100, 1000)] {
            let window = PrefetchWindow { behind, ahead };
            let run = |old: bool| {
                let start = std::time::Instant::now();
                for _ in 0..iterations {
                    let result: Vec<PathBuf> = if old {
                        neighbour_prefetch_indices(paths.len(), 512, NavDirection::Forward, window)
                            .into_iter()
                            .map(|i| paths[i].clone())
                            .collect()
                    } else {
                        neighbour_prefetch_paths(&paths, 512, NavDirection::Forward, window)
                    };
                    std::hint::black_box(result);
                }
                start.elapsed().as_nanos() as u64
            };
            run(true);
            run(false);
            for pair in 0..9 {
                let (old, new) = if pair % 2 == 0 {
                    (run(true), run(false))
                } else {
                    let new = run(false);
                    (run(true), new)
                };
                rows.push(serde_json::json!({"behind":behind,"ahead":ahead,"iterations":iterations,"pair":pair,"old_ns":old,"new_ns":new}));
            }
        }
        eprintln!(
            "PREFETCH_PAIRED_PROFILE {}",
            serde_json::to_string(&rows).unwrap()
        );
    }
    #[test]
    fn filtered_raw_neighbours_preserve_mixed_gallery_order_and_boundaries() {
        let paths: Vec<_> = [
            "a.png", "b.cr3", "c.jpg", "d.nef", "e.webp", "f.dng", "g.hdr", "h.arw",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        let mut cases = 0;
        for count in 0..=paths.len() {
            for selected in (0..=count).chain([usize::MAX]) {
                for direction in [NavDirection::None, NavDirection::Forward, NavDirection::Backward] {
                    for behind in [0, 1, 3, usize::MAX] {
                        for ahead in [0, 1, 3, usize::MAX] {
                            let window = PrefetchWindow { behind, ahead };
                            let expected: Vec<_> =
                                neighbour_prefetch_paths(&paths[..count], selected, direction, window)
                                    .into_iter()
                                    .filter(|path| rrrah_decode::is_supported_raw_path(path))
                                    .collect();
                            assert_eq!(
                                raw_neighbour_prefetch_paths(&paths[..count], selected, direction, window),
                                expected
                            );
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 2592);
    }

    #[test]
    #[ignore = "manual alternating paired mixed-gallery RAW planning profile"]
    fn raw_prefetch_filtered_clone_paired_profile() {
        use std::{hint::black_box, time::Instant};
        let paths: Vec<_> = (0..1024)
            .map(|i| {
                PathBuf::from(format!(
                    "collection/subfolder/image-{i:05}.{}",
                    if i % 4 == 0 { "cr3" } else { "png" }
                ))
            })
            .collect();
        for window in [
            PrefetchWindow { behind: 2, ahead: 5 },
            PrefetchWindow {
                behind: 100,
                ahead: 100,
            },
        ] {
            let run = |candidate| {
                let start = Instant::now();
                for _ in 0..4 {
                    for selected in 0..paths.len() {
                        let result = if candidate {
                            raw_neighbour_prefetch_paths(
                                black_box(&paths),
                                black_box(selected),
                                NavDirection::Forward,
                                window,
                            )
                        } else {
                            neighbour_prefetch_paths(
                                black_box(&paths),
                                black_box(selected),
                                NavDirection::Forward,
                                window,
                            )
                            .into_iter()
                            .filter(|path| rrrah_decode::is_supported_raw_path(path))
                            .collect()
                        };
                        black_box(result);
                    }
                }
                start.elapsed().as_nanos()
            };
            run(false);
            run(true);
            for pair in 0..12 {
                let (previous_ns, filtered_ns) = if pair % 2 == 0 {
                    (run(false), run(true))
                } else {
                    let filtered = run(true);
                    (run(false), filtered)
                };
                eprintln!(
                    "RAW_PLAN_AB behind={} ahead={} pair={pair} plans=4096 previous_ns={previous_ns} filtered_ns={filtered_ns}",
                    window.behind, window.ahead
                );
            }
        }
    }

    #[test]
    fn virtual_maximum_collection_prefetch_stays_lazy_and_never_overflows() {
        let maximum = usize::MAX;
        let full = PrefetchWindow {
            behind: maximum,
            ahead: maximum,
        };
        for selected in [0, maximum / 2, maximum - 1] {
            for direction in [NavDirection::None, NavDirection::Forward, NavDirection::Backward] {
                let iterator = neighbour_prefetch_iterator(maximum, selected, direction, full);
                assert_eq!(iterator.size_hint(), (maximum - 1, Some(maximum - 1)));
                let actual: Vec<_> = iterator.take(16).collect();
                let ascend = selected == 0 || selected != maximum - 1 && direction == NavDirection::Forward;
                let expected: Vec<_> = (1..=16)
                    .map(|step| if ascend { selected + step } else { selected - step })
                    .collect();
                assert_eq!(actual, expected);
            }
        }
        let window = PrefetchWindow { behind: 2, ahead: 4 };
        for (direction, expected) in [
            (NavDirection::Forward, vec![maximum - 1, maximum - 3, maximum - 4]),
            (
                NavDirection::Backward,
                vec![maximum - 3, maximum - 4, maximum - 5, maximum - 6, maximum - 1],
            ),
            (NavDirection::None, vec![maximum - 3, maximum - 4, maximum - 1]),
        ] {
            assert_eq!(
                neighbour_prefetch_iterator(maximum, maximum - 2, direction, window).collect::<Vec<_>>(),
                expected
            );
        }
        for (count, selected) in [(maximum, maximum), (0, maximum), (0, 0), (1, 0)] {
            for direction in [NavDirection::None, NavDirection::Forward, NavDirection::Backward] {
                let mut iterator = neighbour_prefetch_iterator(count, selected, direction, full);
                assert_eq!(iterator.size_hint(), (0, Some(0)));
                assert_eq!(iterator.next(), None);
            }
        }
    }
    #[test]
    fn directional_prefetch_matches_sorted_distance_model_for_all_small_windows() {
        let mut cases = 0;
        for count in 0..=32 {
            let paths: Vec<_> = (0..count).map(|i| PathBuf::from(format!("{i}.png"))).collect();
            for selected in (0..=count).chain(std::iter::once(usize::MAX)) {
                for direction in [NavDirection::None, NavDirection::Forward, NavDirection::Backward] {
                    for behind in [0, 1, 2, 5, usize::MAX] {
                        for ahead in [0, 1, 2, 5, usize::MAX] {
                            let (left, right) = if direction == NavDirection::Backward {
                                (ahead, behind)
                            } else {
                                (behind, ahead)
                            };
                            let mut expected: Vec<_> = (0..count)
                                .filter(|&i| {
                                    selected < count
                                        && i != selected
                                        && if i < selected {
                                            selected - i <= left
                                        } else {
                                            i - selected <= right
                                        }
                                })
                                .collect();
                            expected.sort_unstable_by_key(|&i| {
                                (
                                    if direction == NavDirection::Forward {
                                        i < selected
                                    } else {
                                        i > selected
                                    },
                                    i.abs_diff(selected),
                                )
                            });
                            let window = PrefetchWindow { behind, ahead };
                            assert_eq!(
                                neighbour_prefetch_indices(count, selected, direction, window),
                                expected
                            );
                            assert_eq!(
                                neighbour_prefetch_paths(&paths, selected, direction, window),
                                expected.iter().map(|&i| paths[i].clone()).collect::<Vec<_>>()
                            );
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 44550);
    }
    #[test]
    fn raw_prefetch_paths_are_two_back_then_five_ahead() {
        let paths = (0..20)
            .map(|i| PathBuf::from(format!("{i}.cr3")))
            .collect::<Vec<_>>();
        assert_eq!(
            raw_prefetch_paths(&paths, 10, NavDirection::None),
            [9, 8, 11, 12, 13, 14, 15].map(|i| PathBuf::from(format!("{i}.cr3")))
        );
        assert_eq!(
            raw_prefetch_paths(&paths, 10, NavDirection::Forward),
            [11, 12, 13, 14, 15, 9, 8].map(|i| PathBuf::from(format!("{i}.cr3"))),
            "forward travel warms the upcoming frames before revisited frames"
        );
    }

    #[test]
    fn raw_prefetch_paths_swap_window_when_travelling_backward() {
        let paths = (0..20)
            .map(|i| PathBuf::from(format!("{i}.cr3")))
            .collect::<Vec<_>>();
        assert_eq!(
            raw_prefetch_paths(&paths, 10, NavDirection::Backward),
            [9, 8, 7, 6, 5, 11, 12].map(|i| PathBuf::from(format!("{i}.cr3")))
        );
    }

    #[test]
    fn raw_prefetch_backward_window_is_bounded_at_gallery_edges() {
        let paths = (0..7)
            .map(|i| PathBuf::from(format!("{i}.dng")))
            .collect::<Vec<_>>();

        assert_eq!(
            raw_prefetch_paths(&paths, 0, NavDirection::Backward),
            [1, 2].map(|i| PathBuf::from(format!("{i}.dng")))
        );
        assert_eq!(
            raw_prefetch_paths(&paths, 6, NavDirection::Backward),
            [5, 4, 3, 2, 1].map(|i| PathBuf::from(format!("{i}.dng")))
        );
    }

    #[test]
    fn raw_prefetch_window_is_bounded_at_both_gallery_edges() {
        let paths = (0..7)
            .map(|i| PathBuf::from(format!("{i}.dng")))
            .collect::<Vec<_>>();

        assert_eq!(
            raw_prefetch_paths(&paths, 0, NavDirection::None),
            [1, 2, 3, 4, 5].map(|i| PathBuf::from(format!("{i}.dng")))
        );
        assert_eq!(
            raw_prefetch_paths(&paths, 6, NavDirection::None),
            [5, 4].map(|i| PathBuf::from(format!("{i}.dng")))
        );
        assert!(raw_prefetch_paths(&paths, paths.len(), NavDirection::None).is_empty());
        assert!(raw_prefetch_paths(&[], 0, NavDirection::None).is_empty());
    }

    #[test]
    fn dropping_thumbnail_prefetcher_cancels_active_loader() {
        let budget = rrrah_cache::MemoryBudget::new(64);
        let loader_credit = budget.try_reserve(64).unwrap();
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let (finished_tx, finished_rx) = bounded(1);
        let prefetcher = Prefetcher::new_with_cancel(1, move |_, token| {
            // Model resources owned by the decoder closure, not its result.
            let _keep_decoder_credit_alive = &loader_credit;
            started_tx.send(token.clone()).unwrap();
            release_rx.recv().unwrap();
            finished_tx.send(token.is_cancelled()).unwrap();
            None
        });
        prefetcher.submit([thumbnail_job(1)]);
        let token = recv_test(&started_rx);
        assert!(!token.is_cancelled());
        let (dropped_tx, dropped_rx) = bounded(1);
        let dropping = thread::spawn(move || {
            drop(prefetcher);
            dropped_tx.send(()).unwrap();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !token.is_cancelled() {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(token.is_cancelled());
        assert!(
            dropped_rx.try_recv().is_err(),
            "drop returned before loader finished"
        );
        assert_eq!(budget.used(), 64);
        release_tx.send(()).unwrap();
        assert!(recv_test(&finished_rx));
        recv_test(&dropped_rx);
        dropping.join().unwrap();
        assert_eq!(budget.used(), 0, "decoder credit outlived prefetcher shutdown");
    }

    #[test]
    fn thumbnail_viewport_cancels_active_loader() {
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let prefetcher = Prefetcher::new_with_cancel(1, move |job, token| {
            if job.index == 1 {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                assert!(token.is_cancelled());
                return None;
            }
            assert!(!token.is_cancelled());
            Some(thumbnail_ready(job.index))
        });
        prefetcher.submit([thumbnail_job(1)]);
        recv_test(&started_rx);
        prefetcher.submit([thumbnail_job(2)]);
        release_tx.send(()).unwrap();
        assert_eq!(recv_test(&prefetcher.rx).index, 2);
        assert!(prefetcher.try_recv().is_none());
    }

    #[test]
    fn thumbnail_worker_drops_an_inflight_stale_generation() {
        let (started_tx, started_rx) = bounded(2);
        let (release_tx, release_rx) = bounded(0);
        let (finished_tx, finished_rx) = bounded(2);
        let prefetcher = Prefetcher::new(1, move |job| {
            started_tx.send(job.index).unwrap();
            if job.index == 1 {
                release_rx.recv().unwrap();
            }
            finished_tx.send(job.index).unwrap();
            Some(thumbnail_ready(job.index))
        });

        prefetcher.submit([thumbnail_job(1)]);
        assert_eq!(recv_test(&started_rx), 1);

        // This generation becomes current while job 1 is inside the injected
        // loader. Releasing it must not allow its result into the ready queue.
        prefetcher.submit([thumbnail_job(2)]);
        release_tx.send(()).unwrap();
        assert_eq!(recv_test(&finished_rx), 1);
        assert_eq!(recv_test(&started_rx), 2);
        assert_eq!(recv_test(&finished_rx), 2);

        assert_eq!(recv_test(&prefetcher.rx).index, 2);
        assert!(prefetcher.try_recv().is_none());
    }

    #[test]
    fn thumbnail_submit_never_consumes_beyond_window_capacity() {
        let prefetcher = Prefetcher::new(1, |job| Some(thumbnail_ready(job.index)));
        let jobs = std::iter::once(thumbnail_job(42)).chain(std::iter::from_fn(|| {
            panic!("jobs outside the admitted window must not be requested")
        }));
        prefetcher.submit(jobs);
        assert_eq!(recv_test(&prefetcher.rx).index, 42);
    }

    #[test]
    fn thumbnail_queue_replaces_stale_pending_window_at_capacity() {
        let (started_tx, started_rx) = bounded(8);
        let (release_tx, release_rx) = bounded(0);
        let (finished_tx, finished_rx) = bounded(8);
        let prefetcher = Prefetcher::new(2, move |job| {
            started_tx.send(job.index).unwrap();
            if job.index == 0 {
                release_rx.recv().unwrap();
            }
            finished_tx.send(job.index).unwrap();
            Some(thumbnail_ready(job.index))
        });

        prefetcher.submit([thumbnail_job(0)]);
        assert_eq!(recv_test(&started_rx), 0);
        prefetcher.submit([thumbnail_job(1), thumbnail_job(2)]);

        // The newest submission drains both queued stale jobs. Capacity two
        // admits only 10 and 11; 12 is deterministically rejected.
        prefetcher.submit([thumbnail_job(10), thumbnail_job(11), thumbnail_job(12)]);
        release_tx.send(()).unwrap();
        assert_eq!(recv_test(&finished_rx), 0);
        assert_eq!(recv_test(&started_rx), 10);
        assert_eq!(recv_test(&finished_rx), 10);
        assert_eq!(recv_test(&started_rx), 11);
        assert_eq!(recv_test(&finished_rx), 11);
        assert!(started_rx.try_recv().is_err());

        assert_eq!(recv_test(&prefetcher.rx).index, 10);
        assert_eq!(recv_test(&prefetcher.rx).index, 11);
        assert!(prefetcher.try_recv().is_none());
    }

    #[test]
    fn empty_thumbnail_window_releases_ready_and_inflight_managed_pixels() {
        const BYTES: usize = 4096;
        for _ in 0..32 {
            let budget = rrrah_core::MemoryBudget::new((BYTES * 2) as u64);
            let worker_budget = budget.clone();
            let (started_tx, started_rx) = bounded(4);
            let (release_tx, release_rx) = bounded(1);
            let prefetcher = Prefetcher::new_with_cancel(3, move |job, token| {
                let pixels = worker_budget.try_buffer(BYTES, job.index as u8).unwrap().freeze();
                started_tx.send((job.index, token.clone())).unwrap();
                if job.index == 1 {
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    assert!(token.is_cancelled());
                } else {
                    assert!(!token.is_cancelled());
                }
                Some(ThumbnailReady {
                    source_stamp: SourceStamp::default(),
                    index: job.index,
                    width: 32,
                    height: 32,
                    pixels: pixels.into(),
                })
            });
            prefetcher.submit([thumbnail_job(0), thumbnail_job(1), thumbnail_job(2)]);
            assert_eq!(recv_test(&started_rx).0, 0);
            let (active, token) = recv_test(&started_rx);
            assert_eq!(active, 1);
            // Starting 1 proves 0 was published; 2 is still queued.
            assert_eq!(budget.used(), (BYTES * 2) as u64);
            prefetcher.submit(std::iter::empty());
            assert!(token.is_cancelled());
            assert!(prefetcher.pending.is_empty());
            assert!(prefetcher.try_recv().is_none());
            assert_eq!(budget.used(), BYTES as u64);
            prefetcher.submit([thumbnail_job(3)]);
            release_tx.send(()).unwrap();
            assert_eq!(recv_test(&started_rx).0, 3);
            let ready = recv_test(&prefetcher.rx);
            assert_eq!(ready.index, 3);
            assert!(ready.pixels.iter().all(|&byte| byte == 3));
            assert_eq!(budget.used(), BYTES as u64);
            assert!(prefetcher.try_recv().is_none());
            assert!(started_rx.try_recv().is_err());
            drop(ready);
            drop(prefetcher);
            assert_eq!(budget.used(), 0);
            assert_eq!(budget.peak(), (BYTES * 2) as u64);
        }
    }

    #[test]
    fn thumbnail_submit_discards_already_ready_stale_generation() {
        let (started_tx, started_rx) = bounded(4);
        let (release_tx, release_rx) = bounded(0);
        let prefetcher = Prefetcher::new(2, move |job| {
            started_tx.send(job.index).unwrap();
            if job.index == 99 {
                release_rx.recv().unwrap();
            }
            Some(thumbnail_ready(job.index))
        });

        // Reaching job 99 proves that job 1 has completed and its ready pixel
        // buffer is resident in the output channel. Keep 99 in flight while a
        // newer generation atomically replaces both queues.
        prefetcher.submit([thumbnail_job(1), thumbnail_job(99)]);
        assert_eq!(recv_test(&started_rx), 1);
        assert_eq!(recv_test(&started_rx), 99);
        prefetcher.submit([thumbnail_job(2)]);

        release_tx.send(()).unwrap();
        assert_eq!(recv_test(&started_rx), 2);
        assert_eq!(recv_test(&prefetcher.rx).index, 2);
        assert!(prefetcher.try_recv().is_none());
    }

    #[test]
    fn raw_invalid_selection_cancels_previous_plan_and_allows_fresh_resume() {
        let paths = vec![PathBuf::from("selected.dng"), PathBuf::from("next.dng")];
        for empty in [false, true] {
            let prefetcher = raw_prefetcher_without_worker();
            prefetcher.finish_foreground_and_submit(&paths, 0, NavDirection::Forward);
            let generation = prefetcher.generation.load(Ordering::Acquire);
            let old = GenerationToken::new(Arc::clone(&prefetcher.generation), generation);
            assert_eq!(prefetcher.pending.len(), 1);
            if empty {
                prefetcher.finish_foreground_and_submit(&[], 0, NavDirection::Forward);
            } else {
                prefetcher.finish_foreground_and_submit(&paths, paths.len(), NavDirection::Backward);
            }
            assert!(old.is_cancelled(), "empty={empty}");
            assert!(prefetcher.pending.is_empty(), "empty={empty}");
            // A delayed status report from the old worker cannot revive this plan.
            prefetcher
                .telemetry
                .set_prefetch_phase(generation, PrefetchPhase::Writing);
            prefetcher.telemetry.record_prefetch_stored(generation, 4096);
            let snapshot = prefetcher.telemetry.snapshot();
            assert_eq!(snapshot.prefetch_phase, PrefetchPhase::Idle);
            assert_eq!((snapshot.prefetch_planned, snapshot.prefetch_stored), (0, 0));
            assert_eq!(
                prefetcher.state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND,
                0
            );
            prefetcher.finish_foreground_and_submit(&paths, 1, NavDirection::Backward);
            let resumed = prefetcher.pending.try_recv().unwrap();
            assert_ne!(resumed.generation, generation);
            assert_eq!(resumed.generation, prefetcher.generation.load(Ordering::Acquire));
            assert_eq!(resumed.paths, vec![paths[0].clone()]);
        }
    }

    #[test]
    fn raw_queue_is_latest_wins_and_bounded_to_one_command() {
        let prefetcher = raw_prefetcher_without_worker();
        let paths = (0..20)
            .map(|index| PathBuf::from(format!("{index}.cr3")))
            .collect::<Vec<_>>();

        prefetcher.finish_foreground_and_submit(&paths, 3, NavDirection::None);
        let first_generation = prefetcher.generation.load(Ordering::Acquire);
        prefetcher.finish_foreground_and_submit(&paths, 10, NavDirection::None);

        assert_eq!(prefetcher.pending.len(), 1);
        let command = prefetcher.pending.try_recv().unwrap();
        assert!(command.generation > first_generation);
        assert_eq!(command.generation, prefetcher.generation.load(Ordering::Acquire));
        assert_eq!(command.paths, raw_prefetch_paths(&paths, 10, NavDirection::None));
        assert!(prefetcher.pending.try_recv().is_err());
    }

    #[test]
    fn foreground_pause_invalidates_pending_then_resumes_fresh_generation() {
        let prefetcher = raw_prefetcher_without_worker();
        let paths = (0..12)
            .map(|index| PathBuf::from(format!("{index}.dng")))
            .collect::<Vec<_>>();

        prefetcher.finish_foreground_and_submit(&paths, 4, NavDirection::None);
        let stale_generation = prefetcher.generation.load(Ordering::Acquire);
        assert_eq!(prefetcher.pending.len(), 1);

        prefetcher.begin_foreground();
        assert_ne!(
            prefetcher.state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND,
            0
        );
        assert!(prefetcher.pending.is_empty());
        assert_ne!(prefetcher.generation.load(Ordering::Acquire), stale_generation);

        prefetcher.finish_foreground_and_submit(&paths, 5, NavDirection::None);
        assert_eq!(
            prefetcher.state.load(Ordering::Acquire) & RAW_PREFETCH_FOREGROUND,
            0
        );
        let resumed = prefetcher.pending.try_recv().unwrap();
        assert_eq!(resumed.generation, prefetcher.generation.load(Ordering::Acquire));
        assert_eq!(resumed.paths, raw_prefetch_paths(&paths, 5, NavDirection::None));
    }

    #[test]
    fn foreground_bit_prevents_new_store_admission_without_losing_state() {
        let state = Arc::new(AtomicU8::new(0));
        let admitted = RawStoreAdmission::try_acquire(&state).unwrap();

        state.fetch_or(RAW_PREFETCH_FOREGROUND, Ordering::AcqRel);
        assert!(RawStoreAdmission::try_acquire(&state).is_none());

        drop(admitted);
        assert_eq!(
            state.load(Ordering::Acquire),
            RAW_PREFETCH_FOREGROUND,
            "finishing an admitted store must preserve a concurrent foreground pause"
        );
        state.fetch_and(!RAW_PREFETCH_FOREGROUND, Ordering::Release);
        assert!(RawStoreAdmission::try_acquire(&state).is_some());
    }

    #[test]
    fn rapid_navigation_never_accumulates_raw_commands() {
        let prefetcher = raw_prefetcher_without_worker();
        let paths = (0..128)
            .map(|index| PathBuf::from(format!("{index}.cr2")))
            .collect::<Vec<_>>();

        for step in 0..10_000 {
            if step % 17 == 0 {
                prefetcher.begin_foreground();
                assert!(prefetcher.pending.is_empty());
            }
            let selected = (step * 37) % paths.len();
            prefetcher.finish_foreground_and_submit(&paths, selected, NavDirection::None);
            assert!(prefetcher.pending.len() <= 1, "step {step}");
        }

        let latest = prefetcher.pending.try_recv().unwrap();
        let selected = ((10_000 - 1) * 37) % paths.len();
        assert_eq!(
            latest.paths,
            raw_prefetch_paths(&paths, selected, NavDirection::None)
        );
        assert_eq!(latest.generation, prefetcher.generation.load(Ordering::Acquire));
    }
}

#[cfg(test)]
#[allow(unused_imports)]
mod cyclic_prefetch_tests {
    use super::*;
    #[test]
    fn cyclic_windows_match_independent_modulo_model_without_duplicates() {
        let mut cases = 0;
        for count in 0..=12usize {
            for selected in (0..=count).chain([usize::MAX]) {
                for direction in [NavDirection::None, NavDirection::Forward, NavDirection::Backward] {
                    for behind in [0, 1, 3, usize::MAX] {
                        for ahead in [0, 1, 3, usize::MAX] {
                            let window = PrefetchWindow { behind, ahead };
                            let mut expected = Vec::new();
                            if selected < count {
                                let (left, right) = if direction == NavDirection::Backward {
                                    (ahead, behind)
                                } else {
                                    (behind, ahead)
                                };
                                let sides = if direction == NavDirection::Forward {
                                    [(1i64, right), (-1, left)]
                                } else {
                                    [(-1i64, left), (1, right)]
                                };
                                for (sign, length) in sides {
                                    for offset in 1..=length.min(count - 1) {
                                        let index = (selected as i64 + sign * offset as i64)
                                            .rem_euclid(count as i64)
                                            as usize;
                                        if !expected.contains(&index) {
                                            expected.push(index);
                                        }
                                    }
                                }
                            }
                            let actual =
                                cyclic_neighbour_prefetch_indices(count, selected, direction, window);
                            assert_eq!(
                                actual, expected,
                                "count={count} selected={selected} direction={direction:?} window={window:?}"
                            );
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 4992);
    }
    #[test]
    fn virtual_maximum_cycles_stay_lazy_overflow_safe_and_wrap_direction_correct() {
        let count = usize::MAX;
        for selected in [0, 1, count - 2, count - 1] {
            for direction in [NavDirection::None, NavDirection::Forward, NavDirection::Backward] {
                for window in [
                    PrefetchWindow {
                        behind: usize::MAX,
                        ahead: usize::MAX,
                    },
                    PrefetchWindow {
                        behind: 0,
                        ahead: usize::MAX,
                    },
                    PrefetchWindow {
                        behind: usize::MAX,
                        ahead: 0,
                    },
                ] {
                    let values: Vec<_> =
                        cyclic_neighbour_prefetch_iterator(count, selected, direction, window)
                            .take(16)
                            .collect();
                    assert_eq!(values.len(), 16);
                    assert!(!values.contains(&selected));
                    let mut unique = values.clone();
                    unique.sort_unstable();
                    unique.dedup();
                    assert_eq!(unique.len(), 16);
                    let (behind, ahead) = if direction == NavDirection::Backward {
                        (window.ahead, window.behind)
                    } else {
                        (window.behind, window.ahead)
                    };
                    let left = if direction == NavDirection::Forward {
                        ahead == 0
                    } else {
                        behind != 0
                    };
                    for (offset, &actual) in values.iter().enumerate() {
                        let n = count as u128;
                        let p = selected as u128;
                        let d = offset as u128 + 1;
                        let expected = if left { (p + n - d) % n } else { (p + d) % n };
                        assert_eq!(actual, expected as usize);
                    }
                }
            }
        }
        assert_eq!(
            container_prefetch_direction(count, 0, Some(count - 1), true),
            NavDirection::Forward
        );
        assert_eq!(
            container_prefetch_direction(count, count - 1, Some(0), true),
            NavDirection::Backward
        );
        assert_eq!(
            container_prefetch_direction(4, 0, Some(3), false),
            NavDirection::Backward
        );
        assert_eq!(
            container_prefetch_direction(4, 0, Some(3), true),
            NavDirection::Forward
        );
    }
}

#[cfg(test)]
#[allow(unused_imports)]
mod repeat_phase_prefetch_tests {
    use super::*;
    #[test]
    fn final_pass_is_linear_and_auto_wrap_direction_is_explicit() {
        let window = PrefetchWindow { ahead: 2, behind: 0 };
        let repeating = container_prefetch_plan(4, 3, Some(2), true, Some(true), window);
        assert_eq!(repeating.indices, [0, 1]);
        assert!(repeating.cyclic);
        let final_pass = container_prefetch_plan(4, 3, Some(2), true, Some(false), window);
        assert!(final_pass.indices.is_empty());
        assert!(!final_pass.cyclic);
        let wrapped_final = container_prefetch_plan(4, 0, Some(3), true, Some(false), window);
        assert_eq!(wrapped_final.direction, NavDirection::Forward);
        assert_eq!(wrapped_final.indices, [1, 2]);
        let manual = container_prefetch_plan(4, 2, Some(3), true, None, window);
        assert_eq!(manual.direction, NavDirection::Backward);
        assert_eq!(manual.indices, [1, 0]);
        let page = container_prefetch_plan(4, 3, Some(2), false, Some(true), window);
        assert!(!page.cyclic);
        assert!(page.indices.is_empty());
    }
}
