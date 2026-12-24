//! Background foreground-priority asset loader, prefetch, and thumbnail decoding.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
#[cfg(test)]
use rrrah_cache::MosaicRamCache;
use rrrah_cache::{CacheKey, DiskMosaicCache, SourceFingerprint};
use rrrah_core::DecodedMosaic;
use rrrah_decode::{DecodeRequest, DecodeTimings, GenerationToken, NativeRawDecoder, RawDecoder};
use winit::event_loop::EventLoopProxy;

#[cfg(test)]
use crate::cli::UntaggedColor;
use crate::cli::{RasterInterpretation, disk_cache_with_limits, retained_queue_budget};
#[cfg(debug_assertions)]
#[allow(unused_imports)]
use crate::gpu_recovery_probe;
#[allow(unused_imports)]
use crate::{
    asset_cache, cache_maintenance,
    cache_telemetry::CacheTelemetry,
    cache_writer::CacheWriter,
    decode_gate::{DecodeGate, ForegroundTicket},
    edit_store, gallery,
    gallery::NavDirection,
    glb_cache, model_asset, model_swap,
    pipeline_telemetry::{CacheRoute, FrontendTimings, PipelineStageState, RawKind},
    raw_load_policy, source_validation,
};

#[derive(Debug)]
pub(crate) enum LoadEvent {
    Progress {
        generation: u64,
        raw_kind: RawKind,
        cache_route: Option<CacheRoute>,
        timings: FrontendTimings,
    },
    Ready {
        generation: u64,
        mosaic: DecodedMosaic,
        lease: Option<rrrah_cache::CacheLease<asset_cache::UnifiedAsset>>,
        raw_kind: RawKind,
        cache_route: CacheRoute,
        elapsed: Duration,
        requested_at: Instant,
        ready_published_at: Instant,
        frontend: FrontendTimings,
        decode: Option<DecodeTimings>,
    },
    ModelReady {
        generation: u64,
        mesh: model_asset::ModelAsset,
        lease: Option<rrrah_cache::CacheLease<asset_cache::UnifiedAsset>>,
        elapsed: Duration,
    },
    RasterReady {
        region_store: Option<rrrah_swap::SwapStore>,
        generation: u64,
        image_index: usize,
        scalar_window: Option<rrrah_decode::ScalarWindow>,
        raster: rrrah_core::DecodedRaster,
        lease: Option<rrrah_cache::CacheLease<asset_cache::UnifiedAsset>>,
        assumed_srgb: bool,
        development: Option<rrrah_core::develop::DevelopOptions>,
        elapsed: Duration,
    },
    Failed {
        generation: u64,
        error: String,
    },
}

impl LoadEvent {
    pub(crate) fn generation(&self) -> u64 {
        match self {
            Self::Progress { generation, .. }
            | Self::Ready { generation, .. }
            | Self::ModelReady { generation, .. }
            | Self::RasterReady { generation, .. }
            | Self::Failed { generation, .. } => *generation,
        }
    }
}

#[derive(Debug)]
pub(crate) enum WakeEvent {
    AccessKit(accesskit_winit::Event),
    LoadProgress,
    Library,
}
impl From<accesskit_winit::Event> for WakeEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::AccessKit(event)
    }
}

// The production wake remains the native event-loop proxy; tests can drive
// the same worker/channel pipeline without creating a window or event loop.
pub(crate) enum LoaderWake {
    Window(EventLoopProxy<WakeEvent>),
    #[cfg(test)]
    Headless,
    #[cfg(test)]
    ObservePrefetch(Sender<(u64, PathBuf, bool)>),
    #[cfg(test)]
    ObserveCollection {
        prefetch: Sender<(u64, PathBuf, bool)>,
        cache: Sender<(u64, usize, u64, u64, u64, u64)>,
    },
    #[cfg(test)]
    GatePrefetch {
        started: Sender<(u64, PathBuf)>,
        proceed: Receiver<()>,
        completed: Sender<(u64, PathBuf, bool)>,
    },
}
impl LoaderWake {
    #[cfg(test)]
    pub(crate) fn observe_prefetch(&self, generation: u64, path: &std::path::Path, retained: bool) {
        let sender = match self {
            Self::ObservePrefetch(sender) => sender,
            Self::ObserveCollection { prefetch, .. } => prefetch,
            Self::GatePrefetch { completed, .. } => completed,
            _ => return,
        };
        let _ = sender.send((generation, path.to_path_buf(), retained));
    }
    pub(crate) fn notify(&self) {
        match self {
            Self::Window(proxy) => {
                let _ = proxy.send_event(WakeEvent::LoadProgress);
            }
            #[cfg(test)]
            Self::Headless
            | Self::ObservePrefetch(_)
            | Self::ObserveCollection { .. }
            | Self::GatePrefetch { .. } => {}
        }
    }
}

