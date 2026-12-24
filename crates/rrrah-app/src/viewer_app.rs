//! Unified desktop window controller, event loop, and rendering orchestration.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(debug_assertions)]
use anyhow::bail;
use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, TryRecvError, unbounded};
use rrrah_decode::{DecodeRequest, GenerationToken};
use rrrah_gpu::{GpuUploadTimings, HudEditPanelExt, HudRenderer, ViewParameters};
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition},
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    window::{Window, WindowId},
};

use crate::cli::{RasterInterpretation, default_cache_dir};
use crate::gpu_state::{DeferredThumbnail, GpuState, TelemetryState, submit_upload_lease};
use crate::loader::{
    ForegroundLoader, LoadEvent, LoaderWake, PendingFirstPresent, WakeEvent, adjusted_scalar_window,
    app_model_path, finish_foreground_flight, next_image_index, thumbnail_loader_with_cancel,
};
#[allow(unused_imports)]
use crate::{
    accessibility,
    cache_telemetry::CacheTelemetry,
    catalog_cli, curve_ui,
    decode_gate::DecodeGate,
    drop_inspection, editor,
    filmstrip_ui::{FolderStrip, THUMB_CACHE_CAPACITY, ThumbCache},
    gallery,
    gallery::NavDirection,
    glb_view, gpu_budget, histogram_worker, model_asset, model_upload_worker,
    pipeline_telemetry::{CacheRoute, PipelineSnapshot, RawKind},
    raster_lod_worker, raster_playback, raster_viewport, source_validation,
};
#[cfg(debug_assertions)]
#[allow(unused_imports)]
use crate::{edit_qualification, gpu_recovery_probe};