#[derive(Debug)]
pub(crate) struct LoadRequest {
    pub(crate) prefetch_paths: Arc<std::sync::Mutex<Option<Vec<PathBuf>>>>,
    pub(crate) raster_prefetch_hint: Arc<std::sync::atomic::AtomicU8>,
    pub(crate) decode_first: bool,
    pub(crate) automatic_policy: bool,
    pub(crate) path: PathBuf,
    pub(crate) image_index: usize,
    pub(crate) scalar_window: Option<rrrah_decode::ScalarWindow>,
    pub(crate) generation: u64,
    pub(crate) requested_at: Instant,
    pub(crate) foreground: ForegroundTicket,
    pub(crate) development: Option<rrrah_core::develop::DevelopOptions>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingFirstPresent {
    pub(crate) generation: u64,
    pub(crate) requested_at: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct ForegroundIdentity {
    pub(crate) prefetch_paths: Arc<std::sync::Mutex<Option<Vec<PathBuf>>>>,
    pub(crate) raster_prefetch_hint: Arc<std::sync::atomic::AtomicU8>,
    pub(crate) path: PathBuf,
    pub(crate) source: Option<gallery::SourceStamp>,
    pub(crate) image_index: usize,
    pub(crate) scalar_window: Option<rrrah_decode::ScalarWindow>,
    pub(crate) development: Option<rrrah_core::develop::DevelopOptions>,
    pub(crate) decode_first: bool,
    pub(crate) automatic_policy: bool,
}

impl ForegroundIdentity {
    pub(crate) fn same_decode(&self, other: &Self) -> bool {
        self.path == other.path
            && self.source == other.source
            && self.image_index == other.image_index
            && self.scalar_window == other.scalar_window
            && self.development == other.development
            && self.decode_first == other.decode_first
            && self.automatic_policy == other.automatic_policy
    }
}

pub(crate) type ForegroundFlight = Arc<std::sync::Mutex<Option<(ForegroundIdentity, u64)>>>;

pub(crate) struct DuplicateForeground {
    pub(crate) identity: ForegroundIdentity,
    pub(crate) generation: u64,
    pub(crate) check: source_validation::Check,
}

pub(crate) fn finish_foreground_flight(flight: &ForegroundFlight, generation: u64) {
    let mut flight = flight.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if flight.as_ref().is_some_and(|(_, current)| *current == generation) {
        *flight = None;
    }
}

pub(crate) fn admit_foreground_source(
    path: &Path,
    token: &GenerationToken,
    read: impl FnOnce(&Path) -> Result<gallery::SourceStamp, rrrah_cache::CacheError>,
) -> Option<Result<gallery::SourceStamp, String>> {
    if token.is_cancelled() {
        return None;
    }
    let result = read(path);
    if token.is_cancelled() {
        return None;
    }
    Some(result.map_err(|error| error.to_string()))
}

/// One persistent foreground decoder with a latest-wins queue. Serializing
/// requests is essential while a plane is inside entropy decode: rapid
/// navigation keeps at most one active decode and one pending path instead of
/// spawning an unbounded set of competing decoder threads.
#[derive(Clone, Debug)]
pub(crate) struct AdmittedEditSource {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
    pub(crate) stamp: gallery::SourceStamp,
    pub(crate) version: Result<edit_store::SourceVersion, String>,
}
pub(crate) type EditAdmission = Arc<std::sync::Mutex<Option<AdmittedEditSource>>>;
pub(crate) struct ForegroundLoader {
    pub(crate) edit_admission: EditAdmission,
    pub(crate) worker: Option<thread::JoinHandle<()>>,
    pub(crate) decode_first: bool,
    pub(crate) automatic_policy: bool,
    pub(crate) flight: ForegroundFlight,
    pub(crate) duplicate_validator: source_validation::SourceValidator,
    pub(crate) duplicate: std::sync::Mutex<Option<DuplicateForeground>>,
    pub(crate) tx: Sender<LoadRequest>,
    pub(crate) pending: Receiver<LoadRequest>,
    pub(crate) stale_events: Option<Receiver<LoadEvent>>,
    pub(crate) generation: Arc<AtomicU64>,
    pub(crate) decode_gate: Arc<DecodeGate>,
    pub(crate) telemetry: Arc<CacheTelemetry>,
    pub(crate) development: Option<rrrah_core::develop::DevelopOptions>,
}

impl Drop for ForegroundLoader {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl ForegroundLoader {
    pub(crate) fn bind_event_drain(&mut self, receiver: Receiver<LoadEvent>) {
        self.stale_events = Some(receiver);
    }

    pub(crate) fn drain_stale_events(&self) {
        let Some(receiver) = &self.stale_events else {
            return;
        };
        let current = self.current_generation();
        let mut retained = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if event.generation() == current {
                retained.push(event);
            }
        }
        if !retained.is_empty() {
            log::warn!(
                "unexpected current-generation events ({}) observed while draining stale mailbox",
                retained.len()
            );
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.cancel_pending();
        let (disconnected, _) = bounded(1);
        drop(std::mem::replace(&mut self.tx, disconnected));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
    /// Supersede a file selection even when no replacement file is available.
    pub(crate) fn cancel_pending(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.drain_stale_events();
        self.duplicate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        *self
            .flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        while self.pending.try_recv().is_ok() {}
    }
}

/// Services cache expiry while idle without creating another cache owner/thread.
/// A ready foreground request is returned before running background maintenance.
pub(crate) fn receive_with_maintenance<T>(
    requests: &Receiver<T>,
    interval: Option<Duration>,
    mut maintain: impl FnMut(),
) -> Result<T, crossbeam_channel::RecvError> {
    let Some(interval) = interval else {
        return requests.recv();
    };
    loop {
        match requests.recv_timeout(interval) {
            Ok(request) => return Ok(request),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(crossbeam_channel::RecvError);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => maintain(),
        }
    }
}

pub(crate) fn foreground_neighbour_supported(path: &Path) -> bool {
    // TIFF can contain either a raster or a sensor mosaic. Let the worker's
    // bounded content classifier choose the cache instead of excluding both.
    let tiff = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("tif") || extension.eq_ignore_ascii_case("tiff")
        });
    app_model_path(path)
        || (rrrah_decode::is_supported_image_path(path)
            && (!rrrah_decode::is_supported_raw_path(path)
                || tiff
                || matches!(
                    rrrah_decode::image_source_kind(&DecodeRequest::new(path)),
                    Ok(rrrah_decode::ImageSourceKind::Raster)
                )))
}

pub(crate) fn resolve_foreground_prefetch_paths(
    known: Option<Vec<PathBuf>>,
    path: &Path,
    previous: Option<&Path>,
    window: gallery::PrefetchWindow,
    scan: impl FnOnce(&Path) -> Option<Vec<PathBuf>>,
) -> Vec<PathBuf> {
    if let Some(paths) = known {
        return paths;
    }
    let Some(folder) = path.parent() else {
        return Vec::new();
    };
    let Some(paths) = scan(folder) else {
        return Vec::new();
    };
    let Some(selected) = paths.iter().position(|candidate| candidate == path) else {
        return Vec::new();
    };
    let direction = previous
        .filter(|old| old.parent() == path.parent())
        .and_then(|old| paths.iter().position(|candidate| candidate == old))
        .map_or(NavDirection::None, |old| {
            if selected < old {
                NavDirection::Backward
            } else {
                NavDirection::Forward
            }
        });
    gallery::neighbour_prefetch_paths(&paths, selected, direction, window)
}

impl ForegroundLoader {
    pub(crate) fn new(
        cache_root: Option<PathBuf>,
        no_cache: bool,
        ram_cache_limits: rrrah_cache::CacheLimits,
        sender: Sender<LoadEvent>,
        proxy: LoaderWake,
        decode_gate: Arc<DecodeGate>,
        telemetry: Arc<CacheTelemetry>,
        swap_config: Option<rrrah_cache::ImageSwapConfig>,
        disk_limits: rrrah_cache::CacheLimits,
        write_queue_bytes: u64,
        managed_budget: Option<rrrah_cache::MemoryBudget>,
        prefetch_window: gallery::PrefetchWindow,
        untagged_color: RasterInterpretation,
    ) -> std::io::Result<Self> {
        let (decode_first, automatic_policy) = match std::env::var("RRRAH_RAW_LOAD_POLICY") {
            Err(std::env::VarError::NotPresent) => (false, false),
            Ok(value) if value == "cache-first" => (false, false),
            Ok(value) if value == "decode-first" => (true, false),
            Ok(value) if value == "auto" => (false, true),
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "RRRAH_RAW_LOAD_POLICY must be cache-first, decode-first or auto",
                ));
            }
        };
        let (tx, requests) = bounded::<LoadRequest>(1);
        let pending = requests.clone();
        let generation = Arc::new(AtomicU64::new(0));
        let worker_generation = Arc::clone(&generation);
        let edit_admission: EditAdmission = Arc::new(std::sync::Mutex::new(None));
        let worker_edit_admission = edit_admission.clone();
        let flight: ForegroundFlight = Arc::new(std::sync::Mutex::new(None));
        let worker_flight = Arc::clone(&flight);
        let worker_telemetry = Arc::clone(&telemetry);
        let worker_gate = Arc::clone(&decode_gate);
        let worker = thread::Builder::new()
            .name("rrrah-raw-decode".into())
            .spawn(move || {
                let swap_parent = cache_root.clone();
                let cache = cache_root
                    .filter(|_| !no_cache)
                    .map(|root| disk_cache_with_limits(root, disk_limits));
                let mut asset_cache = asset_cache::UnifiedAssetCache::new(
                    swap_parent.as_deref(),
                    no_cache,
                    ram_cache_limits,
                    swap_config,
                    managed_budget.as_ref(),
                );
                if let Some(cache) = &cache {
                    match cache.usage() {
                        Ok(usage) => worker_telemetry.update_disk_usage(usage),
                        Err(_) => worker_telemetry.record_disk_scan_error(),
                    }
                }
                let cache_writer = cache.as_ref().and_then(|cache| {
                    CacheWriter::spawn_with_budget(
                        cache.clone(),
                        Arc::clone(&worker_generation),
                        Arc::clone(&worker_telemetry),
                        retained_queue_budget(write_queue_bytes),
                    )
                    .map_err(|error| log::warn!("failed to start cache write-back worker: {error}"))
                    .ok()
                });
                let mut neighbours: Box<dyn Iterator<Item = (
                    PathBuf, usize, u64, Option<rrrah_decode::ScalarWindow>,
                )> + Send> = Box::new(std::iter::empty());
                let mut container_prefetch_exhausted = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let mut protected_neighbours: Vec<rrrah_cache::CacheLease<asset_cache::UnifiedAsset>> = Vec::new();
                let mut resident_model_neighbours: Vec<rrrah_cache::CacheLease<asset_cache::UnifiedAsset>> = Vec::new();
                let mut load_costs = raw_load_policy::RawLoadCosts::default();
                let mut previous: Option<PathBuf> = None;
                let mut previous_image_index = 0;
                let maintenance_interval = ram_cache_limits.ttl.map(|_| Duration::from_secs(1));
                let mut maintenance =
                    cache_maintenance::CacheMaintenance::new(maintenance_interval, Instant::now());
                loop {
                    let request = match requests.try_recv() {
                        Ok(request) => request,
                        Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                        Err(crossbeam_channel::TryRecvError::Empty) => {
                            if maintenance.due(Instant::now()) {
                                asset_cache.spill_expired();
                            }
                            if let Some((path, image_index, generation, window)) = neighbours.next() {
                                if worker_generation.load(Ordering::Acquire) == generation {
                                    let mut request = DecodeRequest::new(path);
                                    request.image_index = image_index;
                                    untagged_color.apply(&mut request);
                                    request.memory_budget = managed_budget.clone();
                                    request.cancellation = Some(GenerationToken::new(
                                        Arc::clone(&worker_generation),
                                        generation,
                                    ));
                                    if app_model_path(&request.path) {
                                        if asset_cache.has_budget() && ram_cache_limits.max_entries != Some(0) {
                                            let warmed = asset_cache.preload_model_window(&request, &worker_gate, &mut resident_model_neighbours);
                                            #[cfg(test)]
                                            proxy.observe_prefetch(generation, &request.path, warmed.as_ref().is_ok_and(|(_, lease)| lease.is_some()));
                                            #[cfg(debug_assertions)]
                                            gpu_recovery_probe::record_model_prefetch(generation, &request.path,
                                                warmed.as_ref().is_ok_and(|(_, lease)| lease.is_some()));
                                            if let Ok((_, Some(lease))) = warmed {
                                                protected_neighbours.push(lease);
                                            }
                                        }
                                    } else if matches!(
                                        rrrah_decode::image_source_kind(&request),
                                        Ok(rrrah_decode::ImageSourceKind::Sensor)
                                    ) {
                                        if let Some(disk) = cache.as_ref()
                                            && ram_cache_limits.max_bytes > 0
                                            && ram_cache_limits.max_entries != Some(0)
                                            && let Ok((true, Some(lease))) = asset_cache.preload_raw_with_lease(
                                                &request,
                                                disk,
                                                cache_writer.as_ref(),
                                                generation,
                                                &worker_gate,
                                            )
                                        {
                                            protected_neighbours.push(lease);
                                        }
                                    } else if asset_cache.has_budget()
                                        && ram_cache_limits.max_entries != Some(0)
                                    {
                                        #[cfg(test)]
                                        if let LoaderWake::GatePrefetch { started, proceed, .. } = &proxy {
                                            let _ = started.send((generation, request.path.clone()));
                                            let _ = proceed.recv();
                                        }
                                        let mut warmed = asset_cache.preload_raster_with_lease(&request, window, &worker_gate);
                                        if warmed.is_err() && window.is_some() {
                                            warmed = asset_cache.preload_raster_with_lease(&request, None, &worker_gate);
                                        }
                                        match warmed {
                                            Ok((raster, _, lease)) => {
                                                #[cfg(test)]
                                                if lease.is_none() && matches!(&proxy, LoaderWake::ObservePrefetch(_)) {
                                                    eprintln!("unretained prefetch generation={generation} path={} bytes={} resident={} entries={}", request.path.display(), raster.capacity_bytes(), asset_cache.resident_bytes(), asset_cache.len());
                                                }
                                                #[cfg(test)]
                                                proxy.observe_prefetch(generation, &request.path, lease.is_some());
                                                #[cfg(debug_assertions)]
                                                gpu_recovery_probe::record_raster_prefetch(generation, &request.path, lease.is_some());
                                                log::debug!(
                                                    "raster prefetch ready generation={generation} path={} image_index={} image_count={} retained={}",
                                                    request.path.display(), raster.image_index(),
                                                    raster.image_count(), lease.is_some(),
                                                );
                                                if let Some(lease) = lease {
                                                    protected_neighbours.push(lease);
                                                }
                                            }
                                            Err(error) => {
                                                #[cfg(test)]
                                                if matches!(&proxy, LoaderWake::ObservePrefetch(_))
                                                    && !matches!(error, RasterCacheLoadError::ProtectedCount)
                                                    && !error.to_string().contains("protected byte budget exhausted") {
                                                    eprintln!("prefetch refusal generation={generation} path={}: {error}", request.path.display());
                                                }
                                                if matches!(error, RasterCacheLoadError::ProtectedCount) {
                                                    container_prefetch_exhausted.store(true, Ordering::Release);
                                                }
                                                #[cfg(test)]
                                                proxy.observe_prefetch(generation, &request.path, false);
                                                #[cfg(debug_assertions)]
                                                gpu_recovery_probe::record_raster_prefetch(generation, &request.path, false);
                                                log::debug!(
                                                    "raster prefetch refused generation={generation} path={} image_index={image_index}: {error}",
                                                    request.path.display(),
                                                );
                                            }
                                        }
                                    }
                                } else {
                                    log::debug!(
                                        "prefetch stale generation={generation} path={} image_index={image_index}",
                                        path.display(),
                                    );
                                }
                                continue;
                            }
                            protected_neighbours.clear();
                            resident_model_neighbours.clear();
                            match receive_with_maintenance(&requests, maintenance_interval, || {
                                asset_cache.spill_expired();
                                maintenance.completed(Instant::now());
                            }) {
                                Ok(request) => request,
                                Err(_) => break,
                            }
                        }
                    };
                    neighbours = Box::new(std::iter::empty());
                    container_prefetch_exhausted = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    protected_neighbours.clear();
                    resident_model_neighbours.clear();
                    let path = request.path.clone();
                    let generation = request.generation;
                    let window = request.scalar_window;
                    let image_index = request.image_index;
                    let token = GenerationToken::new(worker_generation.clone(), generation);
                    // Establish the active source identity on the decoder thread.
                    // A new selection must never open its file on the UI thread.
                    let source = match admit_foreground_source(&path, &token, |path| {
                        gallery::SourceStamp::try_read_with_cancel(path, || token.is_cancelled())
                    }) {
                        None => continue,
                        Some(Ok(source)) => source,
                        Some(Err(error)) => {
                            publish_load_failure(generation, error, &token, &sender, &proxy);
                            finish_foreground_flight(&worker_flight, generation);
                            continue;
                        }
                    };
                    {
                        let mut flight = worker_flight.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some((identity, current)) = flight.as_mut() {
                            if *current == generation {
                                identity.source = Some(source.clone());
                            }
                        }
                    }
                    // Bind persistence to the source admitted before decoding, not
                    // to whichever file occupies this path after a frame is ready.
                    // Reuse an already admitted full digest for animation/page requests
                    // only while the decoder's size/mtime/sample fingerprint matches.
                    // Every write still verifies the complete digest, so an unsampled
                    // in-place change cannot authorize writing edits to the new file.
                    let cached=worker_edit_admission.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref()
                        .filter(|old|old.path==path && old.stamp==source && old.version.is_ok()).map(|old|old.version.clone());
                    let version=cached.unwrap_or_else(||edit_store::source_version_with_cancel(&path,||token.is_cancelled()).map_err(|e|e.to_string()));
                    if token.is_cancelled() {continue;}
                    *worker_edit_admission.lock().unwrap_or_else(std::sync::PoisonError::into_inner)=Some(AdmittedEditSource{generation,path:path.clone(),stamp:source,version});
                    let request = request;
                    let prefetch_plan = Arc::clone(&request.prefetch_paths);
                    let raster_hint=Arc::clone(&request.raster_prefetch_hint);
                    let mut selected_raster_prefetch = None;
                    execute_load(
                        request,
                        untagged_color,
                        cache.as_ref(),
                        &mut asset_cache,
                        cache_writer.as_ref(),
                        managed_budget.as_ref(),
                        Arc::clone(&worker_generation),
                        &sender,
                        &proxy,
                        &worker_telemetry,
                        &mut load_costs,
                        &mut selected_raster_prefetch,
                    );
                    finish_foreground_flight(&worker_flight, generation);
                    if !no_cache
                        && asset_cache.has_budget()
                        && ram_cache_limits.max_entries != Some(0)
                        && worker_generation.load(Ordering::Acquire) == generation
                    {
                        if let Some((count,looping)) = selected_raster_prefetch {
                            let previous_index=(previous.as_ref()==Some(&path)).then_some(previous_image_index);
                            let automatic_wrap=match raster_hint.load(Ordering::Acquire) { 1=>Some(false),2=>Some(true),_=>None };
                            let (direction,looping,indices)=gallery::container_prefetch_plan_lazy(count,image_index,previous_index,looping,automatic_wrap,prefetch_window);
                            log::debug!(
                                "raster prefetch plan generation={generation} path={} selected={image_index} count={count} looping={looping} direction={direction:?} ahead={} behind={}",
                                path.display(), prefetch_window.ahead, prefetch_window.behind,
                            );
                            let prefetch_path = path.clone();
                            neighbours = Box::new(gallery::container_prefetch_until_capacity(
                                indices, Arc::clone(&container_prefetch_exhausted),
                            ).map(move |index| (prefetch_path.clone(), index, generation, window)));
                        }
                        let prefetch_paths = prefetch_plan.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                        let paths = resolve_foreground_prefetch_paths(
                            prefetch_paths, &path, previous.as_deref(), prefetch_window,
                            |folder| gallery::scan_folder_with_cancel(folder, &|| {
                                worker_generation.load(Ordering::Acquire) != generation
                            }));
                        for neighbour in paths.iter().filter(|p| app_model_path(p)) {
                            if token.is_cancelled() { break; }
                            let mut resident = DecodeRequest::new(neighbour);
                            resident.cancellation = Some(token.clone());
                            if let Some(lease) = asset_cache.model_prefetch_lease(&resident) {
                                resident_model_neighbours.push(lease);
                            }
                        }
                        neighbours = Box::new(neighbours.chain(paths.into_iter()
                            .filter(|path| foreground_neighbour_supported(path))
                            .map(move |path| (path, 0, generation, window))));
                    }
                    previous = Some(path);
                    previous_image_index = image_index;
                }
                asset_cache.shutdown_swap();
            })?;
        Ok(Self {
            edit_admission,
            worker: Some(worker),
            decode_first,
            automatic_policy,
            flight,
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending,
            stale_events: None,
            generation,
            decode_gate,
            telemetry,
            development: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn submit_initial(&self, path: PathBuf) -> Result<()> {
        self.submit_initial_image(path, 0)
    }
    #[cfg(test)]
    pub(crate) fn submit_initial_image(&self, path: PathBuf, image_index: usize) -> Result<()> {
        self.submit_initial_with_window(path, image_index, None)
    }
    pub(crate) fn submit_initial_with_window(
        &self,
        path: PathBuf,
        image_index: usize,
        scalar_window: Option<rrrah_decode::ScalarWindow>,
    ) -> Result<()> {
        self.submit_request(path, image_index, scalar_window, false)
            .map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn submit(&self, path: PathBuf) -> Result<u64> {
        self.submit_image(path, 0)
    }
    #[cfg(test)]
    pub(crate) fn submit_image(&self, path: PathBuf, image_index: usize) -> Result<u64> {
        self.submit_image_with_window(path, image_index, None)
    }
    pub(crate) fn submit_image_with_window(
        &self,
        path: PathBuf,
        image_index: usize,
        scalar_window: Option<rrrah_decode::ScalarWindow>,
    ) -> Result<u64> {
        self.submit_request(path, image_index, scalar_window, true)
    }

    pub(crate) fn submit_request(
        &self,
        path: PathBuf,
        image_index: usize,
        scalar_window: Option<rrrah_decode::ScalarWindow>,
        advance: bool,
    ) -> Result<u64> {
        self.submit_request_with_prefetch(path, image_index, scalar_window, advance, None)
    }

    pub(crate) fn submit_request_with_prefetch(
        &self,
        path: PathBuf,
        image_index: usize,
        scalar_window: Option<rrrah_decode::ScalarWindow>,
        advance: bool,
        prefetch_paths: Option<Vec<PathBuf>>,
    ) -> Result<u64> {
        self.submit_request_with_context(path, image_index, scalar_window, advance, prefetch_paths, None)
    }
    pub(crate) fn submit_animation_frame(
        &self,
        path: PathBuf,
        image_index: usize,
        scalar_window: Option<rrrah_decode::ScalarWindow>,
        wrap: bool,
    ) -> Result<u64> {
        self.submit_request_with_context(path, image_index, scalar_window, true, None, Some(wrap))
    }

    pub(crate) fn submit_request_with_context(
        &self,
        path: PathBuf,
        image_index: usize,
        scalar_window: Option<rrrah_decode::ScalarWindow>,
        advance: bool,
        prefetch_paths: Option<Vec<PathBuf>>,
        animation_wrap: Option<bool>,
    ) -> Result<u64> {
        let mut identity = ForegroundIdentity {
            prefetch_paths: Arc::new(std::sync::Mutex::new(None)),
            raster_prefetch_hint: Arc::new(std::sync::atomic::AtomicU8::new(match animation_wrap {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            })),
            source: None,
            path: path.clone(),
            image_index,
            scalar_window,
            development: self.development.clone(),
            decode_first: self.decode_first,
            automatic_policy: self.automatic_policy,
        };
        #[cfg(test)]
        let profile_wait = Instant::now();
        let mut flight = self
            .flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(test)]
        crate::first30_remaining::record_wait(profile_wait.elapsed());
        #[cfg(test)]
        let _profile_hold = crate::first30_remaining::Hold::start();
        #[cfg(test)]
        let _legacy_prefetch_copy = crate::first30_remaining::legacy_copy(&prefetch_paths);
        if let Some((current, generation)) = flight.as_ref() {
            identity.source = current.source.clone();
            if current.same_decode(&identity) && *generation == self.current_generation() {
                current.raster_prefetch_hint.store(
                    match animation_wrap {
                        None => 0,
                        Some(false) => 1,
                        Some(true) => 2,
                    },
                    Ordering::Release,
                );
                if prefetch_paths.is_some() {
                    *current
                        .prefetch_paths
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = prefetch_paths;
                }
                if let Some(source) = current.source.as_ref() {
                    let mut duplicate = self
                        .duplicate
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Each new intent replaces validation evidence: a result
                    // completed before this request cannot prove that the file
                    // is still unchanged. The validator keeps only one queued
                    // check, while the useful decode remains uninterrupted.
                    *duplicate = Some(DuplicateForeground {
                        identity: current.clone(),
                        generation: *generation,
                        check: self.duplicate_validator.submit(path, source.clone()),
                    });
                }
                // A pending job with no source identity reads the current file
                // when its worker begins. Active jobs validate duplicates in
                // the background without interrupting unchanged decodes.
                return Ok(*generation);
            }
        }
        if flight.as_ref().is_none_or(|(current, _)| current.path != path) {
            identity.source = None;
        }
        self.duplicate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.enqueue_foreground(identity, advance, prefetch_paths, &mut flight)
    }

    pub(crate) fn enqueue_foreground(
        &self,
        identity: ForegroundIdentity,
        advance: bool,
        prefetch_paths: Option<Vec<PathBuf>>,
        flight: &mut Option<(ForegroundIdentity, u64)>,
    ) -> Result<u64> {
        let requested_at = Instant::now();
        let generation = if advance {
            let next = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            self.drain_stale_events();
            next
        } else {
            self.current_generation()
        };
        #[cfg(test)]
        crate::first30_remaining::before_enqueue_publication(generation);
        self.telemetry.begin_lookup(generation);
        *identity
            .prefetch_paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = prefetch_paths;
        let result = self.replace_pending(LoadRequest {
            prefetch_paths: Arc::clone(&identity.prefetch_paths),
            raster_prefetch_hint: Arc::clone(&identity.raster_prefetch_hint),
            decode_first: self.decode_first,
            automatic_policy: self.automatic_policy,
            path: identity.path.clone(),
            image_index: identity.image_index,
            scalar_window: identity.scalar_window,
            generation,
            requested_at,
            foreground: self.decode_gate.request_foreground(),
            development: identity.development.clone(),
        });
        *flight = result.as_ref().ok().map(|_| (identity, generation));
        result.map(|()| generation)
    }

    pub(crate) fn has_pending_duplicate(&self) -> bool {
        self.duplicate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Called by the event loop; never waits for filesystem I/O. Only the
    /// generation that requested validation may schedule a replacement decode.
    pub(crate) fn poll_duplicate(&self) -> Option<Result<u64>> {
        let mut flight = self
            .flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut duplicate = self
            .duplicate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = duplicate.as_ref()?;
        if pending.generation != self.current_generation()
            || pending.identity.development != self.development
            || pending.identity.decode_first != self.decode_first
            || pending.identity.automatic_policy != self.automatic_policy
        {
            duplicate.take();
            return None;
        }
        let valid = pending.check.poll()?;
        let mut pending = duplicate.take()?;
        if valid {
            return None;
        }
        pending.identity.source = None;
        pending.identity.raster_prefetch_hint.store(0, Ordering::Release);
        // A duplicate without an explicit plan leaves the shared plan intact.
        // Carry that latest plan through a source-change retry as well.
        let prefetch_paths = pending
            .identity
            .prefetch_paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Some(self.enqueue_foreground(pending.identity, true, prefetch_paths, &mut flight))
    }

    pub(crate) fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn replace_pending(&self, request: LoadRequest) -> Result<()> {
        while self.pending.try_recv().is_ok() {}
        self.tx
            .try_send(request)
            .map_err(|error| anyhow::anyhow!("foreground RAW queue unavailable: {error}"))
    }
}

pub(crate) fn next_image_index(index: usize, count: usize, direction: isize) -> Option<usize> {
    if index >= count {
        return None;
    }
    match direction {
        -1 => index.checked_sub(1),
        1 => index.checked_add(1).filter(|v| *v < count),
        _ => None,
    }
}

pub(crate) fn adjusted_scalar_window(
    window: rrrah_decode::ScalarWindow,
    shift: f64,
    width_factor: f64,
) -> Option<rrrah_decode::ScalarWindow> {
    if !shift.is_finite() || !width_factor.is_finite() || width_factor <= 0. {
        return None;
    }
    let minimum = f64::from(window.minimum());
    let maximum = f64::from(window.maximum());
    let width = maximum - minimum;
    let center = (minimum + maximum) * 0.5 + width * shift;
    let radius = width * width_factor * 0.5;
    rrrah_decode::ScalarWindow::new((center - radius) as f32, (center + radius) as f32).ok()
}

#[derive(Debug)]
pub(crate) enum ModelLoadError {
    SourceHeadroom { recoverable: bool },
    Decode(rrrah_decode::ModelDecodeError),
    Glb(rrrah_decode::GlbAssetError),
    Message(String),
}
impl From<rrrah_decode::GlbAssetError> for ModelLoadError {
    fn from(value: rrrah_decode::GlbAssetError) -> Self {
        Self::Glb(value)
    }
}
impl From<&str> for ModelLoadError {
    fn from(value: &str) -> Self {
        Self::Message(value.into())
    }
}
impl From<String> for ModelLoadError {
    fn from(value: String) -> Self {
        Self::Message(value)
    }
}
impl std::fmt::Display for ModelLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SourceHeadroom { .. } => {
                f.write_str("model prefetch skipped: insufficient source memory headroom")
            }
            Self::Decode(error) => error.fmt(f),
            Self::Glb(error) => error.fmt(f),
            Self::Message(message) => f.write_str(message),
        }
    }
}
impl ModelLoadError {
    pub(crate) fn retryable_memory_pressure(&self) -> bool {
        if let Self::SourceHeadroom { recoverable } = self {
            return *recoverable;
        }
        if let Self::Glb(error) = self {
            return glb_cache::memory_error(error).is_some_and(retryable_memory_pressure);
        }
        use rrrah_decode::{DecodeError as D, ModelDecodeError as M};
        let memory = match self {
            Self::Decode(M::Memory(error)) | Self::Decode(M::Source(D::Memory(error))) => Some(error),
            Self::Decode(M::Stl(rrrah_decode::StlDecodeError::Source(D::Memory(error)))) => Some(error),
            Self::Decode(M::Obj(rrrah_decode::ObjDecodeError::Source(D::Memory(error)))) => Some(error),
            Self::Decode(M::Ply(rrrah_decode::PlyDecodeError::Source(D::Memory(error)))) => Some(error),
            Self::Decode(M::Off(rrrah_decode::OffDecodeError::Source(D::Memory(error)))) => Some(error),
            _ => None,
        };
        memory.is_some_and(retryable_memory_pressure)
    }
}