pub(crate) fn run_viewer(
    path: Option<PathBuf>,
    cache_root: Option<PathBuf>,
    no_cache: bool,
    ram_cache_limits: rrrah_cache::CacheLimits,
    image_index: usize,
    disk_limits: rrrah_cache::CacheLimits,
    scalar_window: Option<rrrah_decode::ScalarWindow>,
    prefetch_window: gallery::PrefetchWindow,
    untagged_color: RasterInterpretation,
    swap_config: Option<rrrah_cache::ImageSwapConfig>,
    write_queue_bytes: u64,
    managed_budget: Option<rrrah_cache::MemoryBudget>,
    gpu_budgets: gpu_budget::GpuBudgetSet,
    gpu_backend: rrrah_gpu::GpuBackend,
    gpu_vendor: rrrah_gpu::GpuVendor,
    gpu_demosaic: rrrah_gpu::GpuDemosaicAlgorithm,
    gpu_raw_compute: bool,
    development: Option<rrrah_core::develop::DevelopOptions>,
    start_in_library: bool,
    catalog_path: Option<PathBuf>,
) -> Result<()> {
    let resolved_catalog = if start_in_library {
        Some(catalog_cli::resolve_catalog_path(catalog_path.clone())?)
    } else {
        None
    };
    let (sender, receiver) = unbounded();
    let event_loop = EventLoop::<WakeEvent>::with_user_event()
        .build()
        .context("create event loop")?;
    let proxy = event_loop.create_proxy();
    let decode_gate = Arc::new(DecodeGate::new());
    let cache_telemetry = Arc::new(CacheTelemetry::new(
        cache_root.is_some() && !no_cache,
        disk_limits.max_bytes,
    ));
    let mut foreground_loader = ForegroundLoader::new(
        cache_root.clone(),
        no_cache,
        ram_cache_limits,
        sender,
        LoaderWake::Window(proxy.clone()),
        Arc::clone(&decode_gate),
        Arc::clone(&cache_telemetry),
        swap_config,
        disk_limits,
        write_queue_bytes,
        managed_budget.clone(),
        prefetch_window,
        untagged_color,
    )
    .context("start foreground RAW worker")?;
    foreground_loader.bind_event_drain(receiver.clone());
    foreground_loader.development = development;
    if !start_in_library && let Some(path) = &path {
        foreground_loader.submit_initial_with_window(path.clone(), image_index, scalar_window)?;
    }
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = App::new(
        path.unwrap_or_default(),
        cache_root,
        no_cache,
        receiver,
        foreground_loader,
        decode_gate,
        cache_telemetry,
        prefetch_window,
        // Disable only the independent disk warmer when the loader warms RAW RAM.
        // Gallery navigation must retain the user's configured raster/model window.
        if ram_cache_limits.max_bytes > 0 && ram_cache_limits.max_entries != Some(0) {
            gallery::PrefetchWindow { behind: 0, ahead: 0 }
        } else {
            prefetch_window
        },
        disk_limits,
        managed_budget,
        gpu_budgets,
        gpu_backend,
        gpu_vendor,
        gpu_demosaic,
        untagged_color,
    );
    app.gpu_raw_compute = gpu_raw_compute;
    app.event_proxy = Some(proxy.clone());
    if let Some(resolved_catalog) = resolved_catalog {
        let lib_proxy = proxy.clone();
        let wakeup = rrrah_manager::Wakeup::from_fn(move || {
            let _ = lib_proxy.send_event(WakeEvent::Library);
        });
        let session = rrrah_manager::LibrarySession::open(
            rrrah_manager::LibraryLaunchOptions {
                catalog_path: resolved_catalog.clone(),
                startup_folders: Vec::new(),
                initial_filter: None,
                host_viewer: true,
            },
            wakeup,
        )?;
        app.workspace_mode = WorkspaceMode::Library;
        app.library = Some(session);
        app.catalog_path = Some(resolved_catalog);
    } else {
        app.catalog_path = catalog_path;
    }
    let histogram_proxy = proxy.clone();
    app.histogram_worker.set_waker(move || {
        let _ = histogram_proxy.send_event(WakeEvent::LoadProgress);
    });
    let editor_proxy = proxy.clone();
    app.editor.set_waker(move || {
        let _ = editor_proxy.send_event(WakeEvent::LoadProgress);
    });
    let model_proxy = proxy.clone();
    app.model_upload_worker.set_waker(move || {
        let _ = model_proxy.send_event(WakeEvent::LoadProgress);
    });
    app.raster_lod_worker.set_waker(move || {
        let _ = proxy.send_event(WakeEvent::LoadProgress);
    });
    app.image_index = image_index;
    app.scalar_window = scalar_window;
    event_loop.run_app(&mut app).context("run event loop")?;
    #[cfg(debug_assertions)]
    if let Some(probe) = &app.recovery_probe {
        if !probe.success {
            bail!("live recovery qualification failed: {:?}", probe.failure);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceMode {
    Viewer { return_to_library: bool },
    Library,
}

pub(crate) struct App {
    pub(crate) workspace_mode: WorkspaceMode,
    pub(crate) library: Option<rrrah_manager::LibrarySession>,
    pub(crate) catalog_path: Option<PathBuf>,
    pub(crate) editor: editor::Editor,
    pub(crate) failed_editor_sync: Option<(PathBuf, usize, u64)>,
    pub(crate) accesskit: Option<accesskit_winit::Adapter>,
    pub(crate) access_focus: accesskit::NodeId,
    pub(crate) event_proxy: Option<EventLoopProxy<WakeEvent>>,
    pub(crate) before: bool,
    pub(crate) ready_generation: Option<u64>,
    pub(crate) playback: raster_playback::Playback,
    pub(crate) command_focus_visible: bool,
    pub(crate) split_comparison: bool,
    pub(crate) histogram_worker: histogram_worker::HistogramWorker,
    pub(crate) histogram: Option<rrrah_core::histogram::Histogram>,
    pub(crate) edit_panel: Option<rrrah_gpu::EditPanel>,
    pub(crate) curve_drag: Option<usize>,
    pub(crate) curve_selected: usize,
    pub(crate) path: PathBuf,
    pub(crate) receiver: Receiver<LoadEvent>,
    pub(crate) foreground_loader: ForegroundLoader,
    pub(crate) folder_scanner: gallery::FolderScanner,
    pub(crate) pending_folder_scan: Option<(u64, bool)>,
    pub(crate) pending_folder_metadata: Option<u64>,
    pub(crate) drop_inspector: drop_inspection::DropInspector,
    pub(crate) pending_drop: Option<u64>,
    pub(crate) gallery: Vec<PathBuf>,
    pub(crate) gallery_index: Option<usize>,
    pub(crate) image_index: usize,
    pub(crate) pending_image_index: Option<(u64, usize)>,
    pub(crate) image_count: usize,
    pub(crate) scalar_window: Option<rrrah_decode::ScalarWindow>,
    pub(crate) last_nav_direction: NavDirection,
    pub(crate) raw_prefetcher: gallery::RawPrefetcher,
    pub(crate) prefetch_window: gallery::PrefetchWindow,
    pub(crate) strip: FolderStrip,
    pub(crate) strip_thumbs: ThumbCache,
    pub(crate) thumbnail_prefetcher: gallery::Prefetcher,
    pub(crate) thumbnail_validator: source_validation::SourceValidator,
    pub(crate) deferred_thumbnail: Option<DeferredThumbnail>,
    pub(crate) deferred_load_events: std::collections::VecDeque<LoadEvent>,
    pub(crate) cache_telemetry: Arc<CacheTelemetry>,
    pub(crate) window: Option<Arc<Window>>,
    pub(crate) gpu: Option<GpuState>,
    #[cfg(debug_assertions)]
    pub(crate) recovery_probe: Option<gpu_recovery_probe::Probe>,
    pub(crate) last_gpu_recovery: Option<Instant>,
    pub(crate) gpu_recovery_generation: Option<u64>,
    pub(crate) raster_lod_budget: rrrah_core::MemoryBudget,
    pub(crate) raster_lod_worker: raster_lod_worker::LodWorker,
    pub(crate) pending_raster_lod: Option<(u64, u64, LoadEvent)>,
    pub(crate) model_upload_worker: model_upload_worker::ModelUploadWorker,
    pub(crate) pending_model_upload: Option<(u64, u64, LoadEvent, Instant)>,
    pub(crate) gpu_budgets: gpu_budget::GpuBudgetSet,
    pub(crate) gpu_backend: rrrah_gpu::GpuBackend,
    pub(crate) gpu_vendor: rrrah_gpu::GpuVendor,
    pub(crate) gpu_demosaic: rrrah_gpu::GpuDemosaicAlgorithm,
    pub(crate) gpu_raw_compute: bool,
    pub(crate) upload_memory_budget: Option<rrrah_core::MemoryBudget>,
    pub(crate) telemetry_window: Option<Arc<Window>>,
    pub(crate) telemetry: Option<TelemetryState>,
    pub(crate) last_telemetry_recovery: Option<Instant>,
    pub(crate) telemetry_recovery_view: Option<[f32; 2]>,
    pub(crate) view: ViewParameters,
    pub(crate) dragging: bool,
    pub(crate) last_cursor: Option<PhysicalPosition<f64>>,
    pub(crate) modifiers: ModifiersState,
    pub(crate) telemetry_dragging: bool,
    pub(crate) telemetry_last_cursor: Option<PhysicalPosition<f64>>,
    pub(crate) status: String,
    pub(crate) pipeline: PipelineSnapshot,
    pub(crate) pending_first_present: Option<PendingFirstPresent>,
}

impl App {
    pub(crate) fn submit_raw_neighbours(&self) {
        if let Some(index) = self.gallery_index {
            self.raw_prefetcher
                .finish_foreground_and_submit(&self.gallery, index, self.last_nav_direction);
        } else {
            self.raw_prefetcher
                .finish_foreground_and_submit(&[], 0, NavDirection::None);
        }
    }

    pub(crate) fn new(
        path: PathBuf,
        cache_root: Option<PathBuf>,
        no_cache: bool,
        receiver: Receiver<LoadEvent>,
        foreground_loader: ForegroundLoader,
        decode_gate: Arc<DecodeGate>,
        cache_telemetry: Arc<CacheTelemetry>,
        prefetch_window: gallery::PrefetchWindow,
        raw_disk_prefetch_window: gallery::PrefetchWindow,
        disk_limits: rrrah_cache::CacheLimits,
        managed_budget: Option<rrrah_cache::MemoryBudget>,
        gpu_budgets: gpu_budget::GpuBudgetSet,
        gpu_backend: rrrah_gpu::GpuBackend,
        gpu_vendor: rrrah_gpu::GpuVendor,
        gpu_demosaic: rrrah_gpu::GpuDemosaicAlgorithm,
        untagged_color: RasterInterpretation,
    ) -> Self {
        let thumbnail_prefetcher = gallery::Prefetcher::new_with_cancel(
            32,
            thumbnail_loader_with_cancel(Arc::clone(&decode_gate), managed_budget.clone(), untagged_color),
        );
        let edit_journal_root = cache_root
            .clone()
            .or_else(default_cache_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("edit-journal");
        let raw_prefetcher = gallery::RawPrefetcher::with_budget(
            cache_root,
            no_cache,
            decode_gate,
            Arc::clone(&cache_telemetry),
            raw_disk_prefetch_window,
            disk_limits,
            managed_budget.clone(),
        );
        let generation = foreground_loader.current_generation();
        let has_initial_path = !path.as_os_str().is_empty();
        let raw_kind = RawKind::from_path(&path);
        if has_initial_path {
            raw_prefetcher.begin_foreground();
        }
        let mut app = Self {
            workspace_mode: WorkspaceMode::Viewer {
                return_to_library: false,
            },
            library: None,
            catalog_path: None,
            path,
            receiver,
            foreground_loader,
            folder_scanner: gallery::FolderScanner::new(),
            pending_folder_scan: None,
            pending_folder_metadata: None,
            drop_inspector: drop_inspection::DropInspector::new(),
            pending_drop: None,
            gallery: Vec::new(),
            gallery_index: None,
            image_index: 0,
            pending_image_index: None,
            image_count: 1,
            scalar_window: None,
            last_nav_direction: NavDirection::None,
            raw_prefetcher,
            prefetch_window,
            strip: FolderStrip::default(),
            strip_thumbs: ThumbCache::new(THUMB_CACHE_CAPACITY),
            thumbnail_prefetcher,
            thumbnail_validator: source_validation::SourceValidator::new(),
            deferred_thumbnail: None,
            deferred_load_events: std::collections::VecDeque::new(),
            cache_telemetry,
            window: None,
            gpu: None,
            #[cfg(debug_assertions)]
            recovery_probe: gpu_recovery_probe::Probe::from_env(),
            last_gpu_recovery: None,
            gpu_recovery_generation: None,
            raster_lod_worker: raster_lod_worker::LodWorker::default(),
            pending_raster_lod: None,
            model_upload_worker: model_upload_worker::ModelUploadWorker::default(),
            pending_model_upload: None,
            raster_lod_budget: managed_budget.as_ref().map_or_else(
                || rrrah_core::MemoryBudget::new(16 * 1024 * 1024),
                |root| root.child(16 * 1024 * 1024),
            ),
            gpu_budgets,
            gpu_backend,
            gpu_vendor,
            gpu_demosaic,
            gpu_raw_compute: false,
            editor: editor::Editor::new(
                managed_budget.as_ref().map_or_else(
                    || rrrah_core::MemoryBudget::new(1024 * 1024),
                    |b| b.child(1024 * 1024),
                ),
                edit_journal_root,
            ),
            failed_editor_sync: None,
            before: false,
            ready_generation: None,
            playback: Default::default(),
            command_focus_visible: false,
            split_comparison: false,
            histogram_worker: histogram_worker::HistogramWorker::default(),
            histogram: None,
            edit_panel: None,
            curve_drag: None,
            curve_selected: 0,
            accesskit: None,
            access_focus: accesskit::NodeId(10),
            event_proxy: None,
            upload_memory_budget: managed_budget,
            telemetry_window: None,
            telemetry: None,
            last_telemetry_recovery: None,
            telemetry_recovery_view: None,
            view: ViewParameters::default(),
            dragging: false,
            last_cursor: None,
            modifiers: ModifiersState::empty(),
            telemetry_dragging: false,
            telemetry_last_cursor: None,
            status: "loading image…".into(),
            pipeline: if has_initial_path {
                PipelineSnapshot::waiting(generation, raw_kind)
            } else {
                PipelineSnapshot::idle(generation)
            },
            pending_first_present: None,
        };
        app.initialize_folder_context();
        app
    }

    pub(crate) fn drain_load_events(&mut self) {
        // A worker wake can carry a viewport replacement without a loader event.
        if self
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.viewport_worker.has_completed() || gpu.storage_worker.has_completed())
        {
            self.update_view();
        }
        loop {
            let current = self.foreground_loader.current_generation();
            if self
                .pending_raster_lod
                .as_ref()
                .is_some_and(|(_, generation, _)| *generation != current)
            {
                self.pending_raster_lod = None;
                self.raster_lod_worker.cancel();
            }
            if self
                .pending_model_upload
                .as_ref()
                .is_some_and(|(_, g, _, _)| *g != current)
            {
                self.pending_model_upload = None;
                self.model_upload_worker.cancel();
            }
            let mut prepared_glb = None;
            let mut prepared_model = None;
            let mut prepared_model_renderer = None;
            let mut model_upload_started = None;
            let mut prepared_lod = None;
            let mut completed_event = None;
            if let Some(completed) = self.model_upload_worker.try_take_glb() {
                if self.pending_model_upload.as_ref().is_some_and(|(id, g, _, _)| {
                    *id == completed.id && *g == completed.generation && *g == current
                }) {
                    let (_, _, event, started) = self.pending_model_upload.take().unwrap();
                    match completed.result {
                        Ok(viewport) => {
                            prepared_glb = Some(viewport);
                            model_upload_started = Some(started);
                            completed_event = Some(event);
                        }
                        Err(error) => {
                            finish_foreground_flight(&self.foreground_loader.flight, current);
                            self.pending_image_index = None;
                            self.pending_first_present = None;
                            self.pipeline = PipelineSnapshot::idle(current);
                            if let Some(telemetry) = self.telemetry.as_mut() {
                                telemetry.set_pipeline(&self.pipeline);
                            }
                            self.set_status(format!("GLB GPU preparation failed: {error}"));
                            self.submit_raw_neighbours();
                            continue;
                        }
                    }
                }
            }
            if let Some(completed) = self.model_upload_worker.try_take() {
                if self.pending_model_upload.as_ref().is_some_and(|(id, g, _, _)| {
                    *id == completed.id && *g == completed.generation && *g == current
                }) {
                    let (_, _, event, started) = self.pending_model_upload.take().unwrap();
                    match completed.result {
                        Ok(prepared) => {
                            prepared_model = Some(prepared);
                            prepared_model_renderer = completed.renderer;
                            model_upload_started = Some(started);
                            completed_event = Some(event);
                        }
                        Err(error) => {
                            finish_foreground_flight(&self.foreground_loader.flight, current);
                            self.pending_image_index = None;
                            self.pending_first_present = None;
                            self.pipeline = PipelineSnapshot::idle(current);
                            if let Some(telemetry) = self.telemetry.as_mut() {
                                telemetry.set_pipeline(&self.pipeline);
                            }
                            self.set_status(format!("GPU model preparation failed: {error}"));
                            self.submit_raw_neighbours();
                            continue;
                        }
                    }
                }
            }
            if let Some(completed) = completed_event
                .is_none()
                .then(|| self.raster_lod_worker.try_take())
                .flatten()
            {
                if self.pending_raster_lod.as_ref().is_some_and(|(id, g, _)| {
                    *id == completed.id && *g == completed.generation && *g == current
                }) {
                    let (_, _, event) = self.pending_raster_lod.take().unwrap();
                    match completed.into_frame() {
                        Ok(lod) => {
                            prepared_lod = Some(lod);
                            completed_event = Some(event);
                        }
                        Err(error) => {
                            finish_foreground_flight(&self.foreground_loader.flight, current);
                            self.pending_image_index = None;
                            self.set_status(format!("HDR level preparation failed: {error}"));
                            self.submit_raw_neighbours();
                            continue;
                        }
                    }
                }
            }
            let event = match completed_event {
                Some(event) => event,
                None if self.gpu.is_some() && !self.deferred_load_events.is_empty() => {
                    self.deferred_load_events.pop_front().unwrap()
                }
                None => match self.receiver.try_recv() {
                    Ok(event) => event,
                    Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                },
            };
            if self.gpu.is_none() {
                let defer_ready = match &event {
                    LoadEvent::Ready { generation, .. }
                    | LoadEvent::RasterReady { generation, .. }
                    | LoadEvent::ModelReady { generation, .. } => Some(*generation),
                    LoadEvent::Progress { .. } | LoadEvent::Failed { .. } => None,
                };
                if let Some(generation) = defer_ready {
                    if generation == current {
                        self.deferred_load_events.push_back(event);
                    }
                    continue;
                }
            }
            if prepared_model.is_none() && prepared_glb.is_none() {
                if let LoadEvent::ModelReady { generation, mesh, .. } = &event {
                    if *generation != current {
                        continue;
                    }
                    if let Some(gpu) = self.gpu.as_mut() {
                        if gpu.config.format.is_srgb()
                            || (gpu.config.format == wgpu::TextureFormat::Rgba16Float
                                && gpu.config.color_space == wgpu::SurfaceColorSpace::ExtendedSrgbLinear)
                        {
                            let started = Instant::now();
                            let token =
                                GenerationToken::new(self.foreground_loader.generation.clone(), *generation);
                            let submitted = if let model_asset::ModelAsset::Glb(asset) = mesh {
                                let budget = self
                                    .gpu_budgets
                                    .shared()
                                    .unwrap_or_else(|| rrrah_core::MemoryBudget::new(1024 * 1024 * 1024));
                                let preparer = match gpu.glb_preparer.clone() {
                                    Some(p) => Ok(p),
                                    None => glb_view::GlbViewportPreparer::new(
                                        &gpu.device,
                                        &gpu.queue,
                                        budget,
                                        gpu.config.format,
                                    ),
                                };
                                match preparer {
                                    Ok(preparer) => {
                                        gpu.glb_preparer = Some(preparer.clone());
                                        let mut request = DecodeRequest::new("GLB GPU preparation");
                                        request.memory_budget = Some(self.raster_lod_budget.clone());
                                        request.cancellation = Some(token.clone());
                                        self.model_upload_worker.submit_glb(
                                            asset.clone(),
                                            preparer,
                                            request,
                                            *generation,
                                            token,
                                        )
                                    }
                                    Err(e) => Err(std::io::Error::other(e.to_string())),
                                }
                            } else {
                                let model_asset::ModelAsset::Geometry(mesh) = mesh else {
                                    unreachable!()
                                };
                                match gpu.model.as_ref() {
                                    Some(renderer) => self.model_upload_worker.submit(
                                        mesh.clone(),
                                        renderer.upload_preparer(),
                                        *generation,
                                        token,
                                    ),
                                    None => self.model_upload_worker.submit_new(
                                        mesh.clone(),
                                        gpu.device.clone(),
                                        gpu.config.format,
                                        self.gpu_budgets.shared(),
                                        *generation,
                                        token,
                                    ),
                                }
                            };
                            match submitted {
                                Ok(id) => {
                                    self.pending_model_upload = Some((id, *generation, event, started));
                                    self.set_status("preparing model on GPU".into());
                                }
                                Err(error) => {
                                    finish_foreground_flight(&self.foreground_loader.flight, current);
                                    self.pending_image_index = None;
                                    self.pending_first_present = None;
                                    self.pipeline = PipelineSnapshot::idle(current);
                                    if let Some(telemetry) = self.telemetry.as_mut() {
                                        telemetry.set_pipeline(&self.pipeline);
                                    }
                                    self.set_status(format!("model worker unavailable: {error}"));
                                    self.submit_raw_neighbours();
                                }
                            }
                            continue;
                        }
                    }
                }
            }
            // Plan with current device headroom here; all pixel filtering runs on the
            // replaceable background worker, retaining the original event/consumer lease.
            if prepared_lod.is_none() {
                if let LoadEvent::RasterReady {
                    generation, raster, ..
                } = &event
                {
                    if *generation != current {
                        continue;
                    }
                    if let Some(gpu) = self.gpu.as_ref() {
                        if let Some(renderer) = gpu.raster.as_ref() {
                            let view = ViewParameters {
                                viewport: [gpu.size.width as f32, gpu.size.height as f32],
                                ..self.view
                            };
                            let region = rrrah_gpu::RasterRenderer::visible_source_region(raster, view);
                            let region_fits = region.as_ref().is_ok_and(|r| {
                                r.is_none_or(|r| renderer.can_admit_texture_extent(&gpu.device, r[2], r[3]))
                            });
                            if !renderer.can_admit_texture_extent(
                                &gpu.device,
                                raster.width(),
                                raster.height(),
                            ) && !region_fits
                            {
                                let size = match raster_viewport::ResidentSource::plan_lod_size(
                                    raster,
                                    &self.raster_lod_budget,
                                    renderer,
                                    &gpu.device,
                                ) {
                                    Ok(size) => size,
                                    Err(error) => {
                                        finish_foreground_flight(&self.foreground_loader.flight, current);
                                        self.pending_image_index = None;
                                        self.set_status(format!("HDR level unavailable: {error}"));
                                        self.submit_raw_neighbours();
                                        continue;
                                    }
                                };
                                let token = GenerationToken::new(
                                    Arc::clone(&self.foreground_loader.generation),
                                    *generation,
                                );
                                match self.raster_lod_worker.submit(
                                    raster.clone(),
                                    size,
                                    self.raster_lod_budget.clone(),
                                    *generation,
                                    token,
                                ) {
                                    Ok(id) => {
                                        self.pending_raster_lod = Some((id, *generation, event));
                                        self.set_status("preparing HDR level".into());
                                        continue;
                                    }
                                    Err(error) => {
                                        finish_foreground_flight(&self.foreground_loader.flight, current);
                                        self.pending_image_index = None;
                                        self.set_status(format!("HDR worker unavailable: {error}"));
                                        self.submit_raw_neighbours();
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            match &event {
                LoadEvent::Progress { .. } => {}
                LoadEvent::Ready { generation, .. }
                | LoadEvent::RasterReady { generation, .. }
                | LoadEvent::ModelReady { generation, .. }
                | LoadEvent::Failed { generation, .. } => {
                    finish_foreground_flight(&self.foreground_loader.flight, *generation);
                    if *generation == self.foreground_loader.current_generation() {
                        self.pending_image_index = None;
                    }
                }
            }
            match event {
                LoadEvent::Progress {
                    generation,
                    raw_kind,
                    cache_route,
                    timings,
                } => {
                    if generation != self.foreground_loader.current_generation() {
                        continue;
                    }
                    self.pending_first_present = None;
                    self.pipeline =
                        PipelineSnapshot::from_frontend(generation, raw_kind, cache_route, timings);
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_pipeline(&self.pipeline);
                    }
                }
                LoadEvent::Ready {
                    generation,
                    mosaic,
                    lease,
                    raw_kind,
                    cache_route,
                    elapsed,
                    requested_at,
                    ready_published_at,
                    frontend,
                    decode,
                } => {
                    if generation != self.foreground_loader.current_generation() {
                        continue;
                    }
                    self.histogram = None;
                    self.histogram_worker.cancel();
                    let cache_hit = cache_route == CacheRoute::Hit;
                    log::debug!(
                        "RAW Ready generation={generation} GPU available={}",
                        self.gpu.is_some()
                    );
                    let ui_dispatch = ready_published_at.elapsed();
                    let mut pipeline = PipelineSnapshot::from_worker(
                        generation,
                        raw_kind,
                        cache_route,
                        frontend,
                        decode.as_ref(),
                        ui_dispatch,
                    );
                    let upload_token =
                        GenerationToken::new(Arc::clone(&self.foreground_loader.generation), generation);
                    let gpu_prepare_result: Option<Result<(GpuUploadTimings, Duration), String>> =
                        if let Some(gpu) = self.gpu.as_mut() {
                            let use_compute = self.gpu_raw_compute
                                && mosaic.metadata.width >= 2
                                && mosaic.metadata.height >= 2
                                && mosaic
                                    .metadata
                                    .cfa
                                    .as_ref()
                                    .is_some_and(|cfa| cfa.bayer_quad().is_ok());
                            let upload = if use_compute {
                                let histogram_token = upload_token.clone();
                                gpu.upload_bayer_compute(
                                    &mosaic,
                                    self.gpu_demosaic,
                                    || upload_token.is_cancelled(),
                                    Arc::new(move || histogram_token.is_cancelled()),
                                )
                                .map_err(|e| e.to_string())
                            } else {
                                let upload = gpu
                                    .prepare_raw_renderer(self.view)
                                    .map_err(|e| e.to_string())
                                    .and_then(|()| {
                                        gpu.renderer
                                            .as_mut()
                                            .expect("RAW renderer prepared")
                                            .upload_mosaic_with_cancel(
                                                &gpu.device,
                                                &gpu.queue,
                                                &mosaic,
                                                || upload_token.is_cancelled(),
                                            )
                                            .map_err(|e| e.to_string())
                                    });
                                upload
                            };
                            match upload {
                                Ok(upload_timings) => {
                                    gpu.upload_completions.track_submitted(&gpu.queue);
                                    // Transfer the consumer lease through actual GPU completion.
                                    // Rejected or stale events release theirs automatically.
                                    if let Some(lease) = lease {
                                        submit_upload_lease(&gpu.queue, &gpu.upload_completions, lease);
                                    }
                                    self.image_index = 0;
                                    self.ready_generation = Some(generation);
                                    self.failed_editor_sync = None;
                                    self.image_count = 1;
                                    gpu.raster_active = use_compute;
                                    gpu.raster_viewport = None;
                                    gpu.raster_region_error = None;
                                    gpu.model_active = false;
                                    gpu.glb = None;
                                    if let Some(model) = gpu.model.as_mut() {
                                        model.clear_model();
                                    }
                                    if use_compute {
                                        if let Some(renderer) = gpu.renderer.as_mut() {
                                            renderer.clear_image();
                                        }
                                    } else if let Some(raster) = gpu.raster.as_mut() {
                                        raster.clear_image();
                                    }
                                    self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
                                    let view_uniform_started = Instant::now();
                                    gpu.update_view(self.view);
                                    Some(Ok((upload_timings, view_uniform_started.elapsed())))
                                }
                                Err(error) => Some(Err(error.to_string())),
                            }
                        } else {
                            None
                        };

                    let gallery_prefix = self
                        .gallery_index
                        .map(|index| format!("RAW {}/{}; ", index + 1, self.gallery.len()))
                        .unwrap_or_default();
                    self.status = if cache_hit {
                        format!(
                            "{gallery_prefix}full RAW ready from mosaic cache in {:.2?}",
                            elapsed
                        )
                    } else if let Some(decode) = decode {
                        format!(
                            "{gallery_prefix}full RAW ready; native RAW decode {:.2?}, total {:.2?}",
                            decode.raw_decode, elapsed
                        )
                    } else {
                        format!("{gallery_prefix}full RAW ready in {:.2?}", elapsed)
                    };

                    match gpu_prepare_result {
                        Some(Ok((upload_timings, view_uniform_elapsed))) => {
                            if pipeline.complete_gpu(upload_timings, view_uniform_elapsed) {
                                self.pending_first_present = Some(PendingFirstPresent {
                                    generation,
                                    requested_at,
                                });
                            } else {
                                log::warn!("incomplete pipeline data for generation {generation}");
                                self.pending_first_present = None;
                                pipeline.mark_failed();
                            }
                        }
                        Some(Err(error)) => {
                            log::warn!("RAW GPU upload generation={generation} rejected: {error}");
                            self.status = format!("GPU upload rejected RAW: {error}");
                            self.pending_first_present = None;
                            pipeline.mark_failed();
                        }
                        None => {
                            log::warn!(
                                "RAW Ready generation={generation} received before GPU initialization"
                            );
                            self.pending_first_present = None;
                        }
                    }
                    self.pipeline = pipeline;
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_pipeline(&self.pipeline);
                    }
                    self.submit_raw_neighbours();
                }
                LoadEvent::ModelReady {
                    generation,
                    mesh,
                    lease,
                    elapsed,
                } => {
                    if generation != self.foreground_loader.current_generation() {
                        continue;
                    }
                    self.pending_first_present = None;
                    self.pipeline = PipelineSnapshot::idle(generation);
                    let upload_started = model_upload_started.unwrap_or_else(Instant::now);
                    let result = self.gpu.as_mut().map(|gpu| {
                        if let Some(mut viewport) = prepared_glb.take() {
                            viewport
                                .resize([gpu.size.width.max(1), gpu.size.height.max(1)])
                                .map_err(|e| e.to_string())?;
                            let next = if self.gpu_recovery_generation == Some(generation) {
                                self.view
                            } else {
                                ViewParameters {
                                    viewport: [gpu.size.width as f32, gpu.size.height as f32],
                                    ..ViewParameters::default()
                                }
                            };
                            viewport
                                .update_view(
                                    next.viewport[0] / next.viewport[1].max(1.),
                                    0.65 + next.pan[0] * 0.01,
                                    0.45 + next.pan[1] * 0.01,
                                    next.zoom,
                                )
                                .map_err(|e| e.to_string())?;
                            log::debug!(
                                "GLB viewport installed: draws={} source_image_uploads={}",
                                viewport.draw_count(),
                                viewport.texture_upload_count()
                            );
                            gpu.glb = Some(viewport);
                            gpu.model = None;
                        } else {
                            if let Some(renderer) = prepared_model_renderer.take() {
                                gpu.model = Some(renderer);
                            }
                            let renderer = gpu
                                .model
                                .as_mut()
                                .ok_or_else(|| "surface has no supported linear model target".to_string())?;
                            renderer
                                .resize(&gpu.device, [gpu.size.width.max(1), gpu.size.height.max(1)])
                                .map_err(|e| e.to_string())?;
                            renderer
                                .install_prepared_upload(
                                    prepared_model
                                        .take()
                                        .ok_or_else(|| "model preparation unavailable".to_string())?,
                                )
                                .map_err(|e| e.to_string())?;
                            gpu.glb = None;
                        }
                        if let Some(lease) = lease {
                            submit_upload_lease(&gpu.queue, &gpu.upload_completions, lease);
                        }
                        if let Some(renderer) = &mut gpu.renderer {
                            renderer.clear_image();
                        }
                        if let Some(raster) = gpu.raster.as_mut() {
                            raster.clear_image();
                        }
                        gpu.raster_active = false;
                        gpu.raster_viewport = None;
                        gpu.raster_region_error = None;
                        gpu.model_active = true;
                        if self.gpu_recovery_generation != Some(generation) {
                            self.view = ViewParameters {
                                viewport: [gpu.size.width as f32, gpu.size.height as f32],
                                ..ViewParameters::default()
                            };
                        }
                        gpu.update_view(self.view);
                        Ok::<(), String>(())
                    });
                    self.status = match result {
                        Some(Ok(())) => {
                            self.image_index = 0;
                            self.ready_generation = Some(generation);
                            self.failed_editor_sync = None;
                            self.image_count = 1;
                            self.scalar_window = None;
                            format!(
                                "{} {} triangles; decoded in {elapsed:.2?}; GPU preparation {:.2?}; drag to orbit",
                                mesh.format_name(),
                                mesh.triangle_count(),
                                upload_started.elapsed()
                            )
                        }
                        Some(Err(error)) => format!("GPU upload rejected model: {error}"),
                        None => "model ready; waiting for window".into(),
                    };
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_pipeline(&self.pipeline);
                    }
                    self.submit_raw_neighbours();
                }
                LoadEvent::RasterReady {
                    region_store,
                    generation,
                    image_index,
                    scalar_window,
                    raster,
                    lease,
                    assumed_srgb,
                    development,
                    elapsed,
                } => {
                    if generation != self.foreground_loader.current_generation() {
                        continue;
                    }
                    self.pending_first_present = None;
                    self.pipeline = PipelineSnapshot::idle(generation);
                    let upload_token =
                        GenerationToken::new(Arc::clone(&self.foreground_loader.generation), generation);
                    self.histogram = None;
                    if raster.color_space() == &rrrah_core::RasterColorSpace::LinearSrgb {
                        let token =
                            GenerationToken::new(Arc::clone(&self.foreground_loader.generation), generation);
                        if let Err(error) = self.histogram_worker.submit(raster.pixels().clone(), token) {
                            log::warn!("histogram unavailable: {error}");
                        }
                    }
                    let result = self.gpu.as_mut().map(|gpu| {
                        let renderer = gpu
                            .raster
                            .as_mut()
                            .ok_or_else(|| "surface has no sRGB target".to_string())?;
                        self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
                        let retained = raster_viewport::ResidentSource::install_with_prepared_lod(
                            renderer,
                            &gpu.device,
                            &gpu.queue,
                            &raster,
                            self.view,
                            development.as_ref().map(|options| &options.curve),
                            &self.raster_lod_budget,
                            prepared_lod.take(),
                            || upload_token.is_cancelled(),
                        )
                        .map_err(|e| e.to_string())?;
                        gpu.raster_viewport = retained;
                        gpu.storage_worker.cancel();
                        gpu.storage_pending = None;
                        if let (Some(store), Some(source)) = (region_store, gpu.raster_viewport.as_ref()) {
                            if let Some((pixels, index)) = source.persistence_source() {
                                let identity = source.identity();
                                gpu.viewport_generation
                                    .store(identity, std::sync::atomic::Ordering::Release);
                                let token = GenerationToken::new(gpu.viewport_generation.clone(), identity);
                                match gpu
                                    .storage_worker
                                    .submit_swap(pixels, store, index, identity, token)
                                {
                                    Ok(id) => gpu.storage_pending = Some((id, identity)),
                                    Err(error) => log::warn!("visible raster swap unavailable: {error}"),
                                }
                            }
                        }
                        gpu.raster_region_error = None;
                        gpu.upload_completions.track_submitted(&gpu.queue);
                        if let Some(lease) = lease {
                            submit_upload_lease(&gpu.queue, &gpu.upload_completions, lease);
                        }
                        if let Some(options) = development.as_ref() {
                            renderer.set_raw_development(&gpu.queue, &options.curve);
                        }
                        if let Some(renderer) = &mut gpu.renderer {
                            renderer.clear_image();
                        }
                        gpu.raster_active = true;
                        gpu.model_active = false;
                        gpu.glb = None;
                        if let Some(model) = gpu.model.as_mut() {
                            model.clear_model();
                        }
                        self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
                        gpu.update_view(self.view);
                        Ok::<(), String>(())
                    });
                    // A superseded upload must not overwrite the current request's status
                    // or start neighbour work from this stale ready event.
                    if upload_token.is_cancelled() {
                        continue;
                    }
                    self.status = match result {
                        Some(Ok(())) => {
                            log::info!(
                                "Raster ready: generation={generation} path={} index={image_index} dimensions={}x{} elapsed={elapsed:?}",
                                self.path.display(),
                                raster.width(),
                                raster.height()
                            );
                            self.image_index = image_index;
                            self.ready_generation = Some(generation);
                            self.failed_editor_sync = None;
                            self.scalar_window = scalar_window;
                            self.image_count = raster.image_count();
                            self.playback.ready(
                                generation,
                                image_index,
                                raster.image_count(),
                                raster.animation_timing(),
                            );
                            let paused = if self.playback.is_paused(generation) {
                                "; animation paused (P to resume)"
                            } else {
                                ""
                            };
                            let page = if raster.image_count() > 1 {
                                format!(" ({} of {})", image_index + 1, raster.image_count())
                            } else {
                                String::new()
                            };
                            format!(
                                "image {}x{}{page} ready in {elapsed:.2?}{}{}{paused}",
                                raster.width(),
                                raster.height(),
                                if assumed_srgb { "; assumed sRGB" } else { "" },
                                scalar_window
                                    .map(|w| format!("; window {}..{}", w.minimum(), w.maximum()))
                                    .unwrap_or_default()
                            )
                        }
                        Some(Err(error)) => {
                            log::warn!(
                                "Raster GPU upload rejected: generation={generation} path={} index={image_index} error={error}",
                                self.path.display()
                            );
                            format!("GPU upload rejected image: {error}")
                        }
                        None => "image ready; waiting for window".into(),
                    };
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_pipeline(&self.pipeline);
                    }
                    self.submit_raw_neighbours();
                }
                LoadEvent::Failed { generation, error } => {
                    if generation == self.foreground_loader.current_generation() {
                        log::warn!(
                            "Image load failed: generation={generation} path={} error={error}",
                            self.path.display()
                        );
                        self.status = format!("image load failed: {error}");
                        self.pending_first_present = None;
                        if self.pipeline.generation() != generation {
                            self.pipeline =
                                PipelineSnapshot::waiting(generation, RawKind::from_path(&self.path));
                        }
                        self.pipeline.mark_failed();
                        if let Some(telemetry) = self.telemetry.as_mut() {
                            telemetry.set_pipeline(&self.pipeline);
                        }
                        self.raw_prefetcher
                            .finish_foreground_and_submit(&[], 0, NavDirection::None);
                    }
                }
            }
            if self.gpu_recovery_generation.is_some() && self.gpu_recovery_generation == self.ready_generation
            {
                self.gpu_recovery_generation = None;
            }
            if let Some(window) = &self.window {
                window.set_title(&self.window_title());
                window.request_redraw();
            }
        }
    }

    pub(crate) fn window_title(&self) -> String {
        if matches!(self.workspace_mode, WorkspaceMode::Library) {
            return self
                .library
                .as_ref()
                .map_or("Rrrah — Library", rrrah_manager::LibrarySession::title)
                .to_owned();
        }
        let command = if self.command_focus_visible {
            accessibility::COMMANDS
                .get(self.access_focus.0.saturating_sub(accessibility::FIRST_COMMAND) as usize)
                .map_or_else(String::new, |label| format!("{label} (Enter) — "))
        } else {
            String::new()
        };
        format!("Rrrah — {command}{}", self.status)
    }

    pub(crate) fn open_from_library(&mut self, path: PathBuf, gallery: Vec<PathBuf>, gallery_index: usize) {
        self.workspace_mode = WorkspaceMode::Viewer {
            return_to_library: true,
        };
        self.pending_folder_scan = None;
        self.pending_folder_metadata = None;
        self.gallery = if gallery.is_empty() { vec![path] } else { gallery };
        let idx = gallery_index.min(self.gallery.len().saturating_sub(1));
        self.open_gallery_index(idx);
        if let Some(window) = &self.window {
            window.set_title(&self.window_title());
            window.request_redraw();
        }
    }

    pub(crate) fn enter_library_mode(&mut self) {
        if self.library.is_none() {
            let catalog_path = match catalog_cli::resolve_catalog_path(self.catalog_path.clone()) {
                Ok(path) => path,
                Err(error) => {
                    self.set_status(format!("library unavailable: {error:#}"));
                    return;
                }
            };
            let wakeup = match self.event_proxy.clone() {
                Some(proxy) => rrrah_manager::Wakeup::from_fn(move || {
                    let _ = proxy.send_event(WakeEvent::Library);
                }),
                None => rrrah_manager::Wakeup::none(),
            };
            let mut session = match rrrah_manager::LibrarySession::open(
                rrrah_manager::LibraryLaunchOptions {
                    catalog_path: catalog_path.clone(),
                    startup_folders: Vec::new(),
                    initial_filter: None,
                    host_viewer: true,
                },
                wakeup,
            ) {
                Ok(session) => session,
                Err(error) => {
                    self.set_status(format!("library unavailable: {error:#}"));
                    return;
                }
            };
            if let (Some(gpu), Some(window)) = (&self.gpu, &self.window) {
                session.attach_gpu(
                    &gpu.device,
                    &gpu.queue,
                    gpu.config.format,
                    (gpu.size.width, gpu.size.height),
                    window.scale_factor() as f32,
                );
            }
            self.catalog_path = Some(catalog_path);
            self.library = Some(session);
        }
        self.workspace_mode = WorkspaceMode::Library;
        if !self.path.as_os_str().is_empty()
            && let Some(library) = &mut self.library
        {
            library.select_path(&self.path);
        }
        if let Some(window) = &self.window {
            window.set_title(&self.window_title());
            window.request_redraw();
        }
    }
    pub(crate) fn accessibility_tree(&self) -> accesskit::TreeUpdate {
        let name = accessibility::document_label(
            &display_name(&self.path),
            self.gallery_index.map(|index| (index, self.gallery.len())),
            (self.image_index, self.image_count),
            self.view.exposure_stops,
            self.before,
        );
        let folder = self
            .strip
            .current
            .and_then(|i| self.strip.tiles.get(i))
            .map(|t| t.folder.display().to_string());
        let mut tree = accessibility::tree(&name, &self.status, folder.as_deref(), self.access_focus);
        for (id, node) in &mut tree.nodes {
            let active = match id.0 {
                17 => Some(self.before),
                21 => Some(self.edit_panel == Some(rrrah_gpu::EditPanel::Curve)),
                22 => Some(self.edit_panel == Some(rrrah_gpu::EditPanel::Histogram)),
                23 => Some(self.split_comparison),
                _ => None,
            };
            if let Some(active) = active {
                node.set_toggled(accesskit::Toggled::from(active));
            }
        }
        tree
    }
    pub(crate) fn update_accessibility(&mut self) {
        if self.accesskit.is_some() {
            let tree = self.accessibility_tree();
            self.accesskit.as_mut().unwrap().update_if_active(|| tree);
        }
    }
    pub(crate) fn access_command(&mut self, id: accesskit::NodeId) {
        match id.0 {
            10 => self.navigate_gallery(-1),
            11 => self.navigate_gallery(1),
            12 => self.set_exposure((self.editor.current().exposure_stops - 0.25).max(-10.)),
            13 => self.set_exposure((self.editor.current().exposure_stops + 0.25).min(10.)),
            14 => {
                self.undo_redo_edit(false);
            }
            15 => {
                self.undo_redo_edit(true);
            }
            16 => self.save_edits(),
            17 => {
                self.before = !self.before;
                self.update_view();
            }
            18 => self.resolve_edit_conflict(true),
            19 => self.resolve_edit_conflict(false),
            20 => self.restart_refused_recovery(),
            21 => self.toggle_curve_panel(),
            22 => self.toggle_histogram_panel(),
            23 => self.toggle_split_comparison(),
            24..=30 => {
                accessibility::view_command(&mut self.view.zoom, &mut self.view.pan, id.0);
                self.update_view();
            }
            31..=38 => self.keyboard_curve_command(id.0),
            39 => self.focus_timing_panel(),
            _ => {}
        }
    }
    pub(crate) fn focus_timing_panel(&mut self) {
        if let Some(window) = &self.telemetry_window {
            window.set_minimized(false);
            window.focus_window();
            window.request_redraw();
        } else {
            self.set_status("Timing panel is unavailable".into());
        }
    }
    pub(crate) fn keyboard_curve_command(&mut self, id: u64) {
        if !self.gpu.as_ref().is_some_and(|gpu| gpu.raster_active) || !self.edit_ready() {
            self.set_status("Curve editing requires a ready linear raster or developed RAW frame".into());
            return;
        }
        self.curve_drag = None;
        self.editor.end_curve_gesture();
        match curve_ui::keyboard_command(&self.editor.current(), self.curve_selected, id) {
            Ok((state, selected)) => {
                if let Err(error) = self.editor.apply_curve(state.points()) {
                    self.set_status(error.to_string());
                    return;
                }
                self.curve_selected = selected;
                self.edit_panel = Some(rrrah_gpu::EditPanel::Curve);
                let p = state.points()[selected];
                self.set_status(format!(
                    "Curve point {}/{}: x={:.6}, y={:.6}; Tab selects commands, Enter applies",
                    selected + 1,
                    state.points().len(),
                    p[0],
                    p[1]
                ));
                self.update_view();
            }
            Err(error) => self.set_status(error.to_string()),
        }
    }
    pub(crate) fn toggle_curve_panel(&mut self) {
        if self.gpu.as_ref().is_some_and(|g| g.raster_active) && self.edit_ready() {
            self.curve_drag = None;
            self.editor.end_curve_gesture();
            self.edit_panel = if self.edit_panel == Some(rrrah_gpu::EditPanel::Curve) {
                None
            } else {
                Some(rrrah_gpu::EditPanel::Curve)
            };
            self.set_status(
                "Tone curve: click to add, drag to adjust; Ctrl/Cmd+Z undoes a gesture; T closes.".into(),
            );
            self.update_view();
        } else {
            self.set_status("Tone curves require a linear raster or developed RAW frame.".into());
        }
    }
    pub(crate) fn toggle_histogram_panel(&mut self) {
        self.curve_drag = None;
        self.editor.end_curve_gesture();
        self.edit_panel = if self.edit_panel == Some(rrrah_gpu::EditPanel::Histogram) {
            None
        } else {
            Some(rrrah_gpu::EditPanel::Histogram)
        };
        self.set_status(self.histogram.as_ref().map_or_else(
            || "Source-linear histogram unavailable for this frame".into(),
            |h| {
                format!(
                    "Source-linear RGB/Y histogram: {} samples; negative {:?}; overflow {:?}; invalid {}",
                    h.sampled, h.negative, h.overflow, h.invalid
                )
            },
        ));
        self.update_view();
    }
    pub(crate) fn toggle_split_comparison(&mut self) {
        self.split_comparison = !self.split_comparison;
        self.update_view();
    }
    pub(crate) fn visible_edit_panel(&self) -> Option<rrrah_gpu::EditPanel> {
        if self.ready_generation != Some(self.foreground_loader.current_generation()) {
            return None;
        }
        if self.editor.has_conflict() {
            Some(rrrah_gpu::EditPanel::Conflict)
        } else {
            self.edit_panel
        }
    }
    pub(crate) fn poll_gpu_histogram(&mut self) {
        if let Some(gpu) = self.gpu.as_mut() {
            if let Some(result) = gpu.gpu_histogram.as_mut().and_then(|h| h.poll(&gpu.queue)) {
                match result {
                    Ok(histogram) => {
                        self.histogram = Some(histogram);
                        gpu.window.request_redraw();
                    }
                    Err(error) => log::warn!("GPU histogram unavailable: {error}"),
                }
            }
        }
    }
    pub(crate) fn prepare_edit_panel(&mut self) {
        let panel = self.visible_edit_panel();
        let current_version = self.editor.is_current_version(
            &self.path,
            self.image_index,
            self.foreground_loader.current_generation(),
        ) && self.ready_generation == Some(self.foreground_loader.current_generation());
        let state = if current_version {
            self.editor.current()
        } else {
            rrrah_core::edit::EditState::default()
        };
        let original = if current_version {
            self.editor.original()
        } else {
            rrrah_core::edit::EditState::default()
        };
        if let Some(gpu) = self.gpu.as_mut() {
            if gpu.raster_active && self.ready_generation == Some(self.foreground_loader.current_generation())
            {
                if let Some(raster) = gpu.raster.as_mut() {
                    if let Err(error) = raster.set_edit_curves(
                        &gpu.queue,
                        &(if self.before { original } else { state }),
                        &original,
                    ) {
                        log::warn!("display curve unavailable: {error}");
                    }
                }
            }
            if let Some(panel) = panel {
                let key = (
                    panel,
                    state,
                    self.histogram.clone(),
                    [gpu.size.width, gpu.size.height],
                );
                if gpu.edit_panel_cache.as_ref() != Some(&key) {
                    let renderer = gpu.edit_panel_renderer.get_or_insert_with(|| {
                        HudRenderer::new(
                            &gpu.device,
                            gpu.config.format,
                            [gpu.size.width as f32, gpu.size.height as f32],
                        )
                    });
                    renderer.resize(&gpu.queue, [gpu.size.width as f32, gpu.size.height as f32]);
                    renderer.update_edit_panel(
                        &gpu.device,
                        &gpu.queue,
                        panel,
                        &state,
                        self.histogram.as_ref(),
                    );
                    gpu.edit_panel_cache = Some(key);
                }
            } else {
                gpu.edit_panel_cache = None;
            }
        }
    }
    pub(crate) fn drag_curve(&mut self, position: PhysicalPosition<f64>) {
        let Some(index) = self.curve_drag else {
            return;
        };
        if !self.edit_ready() {
            self.curve_drag = None;
            self.editor.end_curve_gesture();
            return;
        }
        let [x, y, w, h] = rrrah_gpu::EDIT_GRAPH;
        let point = [
            ((position.x - f64::from(x)) / f64::from(w)).clamp(0., 1.),
            (1. - (position.y - f64::from(y)) / f64::from(h)).clamp(0., 1.),
        ];
        match curve_ui::move_point(&self.editor.current(), index, point)
            .and_then(|s| self.editor.apply_curve(s.points()))
        {
            Ok(()) => self.update_view(),
            Err(error) => self.set_status(format!("curve unchanged: {error}")),
        }
    }
    pub(crate) fn needs_editor_sync(&self) -> bool {
        if self.path.as_os_str().is_empty() {
            return false;
        }
        let generation = self.foreground_loader.current_generation();
        if self.ready_generation != Some(generation) {
            return false;
        }
        if self
            .editor
            .is_current_version(&self.path, self.image_index, generation)
        {
            return false;
        }
        self.failed_editor_sync.as_ref() != Some(&(self.path.clone(), self.image_index, generation))
    }

    pub(crate) fn sync_editor(&mut self) {
        if self.ready_generation != Some(self.foreground_loader.current_generation()) {
            return;
        }
        if self.path.as_os_str().is_empty() {
            return;
        }
        let generation = self.foreground_loader.current_generation();
        let admitted = self
            .foreground_loader
            .edit_admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|source| source.generation == generation && source.path == self.path)
            .map(|source| source.version.clone())
            .unwrap_or_else(|| {
                Err("source identity was not admitted for this frame; reload before editing".into())
            });
        match self
            .editor
            .activate_admitted(self.path.clone(), self.image_index, generation, admitted)
        {
            Ok(true) => {
                self.failed_editor_sync = None;
                self.curve_drag = None;
                self.editor.end_curve_gesture();
                self.before = false;
            }
            Ok(false) => {
                self.failed_editor_sync = None;
            }
            Err(error) => {
                self.failed_editor_sync = Some((self.path.clone(), self.image_index, generation));
                self.status = format!("edit session unavailable: {error:#}");
            }
        }
    }
    pub(crate) fn resolve_edit_conflict(&mut self, use_recovery: bool) {
        if self.ready_generation != Some(self.foreground_loader.current_generation()) {
            self.set_status("wait for the requested image before resolving edits".into());
            return;
        }
        self.sync_editor();
        match self.editor.resolve_conflict(use_recovery) {
            Ok(true) => self.set_status(if use_recovery {
                "using local edits; Ctrl/Cmd+S saves them to XMP".into()
            } else {
                "using saved edits; updating recovery snapshot".into()
            }),
            Ok(false) => self.set_status("no recovery/XMP conflict to resolve".into()),
            Err(error) => self.set_status(format!("edit conflict retained: {error:#}")),
        }
        self.update_view();
    }
    pub(crate) fn restart_refused_recovery(&mut self) {
        if self.ready_generation != Some(self.foreground_loader.current_generation()) {
            self.set_status("wait for the requested image before restarting edits".into());
            return;
        }
        self.sync_editor();
        match self.editor.request_restart_recovery() {
            Ok(true) => self.set_status("retaining refused recovery before starting clean edits…".into()),
            Ok(false) => self.set_status("no refused recovery ready to restart".into()),
            Err(error) => self.set_status(format!("recovery retained; restart refused: {error:#}")),
        }
        self.update_view();
    }
    pub(crate) fn edit_ready(&mut self) -> bool {
        if self.ready_generation != Some(self.foreground_loader.current_generation()) {
            self.set_status("wait for the requested image to finish loading before editing".into());
            return false;
        }
        self.sync_editor();
        if !self.editor.is_ready() {
            self.set_status(self.editor.blocked_message().into());
            return false;
        }
        true
    }
    pub(crate) fn undo_redo_edit(&mut self, redo: bool) {
        self.curve_drag = None;
        self.editor.end_curve_gesture();
        if self.edit_ready() {
            self.editor.undo_redo(redo);
            self.update_view();
        }
    }
    pub(crate) fn save_edits(&mut self) {
        if !self.edit_ready() {
            return;
        }
        if self.editor.request_save() {
            self.set_status("saving XMP edits…".into());
        } else {
            self.set_status("edits cannot be saved: resolve source/recovery errors first".into());
        }
    }
    pub(crate) fn set_exposure(&mut self, exposure: f32) {
        if !self.edit_ready() {
            return;
        }
        self.sync_editor();
        if let Err(error) = self.editor.apply_exposure(exposure) {
            self.set_status(format!("edit refused: {error:#}"));
        }
        self.update_view();
    }
    pub(crate) fn poll_editor_without_view(&mut self) {
        let (changed, message) = self.editor.poll();
        if changed {
            self.failed_editor_sync = None;
        }
        if let Some(message) = message {
            self.status = message;
        }
    }
    pub(crate) fn poll_editor(&mut self) {
        let (changed, message) = self.editor.poll();
        if changed {
            self.failed_editor_sync = None;
        }
        if let Some(message) = message {
            self.set_status(message);
        }
        if changed {
            self.update_view();
        }
    }
    pub(crate) fn update_view(&mut self) {
        self.poll_editor_without_view();
        self.sync_editor();
        self.view.exposure_stops = if self.before {
            self.editor.original().exposure_stops
        } else {
            self.editor.current().exposure_stops
        };
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.update_view(self.view);
            let split = if self.split_comparison && !self.before {
                0.5
            } else {
                0.
            };
            gpu.update_comparison(split, self.editor.original().exposure_stops);
            if let Some(error) = gpu.raster_region_error.take() {
                self.status = error;
            } else if self.status.starts_with("Image region unavailable:") {
                self.status = "image region ready".into();
            }
        }
        self.update_accessibility();
        // Uniform writes alone do not wake the event-driven renderer. Exposure,
        // zoom, pan and reset must present their new state without another event.
        if let Some(window) = &self.window {
            window.set_title(&self.window_title());
            window.request_redraw();
        }
    }

    /// Establish the folder context for a CLI-opened file: sibling files for
    /// arrow-key navigation plus the filmstrip tile list.
    pub(crate) fn initialize_folder_context(&mut self) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        let Some(folder) = self.path.parent().map(Path::to_path_buf) else {
            return;
        };
        self.request_folder_scan(folder, false);
    }

    pub(crate) fn request_folder_scan(&mut self, folder: PathBuf, open_first: bool) {
        let generation = self
            .folder_scanner
            .submit_with_sources(folder, self.strip_thumbs.source_snapshot());
        self.pending_folder_scan = Some((generation, open_first));
        self.pending_folder_metadata = Some(generation);
    }

    pub(crate) fn replace_folder_paths(
        &mut self,
        folder: &std::path::Path,
        paths: Vec<PathBuf>,
        open_first: bool,
    ) -> bool {
        let has_paths = !paths.is_empty();
        if !has_paths && open_first {
            self.set_status(format!("no supported images in {}", folder.display()));
        }
        self.gallery_index = paths.iter().position(|candidate| candidate == &self.path);
        self.gallery = paths;
        has_paths
    }
    pub(crate) fn apply_early_folder_paths(&mut self, ready: gallery::FolderPathsReady) {
        let Some((generation, open_first)) = self.pending_folder_scan else {
            return;
        };
        if ready.generation != generation || self.pending_folder_metadata != Some(generation) {
            return;
        }
        self.pending_folder_scan = None;
        let has_paths = self.replace_folder_paths(&ready.folder, ready.paths, open_first);
        // Do not present old-folder or unvalidated cached cover thumbnails.
        self.strip
            .set_folder(Vec::new(), &ready.folder, self.view.viewport[0]);
        self.submit_thumb_jobs();
        if open_first && has_paths {
            self.last_nav_direction = NavDirection::None;
            self.open_gallery_index(0);
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
    pub(crate) fn drain_folder_scan(&mut self) {
        // A pending drop preserves both phases until its intent is resolved.
        if self.pending_drop.is_some() {
            return;
        }
        let ready = match self.folder_scanner.try_recv() {
            Ok(Some(ready)) => ready,
            Ok(None) => {
                if let Ok(Some(paths)) = self.folder_scanner.try_recv_paths() {
                    self.apply_early_folder_paths(paths);
                }
                return;
            }
            Err(error) => {
                // Valid paths remain usable even if the metadata worker exits.
                if let Ok(Some(paths)) = self.folder_scanner.try_recv_paths() {
                    self.apply_early_folder_paths(paths);
                }
                let path_pending = self.pending_folder_scan.take().is_some();
                let metadata_pending = self.pending_folder_metadata.take().is_some();
                if path_pending || metadata_pending {
                    self.set_status(format!("folder scan failed: {error}"));
                }
                return;
            }
        };
        if self.pending_folder_metadata != Some(ready.generation) {
            return;
        }
        let open_first = self
            .pending_folder_scan
            .filter(|(generation, _)| *generation == ready.generation)
            .is_some_and(|(_, open)| open);
        self.pending_folder_scan = None;
        self.pending_folder_metadata = None;
        let has_paths = if ready.paths_already_taken {
            false
        } else {
            self.replace_folder_paths(&ready.folder, ready.paths, open_first)
        };
        for id in self.strip_thumbs.invalidate_sources(ready.stale_thumbnails) {
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.filmstrip.remove_tile(id);
            }
        }
        self.strip
            .set_folder(ready.tiles, &ready.folder, self.view.viewport[0]);
        self.submit_thumb_jobs();
        if !ready.paths_already_taken && open_first && has_paths {
            self.last_nav_direction = NavDirection::None;
            self.open_gallery_index(0);
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    pub(crate) fn submit_thumb_jobs(&mut self) {
        self.deferred_thumbnail = None;
        let jobs = self
            .strip
            .tiles
            .iter()
            .enumerate()
            .filter(|(_, tile)| !self.strip_thumbs.contains(&tile.folder))
            .map(|(index, tile)| gallery::ThumbnailJob {
                index,
                source: tile.cover.clone(),
                edge: gallery::THUMB_EDGE,
            });
        self.thumbnail_prefetcher.submit(jobs);
    }

    /// Open a different folder (filmstrip click or dropped directory): scan
    /// it, retarget the strip and load its first image.
    pub(crate) fn open_folder(&mut self, folder: PathBuf) {
        self.cancel_drop();
        self.foreground_loader.cancel_pending();
        self.raw_prefetcher.begin_foreground();
        self.request_folder_scan(folder, true);
    }

    /// Drain finished cover thumbnails, upload them to the strip and free
    /// LRU-evicted textures.
    pub(crate) fn drain_thumbnails(&mut self) {
        if self.gpu.is_none() {
            return;
        }
        loop {
            let now = Instant::now();
            let (ready, expires_at) = if let Some(mut deferred) = self.deferred_thumbnail.take() {
                if deferred.expired(now) {
                    continue;
                }
                if !deferred.due(now) {
                    self.deferred_thumbnail = Some(deferred);
                    break;
                }
                let matches = deferred.matches_tile(&self.strip.tiles);
                if !matches {
                    continue;
                }
                match deferred.poll_source(&self.thumbnail_validator) {
                    Some(true) => {}
                    Some(false) => continue,
                    None => {
                        deferred.retry_at = now + Duration::from_millis(25);
                        self.deferred_thumbnail = Some(deferred);
                        break;
                    }
                }
                (deferred.ready, deferred.expires_at)
            } else {
                let Some(ready) = self.thumbnail_prefetcher.try_recv() else {
                    break;
                };
                (ready, now + Duration::from_secs(2))
            };
            let Some(folder) = self.strip.tiles.get(ready.index).map(|tile| tile.folder.clone()) else {
                continue;
            };
            let Some(gpu) = self.gpu.as_mut() else {
                break;
            };
            let id =
                match gpu.filmstrip.try_upload_tile(
                    &gpu.device,
                    &gpu.queue,
                    ready.width,
                    ready.height,
                    &ready.pixels,
                ) {
                    Ok(id) => {
                        gpu.upload_completions.track_submitted(&gpu.queue);
                        id
                    }
                    Err(rrrah_gpu::FilmstripUploadError::TextureMemory(
                        rrrah_core::BufferError::Capacity { requested, limit, .. },
                    )) if requested <= limit => {
                        if let Some(victim) = self.strip_thumbs.evict_oldest() {
                            gpu.filmstrip.remove_tile(victim);
                            self.strip.dirty = true;
                        }
                        self.deferred_thumbnail = Some(DeferredThumbnail {
                            validation: None,
                            cover: self.strip.tiles[ready.index].cover.clone(),
                            ready,
                            folder,
                            retry_at: now + Duration::from_millis(25),
                            expires_at,
                        });
                        break;
                    }
                    Err(rrrah_gpu::FilmstripUploadError::Memory(rrrah_core::BufferError::Capacity {
                        requested,
                        limit,
                        ..
                    })) if requested <= limit => {
                        self.deferred_thumbnail = Some(DeferredThumbnail {
                            validation: None,
                            cover: self.strip.tiles[ready.index].cover.clone(),
                            ready,
                            folder,
                            retry_at: now + Duration::from_millis(25),
                            expires_at,
                        });
                        break;
                    }
                    Err(error) => {
                        log::debug!("thumbnail upload skipped: {error}");
                        continue;
                    }
                };
            let source = self.strip.tiles[ready.index].cover.clone();
            if let Some(evicted) =
                self.strip_thumbs
                    .insert_decoded_source(folder, source, ready.source_stamp, id)
            {
                gpu.filmstrip.remove_tile(evicted);
            }
            self.strip.dirty = true;
        }
        if self.strip.dirty
            && let Some(window) = &self.window
        {
            window.request_redraw();
        }
    }

    pub(crate) fn open_dropped_path(&mut self, path: PathBuf) {
        self.last_nav_direction = NavDirection::None;
        // Earlier scan results remain queued until this intent is resolved.
        self.pending_drop = Some(self.drop_inspector.submit(path.clone()));
        self.set_status(format!("checking dropped path: {}", display_name(&path)));
    }

    pub(crate) fn cancel_drop(&mut self) {
        self.drop_inspector.cancel();
        self.pending_drop = None;
    }

    pub(crate) fn drain_dropped_paths(&mut self) {
        let ready = match self.drop_inspector.try_recv() {
            Ok(Some(ready)) => ready,
            Ok(None) => return,
            Err(error) => {
                if self.pending_drop.take().is_some() {
                    self.set_status(format!("drop inspection failed: {error}"));
                }
                return;
            }
        };
        if self.pending_drop != Some(ready.generation) {
            return;
        }
        self.pending_drop = None;
        match ready.kind {
            Ok(drop_inspection::DropKind::Folder) => self.open_folder(ready.path),
            Ok(drop_inspection::DropKind::File) => {
                let path = ready.path;
                self.gallery = vec![path.clone()];
                if let Some(parent) = path.parent().map(Path::to_path_buf) {
                    self.request_folder_scan(parent, false);
                }
                self.open_gallery_index(0);
            }
            Err(error) => self.set_status(format!("drop rejected: {error}")),
        }
    }

    pub(crate) fn open_gallery_index(&mut self, index: usize) {
        let Some(path) = self.gallery.get(index).cloned() else {
            return;
        };
        self.cancel_drop();
        self.playback.reset();
        self.gallery_index = Some(index);
        self.image_index = 0;
        self.pending_image_index = None;
        self.image_count = 1;
        self.scalar_window = None;
        self.raw_prefetcher.begin_foreground();
        self.path.clone_from(&path);
        self.histogram_worker.cancel();
        if let Some(histogram) = self.gpu.as_mut().and_then(|g| g.gpu_histogram.as_mut()) {
            histogram.cancel_pending();
        }
        self.histogram = None;
        if let Some(gpu) = self.gpu.as_ref() {
            self.view = ViewParameters {
                viewport: [gpu.size.width as f32, gpu.size.height as f32],
                ..ViewParameters::default()
            };
        }
        let neighbours = self.pending_folder_scan.is_none().then(|| {
            gallery::neighbour_prefetch_paths(
                &self.gallery,
                index,
                self.last_nav_direction,
                self.prefetch_window,
            )
        });
        let generation =
            match self
                .foreground_loader
                .submit_request_with_prefetch(path.clone(), 0, None, true, neighbours)
            {
                Ok(generation) => generation,
                Err(error) => {
                    self.submit_raw_neighbours();
                    self.set_status(format!("image loader failed: {error}"));
                    return;
                }
            };
        self.pending_first_present = None;
        self.pipeline = PipelineSnapshot::waiting(generation, RawKind::from_path(&path));
        if let Some(telemetry) = self.telemetry.as_mut() {
            telemetry.set_pipeline(&self.pipeline);
        }
        let position = format!("{}/{}", index + 1, self.gallery.len());
        self.set_status(format!("decoding image {position}: {}", display_name(&path)));
    }

    pub(crate) fn image_navigation_index(&self) -> usize {
        self.pending_image_index
            .filter(|(generation, _)| *generation == self.foreground_loader.current_generation())
            .map_or(self.image_index, |(_, index)| index)
    }

    pub(crate) fn advance_animation(&mut self) {
        let current = self.foreground_loader.current_generation();
        if self.ready_generation != Some(current) {
            return;
        }
        let Some(next) = self.playback.take_next(current, Instant::now()) else {
            return;
        };
        let wrap = self.playback.repeat_after_current_cycle(current).unwrap_or(false);
        self.raw_prefetcher.begin_foreground();
        match self
            .foreground_loader
            .submit_animation_frame(self.path.clone(), next, self.scalar_window, wrap)
        {
            Ok(generation) => {
                self.playback.submitted(generation);
                self.pending_image_index = Some((generation, next));
                self.pending_first_present = None;
                self.pipeline = PipelineSnapshot::waiting(generation, RawKind::from_path(&self.path));
            }
            Err(error) => {
                self.playback.reset();
                self.submit_raw_neighbours();
                self.set_status(format!("animation loader failed: {error}"));
            }
        }
    }

    pub(crate) fn navigate_image(&mut self, direction: isize) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        let next = next_image_index(self.image_navigation_index(), self.image_count, direction);
        let Some(next) = next else {
            return;
        };
        self.playback.seek();
        self.cancel_drop();
        self.raw_prefetcher.begin_foreground();
        match self
            .foreground_loader
            .submit_image_with_window(self.path.clone(), next, self.scalar_window)
        {
            Ok(generation) => {
                self.playback.submitted(generation);
                self.pending_image_index = Some((generation, next));
                self.pending_first_present = None;
                self.pipeline = PipelineSnapshot::waiting(generation, RawKind::from_path(&self.path));
                self.set_status(format!(
                    "decoding image {}: {}",
                    next + 1,
                    display_name(&self.path)
                ));
            }
            Err(error) => {
                self.playback.reset();
                self.submit_raw_neighbours();
                self.set_status(format!("image loader failed: {error}"));
            }
        }
    }

    pub(crate) fn adjust_scientific_window(&mut self, shift: f64, width_factor: f64) {
        let Some(current) = self.scalar_window else {
            return;
        };
        let Some(window) = adjusted_scalar_window(current, shift, width_factor) else {
            self.set_status("window adjustment exceeds finite sample bounds".into());
            return;
        };
        self.cancel_drop();
        self.raw_prefetcher.begin_foreground();
        let index = self.image_navigation_index();
        match self
            .foreground_loader
            .submit_image_with_window(self.path.clone(), index, Some(window))
        {
            Ok(generation) => {
                self.pending_image_index = Some((generation, index));
                self.pending_first_present = None;
                self.pipeline = PipelineSnapshot::waiting(generation, RawKind::from_path(&self.path));
                self.set_status(format!(
                    "applying window {}..{}",
                    window.minimum(),
                    window.maximum()
                ));
            }
            Err(error) => {
                self.submit_raw_neighbours();
                self.set_status(format!("image loader failed: {error}"));
            }
        }
    }

    pub(crate) fn navigate_gallery(&mut self, direction: isize) {
        let Some(current) = self.gallery_index else {
            return;
        };
        let next = match direction {
            -1 => current.checked_sub(1),
            1 => current.checked_add(1),
            _ => None,
        };
        if let Some(next) = next.filter(|next| *next < self.gallery.len()) {
            self.last_nav_direction = match direction {
                -1 => NavDirection::Backward,
                1 => NavDirection::Forward,
                _ => NavDirection::None,
            };
            self.open_gallery_index(next);
        }
    }

    pub(crate) fn recover_lost_gpu(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(reason) = self.gpu.as_ref().and_then(GpuState::poll_loss) {
            self.restore_gpu(event_loop, &reason, true);
        }
        if let Some(reason) = self.telemetry.as_ref().and_then(TelemetryState::poll_loss) {
            self.restore_telemetry_gpu(event_loop, &reason, true);
        }
    }

    pub(crate) fn restore_telemetry_gpu(
        &mut self,
        event_loop: &ActiveEventLoop,
        reason: &str,
        automatic: bool,
    ) {
        log::error!("telemetry GPU device lost: {reason}");
        let Some(window) = self.telemetry_window.clone() else {
            return;
        };
        if let Some(old) = self.telemetry.take() {
            self.telemetry_recovery_view = Some(old.hud.cards_view());
            drop(old);
        }
        if automatic
            && self
                .last_telemetry_recovery
                .is_some_and(|last| last.elapsed() < Duration::from_secs(30))
        {
            window.set_title("Rrrah — display unavailable; refocus to retry");
            return;
        }
        self.last_telemetry_recovery = Some(Instant::now());
        match pollster::block_on(TelemetryState::new(
            event_loop.owned_display_handle(),
            window.clone(),
            self.gpu_backend,
            self.gpu_vendor,
        )) {
            Ok(mut telemetry) => {
                telemetry.set_pipeline(&self.pipeline);
                telemetry.set_cache_snapshot(self.cache_telemetry.snapshot());
                telemetry.set_resource_snapshot(self.resource_telemetry_snapshot());
                if let Some(view) = self.telemetry_recovery_view.take() {
                    telemetry.hud.restore_cards_view(view);
                    telemetry.rebuild_hud();
                }
                self.telemetry = Some(telemetry);
                window.set_title("Rrrah — processing pipeline");
                window.request_redraw();
            }
            Err(error) => {
                log::error!("telemetry GPU recreation failed: {error:#}");
                window.set_title("Rrrah — display unavailable; refocus to retry");
            }
        }
    }

    pub(crate) fn restore_gpu(&mut self, event_loop: &ActiveEventLoop, reason: &str, automatic: bool) {
        log::error!("viewer GPU device lost: {reason}");
        let Some(window) = self.window.clone() else {
            return;
        };
        let image_index = self.image_navigation_index();
        self.foreground_loader.cancel_pending();
        self.gpu_recovery_generation = None;
        self.pending_first_present = None;
        self.ready_generation = None;
        self.pending_model_upload = None;
        self.model_upload_worker.cancel();
        self.pending_raster_lod = None;
        self.raster_lod_worker.cancel();
        self.raw_prefetcher.begin_foreground();
        // Release device-owned textures and upload leases before admitting new ones.
        if let Some(library) = &mut self.library {
            library.detach_gpu();
        }
        drop(self.gpu.take());
        if automatic
            && self
                .last_gpu_recovery
                .is_some_and(|last| last.elapsed() < Duration::from_secs(30))
        {
            self.submit_raw_neighbours();
            self.set_status("display unavailable — refocus window to retry".into());
            return;
        }
        self.last_gpu_recovery = Some(Instant::now());
        self.set_status("restoring display".into());
        let mut gpu = match pollster::block_on(GpuState::new(
            event_loop.owned_display_handle(),
            window.clone(),
            self.gpu_budgets.shared(),
            self.upload_memory_budget.clone(),
            self.gpu_backend,
            self.gpu_vendor,
        )) {
            Ok(gpu) => gpu,
            Err(error) => {
                log::error!("viewer GPU recreation failed: {error:#}");
                self.submit_raw_neighbours();
                self.set_status("display unavailable — refocus window to retry".into());
                return;
            }
        };
        gpu.raw_demosaic = Some(self.gpu_demosaic);
        gpu.viewport_worker = self.raster_lod_worker.with_same_waker();
        gpu.storage_worker = self.raster_lod_worker.with_same_waker();
        self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
        gpu.update_view(self.view);
        gpu.update_comparison(
            if self.split_comparison && !self.before {
                0.5
            } else {
                0.0
            },
            self.editor.original().exposure_stops,
        );
        if let Some(library) = &mut self.library {
            library.attach_gpu(
                &gpu.device,
                &gpu.queue,
                gpu.config.format,
                (gpu.size.width, gpu.size.height),
                window.scale_factor() as f32,
            );
        }
        self.gpu = Some(gpu);
        self.strip_thumbs.clear();
        self.deferred_thumbnail = None;
        self.strip.dirty = true;
        self.submit_thumb_jobs();
        if !self.path.as_os_str().is_empty() {
            let neighbours = self.gallery_index.map(|index| {
                gallery::neighbour_prefetch_paths(
                    &self.gallery,
                    index,
                    self.last_nav_direction,
                    self.prefetch_window,
                )
            });
            match self.foreground_loader.submit_request_with_prefetch(
                self.path.clone(),
                image_index,
                self.scalar_window,
                true,
                neighbours,
            ) {
                Ok(generation) => {
                    self.pending_image_index = Some((generation, image_index));
                    self.gpu_recovery_generation = Some(generation);
                    self.pipeline = PipelineSnapshot::waiting(generation, RawKind::from_path(&self.path));
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_pipeline(&self.pipeline);
                    }
                }
                Err(error) => {
                    self.submit_raw_neighbours();
                    self.set_status(format!("image reload failed: {error}"));
                }
            }
        } else {
            self.submit_raw_neighbours();
        }
        window.request_redraw();
    }

    pub(crate) fn resource_telemetry_snapshot(&self) -> crate::resource_telemetry::ResourceTelemetrySnapshot {
        crate::resource_telemetry::ResourceTelemetrySnapshot::sample(
            self.gpu
                .as_ref()
                .map(|gpu| (&gpu.device, gpu.adapter_name.as_str(), gpu.adapter_backend)),
            self.upload_memory_budget.as_ref(),
            self.gpu_budgets.shared().as_ref(),
        )
    }

    pub(crate) fn set_status(&mut self, status: String) {
        self.status = status;
        self.update_accessibility();
        if let Some(window) = &self.window {
            window.set_title(&self.window_title());
            window.request_redraw();
        }
    }
}

pub(crate) fn is_supported_image(path: &Path) -> bool {
    rrrah_decode::is_supported_image_path(path) || app_model_path(path)
}

pub(crate) fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

impl ApplicationHandler<WakeEvent> for App {
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.editor.shutdown();
        self.histogram_worker.cancel();
        self.raster_lod_worker.cancel();
        self.pending_raster_lod = None;
        self.pending_model_upload = None;
        self.model_upload_worker.cancel();
        // macOS terminate may exit without Rust stack unwinding. Release transient
        // storage owners here while the application still receives exit callbacks.
        if let Some(library) = &mut self.library {
            library.on_exit();
            library.detach_gpu();
        }
        self.gpu = None;
        self.foreground_loader.shutdown();
        while self.receiver.try_recv().is_ok() {}
        log::info!("Viewer transient storage shutdown complete");
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = if matches!(self.workspace_mode, WorkspaceMode::Library) {
            Window::default_attributes()
                .with_title(self.window_title())
                .with_inner_size(LogicalSize::new(1600.0, 1000.0))
                .with_min_inner_size(LogicalSize::new(900.0, 600.0))
                .with_visible(false)
        } else {
            Window::default_attributes()
                .with_title("Rrrah — loading…")
                .with_visible(false)
        };
        let window = match event_loop.create_window(attrs) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::error!("failed to create viewer window: {error}");
                self.status = format!("window creation failed: {error}");
                event_loop.exit();
                return;
            }
        };
        if let Some(proxy) = self.event_proxy.clone() {
            self.accesskit = Some(accesskit_winit::Adapter::with_event_loop_proxy(
                event_loop, &window, proxy,
            ));
        }
        window.set_visible(true);
        let gpu = match pollster::block_on(GpuState::new(
            event_loop.owned_display_handle(),
            window.clone(),
            self.gpu_budgets.shared(),
            self.upload_memory_budget.clone(),
            self.gpu_backend,
            self.gpu_vendor,
        )) {
            Ok(gpu) => gpu,
            Err(error) => {
                log::error!("GPU initialization failed: {error:#}");
                window.set_title(&format!("Rrrah — GPU unavailable: {error:#}"));
                self.window = Some(window);
                self.status = format!("GPU initialization failed: {error:#}");
                event_loop.exit();
                return;
            }
        };
        self.sync_editor();
        self.view.exposure_stops = self.editor.current().exposure_stops;
        self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
        self.window = Some(window.clone());
        let mut gpu = gpu;
        gpu.raw_demosaic = Some(self.gpu_demosaic);
        gpu.viewport_worker = self.raster_lod_worker.with_same_waker();
        gpu.storage_worker = self.raster_lod_worker.with_same_waker();
        if let Some(library) = &mut self.library {
            library.attach_gpu(
                &gpu.device,
                &gpu.queue,
                gpu.config.format,
                (gpu.size.width, gpu.size.height),
                window.scale_factor() as f32,
            );
            window.set_title(&self.window_title());
        }
        self.gpu = Some(gpu);
        match event_loop.create_window(
            Window::default_attributes()
                .with_title("Rrrah — processing pipeline")
                .with_inner_size(LogicalSize::new(1600.0, 1080.0))
                .with_min_inner_size(LogicalSize::new(1180.0, 820.0))
                .with_visible(false),
        ) {
            Ok(telemetry_window) => {
                let telemetry_window = Arc::new(telemetry_window);
                match pollster::block_on(TelemetryState::new(
                    event_loop.owned_display_handle(),
                    telemetry_window.clone(),
                    self.gpu_backend,
                    self.gpu_vendor,
                )) {
                    Ok(mut telemetry) => {
                        telemetry.set_pipeline(&self.pipeline);
                        telemetry.set_cache_snapshot(self.cache_telemetry.snapshot());
                        telemetry.set_resource_snapshot(self.resource_telemetry_snapshot());
                        telemetry_window.set_minimized(true);
                        telemetry_window.set_visible(true);
                        self.telemetry_window = Some(telemetry_window);
                        self.telemetry = Some(telemetry);
                    }
                    Err(error) => {
                        log::warn!("timing window GPU initialization failed: {error:#}");
                    }
                }
            }
            Err(error) => log::warn!("timing window creation failed: {error}"),
        }
        window.focus_window();
        window.request_redraw();
        if let Some(telemetry_window) = &self.telemetry_window {
            telemetry_window.request_redraw();
        }
        self.drain_load_events();
        self.drain_thumbnails();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.recover_lost_gpu(event_loop);
        if let Some(library) = &mut self.library
            && library.poll_background()
            && matches!(self.workspace_mode, WorkspaceMode::Library)
            && let Some(window) = &self.window
        {
            window.request_redraw();
        }
        self.drain_dropped_paths();
        if let Some(result) = self.foreground_loader.poll_duplicate() {
            match result {
                Ok(generation) => {
                    self.raw_prefetcher.begin_foreground();
                    self.pending_first_present = None;
                    self.pipeline = PipelineSnapshot::waiting(generation, RawKind::from_path(&self.path));
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_pipeline(&self.pipeline);
                    }
                    self.set_status(format!("source changed; reloading {}", display_name(&self.path)));
                }
                Err(error) => {
                    self.submit_raw_neighbours();
                    self.set_status(format!("image loader failed: {error}"));
                }
            }
        }
        self.drain_folder_scan();
        self.drain_load_events();
        self.advance_animation();
        if self.needs_editor_sync() {
            self.update_view();
        }
        self.drain_thumbnails();
        if let Some(gpu) = self.gpu.as_mut() {
            if let Some((size, deadline)) = gpu.model_resize_retry {
                if Instant::now() >= deadline {
                    gpu.resize(size);
                    if gpu.model_resize_retry.is_none() {
                        self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
                        gpu.update_view(self.view);
                        gpu.window.request_redraw();
                    }
                }
            }
        }
        let telemetry_pending = self.telemetry.as_ref().is_some_and(|telemetry| {
            telemetry
                .upload_completions
                .poll(&telemetry.device)
                .unwrap_or_else(|error| {
                    log::warn!("telemetry completion polling failed: {error}");
                    false
                })
        });
        let pending = self.gpu.as_ref().is_some_and(|gpu| {
            gpu.upload_completions.poll(&gpu.device).unwrap_or_else(|error| {
                log::warn!("GPU upload completion polling failed: {error}");
                false
            })
        });
        // Callback delivery must progress without redraw or surface acquisition.
        let retry = self
            .deferred_thumbnail
            .as_ref()
            .map(|thumbnail| thumbnail.retry_at)
            .into_iter()
            .chain(
                self.gpu
                    .as_ref()
                    .and_then(|gpu| gpu.model_resize_retry.map(|(_, deadline)| deadline)),
            )
            .min();
        if retry.is_some()
            && let Some(gpu) = &self.gpu
        {
            // Budget callbacks must advance without a visible redraw.
            if let Err(error) = gpu.device.poll(wgpu::PollType::Poll) {
                log::warn!("thumbnail upload completion polling failed: {error}");
            }
        }
        self.poll_gpu_histogram();
        #[cfg(debug_assertions)]
        self.qualify_recovery_step(event_loop);
        event_loop.set_control_flow(
            if pending
                || self
                    .gpu
                    .as_ref()
                    .and_then(|g| g.gpu_histogram.as_ref())
                    .is_some_and(|h| h.is_pending())
                || telemetry_pending
                || cfg!(debug_assertions) && {
                    #[cfg(debug_assertions)]
                    {
                        self.recovery_probe.is_some()
                    }
                    #[cfg(not(debug_assertions))]
                    {
                        false
                    }
                }
                || self.pending_folder_scan.is_some()
                || self.pending_folder_metadata.is_some()
                || self.pending_drop.is_some()
                || self.foreground_loader.has_pending_duplicate()
            {
                ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(10))
            } else if let Some(deadline) = match (
                retry,
                self.playback
                    .deadline(self.foreground_loader.current_generation()),
            ) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            } {
                ControlFlow::WaitUntil(deadline)
            } else {
                ControlFlow::Wait
            },
        );
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: WakeEvent) {
        if matches!(event, WakeEvent::Library) {
            if let Some(library) = &mut self.library {
                library.poll_background();
            }
            if matches!(self.workspace_mode, WorkspaceMode::Library)
                && let Some(window) = &self.window
            {
                window.request_redraw();
            }
            return;
        }
        if let WakeEvent::AccessKit(event) = event {
            if self.window.as_ref().is_some_and(|w| w.id() == event.window_id) {
                match event.window_event {
                    accesskit_winit::WindowEvent::InitialTreeRequested => self.update_accessibility(),
                    accesskit_winit::WindowEvent::ActionRequested(request) => {
                        if request.target_tree != accesskit::TreeId::ROOT
                            || !(accessibility::FIRST_COMMAND
                                ..accessibility::FIRST_COMMAND + accessibility::COMMANDS.len() as u64)
                                .contains(&request.target_node.0)
                        {
                            return;
                        }
                        if request.action == accesskit::Action::Focus {
                            self.access_focus = request.target_node;
                            self.update_accessibility();
                        } else if request.action == accesskit::Action::Click {
                            self.access_command(request.target_node);
                        }
                    }
                    accesskit_winit::WindowEvent::AccessibilityDeactivated => {}
                }
            }
        }
        self.poll_editor();
        if let Some(histogram) = self.histogram_worker.poll() {
            self.histogram = Some(histogram);
        }
        self.drain_load_events();
        if self.needs_editor_sync() {
            self.update_view();
        }
        self.drain_thumbnails();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if matches!(&event, WindowEvent::RedrawRequested | WindowEvent::Resized(_)) {
            self.recover_lost_gpu(event_loop);
        }
        if let (Some(adapter), Some(window)) = (self.accesskit.as_mut(), self.window.as_ref()) {
            if window.id() == id {
                adapter.process_event(window, &event);
            }
        }
        if self
            .telemetry_window
            .as_ref()
            .is_some_and(|window| window.id() == id)
        {
            match event {
                WindowEvent::CloseRequested => {
                    self.telemetry_window = None;
                    self.telemetry = None;
                }
                WindowEvent::Focused(true) if self.telemetry.is_none() => {
                    self.restore_telemetry_gpu(event_loop, "retry after window focus", false);
                }
                WindowEvent::Resized(size) => {
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.resize(size);
                    }
                }
                WindowEvent::ModifiersChanged(modifiers) => {
                    self.modifiers = modifiers.state();
                }
                WindowEvent::MouseInput { state, button, .. } if button == MouseButton::Left => {
                    self.telemetry_dragging = state == ElementState::Pressed;
                    if !self.telemetry_dragging {
                        self.telemetry_last_cursor = None;
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    if self.telemetry_dragging {
                        if let Some(previous) = self.telemetry_last_cursor {
                            if let Some(telemetry) = self.telemetry.as_mut() {
                                // Grab-pan: dragging down pulls the content
                                // down, i.e. scrolls back toward the top.
                                telemetry.scroll_cards(previous.y as f32 - position.y as f32);
                            }
                        }
                    }
                    self.telemetry_last_cursor = Some(position);
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        let amount = match delta {
                            MouseScrollDelta::LineDelta(_, y) => y,
                            MouseScrollDelta::PixelDelta(position) => position.y as f32 / 80.0,
                        };
                        if self.modifiers.control_key() || self.modifiers.super_key() {
                            telemetry.zoom_cards(1.12_f32.powf(amount));
                        } else {
                            telemetry.scroll_cards(-amount * 48.0);
                        }
                    }
                }
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed && !event.repeat =>
                {
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        match event.physical_key {
                            PhysicalKey::Code(KeyCode::F6) => {
                                if let Some(window) = &self.window {
                                    window.set_minimized(false);
                                    window.focus_window();
                                    window.request_redraw();
                                }
                            }
                            PhysicalKey::Code(KeyCode::Digit0) | PhysicalKey::Code(KeyCode::KeyF) => {
                                telemetry.reset_cards_view();
                            }
                            PhysicalKey::Code(KeyCode::Equal) | PhysicalKey::Code(KeyCode::NumpadAdd) => {
                                telemetry.zoom_cards(1.12);
                            }
                            PhysicalKey::Code(KeyCode::Minus)
                            | PhysicalKey::Code(KeyCode::NumpadSubtract) => {
                                telemetry.zoom_cards(1.0 / 1.12);
                            }
                            _ => {}
                        }
                    }
                }
                WindowEvent::RedrawRequested => {
                    let resource_snapshot = self.resource_telemetry_snapshot();
                    if let Some(telemetry) = self.telemetry.as_mut() {
                        telemetry.set_cache_snapshot(self.cache_telemetry.snapshot());
                        telemetry.set_resource_snapshot(resource_snapshot);
                        telemetry.render();
                    }
                }
                _ => {}
            }
            return;
        }
        if matches!(self.workspace_mode, WorkspaceMode::Library) {
            match event {
                WindowEvent::Resized(size) => {
                    if let Some(gpu) = self.gpu.as_mut() {
                        gpu.resize(size);
                        self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
                        let scale = gpu.window.scale_factor() as f32;
                        if let Some(library) = &mut self.library {
                            library.resize(&gpu.queue, (gpu.size.width, gpu.size.height), scale);
                        }
                    }
                    self.strip.dirty = true;
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    if let (Some(gpu), Some(library)) = (&self.gpu, &mut self.library) {
                        library.resize(&gpu.queue, (gpu.size.width, gpu.size.height), scale_factor as f32);
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                WindowEvent::Focused(true) => {
                    if self.gpu.is_none() {
                        self.restore_gpu(event_loop, "retry after window focus", false);
                    }
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                WindowEvent::Occluded(false) => {
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
                WindowEvent::RedrawRequested => {
                    if let (Some(gpu), Some(library)) = (&mut self.gpu, &mut self.library) {
                        gpu.render_library(library);
                    }
                }
                other => {
                    let action = self
                        .library
                        .as_mut()
                        .map_or(rrrah_manager::LibraryAction::None, |library| {
                            library.handle_window_event(&other)
                        });
                    match action {
                        rrrah_manager::LibraryAction::Exit => event_loop.exit(),
                        rrrah_manager::LibraryAction::Redraw => {
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                        }
                        rrrah_manager::LibraryAction::OpenInViewer {
                            path,
                            gallery,
                            gallery_index,
                        } => self.open_from_library(path, gallery, gallery_index),
                        rrrah_manager::LibraryAction::None => {}
                    }
                }
            }
            return;
        }
        match event {
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::Focused(false) => {
                self.curve_drag = None;
                self.dragging = false;
                self.editor.end_curve_gesture();
                self.before = false;
                self.update_view();
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Released
                    && event.physical_key == PhysicalKey::Code(KeyCode::KeyB) =>
            {
                self.before = false;
                self.update_view();
            }
            WindowEvent::Focused(true) => {
                if self.gpu.is_none() {
                    self.restore_gpu(event_loop, "retry after window focus", false);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::HoveredFile(path) => {
                self.set_status(format!("drop ready: {}", display_name(&path)));
            }
            WindowEvent::HoveredFileCancelled => {
                self.set_status("drop cancelled".into());
            }
            WindowEvent::DroppedFile(path) => {
                log::info!("received dropped path: {}", path.display());
                self.open_dropped_path(path);
            }
            WindowEvent::Resized(size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size);
                    self.view.viewport = [gpu.size.width as f32, gpu.size.height as f32];
                    gpu.update_view(self.view);
                    if let Some(library) = &mut self.library {
                        library.resize(
                            &gpu.queue,
                            (gpu.size.width, gpu.size.height),
                            gpu.window.scale_factor() as f32,
                        );
                    }
                }
                self.strip.dirty = true;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let (Some(gpu), Some(library)) = (&self.gpu, &mut self.library) {
                    library.resize(&gpu.queue, (gpu.size.width, gpu.size.height), scale_factor as f32);
                }
            }
            WindowEvent::RedrawRequested => {
                if self.strip.dirty
                    && let Some(gpu) = self.gpu.as_mut()
                {
                    let frame = self.strip.build_frame(&mut self.strip_thumbs);
                    gpu.filmstrip.update(&gpu.device, &gpu.queue, &frame);
                    self.strip.dirty = false;
                }
                #[cfg(debug_assertions)]
                let edit_frame_started = Instant::now();
                self.poll_gpu_histogram();
                let draw_strip = self.strip.visible && !self.strip.tiles.is_empty();
                self.prepare_edit_panel();
                let draw_panel = self.visible_edit_panel().is_some();
                let display_submit = self
                    .gpu
                    .as_mut()
                    .and_then(|gpu| gpu.render(draw_strip, draw_panel));
                #[cfg(debug_assertions)]
                if display_submit.is_some() {
                    if let Some(gpu) = &mut self.gpu {
                        gpu.presented_generation = self.ready_generation;
                    }
                }
                if let Some(display_submit) = display_submit {
                    #[cfg(debug_assertions)]
                    if self.visible_edit_panel() == Some(rrrah_gpu::EditPanel::Histogram)
                        || ((self.before || self.split_comparison)
                            && edit_qualification::capture_comparison_frames())
                    {
                        if let Some(gpu) = &self.gpu {
                            edit_qualification::frame(
                                &gpu.queue,
                                &gpu.device,
                                &gpu.window,
                                edit_frame_started,
                                edit_frame_started.elapsed().as_secs_f64() * 1000.,
                                self.upload_memory_budget
                                    .as_ref()
                                    .map(rrrah_core::MemoryBudget::peak),
                                [
                                    self.gpu_budgets
                                        .shared()
                                        .as_ref()
                                        .map(rrrah_core::MemoryBudget::peak),
                                    self.gpu_budgets
                                        .shared()
                                        .as_ref()
                                        .map(rrrah_core::MemoryBudget::peak),
                                    self.gpu_budgets
                                        .shared()
                                        .as_ref()
                                        .map(rrrah_core::MemoryBudget::peak),
                                ],
                            );
                        }
                    }

                    if let Some(generation) = self
                        .ready_generation
                        .filter(|g| *g == self.foreground_loader.current_generation())
                    {
                        self.playback.presented(generation, Instant::now());
                    }
                    if let Some(pending) = self.pending_first_present.take() {
                        let current_generation = self.foreground_loader.current_generation();
                        if pending.generation == current_generation
                            && self.pipeline.generation() == pending.generation
                            && self
                                .pipeline
                                .complete_display(display_submit, pending.requested_at.elapsed())
                        {
                            if let Some(telemetry) = self.telemetry.as_mut() {
                                telemetry.set_pipeline(&self.pipeline);
                            }
                            log::debug!(
                                "first window frame presented generation={} total_ms={:.3}",
                                pending.generation,
                                pending.requested_at.elapsed().as_secs_f64() * 1000.0
                            );
                        }
                    }
                }
                if let Some(telemetry_window) = &self.telemetry_window {
                    telemetry_window.request_redraw();
                }
            }
            WindowEvent::Occluded(false) => {
                // Surface acquisition can defer the first frame while hidden.
                // Keep the uploaded frame and resume presentation on visibility.
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.curve_drag.is_some() {
                    self.drag_curve(position);
                    self.last_cursor = Some(position);
                    return;
                }
                if self.dragging {
                    if let Some(previous) = self.last_cursor {
                        self.view.pan[0] += (position.x - previous.x) as f32;
                        self.view.pan[1] += (position.y - previous.y) as f32;
                        self.update_view();
                    }
                }
                self.last_cursor = Some(position);
            }
            WindowEvent::MouseInput { state, button, .. } if button == MouseButton::Left => {
                if state == ElementState::Released && self.curve_drag.take().is_some() {
                    self.editor.end_curve_gesture();
                    self.dragging = false;
                    return;
                }
                if let Some(panel) = self.visible_edit_panel() {
                    if let Some(position) = self.last_cursor {
                        let p = [position.x as f32, position.y as f32];
                        if panel == rrrah_gpu::EditPanel::Conflict {
                            if state == ElementState::Pressed {
                                if let Some(local) = rrrah_gpu::edit_conflict_choice(p) {
                                    self.resolve_edit_conflict(local);
                                }
                            }
                            self.dragging = false;
                            return;
                        }
                        if rrrah_gpu::edit_panel_contains(p) {
                            if state == ElementState::Pressed
                                && panel == rrrah_gpu::EditPanel::Curve
                                && self.edit_ready()
                            {
                                if let Some(point) = rrrah_gpu::edit_graph_point(p) {
                                    match curve_ui::select_or_insert(&self.editor.current(), point) {
                                        Ok((state, index)) => {
                                            self.editor.begin_curve_gesture();
                                            match self.editor.apply_curve(state.points()) {
                                                Ok(()) => {
                                                    self.curve_drag = Some(index);
                                                    self.curve_selected = index;
                                                    self.dragging = false;
                                                    self.update_view();
                                                }
                                                Err(error) => {
                                                    self.editor.end_curve_gesture();
                                                    self.set_status(error.to_string());
                                                }
                                            }
                                        }
                                        Err(error) => self.set_status(error.to_string()),
                                    }
                                } else if (344. ..=368.).contains(&p[1]) {
                                    if let Err(error) = self
                                        .editor
                                        .apply_curve(rrrah_core::edit::EditState::default().points())
                                    {
                                        self.set_status(error.to_string());
                                    }
                                    self.update_view();
                                }
                            }
                            self.dragging = false;
                            return;
                        }
                    }
                }
                let strip_click = state == ElementState::Pressed
                    && self.strip.visible
                    && self.last_cursor.is_some_and(|position| {
                        rrrah_gpu::point_in_strip(position.y as f32, self.view.viewport[1])
                    });
                if strip_click {
                    self.dragging = false;
                    let clicked = self
                        .last_cursor
                        .and_then(|position| self.strip.tile_at(position.x as f32));
                    if let Some(index) = clicked.filter(|index| Some(*index) != self.strip.current) {
                        let folder = self.strip.tiles[index].folder.clone();
                        self.open_folder(folder);
                    }
                } else {
                    self.dragging = state == ElementState::Pressed;
                    if !self.dragging {
                        self.last_cursor = None;
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let amount = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(position) => position.y as f32 / 80.0,
                };
                let over_strip = self.strip.visible
                    && self.last_cursor.is_some_and(|position| {
                        rrrah_gpu::point_in_strip(position.y as f32, self.view.viewport[1])
                    });
                if over_strip {
                    self.strip.scroll_by(-amount * 64.0, self.view.viewport[0]);
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                } else {
                    self.view.zoom = (self.view.zoom * 1.12_f32.powf(amount)).clamp(0.02, 128.0);
                    self.update_view();
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && !event.repeat =>
            {
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::KeyR)
                        if self.modifiers.shift_key()
                            && (self.modifiers.control_key() || self.modifiers.super_key()) =>
                    {
                        self.resolve_edit_conflict(true);
                    }
                    PhysicalKey::Code(KeyCode::KeyX)
                        if self.modifiers.shift_key()
                            && (self.modifiers.control_key() || self.modifiers.super_key()) =>
                    {
                        self.resolve_edit_conflict(false);
                    }
                    PhysicalKey::Code(KeyCode::KeyN)
                        if self.modifiers.shift_key()
                            && (self.modifiers.control_key() || self.modifiers.super_key()) =>
                    {
                        self.restart_refused_recovery();
                    }
                    PhysicalKey::Code(KeyCode::KeyP)
                        if !self.modifiers.control_key()
                            && !self.modifiers.super_key()
                            && !self.modifiers.alt_key() =>
                    {
                        let generation = self.foreground_loader.current_generation();
                        if let Some(paused) = self.playback.toggle_pause(generation, Instant::now()) {
                            self.set_status(if paused {
                                "Animation paused (P to resume)".into()
                            } else {
                                "Animation playing (P to pause)".into()
                            });
                        }
                    }
                    PhysicalKey::Code(KeyCode::Tab) => {
                        self.command_focus_visible = true;
                        self.access_focus =
                            accessibility::next_focus(self.access_focus, self.modifiers.shift_key());
                        self.update_accessibility();
                        if let Some(window) = &self.window {
                            window.set_title(&self.window_title());
                        }
                    }
                    PhysicalKey::Code(KeyCode::Enter) | PhysicalKey::Code(KeyCode::Space)
                        if self.command_focus_visible =>
                    {
                        self.access_command(self.access_focus)
                    }
                    PhysicalKey::Code(KeyCode::KeyZ)
                        if self.modifiers.control_key() || self.modifiers.super_key() =>
                    {
                        self.undo_redo_edit(self.modifiers.shift_key());
                    }
                    PhysicalKey::Code(KeyCode::KeyY)
                        if self.modifiers.control_key() || self.modifiers.super_key() =>
                    {
                        self.undo_redo_edit(true);
                    }
                    PhysicalKey::Code(KeyCode::KeyS)
                        if self.modifiers.control_key() || self.modifiers.super_key() =>
                    {
                        self.save_edits();
                    }
                    PhysicalKey::Code(KeyCode::F6) => self.focus_timing_panel(),
                    PhysicalKey::Code(KeyCode::KeyL)
                        if !self.modifiers.control_key()
                            && !self.modifiers.super_key()
                            && !self.modifiers.alt_key() =>
                    {
                        self.enter_library_mode();
                    }
                    PhysicalKey::Code(KeyCode::Escape)
                        if matches!(
                            self.workspace_mode,
                            WorkspaceMode::Viewer {
                                return_to_library: true
                            }
                        ) && !self.modifiers.control_key()
                            && !self.modifiers.super_key()
                            && !self.modifiers.alt_key() =>
                    {
                        self.enter_library_mode();
                    }
                    PhysicalKey::Code(KeyCode::KeyT) => self.toggle_curve_panel(),
                    PhysicalKey::Code(KeyCode::KeyH) => self.toggle_histogram_panel(),
                    PhysicalKey::Code(KeyCode::KeyC) => self.toggle_split_comparison(),
                    PhysicalKey::Code(KeyCode::KeyB) => {
                        self.before = true;
                        self.update_view();
                    }
                    PhysicalKey::Code(KeyCode::BracketLeft) => self.navigate_image(-1),
                    PhysicalKey::Code(KeyCode::BracketRight) => self.navigate_image(1),
                    PhysicalKey::Code(KeyCode::ArrowLeft) => self.navigate_gallery(-1),
                    PhysicalKey::Code(KeyCode::ArrowRight) => self.navigate_gallery(1),
                    PhysicalKey::Code(KeyCode::ArrowUp) => self.adjust_scientific_window(0.1, 1.),
                    PhysicalKey::Code(KeyCode::ArrowDown) => self.adjust_scientific_window(-0.1, 1.),
                    PhysicalKey::Code(KeyCode::PageUp) => self.adjust_scientific_window(0., 1.25),
                    PhysicalKey::Code(KeyCode::PageDown) => self.adjust_scientific_window(0., 0.8),
                    PhysicalKey::Code(KeyCode::KeyG) => {
                        self.strip.visible = !self.strip.visible;
                        if let Some(window) = &self.window {
                            window.request_redraw();
                        }
                    }
                    PhysicalKey::Code(KeyCode::KeyF) => {
                        self.view.zoom = 1.0;
                        self.view.pan = [0.0, 0.0];
                        self.update_view();
                    }
                    PhysicalKey::Code(KeyCode::KeyR) => {
                        self.set_exposure(0.);
                        self.view = ViewParameters {
                            viewport: self.view.viewport,
                            ..ViewParameters::default()
                        };
                        self.update_view();
                    }
                    PhysicalKey::Code(KeyCode::Equal) | PhysicalKey::Code(KeyCode::NumpadAdd) => {
                        self.set_exposure((self.editor.current().exposure_stops + 0.25).min(10.0));
                    }
                    PhysicalKey::Code(KeyCode::Minus) | PhysicalKey::Code(KeyCode::NumpadSubtract) => {
                        self.set_exposure((self.editor.current().exposure_stops - 0.25).max(-10.0));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