/// A failed model load is retried after evicting unpinned neighbours only when the
/// decode itself reported memory pressure. Unsupported or corrupt files otherwise
/// re-decoded once per cached neighbour and discarded queued cache write-backs.
#[cfg(test)]
pub(crate) fn retry_model_load_after_pressure(failed: bool, cancelled: bool, memory_pressure: bool) -> bool {
    failed && !cancelled && memory_pressure
}

pub(crate) type ModelDisplayKey = (PathBuf, u64, u128, [u8; 32], usize);
pub(crate) fn model_display_key(request: &DecodeRequest) -> Option<ModelDisplayKey> {
    SourceFingerprint::from_path_with_cancel(&request.path, || {
        request
            .cancellation
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
    })
    .ok()
    .map(|source| {
        (
            request.path.clone(),
            source.file_size,
            source.modified_ns,
            source.sampled_blake3,
            request.image_index,
        )
    })
}
pub(crate) trait CachedModel: Clone {
    type Key: Clone + Eq + std::hash::Hash + Send + 'static;
    type Payload: rrrah_cache::SwapPayload;
    fn cache_key(request: &DecodeRequest) -> Option<Self::Key>;
    #[cfg_attr(not(test), allow(dead_code))]
    fn capacity_bytes(&self) -> u64;
    fn shares_storage(&self, other: &Self) -> bool;
    #[cfg_attr(not(test), allow(dead_code))]
    fn into_payload(self) -> Option<Self::Payload>;
    #[cfg_attr(not(test), allow(dead_code))]
    fn from_payload(payload: Self::Payload) -> Self;
}
impl CachedModel for rrrah_decode::DecodedModel {
    type Key = ModelDisplayKey;
    type Payload = model_swap::ModelPayload;
    fn cache_key(request: &DecodeRequest) -> Option<Self::Key> {
        model_display_key(request)
    }
    fn capacity_bytes(&self) -> u64 {
        self.capacity_bytes()
    }
    fn shares_storage(&self, other: &Self) -> bool {
        use rrrah_decode::DecodedModel::*;
        match (self, other) {
            (Stl(a), Stl(b)) => a.ptr_eq(b),
            (Obj(a), Obj(b)) => a.ptr_eq(b),
            (Ply(a), Ply(b)) => a.ptr_eq(b),
            (Off(a), Off(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
    fn into_payload(self) -> Option<Self::Payload> {
        model_swap::ModelPayload::from_model(self)
    }
    fn from_payload(payload: Self::Payload) -> Self {
        payload.0
    }
}
#[cfg(test)]
pub(crate) type ModelDisplayCache = ModelCache<rrrah_decode::DecodedModel>;
#[cfg(test)]
pub(crate) struct ModelCache<M: CachedModel> {
    pub(crate) swap: Option<rrrah_cache::ImageSwapCache<M::Key, M::Payload>>,
    pub(crate) entries: rrrah_cache::LeaseCache<M::Key, M>,
    pub(crate) visible: Option<M::Key>,
}
#[cfg(test)]
impl<M: CachedModel> ModelCache<M> {
    pub(crate) fn new(limits: rrrah_cache::CacheLimits) -> Self {
        Self {
            entries: rrrah_cache::LeaseCache::new(limits),
            visible: None,
            swap: None,
        }
    }
    pub(crate) fn spill_expired(&mut self) {
        let victims = self.entries.drain_expired();
        if let Some(swap) = &self.swap {
            for (key, model) in victims {
                if let Some(payload) = model.into_payload() {
                    swap.enqueue(key, payload);
                }
            }
        }
    }
    pub(crate) fn release_lru_unpinned(&mut self) -> bool {
        if let Some(swap) = &self.swap {
            swap.discard_pending_writes();
        }
        self.entries.take_lru().is_some()
    }
    #[allow(dead_code)]
    pub(crate) fn clear_visible(&mut self) {
        if let Some(previous) = self.visible.take() {
            self.entries.unpin(&previous);
            self.spill_expired();
        }
    }
    pub(crate) fn insert(&mut self, key: M::Key, model: M) -> bool {
        self.spill_expired();
        let weight = model.capacity_bytes();
        let (admitted, victims) = match self.entries.insert(key, model, weight) {
            Ok(victims) => (true, victims),
            Err(_) => (false, Vec::new()),
        };
        if let Some(swap) = &self.swap {
            for (key, model) in victims {
                if let Some(payload) = model.into_payload() {
                    swap.enqueue(key, payload);
                }
            }
        }
        admitted
    }
    pub(crate) fn prefetch_lease(&mut self, request: &DecodeRequest) -> Option<rrrah_cache::CacheLease<M>> {
        self.entries.get(&M::cache_key(request)?)
    }
    pub(crate) fn visible_lease_for(&mut self, model: &M) -> Option<rrrah_cache::CacheLease<M>> {
        let key = self.visible.clone()?;
        let lease = self.entries.get(&key)?;
        let shared = lease.shares_storage(model);
        shared.then_some(lease)
    }
    pub(crate) fn load(
        &mut self,
        request: &DecodeRequest,
        visible: bool,
        decode: impl FnMut() -> Result<M, ModelLoadError>,
    ) -> Result<M, String> {
        self.load_with_cancel(request, visible, decode, || {
            request
                .cancellation
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
        })
    }
    pub(crate) fn load_with_cancel(
        &mut self,
        request: &DecodeRequest,
        visible: bool,
        decode: impl FnMut() -> Result<M, ModelLoadError>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<M, String> {
        self.load_with_cancel_resolving_key(|| M::cache_key(request), visible, decode, cancelled)
    }
    pub(crate) fn load_with_cancel_resolving_key(
        &mut self,
        resolve_key: impl FnOnce() -> Option<M::Key>,
        visible: bool,
        decode: impl FnMut() -> Result<M, ModelLoadError>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<M, String> {
        self.load_with_cancel_resolving_key_mode(resolve_key, visible, false, decode, cancelled)
    }
    pub(crate) fn load_with_cancel_resolving_key_mode(
        &mut self,
        resolve_key: impl FnOnce() -> Option<M::Key>,
        visible: bool,
        require_retention: bool,
        decode: impl FnMut() -> Result<M, ModelLoadError>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<M, String> {
        self.load_with_cancel_resolving_key_mode_with_lease(
            resolve_key,
            visible,
            require_retention,
            false,
            decode,
            cancelled,
        )
        .map(|(model, _)| model)
    }
    pub(crate) fn load_with_cancel_resolving_key_mode_with_lease(
        &mut self,
        resolve_key: impl FnOnce() -> Option<M::Key>,
        visible: bool,
        require_retention: bool,
        handoff_lease: bool,
        mut decode: impl FnMut() -> Result<M, ModelLoadError>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<(M, Option<rrrah_cache::CacheLease<M>>), String> {
        if cancelled() {
            return Err("model load cancelled".into());
        }
        let key = resolve_key();
        self.spill_expired();
        let mut retained = None;
        if let Some(key) = &key {
            let resident = if handoff_lease {
                self.entries.get(key).map(|lease| {
                    let model = (*lease).clone();
                    retained = Some(lease);
                    model
                })
            } else {
                self.entries.get_cloned(key)
            };
            if let Some(model) = resident {
                if cancelled() {
                    return Err("model load cancelled".into());
                }
                if visible {
                    if let Some(previous) = self.visible.take() {
                        self.entries.unpin(&previous);
                    }
                    self.entries.pin(key);
                    self.visible = Some(key.clone());
                }
                return Ok((model, retained));
            }
        }
        if require_retention
            && !visible
            && let Some(key) = &key
            && !self.entries.can_admit_key_by_count(key)
        {
            return Err("model prefetch skipped: all count slots are protected".into());
        }
        if require_retention
            && !visible
            && let Some(key) = &key
            && !self.entries.can_admit_key_by_minimum_weight(
                key,
                self.swap
                    .as_ref()
                    .and_then(|swap| swap.minimum_restore_weight(key))
                    .unwrap_or(1),
            )
        {
            return Err("model prefetch skipped: protected byte budget exhausted".into());
        }
        let mut restored = None;
        if let (Some(key), Some(swap)) = (&key, &self.swap) {
            let mut waited_for_spills = false;
            loop {
                match swap.try_get(key, &mut cancelled) {
                    Ok(value) => {
                        restored = value.map(M::from_payload);
                        break;
                    }
                    Err(error) if visible && retryable_memory_pressure(&error) => {
                        if cancelled() {
                            return Err("model load cancelled".into());
                        }
                        swap.discard_pending_writes();
                        if self.entries.take_lru().is_none() {
                            break;
                        }
                    }
                    Err(error) if require_retention && !visible && retryable_memory_pressure(&error) => {
                        if cancelled() {
                            return Err("model load cancelled".into());
                        }
                        // Retention preflight has admitted a slot. Old unpinned
                        // geometry may still consume this restore pool or be
                        // retained by its cancelled asynchronous spill.
                        swap.discard_pending_writes();
                        if self.entries.take_lru().is_some() {
                            continue;
                        }
                        if !waited_for_spills {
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
        // Cancellation is terminal, not a cache miss requiring native decode.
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
                            && let Some(swap) = &self.swap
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
            if !visible {
                let lease_key = handoff_lease.then(|| key.clone());
                self.insert(key, model.clone());
                return Ok((model, lease_key.and_then(|key| self.entries.get(&key))));
            }
            let previous = self.visible.take();
            if let Some(previous) = &previous {
                self.entries.unpin(previous);
            }
            if self.insert(key.clone(), model.clone()) {
                self.entries.pin(&key);
                self.visible = Some(key);
            } else {
                if let Some(previous) = &previous {
                    self.entries.pin(previous);
                }
                self.visible = previous;
            }
        }
        Ok((model, retained))
    }
}

#[cfg(test)]
pub(crate) fn model_cache_with_swap(
    parent: Option<&Path>,
    no_cache: bool,
    limits: rrrah_cache::CacheLimits,
    config: Option<rrrah_cache::ImageSwapConfig>,
    managed: Option<&rrrah_cache::MemoryBudget>,
) -> ModelDisplayCache {
    model_cache_with_swap_typed(parent, no_cache, limits, config, managed)
}
pub(crate) fn app_model_path(path: &Path) -> bool {
    rrrah_decode::is_supported_model_path(path)
        || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb"))
}
#[cfg(test)]
pub(crate) trait DecodeCachedModel: CachedModel {
    fn decode(request: &DecodeRequest) -> Result<Self, ModelLoadError>;
}
#[cfg(test)]
impl DecodeCachedModel for rrrah_decode::DecodedModel {
    fn decode(request: &DecodeRequest) -> Result<Self, ModelLoadError> {
        rrrah_decode::decode_model(request).map_err(ModelLoadError::Decode)
    }
}
#[cfg(test)]
impl DecodeCachedModel for model_asset::ModelAsset {
    fn decode(request: &DecodeRequest) -> Result<Self, ModelLoadError> {
        Self::decode(request)
    }
}
#[cfg(test)]
pub(crate) fn model_cache_with_swap_typed<M: CachedModel>(
    parent: Option<&Path>,
    no_cache: bool,
    limits: rrrah_cache::CacheLimits,
    config: Option<rrrah_cache::ImageSwapConfig>,
    managed: Option<&rrrah_cache::MemoryBudget>,
) -> ModelCache<M> {
    let mut cache = ModelCache::<M>::new(if no_cache {
        rrrah_cache::CacheLimits::bytes(0)
    } else {
        limits
    });
    if !no_cache {
        if let (Some(parent), Some(config)) = (parent, config) {
            let restore = managed.map_or_else(
                || rrrah_cache::MemoryBudget::new(config.restore_bytes),
                |root| root.child(config.restore_bytes),
            );
            match std::fs::create_dir_all(parent).and_then(|()| {
                rrrah_cache::ImageSwapCache::new_with_budgets(
                    parent,
                    config,
                    retained_queue_budget(config.queue_bytes),
                    restore,
                )
            }) {
                Ok(swap) => cache.swap = Some(swap),
                Err(error) => log::warn!("model swap unavailable: {error}"),
            }
        }
    }
    cache
}

/// Advisory minimum for current whole-file decoders. Metadata errors are left
/// to the decoder, and successful checks do not replace atomic admission.
pub(crate) fn prefetch_source_fits(request: &DecodeRequest) -> bool {
    let Some(budget) = &request.memory_budget else {
        return true;
    };
    std::fs::metadata(&request.path).map_or(true, |metadata| metadata.len() <= budget.available_bytes())
}

#[cfg(test)]
pub(crate) fn preload_model(
    request: &DecodeRequest,
    cache: &mut ModelDisplayCache,
    gate: &Arc<DecodeGate>,
) -> Result<rrrah_decode::DecodedModel, String> {
    preload_model_mode(request, cache, gate, false).map(|(model, _)| model)
}

#[cfg(test)]
pub(crate) fn preload_model_with_lease<M: DecodeCachedModel>(
    request: &DecodeRequest,
    cache: &mut ModelCache<M>,
    gate: &Arc<DecodeGate>,
) -> Result<(M, Option<rrrah_cache::CacheLease<M>>), String> {
    preload_model_mode(request, cache, gate, true)
}

/// Tentative protection must not override the requested neighbour order when
/// the whole window cannot fit. Drop only future warm leases and retry once;
/// already-published neighbour leases and the visible pin remain protected.
#[cfg(test)]
pub(crate) fn preload_model_window<M: DecodeCachedModel>(
    request: &DecodeRequest,
    cache: &mut ModelCache<M>,
    gate: &Arc<DecodeGate>,
    future_warm: &mut Vec<rrrah_cache::CacheLease<M>>,
) -> Result<(M, Option<rrrah_cache::CacheLease<M>>), String> {
    let mut result = preload_model_with_lease(request, cache, gate);
    if result.is_err() && !future_warm.is_empty() {
        future_warm.clear();
        result = preload_model_with_lease(request, cache, gate);
    }
    if let Ok((model, _)) = &result {
        future_warm.retain(|lease| !lease.shares_storage(model));
    }
    result
}

#[cfg(test)]
pub(crate) fn preload_model_mode<M: DecodeCachedModel>(
    request: &DecodeRequest,
    cache: &mut ModelCache<M>,
    gate: &Arc<DecodeGate>,
    retain: bool,
) -> Result<(M, Option<rrrah_cache::CacheLease<M>>), String> {
    let (model, lease) = cache.load_with_cancel_resolving_key_mode_with_lease(
        || M::cache_key(request),
        false,
        retain,
        retain,
        || {
            let cancelled = || {
                request
                    .cancellation
                    .as_ref()
                    .is_some_and(|token| token.is_cancelled())
            };
            let Some(permit) = gate.acquire_prefetch(cancelled) else {
                return Err("model prefetch cancelled".into());
            };
            if let Some(budget) = &request.memory_budget
                && let Ok(metadata) = std::fs::metadata(&request.path)
                && metadata.len() > budget.available_bytes()
            {
                return Err(ModelLoadError::SourceHeadroom {
                    recoverable: metadata.len() <= budget.limit(),
                });
            }
            let model = M::decode(request);
            drop(permit);
            model
        },
        || {
            request
                .cancellation
                .as_ref()
                .is_some_and(GenerationToken::is_cancelled)
        },
    )?;
    Ok((model, lease))
}

#[cfg(test)]
pub(crate) fn preload_raw(
    request: &DecodeRequest,
    disk: &DiskMosaicCache,
    ram: &mut MosaicRamCache,
    writer: Option<&CacheWriter>,
    generation: u64,
    gate: &Arc<DecodeGate>,
) -> Result<bool, String> {
    preload_raw_with_lease(request, disk, ram, writer, generation, gate).map(|(admitted, _)| admitted)
}

/// Reclaim only unleased, unpinned RAW neighbors before a known allocation.
/// A prepared source may stay alive while its sensor headroom is recovered.
#[cfg(test)]
pub(crate) fn reclaim_raw_prefetch_headroom(
    ram: &mut MosaicRamCache,
    budget: &rrrah_core::MemoryBudget,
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
        if ram.release_lru_unpinned() {
            continue;
        }
        if !fenced {
            fenced = true;
            if let Some(swap) = ram.swap() {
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

#[cfg(test)]
pub(crate) fn preload_raw_with_lease(
    request: &DecodeRequest,
    disk: &DiskMosaicCache,
    ram: &mut MosaicRamCache,
    writer: Option<&CacheWriter>,
    generation: u64,
    gate: &Arc<DecodeGate>,
) -> Result<(bool, Option<rrrah_cache::CacheLease<rrrah_core::DecodedMosaic>>), String> {
    let cancelled = || {
        request
            .cancellation
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
    };
    if cancelled() {
        return Err("RAW prefetch cancelled".into());
    }
    let recipe = NativeRawDecoder
        .mosaic_recipe(request)
        .map_err(|e| e.to_string())?;
    let fingerprint =
        SourceFingerprint::from_path_with_cancel(&request.path, cancelled).map_err(|e| e.to_string())?;
    let key = CacheKey::for_mosaic_recipe(&fingerprint, 0, recipe);
    if cancelled() {
        return Err("RAW prefetch cancelled".into());
    }
    if let Some(lease) = ram.get_lease(&key) {
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        return Ok((true, Some(lease)));
    }
    // A swap index hint describes the logical sensor bytes without restoring
    // pixels. Unknown/cold objects retain the one-u16-sample lower bound.
    let minimum = ram
        .swap()
        .and_then(|swap| swap.minimum_restore_weight(&key))
        .unwrap_or(2);
    if !ram.can_admit_key_by_minimum_weight(&key, minimum) {
        return Ok((false, None));
    }
    match ram.try_get_retained_with_cancel(&key, cancelled) {
        Ok(Some(lease)) => return Ok((true, Some(lease))),
        Err(error) if retryable_memory_pressure(&error) => {
            if cancelled() {
                return Err("RAW prefetch cancelled".into());
            }
            // Do not wait for the decode gate or read persistent/native data
            // after a transiently rejected immutable swap restore.
            return Ok((false, None));
        }
        _ => {}
    }
    let Some(permit) = gate.acquire_prefetch(cancelled) else {
        return Err("RAW prefetch cancelled".into());
    };
    // Recheck persistent cache after waiting for another foreground/prefetch decode.
    let budget = ram
        .swap()
        .map(|swap| swap.restore_budget())
        .or(request.memory_budget.as_ref())
        .cloned();
    let mut fenced = false;
    let cached = loop {
        let cached = disk.load_with_cancel(key, budget.as_ref(), cancelled);
        if cancelled() {
            return Err("RAW prefetch cancelled".into());
        }
        if let Err(rrrah_cache::CacheError::Memory(rrrah_core::BufferError::Capacity {
            requested,
            limit,
            ..
        })) = &cached
        {
            // The persistent header supplies the true sensor allocation size.
            // Reclaim only when retaining that allocation is possible.
            if requested <= limit && ram.can_admit_key_by_minimum_weight(&key, *requested) {
                if ram.release_lru_unpinned() {
                    continue;
                }
                if !fenced {
                    fenced = true;
                    if let Some(swap) = ram.swap() {
                        if swap.wait_idle_with_cancel(cancelled).unwrap_or(false) {
                            continue;
                        }
                    }
                }
            }
        }
        break cached;
    };
    // Cancellation is terminal for speculative work, not a cache miss. Avoid
    // entering native decode after a generation changes during disk restore.
    if cancelled() {
        return Err("RAW prefetch cancelled".into());
    }
    let (mosaic, decoded) = match cached {
        Ok(Some(hit)) => (hit.mosaic, false),
        Err(rrrah_cache::CacheError::Cancelled) => return Err("RAW prefetch cancelled".into()),
        Err(rrrah_cache::CacheError::Memory(_)) => return Ok((false, None)),
        _ => {
            if !prefetch_source_fits(request) {
                if let Some(budget) = &request.memory_budget {
                    let source_bytes = std::fs::metadata(&request.path)
                        .map_err(|error| error.to_string())?
                        .len();
                    if !reclaim_raw_prefetch_headroom(ram, budget, source_bytes, cancelled)? {
                        return Ok((false, None));
                    }
                }
            }
            let mosaic = if recipe.decoder_backend_id() == rrrah_decode::NATIVE_CR3_BACKEND_ID {
                let prepared = match rrrah_decode::NativeCr3Decoder.prepare(request) {
                    Ok(prepared) => prepared,
                    Err(rrrah_decode::DecodeError::Memory(_)) => return Ok((false, None)),
                    Err(error) => return Err(error.to_string()),
                };
                if !ram.can_admit_key_by_minimum_weight(&key, prepared.minimum_pixel_bytes()) {
                    return Ok((false, None));
                }
                if let Some(budget) = &request.memory_budget {
                    let sensor_bytes = prepared.minimum_pixel_bytes();
                    let working_bytes = sensor_bytes.checked_add(prepared.source_bytes() as u64);
                    if working_bytes.is_none_or(|bytes| bytes > budget.limit())
                        || !reclaim_raw_prefetch_headroom(ram, budget, sensor_bytes, cancelled)?
                    {
                        return Ok((false, None));
                    }
                }
                prepared.decode().map_err(|error| error.to_string())?.mosaic
            } else {
                NativeRawDecoder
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
    let admitted = ram.insert(key, mosaic.clone());
    if decoded {
        if let Some(writer) = writer {
            writer.submit(generation, key, mosaic);
        }
    }
    let lease = admitted.then(|| ram.get_lease(&key)).flatten();
    Ok((admitted, lease))
}

#[cfg(test)]
pub(crate) fn preload_raster(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    cache: &mut RasterDisplayCache,
    gate: &Arc<DecodeGate>,
) -> Result<(rrrah_core::DecodedRaster, bool), String> {
    preload_raster_mode(request, window, cache, gate, false)
        .map(|(frame, assumed, _)| (frame, assumed))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) fn preload_raster_with_lease(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    cache: &mut RasterDisplayCache,
    gate: &Arc<DecodeGate>,
) -> Result<
    (
        rrrah_core::DecodedRaster,
        bool,
        Option<rrrah_cache::CacheLease<rrrah_core::DecodedRaster>>,
    ),
    String,
> {
    preload_raster_with_lease_typed(request, window, cache, gate).map_err(|error| error.to_string())
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RasterCacheLoadError {
    #[error("raster prefetch skipped: all count slots are protected")]
    ProtectedCount,
    #[error("{0}")]
    MemoryPressure(String),
    #[error("{0}")]
    Message(String),
}
impl RasterCacheLoadError {
    #[allow(dead_code)]
    pub(crate) fn is_memory_pressure(&self) -> bool {
        matches!(self, Self::MemoryPressure(_))
    }
}
impl From<&str> for RasterCacheLoadError {
    fn from(message: &str) -> Self {
        Self::Message(message.into())
    }
}

#[cfg(test)]
pub(crate) fn preload_raster_with_lease_typed(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    cache: &mut RasterDisplayCache,
    gate: &Arc<DecodeGate>,
) -> Result<
    (
        rrrah_core::DecodedRaster,
        bool,
        Option<rrrah_cache::CacheLease<rrrah_core::DecodedRaster>>,
    ),
    RasterCacheLoadError,
> {
    preload_raster_mode(request, window, cache, gate, true)
}

#[cfg(test)]
pub(crate) fn preload_raster_mode(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    cache: &mut RasterDisplayCache,
    gate: &Arc<DecodeGate>,
    retain: bool,
) -> Result<
    (
        rrrah_core::DecodedRaster,
        bool,
        Option<rrrah_cache::CacheLease<rrrah_core::DecodedRaster>>,
    ),
    RasterCacheLoadError,
> {
    let skip_unretained_swap = retain;
    // Explicit opt-in benchmark control; absent from production builds.
    #[cfg(test)]
    let skip_unretained_swap =
        skip_unretained_swap && std::env::var("RRRAH_BENCH_LEGACY_PREFETCH_SWAP").as_deref() != Ok("1");
    let (frame, assumed, lease) = load_cached_raster_mode_resolving_key_policy_with_lease(
        request,
        || raster_display_key(request, window),
        cache,
        false,
        retain,
        skip_unretained_swap,
        retain,
        || {
            let cancelled = || {
                request
                    .cancellation
                    .as_ref()
                    .is_some_and(|token| token.is_cancelled())
            };
            let Some(permit) = gate.acquire_prefetch(cancelled) else {
                return Err("raster prefetch cancelled".into());
            };
            // Whole-file decoding needs at least the source allocation. Check after
            // waiting and after cache probes; a ready RAM frame needs no new buffer.
            if let Some(budget) = &request.memory_budget
                && let Ok(metadata) = std::fs::metadata(&request.path)
                && metadata.len() > budget.available_bytes()
            {
                return Err(RasterLoadError::SourceHeadroom {
                    recoverable: metadata.len() <= budget.limit(),
                });
            }
            let result = load_raster_for_display_typed(request, window);
            drop(permit);
            result
        },
    )?;
    Ok((frame, assumed, lease))
}

pub(crate) type RasterDisplayKey = (
    PathBuf,
    u64,
    u128,
    [u8; 32],
    usize,
    Option<(u32, u32)>,
    bool,
    bool,
    bool,
    Option<rrrah_decode::RlaAlphaMode>,
    Option<rrrah_decode::RlaFloatByteOrder>,
    (
        Option<rrrah_decode::RlaColorSpace>,
        Option<u32>,
        Option<(u32, u32, u32)>,
        Option<rrrah_decode::RpfRasterInterpretation>,
        bool,
        Option<[u64; 8]>,
    ),
);
#[cfg(test)]
pub(crate) type RasterDisplayCache = rrrah_cache::RasterRamCache<RasterDisplayKey>;
#[cfg(test)]
pub(crate) fn raster_cache_with_swap(
    parent: Option<&std::path::Path>,
    no_cache: bool,
    limits: rrrah_cache::CacheLimits,
    config: Option<rrrah_cache::ImageSwapConfig>,
    managed: Option<&rrrah_cache::MemoryBudget>,
) -> RasterDisplayCache {
    let mut cache = RasterDisplayCache::new(if no_cache {
        rrrah_cache::CacheLimits::bytes(0)
    } else {
        limits
    });
    if !no_cache {
        if let (Some(parent), Some(config)) = (parent, config) {
            let restore = managed.map_or_else(
                || rrrah_cache::MemoryBudget::new(config.restore_bytes),
                |root| root.child(config.restore_bytes),
            );
            let swap = std::fs::create_dir_all(parent).and_then(|()| {
                rrrah_cache::RasterSwapCache::new_with_budgets(
                    parent,
                    config,
                    retained_queue_budget(config.queue_bytes),
                    restore,
                )
            });
            match swap {
                Ok(swap) => cache.enable_swap(swap),
                Err(error) => log::warn!("raster swap unavailable: {error}"),
            }
        }
    }
    cache
}

#[cfg(test)]
pub(crate) fn load_cached_raster_for_display(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    cache: &mut RasterDisplayCache,
) -> Result<(rrrah_core::DecodedRaster, bool), String> {
    load_cached_raster_with(request, window, cache, || {
        load_raster_for_display_typed(request, window)
    })
}

#[cfg(test)]
pub(crate) fn load_cached_raster_with(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    cache: &mut RasterDisplayCache,
    load: impl FnMut() -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError>,
) -> Result<(rrrah_core::DecodedRaster, bool), String> {
    load_cached_raster_mode(request, window, cache, true, load)
}
// Keep the tuple layout stable while binding cached pixels to native external inputs.
pub(crate) fn raster_cache_source_fingerprint(request: &DecodeRequest) -> Option<SourceFingerprint> {
    raster_cache_source_fingerprint_with_cancel(request, || {
        request
            .cancellation
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
    })
}

pub(crate) fn raster_cache_source_fingerprint_with_cancel(
    request: &DecodeRequest,
    mut cancelled: impl FnMut() -> bool,
) -> Option<SourceFingerprint> {
    use std::io::Read;
    let mut source = SourceFingerprint::from_path_with_cancel(&request.path, &mut cancelled).ok()?;
    if rrrah_decode::wal_palette_path(&request.path).is_none() {
        return Some(source);
    }
    if cancelled() {
        return None;
    }
    let mut file = std::fs::File::open(&request.path).ok()?;
    let mut header = [0u8; 64];
    let mut length = 0;
    while length < header.len() {
        if cancelled() {
            return None;
        }
        match file.read(&mut header[length..]) {
            Ok(0) => break,
            Ok(count) => length += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    if cancelled() {
        return None;
    }
    let dependencies = rrrah_decode::raster_external_dependencies(request, &header[..length]);
    if dependencies.is_empty() {
        return Some(source);
    }
    let mut hash = blake3::Hasher::new();
    hash.update(b"rrrah/raster-source-dependencies/v1\0");
    hash.update(&source.sampled_blake3);
    for path in dependencies {
        // Missing palettes must reach the decoder rather than an old RAM/swap entry.
        let dependency = SourceFingerprint::from_path_with_cancel(&path, &mut cancelled).ok()?;
        hash.update(&dependency.file_size.to_le_bytes());
        hash.update(&dependency.modified_ns.to_le_bytes());
        hash.update(&dependency.sampled_blake3);
    }
    if cancelled() {
        return None;
    }
    source.sampled_blake3 = *hash.finalize().as_bytes();
    Some(source)
}

pub(crate) fn raster_display_key(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
) -> Option<RasterDisplayKey> {
    let fingerprint = raster_cache_source_fingerprint(request);
    fingerprint.map(|source| {
        (
            request.path.clone(),
            source.file_size,
            source.modified_ns,
            source.sampled_blake3,
            request.image_index,
            window.map(|window| (window.minimum().to_bits(), window.maximum().to_bits())),
            false,
            request.assume_untagged_srgb,
            request.assume_untagged_linear_srgb,
            request.rla_alpha_mode,
            request.rla_float_byte_order,
            (
                request.rla_color_space,
                request.pq_reference_white_nits.map(f32::to_bits),
                request
                    .hlg_display
                    .map(|(white, peak, gamma)| (white.to_bits(), peak.to_bits(), gamma.to_bits())),
                request.rpf_interpretation.clone(),
                request.pfm_top_down,
                request.png_assumed_rgb_primaries.map(|xy| xy.map(f64::to_bits)),
            ),
        )
    })
}
#[cfg(test)]
pub(crate) fn retain_prefetched_raster(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    assumed: bool,
    cache: &mut RasterDisplayCache,
) -> Option<rrrah_cache::CacheLease<rrrah_core::DecodedRaster>> {
    let mut key = raster_display_key(request, window)?;
    key.6 = assumed;
    cache.get_lease(&key)
}

#[cfg(test)]
pub(crate) fn load_cached_raster_mode(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
    cache: &mut RasterDisplayCache,
    visible: bool,
    load: impl FnMut() -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError>,
) -> Result<(rrrah_core::DecodedRaster, bool), String> {
    load_cached_raster_mode_resolving_key(
        request,
        || raster_display_key(request, window),
        cache,
        visible,
        false,
        load,
    )
}

#[cfg(test)]
pub(crate) fn load_cached_raster_mode_resolving_key(
    request: &DecodeRequest,
    resolve_key: impl FnOnce() -> Option<RasterDisplayKey>,
    cache: &mut RasterDisplayCache,
    visible: bool,
    require_retention: bool,
    load: impl FnMut() -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError>,
) -> Result<(rrrah_core::DecodedRaster, bool), String> {
    load_cached_raster_mode_resolving_key_policy(
        request,
        resolve_key,
        cache,
        visible,
        require_retention,
        false,
        load,
    )
    .map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) fn load_cached_raster_mode_resolving_key_policy(
    request: &DecodeRequest,
    resolve_key: impl FnOnce() -> Option<RasterDisplayKey>,
    cache: &mut RasterDisplayCache,
    visible: bool,
    require_retention: bool,
    skip_unretained_swap: bool,
    load: impl FnMut() -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError>,
) -> Result<(rrrah_core::DecodedRaster, bool), RasterCacheLoadError> {
    load_cached_raster_mode_resolving_key_policy_with_lease(
        request,
        resolve_key,
        cache,
        visible,
        require_retention,
        skip_unretained_swap,
        false,
        load,
    )
    .map(|(frame, assumed, _)| (frame, assumed))
}

#[cfg(test)]
pub(crate) fn load_cached_raster_mode_resolving_key_policy_with_lease(
    request: &DecodeRequest,
    resolve_key: impl FnOnce() -> Option<RasterDisplayKey>,
    cache: &mut RasterDisplayCache,
    visible: bool,
    require_retention: bool,
    skip_unretained_swap: bool,
    handoff_lease: bool,
    mut load: impl FnMut() -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError>,
) -> Result<
    (
        rrrah_core::DecodedRaster,
        bool,
        Option<rrrah_cache::CacheLease<rrrah_core::DecodedRaster>>,
    ),
    RasterCacheLoadError,
> {
    if request
        .cancellation
        .as_ref()
        .is_some_and(|token| token.is_cancelled())
    {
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
            let cancelled = || {
                request
                    .cancellation
                    .as_ref()
                    .is_some_and(|token| token.is_cancelled())
            };
            #[cfg(debug_assertions)]
            let qualification_reads = (visible && gpu_recovery_probe::traces_raster_cache(&request.path))
                .then(|| cache.swap().map_or(0, |swap| swap.stats().reads));
            let hit = if visible {
                cache.get_with_cancel(&probe, cancelled)
            } else if skip_unretained_swap {
                if let Some(lease) = cache.get_lease(&probe) {
                    let frame = (*lease).clone();
                    if handoff_lease {
                        retained = Some(lease);
                    }
                    Some(frame)
                } else {
                    let minimum = cache
                        .swap()
                        .and_then(|swap| swap.minimum_restore_weight(&probe))
                        .unwrap_or(4);
                    if cache.can_admit_key_by_minimum_weight(&probe, minimum) {
                        let mut waited_for_spills = false;
                        loop {
                            match cache.try_get_background_with_cancel(&probe, cancelled) {
                                Ok(frame) => break frame,
                                Err(error) => {
                                    // The old unprotected neighbor can still own a restore
                                    // pool slot after a window/direction change. Retention
                                    // preflight above guarantees a cache slot; release only
                                    // unpinned LRU storage before retrying the same object.
                                    let retryable = retryable_memory_pressure(&error);
                                    if retryable && !cancelled() && cache.release_lru_unpinned() {
                                        continue;
                                    }
                                    // A removed frame may still be owned by an in-flight
                                    // cancelled spill. Wait for that writer's fence once,
                                    // while allowing a new foreground generation to cancel.
                                    if retryable
                                        && !waited_for_spills
                                        && !cancelled()
                                        && let Some(swap) = cache.swap()
                                    {
                                        waited_for_spills = true;
                                        // The writer may already have released its final
                                        // bytes between the failed restore and this check.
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
                cache.get_background_with_cancel(&probe, cancelled)
            };
            if cancelled() {
                return Err("raster load cancelled".into());
            }
            if let Some(raster) = hit {
                #[cfg(debug_assertions)]
                if let Some(before) = qualification_reads {
                    let after = cache.swap().map_or(0, |swap| swap.stats().reads);
                    gpu_recovery_probe::record_raster_cache_hit(&request.path, before, after);
                }
                if handoff_lease && retained.is_none() {
                    retained = cache.get_lease(&probe);
                }
                if visible {
                    cache.mark_visible(probe);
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
            cache.can_admit_key_by_count(&probe)
        });
        if !fits_count {
            return Err(RasterCacheLoadError::ProtectedCount);
        }
    }
    if skip_unretained_swap
        && !visible
        && let Some(key) = &key
        && (swap_weight_refused
            || ![false, true].into_iter().any(|assumed| {
                let mut probe = key.clone();
                probe.6 = assumed;
                cache.can_admit_key_by_minimum_weight(&probe, 4)
            }))
    {
        return Err("raster prefetch skipped: protected byte budget exhausted".into());
    }
    if skip_unretained_swap && !visible && swap_memory_refused {
        if request
            .cancellation
            .as_ref()
            .is_some_and(GenerationToken::is_cancelled)
        {
            return Err("raster load cancelled".into());
        }
        return Err("raster prefetch skipped: swap restore memory admission refused".into());
    }
    let mut waited_for_cold_spills = false;
    let retained_candidate = require_retention && skip_unretained_swap && key.is_some();
    let cancelled = || {
        request
            .cancellation
            .as_ref()
            .is_some_and(GenerationToken::is_cancelled)
    };
    let (raster, assumed) = loop {
        if cancelled() {
            return Err("raster load cancelled".into());
        }
        match load() {
            Ok(result) => break result,
            Err(_) if cancelled() => return Err("raster load cancelled".into()),
            Err(error) if (visible || retained_candidate) && error.retryable_memory_pressure() => {
                if cache.release_lru_unpinned() {
                    continue;
                }
                if retained_candidate
                    && !waited_for_cold_spills
                    && let Some(swap) = cache.swap()
                {
                    waited_for_cold_spills = true;
                    if swap.stats().queued_bytes == 0
                        || swap.wait_idle_with_cancel(cancelled).unwrap_or(false)
                    {
                        continue;
                    }
                }
                return Err(RasterCacheLoadError::MemoryPressure(error.to_string()));
            }
            Err(error) => return Err(RasterCacheLoadError::Message(error.to_string())),
        }
    };
    if request
        .cancellation
        .as_ref()
        .is_some_and(|token| token.is_cancelled())
    {
        return Err("raster load cancelled".into());
    }
    if let Some(mut key) = key {
        key.6 = assumed;
        let lease_key = handoff_lease.then(|| key.clone());
        if visible {
            cache.insert_visible(key, raster.clone());
        } else {
            cache.insert(key, raster.clone());
        }
        if let Some(key) = lease_key {
            retained = cache.get_lease(&key);
        }
    }
    Ok((raster, assumed, retained))
}

#[cfg(test)]
pub(crate) fn load_raster_for_display(
    request: &DecodeRequest,
    window: Option<rrrah_decode::ScalarWindow>,
) -> Result<(rrrah_core::DecodedRaster, bool), String> {
    load_raster_for_display_typed(request, window).map_err(|error| error.to_string())
}

#[derive(Debug)]
pub(crate) enum RasterLoadError {
    SourceHeadroom { recoverable: bool },
    Decode(rrrah_decode::RasterDecodeError),
    Color(rrrah_decode::RasterColorError),
    Message(String),
}
impl From<&str> for RasterLoadError {
    fn from(value: &str) -> Self {
        Self::Message(value.into())
    }
}
impl std::fmt::Display for RasterLoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SourceHeadroom { .. } => {
                formatter.write_str("raster prefetch skipped: insufficient source memory headroom")
            }
            Self::Decode(error) => error.fmt(formatter),
            Self::Color(error) => error.fmt(formatter),
            Self::Message(message) => formatter.write_str(message),
        }
    }
}
impl RasterLoadError {
    pub(crate) fn retryable_memory_pressure(&self) -> bool {
        if let Self::SourceHeadroom { recoverable } = self {
            return *recoverable;
        }
        let memory = match self {
            Self::Decode(rrrah_decode::RasterDecodeError::Eps(error)) => error.memory_error(),
            Self::Decode(rrrah_decode::RasterDecodeError::X3f(rrrah_decode::X3fError::Memory(error))) => {
                Some(error)
            }
            Self::Decode(rrrah_decode::RasterDecodeError::Source(rrrah_decode::DecodeError::Memory(
                error,
            ))) => Some(error),
            Self::Color(rrrah_decode::RasterColorError::Frame(rrrah_core::RasterError::Memory(error))) => {
                Some(error)
            }
            _ => None,
        };
        memory.is_some_and(retryable_memory_pressure)
    }
}

pub(crate) fn load_raster_for_display_typed(
    request: &DecodeRequest,
    scalar_window: Option<rrrah_decode::ScalarWindow>,
) -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError> {
    #[cfg(debug_assertions)]
    gpu_recovery_probe::check_raster_decode(&request.path).map_err(RasterLoadError::Message)?;
    let decoded = if let Some(window) = scalar_window {
        rrrah_decode::decode_raster_with_window(request, window)
    } else {
        rrrah_decode::decode_raster(request)
    };
    let raster = decoded.map_err(RasterLoadError::Decode)?;
    prepare_loaded_raster(request, raster)
}

pub(crate) fn prepare_loaded_raster(
    request: &DecodeRequest,
    raster: rrrah_core::DecodedRaster,
) -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError> {
    let assumed = raster.color_space() == &rrrah_core::RasterColorSpace::AssumedSrgb;
    rrrah_decode::prepare_raster_for_display_with_budget_and_cancel(
        &raster,
        request.memory_budget.as_ref(),
        || {
            request
                .cancellation
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
        },
    )
    .map(|prepared| (prepared, assumed))
    .map_err(RasterLoadError::Color)
}

pub(crate) fn retryable_memory_pressure(error: &rrrah_core::BufferError) -> bool {
    matches!(error, rrrah_core::BufferError::Capacity { requested, limit, .. } if requested <= limit)
}

#[cfg(test)]
pub(crate) trait ModelReclaim {
    fn reclaim_model(&mut self) -> bool;
}
#[cfg(test)]
impl<M: CachedModel> ModelReclaim for ModelCache<M> {
    fn reclaim_model(&mut self) -> bool {
        self.release_lru_unpinned()
    }
}
#[cfg(test)]
pub(crate) fn image_source_kind_with_pressure(
    request: &DecodeRequest,
    ram: &mut Option<&mut MosaicRamCache>,
    mut rasters: Option<&mut RasterDisplayCache>,
    mut models: Option<&mut dyn ModelReclaim>,
) -> Result<rrrah_decode::ImageSourceKind, rrrah_decode::RasterDecodeError> {
    loop {
        let result = rrrah_decode::image_source_kind(request);
        if matches!(
            &result,
            Err(rrrah_decode::RasterDecodeError::Source(
                rrrah_decode::DecodeError::Memory(error)
            )) if retryable_memory_pressure(error)
        ) && (rasters.as_mut().is_some_and(|cache| cache.release_lru_unpinned())
            || models.as_mut().is_some_and(|cache| cache.reclaim_model())
            || ram.as_mut().is_some_and(|ram| ram.release_lru_unpinned()))
        {
            continue;
        }
        return result;
    }
}

pub(crate) fn execute_load(
    request: LoadRequest,
    untagged_color: RasterInterpretation,
    cache: Option<&DiskMosaicCache>,
    asset_cache: &mut asset_cache::UnifiedAssetCache,
    cache_writer: Option<&CacheWriter>,
    managed_budget: Option<&rrrah_cache::MemoryBudget>,
    load_generation: Arc<AtomicU64>,
    sender: &Sender<LoadEvent>,
    proxy: &LoaderWake,
    telemetry: &CacheTelemetry,
    load_costs: &mut raw_load_policy::RawLoadCosts,
    selected_raster_prefetch: &mut Option<(usize, bool)>,
) {
    let LoadRequest {
        prefetch_paths: _,
        raster_prefetch_hint: _,
        mut decode_first,
        automatic_policy,
        path,
        image_index,
        scalar_window,
        generation,
        requested_at,
        foreground,
        development,
    } = request;
    let token = GenerationToken::new(load_generation, generation);
    log::debug!(
        "foreground generation={generation} RAW policy={}",
        if decode_first {
            "decode-first"
        } else {
            "cache-first"
        }
    );
    if token.is_cancelled() {
        return;
    }
    let mut decode_request = DecodeRequest::new(&path);
    untagged_color.apply(&mut decode_request);
    decode_request.cancellation = Some(token.clone());
    decode_request.memory_budget = managed_budget.cloned();
    decode_request.image_index = image_index;
    if app_model_path(&path) {
        if scalar_window.is_some() {
            publish_load_failure(
                generation,
                "scalar window does not apply to a model".into(),
                &token,
                sender,
                proxy,
            );
            return;
        }
        #[cfg(debug_assertions)]
        let swap_reads_before = asset_cache.swap().map_or(0, |swap| swap.stats().reads);
        let result = asset_cache
            .load_model_with_lease(
                || <model_asset::ModelAsset as CachedModel>::cache_key(&decode_request),
                true,
                false,
                false,
                || {
                    let Some(permit) = foreground.acquire_decode(|| token.is_cancelled()) else {
                        return Err("model load cancelled".into());
                    };
                    let result = model_asset::ModelAsset::decode(&decode_request);
                    drop(permit);
                    result
                },
                || token.is_cancelled(),
            )
            .map(|(mesh, _)| mesh);
        if token.is_cancelled() {
            return;
        }
        #[cfg(test)]
        if let LoaderWake::ObserveCollection { cache, .. } = proxy {
            let (reads, writes, pending) = asset_cache.swap().map_or((0, 0, 0), |s| {
                let s = s.stats();
                (s.reads, s.writes, s.pending_hits)
            });
            let _ = cache.send((
                generation,
                asset_cache.len(),
                asset_cache.resident_bytes(),
                reads,
                writes,
                pending,
            ));
        }
        #[cfg(debug_assertions)]
        if result.is_ok() && gpu_recovery_probe::traces_model_cache(&path) {
            let after = asset_cache.swap().map_or(0, |swap| swap.stats().reads);
            gpu_recovery_probe::record_model_cache_hit(&path, swap_reads_before, after);
        }
        match result {
            Ok(mesh) => {
                publish_load_event(
                    LoadEvent::ModelReady {
                        generation,
                        lease: asset_cache.get_model_visible_lease_for(&mesh),
                        mesh,
                        elapsed: requested_at.elapsed(),
                    },
                    sender,
                    proxy,
                );
            }
            Err(error) => publish_load_failure(generation, error, &token, sender, proxy),
        }
        return;
    }

    match asset_cache.image_source_kind_with_pressure(&decode_request) {
        Ok(rrrah_decode::ImageSourceKind::Raster) => {
            let result = asset_cache
                .load_raster_with_lease(
                    &decode_request,
                    || raster_display_key(&decode_request, scalar_window),
                    true,
                    false,
                    false,
                    false,
                    || {
                        let Some(permit) = foreground.acquire_decode(|| token.is_cancelled()) else {
                            return Err("raster load cancelled".into());
                        };
                        let result = load_raster_for_display_typed(&decode_request, scalar_window);
                        drop(permit);
                        result
                    },
                )
                .map(|(frame, assumed, _)| (frame, assumed))
                .map_err(|error| error.to_string());
            if token.is_cancelled() {
                return;
            }
            match result {
                Ok((raster, assumed_srgb)) => {
                    *selected_raster_prefetch = Some((
                        raster.image_count(),
                        raster
                            .animation_timing()
                            .is_some_and(|timing| timing.num_plays() != 1),
                    ));
                    publish_load_event(
                        LoadEvent::RasterReady {
                            region_store: asset_cache.region_store(),
                            generation,
                            image_index,
                            scalar_window,
                            lease: asset_cache.get_raster_visible_lease_for(&raster),
                            raster,
                            assumed_srgb,
                            elapsed: requested_at.elapsed(),
                            development: None,
                        },
                        sender,
                        proxy,
                    );
                }
                Err(error) => publish_load_failure(generation, error, &token, sender, proxy),
            }
            return;
        }
        Ok(rrrah_decode::ImageSourceKind::Sensor) => {}
        Err(error) => {
            publish_load_failure(generation, error.to_string(), &token, sender, proxy);
            return;
        }
    }
    if scalar_window.is_some() {
        publish_load_failure(
            generation,
            "scalar window requires a scientific array".into(),
            &token,
            sender,
            proxy,
        );
        return;
    }
    if image_index != 0 {
        publish_load_failure(
            generation,
            format!("sensor image index {image_index} is unsupported"),
            &token,
            sender,
            proxy,
        );
        return;
    }
    let recipe = match NativeRawDecoder.mosaic_recipe(&decode_request) {
        Ok(recipe) => recipe,
        Err(error) => {
            publish_load_failure(generation, error.to_string(), &token, sender, proxy);
            return;
        }
    };
    let raw_kind = RawKind::from_path(&path);
    let mut frontend = FrontendTimings {
        queue_wait: requested_at.elapsed(),
        ..FrontendTimings::default()
    };
    publish_load_event(
        LoadEvent::Progress {
            generation,
            raw_kind,
            cache_route: cache.is_none().then_some(CacheRoute::Disabled),
            timings: frontend,
        },
        sender,
        proxy,
    );
    let fingerprint = match cache {
        Some(_) => {
            let fingerprint_started = Instant::now();
            match SourceFingerprint::from_path_with_cancel(&path, || token.is_cancelled()) {
                Ok(value) => {
                    frontend.fingerprint = Some(fingerprint_started.elapsed());
                    Some(value)
                }
                Err(error) => {
                    if token.is_cancelled() {
                        return;
                    }
                    telemetry.record_read_error(generation);
                    publish_load_failure(generation, error.to_string(), &token, sender, proxy);
                    return;
                }
            }
        }
        None => None,
    };
    if cache.is_some() {
        publish_load_event(
            LoadEvent::Progress {
                generation,
                raw_kind,
                cache_route: None,
                timings: frontend,
            },
            sender,
            proxy,
        );
    }
    if token.is_cancelled() {
        return;
    }
    let mut cache_route = if cache.is_some() {
        CacheRoute::Miss
    } else {
        CacheRoute::Disabled
    };
    let mut cache_key = None;
    if let (Some(cache), Some(fingerprint)) = (cache, &fingerprint) {
        let key = CacheKey::for_mosaic_recipe(fingerprint, 0, recipe);
        cache_key = Some(key);
        let ram_lookup_started = Instant::now();
        let resident = asset_cache.get_mosaic_resident(&key);
        if automatic_policy && resident.is_none() {
            decode_first = load_costs.decode_first(key);
            log::debug!(
                "foreground generation={generation} automatic RAW policy={}",
                if decode_first {
                    "decode-first"
                } else {
                    "cache-first"
                }
            );
        }
        if asset_cache.has_budget() {
            let restoring = resident.is_none() && !decode_first;
            let candidate = if resident.is_some() {
                resident
            } else if decode_first {
                None
            } else {
                asset_cache.get_mosaic_with_cancel(&key, || token.is_cancelled())
            };
            if let Some(mosaic) = candidate {
                log::debug!("foreground generation={generation} RAW resident/restore hit");
                let ram_lookup = ram_lookup_started.elapsed();
                if automatic_policy && restoring && !token.is_cancelled() {
                    load_costs.observe_restore(key, ram_lookup);
                }
                if token.is_cancelled() {
                    return;
                }
                asset_cache.mark_mosaic_visible(&key);
                frontend.cache_lookup = Some(ram_lookup);
                telemetry.record_hit(
                    generation,
                    ram_lookup,
                    u64::try_from(mosaic.byte_len()).unwrap_or(u64::MAX),
                );
                publish_raw_event(
                    LoadEvent::Ready {
                        generation,
                        mosaic,
                        lease: asset_cache.get_mosaic_lease(&key),
                        raw_kind,
                        cache_route: CacheRoute::Hit,
                        elapsed: requested_at.elapsed(),
                        requested_at,
                        ready_published_at: Instant::now(),
                        frontend,
                        decode: None,
                    },
                    sender,
                    proxy,
                    &decode_request,
                    development.as_ref(),
                );
                return;
            }
            frontend.cache_lookup = Some(ram_lookup_started.elapsed());
            if token.is_cancelled() {
                return;
            }
        }
        if !decode_first {
            let cache_lookup_started = Instant::now();
            let cache_result = loop {
                let budget = asset_cache.swap_restore_budget().or(managed_budget);
                let result = cache.load_with_cancel(key, budget, || token.is_cancelled());
                if matches!(&result, Err(rrrah_cache::CacheError::Memory(error)) if retryable_memory_pressure(error))
                    && asset_cache.release_lru_unpinned()
                {
                    continue;
                }
                break result;
            };
            frontend.cache_lookup = Some(cache_lookup_started.elapsed());
            match cache_result {
                Ok(Some(hit)) => {
                    if token.is_cancelled() {
                        return;
                    }
                    if automatic_policy {
                        load_costs.observe_restore(key, cache_lookup_started.elapsed());
                    }
                    asset_cache.insert_mosaic_visible(key, hit.mosaic.clone());
                    telemetry.record_hit(
                        generation,
                        hit.elapsed,
                        u64::try_from(hit.mosaic.byte_len()).unwrap_or(u64::MAX),
                    );
                    publish_raw_event(
                        LoadEvent::Ready {
                            generation,
                            mosaic: hit.mosaic,
                            lease: asset_cache.get_mosaic_lease(&key),
                            raw_kind,
                            cache_route: CacheRoute::Hit,
                            elapsed: requested_at.elapsed(),
                            requested_at,
                            ready_published_at: Instant::now(),
                            frontend,
                            decode: None,
                        },
                        sender,
                        proxy,
                        &decode_request,
                        development.as_ref(),
                    );
                    return;
                }
                Ok(None) => telemetry.record_miss(generation),
                Err(rrrah_cache::CacheError::Cancelled) => return,
                Err(rrrah_cache::CacheError::Memory(_)) => telemetry.record_miss(generation),
                Err(error) => {
                    cache_route = CacheRoute::ErrorFallback;
                    telemetry.record_read_error(generation);
                    log::warn!("ignoring corrupt/unreadable cache: {error}");
                }
            }
        }
    }
    if cache.is_some() {
        publish_load_event(
            LoadEvent::Progress {
                generation,
                raw_kind,
                cache_route: Some(cache_route),
                timings: frontend,
            },
            sender,
            proxy,
        );
    }
    log::debug!("foreground generation={generation} native decode selected");
    let admission_started = Instant::now();
    let Some(decode_permit) = foreground.acquire_decode(|| token.is_cancelled()) else {
        return;
    };
    frontend.admission = Some(admission_started.elapsed());
    if token.is_cancelled() {
        return;
    }
    publish_load_event(
        LoadEvent::Progress {
            generation,
            raw_kind,
            cache_route: Some(cache_route),
            timings: frontend,
        },
        sender,
        proxy,
    );
    let decode_started = Instant::now();
    let decode_result = loop {
        let result = NativeRawDecoder.decode(&decode_request);
        if matches!(&result, Err(rrrah_decode::DecodeError::Memory(error)) if retryable_memory_pressure(error))
            && asset_cache.release_lru_unpinned()
        {
            if token.is_cancelled() {
                return;
            }
            continue;
        }
        break result;
    };
    let output = match decode_result {
        Ok(output) => output,
        Err(error) => {
            if automatic_policy
                && matches!(&error, rrrah_decode::DecodeError::Memory(_))
                && !token.is_cancelled()
            {
                if let (Some(cache), Some(key)) = (cache, cache_key) {
                    let started = Instant::now();
                    load_costs.defer_decode(key);
                    let restored = raw_load_policy::restore_after_pressure_unified(
                        cache,
                        asset_cache,
                        key,
                        managed_budget,
                        &|| token.is_cancelled(),
                    );
                    if let Some(mosaic) = restored {
                        if token.is_cancelled() {
                            return;
                        }
                        drop(decode_permit);
                        let elapsed = started.elapsed();
                        load_costs.observe_restore(key, elapsed);
                        frontend.cache_lookup = Some(elapsed);
                        asset_cache.insert_mosaic_visible(key, mosaic.clone());
                        telemetry.record_hit(
                            generation,
                            elapsed,
                            u64::try_from(mosaic.byte_len()).unwrap_or(u64::MAX),
                        );
                        publish_raw_event(
                            LoadEvent::Ready {
                                generation,
                                mosaic,
                                lease: asset_cache.get_mosaic_lease(&key),
                                raw_kind,
                                cache_route: CacheRoute::Hit,
                                elapsed: requested_at.elapsed(),
                                requested_at,
                                ready_published_at: Instant::now(),
                                frontend,
                                decode: None,
                            },
                            sender,
                            proxy,
                            &decode_request,
                            development.as_ref(),
                        );
                        return;
                    }
                }
            }
            publish_load_failure(generation, error.to_string(), &token, sender, proxy);
            return;
        }
    };
    drop(decode_permit);
    if token.is_cancelled() {
        return;
    }
    if automatic_policy {
        if let Some(key) = cache_key {
            load_costs.observe_decode(key, decode_started.elapsed());
        }
    }
    let decode_timings = output.timings;
    let mosaic = output.mosaic;
    if let Some(key) = cache_key {
        asset_cache.insert_mosaic_visible(key, mosaic.clone());
    }
    let write_back = cache_key.map(|key| (key, mosaic.clone()));
    let elapsed = requested_at.elapsed();
    publish_raw_event(
        LoadEvent::Ready {
            generation,
            mosaic,
            lease: cache_key.and_then(|key| asset_cache.get_mosaic_lease(&key)),
            raw_kind,
            cache_route,
            elapsed,
            requested_at,
            ready_published_at: Instant::now(),
            frontend,
            decode: Some(decode_timings),
        },
        sender,
        proxy,
        &decode_request,
        development.as_ref(),
    );
    if let (Some(cache_writer), Some((key, mosaic))) = (cache_writer, write_back) {
        let _ = cache_writer.submit(generation, key, mosaic);
    }
}

pub(crate) fn publish_load_failure(
    generation: u64,
    error: String,
    token: &GenerationToken,
    sender: &Sender<LoadEvent>,
    proxy: &LoaderWake,
) {
    if !token.is_cancelled() {
        publish_load_event(LoadEvent::Failed { generation, error }, sender, proxy);
    }
}

pub(crate) fn publish_load_event(event: LoadEvent, sender: &Sender<LoadEvent>, proxy: &LoaderWake) {
    if sender.send(event).is_ok() {
        proxy.notify();
    }
}

/// Cover-thumbnail decode for the folder filmstrip. The job waits on the
/// shared decode gate's prefetch admission, so thumbnails never compete with
/// the foreground frame and take turns with RAW neighbor prefetch.
#[allow(clippy::cast_sign_loss)] // Thumbnail transfer clamps linear RGB before byte quantization.
#[cfg(test)]
pub(crate) fn thumbnail_loader(
    decode_gate: Arc<DecodeGate>,
    managed_budget: Option<rrrah_core::MemoryBudget>,
) -> impl Fn(gallery::ThumbnailJob) -> Option<gallery::ThumbnailReady> + Send + Sync + 'static {
    let loader = thumbnail_loader_with_cancel(decode_gate, managed_budget, UntaggedColor::Strict.into());
    move |job| loader(job, GenerationToken::new(Arc::new(AtomicU64::new(0)), 0))
}

pub(crate) fn thumbnail_loader_with_cancel(
    decode_gate: Arc<DecodeGate>,
    managed_budget: Option<rrrah_core::MemoryBudget>,
    untagged_color: RasterInterpretation,
) -> impl Fn(gallery::ThumbnailJob, GenerationToken) -> Option<gallery::ThumbnailReady> + Send + Sync + 'static
{
    move |job: gallery::ThumbnailJob, viewport: GenerationToken| {
        if viewport.is_cancelled() || app_model_path(&job.source) {
            return None;
        }
        let permit = decode_gate.acquire_prefetch(|| viewport.is_cancelled())?;
        let token = permit.cancellation_token()?.combine(&viewport);
        if token.is_cancelled() {
            return None;
        }
        let source_stamp =
            gallery::SourceStamp::try_read_with_cancel(&job.source, || token.is_cancelled()).ok()?;
        let mut request = DecodeRequest::new(&job.source);
        untagged_color.apply(&mut request);
        request.memory_budget = managed_budget.clone();
        request.cancellation = Some(token.clone());
        let result = rrrah_decode::decode_image(&request).ok()?;
        let (width, height, pixels) = match result {
            rrrah_decode::DecodedImage::Sensor(output) => {
                let (width, height) = output.mosaic.metadata.thumbnail_dimensions(job.edge);
                let pixels = if let Some(budget) = &managed_budget {
                    output
                        .mosaic
                        .thumbnail_rgba8_managed_with_cancel(job.edge, budget, &|| token.is_cancelled())
                        .ok()?
                } else {
                    Arc::new(
                        output
                            .mosaic
                            .thumbnail_rgba8_with_cancel(job.edge, &|| token.is_cancelled()),
                    )
                    .into()
                };
                (width, height, pixels)
            }
            rrrah_decode::DecodedImage::Raster(raster) => {
                let raster = rrrah_decode::prepare_raster_for_display_with_budget_and_cancel(
                    &raster,
                    managed_budget.as_ref(),
                    || token.is_cancelled(),
                )
                .ok()?;
                let (width, height) = thumbnail_dimensions(raster.width(), raster.height(), job.edge);
                let rrrah_core::RasterPixels::Rgba32Float(source) = raster.pixels() else {
                    return None;
                };
                let bytes = u64::from(width) * u64::from(height) * 4;
                let reservation = managed_budget
                    .as_ref()
                    .map(|b| b.try_reserve(bytes))
                    .transpose()
                    .ok()?;
                let mut pixels = Vec::new();
                pixels.try_reserve_exact(usize::try_from(bytes).ok()?).ok()?;
                for y in 0..height {
                    if token.is_cancelled() {
                        return None;
                    }
                    for x in 0..width {
                        let sx = (u64::from(x) * u64::from(raster.width()) / u64::from(width)) as usize;
                        let sy = (u64::from(y) * u64::from(raster.height()) / u64::from(height)) as usize;
                        let start = (sy * raster.width() as usize + sx) * 4;
                        let alpha = source[start + 3];
                        for channel in 0..3 {
                            let linear =
                                (source[start + channel] * alpha + 0.018 * (1.0 - alpha)).clamp(0.0, 1.0);
                            let encoded = if linear <= 0.003_130_8 {
                                linear * 12.92
                            } else {
                                1.055 * linear.powf(1.0 / 2.4) - 0.055
                            };
                            pixels.push((encoded * 255.0).round() as u8);
                        }
                        pixels.push(255);
                    }
                }
                let pixels = if let Some(reservation) = reservation {
                    reservation.try_adopt(pixels).ok()?.into()
                } else {
                    Arc::new(pixels).into()
                };
                (width, height, pixels)
            }
        };
        if token.is_cancelled()
            || gallery::SourceStamp::try_read_with_cancel(&job.source, || token.is_cancelled())
                .ok()
                .as_ref()
                != Some(&source_stamp)
        {
            return None;
        }
        drop(permit);
        let expected = width as usize * height as usize * 4;
        (pixels.len() == expected).then_some(gallery::ThumbnailReady {
            source_stamp,
            index: job.index,
            width,
            height,
            pixels,
        })
    }
}

/// Output dimensions of `DecodedMosaic::thumbnail_rgba8` for the same input.
pub(crate) fn thumbnail_dimensions(width: u32, height: u32, max_dimension: u32) -> (u32, u32) {
    let max_dimension = max_dimension.max(1);
    let long_edge = width.max(height);
    if long_edge <= max_dimension {
        return (width, height);
    }
    let scaled = |dimension: u32| {
        u32::try_from(
            u64::from(dimension)
                .saturating_mul(u64::from(max_dimension))
                .div_ceil(u64::from(long_edge)),
        )
        .unwrap_or(max_dimension)
        .max(1)
    };
    (scaled(width), scaled(height))
}

pub(crate) fn publish_raw_event(
    event: LoadEvent,
    sender: &Sender<LoadEvent>,
    proxy: &LoaderWake,
    request: &DecodeRequest,
    settings: Option<&rrrah_core::develop::DevelopOptions>,
) {
    let LoadEvent::Ready {
        generation,
        ref mosaic,
        requested_at,
        ..
    } = event
    else {
        publish_load_event(event, sender, proxy);
        return;
    };
    let cancelled = || {
        request
            .cancellation
            .as_ref()
            .is_some_and(GenerationToken::is_cancelled)
    };
    let result = prepare_quality_raw(mosaic, request, settings);
    if cancelled() {
        return;
    }
    match result {
        Ok(None) => publish_load_event(event, sender, proxy),
        Ok(Some((raster, options))) => publish_load_event(
            LoadEvent::RasterReady {
                region_store: None,
                generation,
                image_index: 0,
                scalar_window: None,
                raster,
                lease: None,
                assumed_srgb: false,
                development: Some(options),
                elapsed: requested_at.elapsed(),
            },
            sender,
            proxy,
        ),
        Err(error) => publish_load_event(
            LoadEvent::Failed {
                generation,
                error: format!("RAW development: {error}"),
            },
            sender,
            proxy,
        ),
    }
}

pub(crate) fn prepare_quality_raw(
    mosaic: &DecodedMosaic,
    request: &DecodeRequest,
    settings: Option<&rrrah_core::develop::DevelopOptions>,
) -> Result<Option<(rrrah_core::DecodedRaster, rrrah_core::develop::DevelopOptions)>, String> {
    let cancelled = || {
        request
            .cancellation
            .as_ref()
            .is_some_and(GenerationToken::is_cancelled)
    };
    let opcodes = rrrah_decode::raw_development_opcodes(request).map_err(|e| e.to_string())?;
    let required = mosaic
        .metadata
        .cfa
        .as_ref()
        .is_some_and(|c| c.bayer_quad().is_err())
        || !opcodes.list1.is_empty()
        || !opcodes.list2.is_empty()
        || !opcodes.list3.is_empty();
    if settings.is_none() && !required {
        return Ok(None);
    }
    let options = settings.cloned().unwrap_or_default();
    let raster = rrrah_core::develop::develop_raw(
        mosaic,
        &options,
        &opcodes,
        request.memory_budget.as_ref(),
        &cancelled,
    )
    .map_err(|e| e.to_string())?;
    Ok::<_, String>(Some((raster, options)))
}
