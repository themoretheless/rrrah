//! Shared GPU device/surface state, upload completion tracking, and telemetry window.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rrrah_core::DecodedMosaic;
use rrrah_decode::GenerationToken;
use rrrah_gpu::{FilmstripRenderer, GpuUploadTimings, HudCard, HudRenderer, RawRenderer, ViewParameters};
use winit::{dpi::PhysicalSize, event_loop::OwnedDisplayHandle, window::Window};

#[allow(unused_imports)]
use crate::{
    cache_telemetry::CacheTelemetrySnapshot,
    gallery, glb_view,
    pipeline_telemetry::{FrameSubmitTimings, PipelineSnapshot, PipelineStageState},
    raster_lod_worker, raster_viewport, source_validation,
};
#[cfg(debug_assertions)]
#[allow(unused_imports)]
use crate::{edit_qualification, gpu_recovery_probe};

pub(crate) struct DeferredThumbnail {
    pub(crate) ready: gallery::ThumbnailReady,
    pub(crate) folder: PathBuf,
    pub(crate) cover: PathBuf,
    pub(crate) retry_at: Instant,
    pub(crate) expires_at: Instant,
    pub(crate) validation: Option<source_validation::Check>,
}

impl DeferredThumbnail {
    pub(crate) fn matches_tile(&self, tiles: &[gallery::FolderTile]) -> bool {
        tiles
            .get(self.ready.index)
            .is_some_and(|tile| tile.folder == self.folder && tile.cover == self.cover)
    }
    pub(crate) fn poll_source(&mut self, validator: &source_validation::SourceValidator) -> Option<bool> {
        let check = self
            .validation
            .get_or_insert_with(|| validator.submit(self.cover.clone(), self.ready.source_stamp.clone()));
        check.poll()
    }
    pub(crate) fn expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }
    pub(crate) fn due(&self, now: Instant) -> bool {
        now >= self.retry_at
    }
}

/// Tracks callbacks needing event-loop polling even when the surface is hidden.
#[derive(Default)]
pub(crate) struct UploadCompletions {
    pub(crate) pending: Arc<AtomicU64>,
}
impl UploadCompletions {
    pub(crate) fn track_submitted(&self, queue: &wgpu::Queue) {
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::AcqRel);
        queue.on_submitted_work_done(move || {
            pending.fetch_sub(1, Ordering::AcqRel);
        });
    }
    pub(crate) fn poll(&self, device: &wgpu::Device) -> Result<bool, wgpu::PollError> {
        if self.pending.load(Ordering::Acquire) == 0 {
            return Ok(false);
        }
        device.poll(wgpu::PollType::Poll)?;
        Ok(self.pending.load(Ordering::Acquire) != 0)
    }
}

/// Flush pending texture writes before attaching a completion callback. A
/// callback on the previous submission would release protection too early.
pub(crate) fn submit_upload_lease<V: Send + Sync + 'static>(
    queue: &wgpu::Queue,
    completions: &UploadCompletions,
    lease: rrrah_cache::CacheLease<V>,
) -> wgpu::SubmissionIndex {
    let submission = queue.submit([]);
    let pending = completions.pending.clone();
    pending.fetch_add(1, Ordering::AcqRel);
    queue.on_submitted_work_done(move || {
        drop(lease);
        let remaining = pending.fetch_sub(1, Ordering::AcqRel) - 1;
        log::debug!("GPU upload consumer lease released; pending={remaining}");
    });
    submission
}

pub(crate) struct TelemetryState {
    #[cfg(debug_assertions)]
    pub(crate) presented_frames: u64,
    #[cfg(debug_assertions)]
    pub(crate) hud_revision: u64,
    #[cfg(debug_assertions)]
    pub(crate) presented_hud_revision: Option<u64>,
    #[cfg(debug_assertions)]
    pub(crate) device_epoch: u64,
    pub(crate) loss: DeviceLossSignal,
    pub(crate) upload_completions: UploadCompletions,
    pub(crate) _instance: wgpu::Instance,
    pub(crate) window: Arc<Window>,
    pub(crate) surface: wgpu::Surface<'static>,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) config: wgpu::SurfaceConfiguration,
    pub(crate) size: PhysicalSize<u32>,
    pub(crate) hud: HudRenderer,
    pub(crate) pipeline: PipelineSnapshot,
    pub(crate) cache_snapshot: Option<CacheTelemetrySnapshot>,
    pub(crate) resource_snapshot: Option<crate::resource_telemetry::ResourceTelemetrySnapshot>,
}

impl TelemetryState {
    pub(crate) fn poll_loss(&self) -> Option<String> {
        if let Err(error) = self.device.poll(wgpu::PollType::Poll) {
            self.loss
                .report(wgpu::DeviceLostReason::Unknown, error.to_string());
        }
        self.loss.take()
    }

    pub(crate) async fn new(
        display: OwnedDisplayHandle,
        window: Arc<Window>,
        backend: rrrah_gpu::GpuBackend,
        vendor: rrrah_gpu::GpuVendor,
    ) -> Result<Self> {
        let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display));
        backend.configure(&mut descriptor)?;
        let instance = wgpu::Instance::new(descriptor);
        let surface = instance
            .create_surface(window.clone())
            .context("create telemetry wgpu surface")?;
        let adapter = vendor
            .request_adapter(
                &instance,
                &wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    compatible_surface: Some(&surface),
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                },
            )
            .await
            .context("request telemetry GPU adapter")?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_limits: viewer_device_limits(&adapter.limits()),
                ..Default::default()
            })
            .await
            .context("request telemetry GPU device")?;
        let loss = DeviceLossSignal::default();
        let callback_loss = loss.clone();
        let callback_window = window.clone();
        device.set_device_lost_callback(move |reason, message| {
            if callback_loss.report(reason, message) {
                callback_window.request_redraw();
            }
        });
        let capabilities = surface.get_capabilities(&adapter);
        let surface_format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .or_else(|| capabilities.formats.first().copied())
            .context("surface has no compatible formats")?;
        let alpha_mode = capabilities
            .alpha_modes
            .first()
            .copied()
            .context("surface has no compatible alpha modes")?;
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let raw_size = window.inner_size();
        let size = PhysicalSize::new(
            raw_size.width.clamp(1, max_dim),
            raw_size.height.clamp(1, max_dim),
        );
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            view_formats: vec![],
            alpha_mode,
            width: size.width,
            height: size.height,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        let hud = HudRenderer::new(&device, surface_format, [size.width as f32, size.height as f32]);
        let mut state = Self {
            #[cfg(debug_assertions)]
            presented_frames: 0,
            #[cfg(debug_assertions)]
            hud_revision: 0,
            #[cfg(debug_assertions)]
            presented_hud_revision: None,
            #[cfg(debug_assertions)]
            device_epoch: gpu_recovery_probe::next_device_epoch(),
            loss,
            upload_completions: UploadCompletions::default(),
            _instance: instance,
            window,
            surface,
            device,
            queue,
            config,
            size,
            hud,
            pipeline: PipelineSnapshot::idle(0),
            cache_snapshot: None,
            resource_snapshot: None,
        };
        state.rebuild_hud();
        Ok(state)
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: &PipelineSnapshot) {
        if self.pipeline == *pipeline {
            return;
        }
        self.pipeline.clone_from(pipeline);
        self.rebuild_hud();
        self.window.request_redraw();
    }

    pub(crate) fn set_cache_snapshot(&mut self, snapshot: CacheTelemetrySnapshot) {
        if self.cache_snapshot == Some(snapshot) {
            return;
        }
        self.cache_snapshot = Some(snapshot);
        self.rebuild_hud();
        self.window.request_redraw();
    }

    pub(crate) fn set_resource_snapshot(
        &mut self,
        snapshot: crate::resource_telemetry::ResourceTelemetrySnapshot,
    ) {
        if self.resource_snapshot == Some(snapshot) {
            return;
        }
        self.resource_snapshot = Some(snapshot);
        self.rebuild_hud();
        self.window.request_redraw();
    }

    pub(crate) fn scroll_cards(&mut self, delta: f32) {
        self.hud.scroll_cards_by(delta);
        self.rebuild_hud();
        self.window.request_redraw();
    }

    pub(crate) fn zoom_cards(&mut self, factor: f32) {
        self.hud.zoom_cards_by(factor);
        self.rebuild_hud();
        self.window.request_redraw();
    }

    pub(crate) fn reset_cards_view(&mut self) {
        self.hud.reset_cards_view();
        self.rebuild_hud();
        self.window.request_redraw();
    }

    pub(crate) fn rebuild_hud(&mut self) {
        let pipeline_cards = self.pipeline.cards();
        let cache_hud = self.cache_snapshot.map(CacheTelemetrySnapshot::format_hud);
        let cache_current = cache_hud
            .as_deref()
            .and_then(|text| text.lines().nth(1))
            .unwrap_or("CACHE STATUS WAITING");
        let cache_session = cache_hud
            .as_deref()
            .and_then(|text| text.lines().nth(2))
            .unwrap_or("SESSION --");
        let cache_description = pipeline_cards
            .iter()
            .find(|card| card.cache_footer)
            .map(|card| format!("{} / {} / {}", card.description, cache_current, cache_session));
        let mut cards: Vec<_> = pipeline_cards
            .iter()
            .map(|card| {
                let accent = match card.state {
                    PipelineStageState::Pending => [0.36, 0.45, 0.58, 0.96],
                    PipelineStageState::Running => [0.96, 0.64, 0.16, 0.96],
                    PipelineStageState::Measured(_) => [0.14, 0.72, 0.48, 0.96],
                    PipelineStageState::Shared(_) => [0.16, 0.68, 0.76, 0.96],
                    PipelineStageState::Conditional(_) => [0.84, 0.52, 0.18, 0.96],
                    PipelineStageState::NotTimed => [0.62, 0.42, 0.88, 0.96],
                    PipelineStageState::Skipped => [0.32, 0.58, 0.86, 0.96],
                    PipelineStageState::Failed => [0.88, 0.24, 0.26, 0.96],
                };
                let description = if card.cache_footer {
                    cache_description.as_deref().unwrap_or(card.description)
                } else {
                    card.description
                };
                HudCard::new(&card.title, &card.time, description)
                    .with_status(&card.status)
                    .with_accent(accent)
            })
            .collect();
        let (title, headline, status, description) = self.resource_snapshot.unwrap_or_default().format_card();
        cards.push(
            HudCard::new(&title, &headline, &description)
                .with_status(&status)
                .with_accent([0.22, 0.62, 0.92, 0.96]),
        );
        self.hud.update_cards(&self.device, &self.queue, &cards);
        #[cfg(debug_assertions)]
        {
            self.hud_revision = self.hud_revision.saturating_add(1);
        }
    }

    pub(crate) fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        let max_dim = self.device.limits().max_texture_dimension_2d.max(1);
        let size = PhysicalSize::new(size.width.clamp(1, max_dim), size.height.clamp(1, max_dim));
        self.size = size;
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        self.hud
            .resize(&self.queue, [size.width as f32, size.height as f32]);
        self.rebuild_hud();
    }

    pub(crate) fn render(&mut self) {
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => return,
            wgpu::CurrentSurfaceTexture::Validation => return,
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Rrrah telemetry frame encoder"),
            });
        self.hud.encode_with_clear(
            &mut encoder,
            &view,
            wgpu::Color {
                r: 0.008,
                g: 0.012,
                b: 0.02,
                a: 1.0,
            },
        );
        self.queue.submit([encoder.finish()]);
        self.upload_completions.track_submitted(&self.queue);
        self.window.pre_present_notify();
        self.queue.present(output);
        #[cfg(debug_assertions)]
        {
            self.presented_frames = self.presented_frames.saturating_add(1);
            self.presented_hud_revision = Some(self.hud_revision);
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct DeviceLossSignal(Arc<std::sync::Mutex<Option<String>>>);

impl DeviceLossSignal {
    pub(crate) fn report(&self, reason: wgpu::DeviceLostReason, message: String) -> bool {
        if reason == wgpu::DeviceLostReason::Destroyed {
            return false;
        }
        let mut loss = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if loss.is_none() {
            *loss = Some(message);
        }
        true
    }

    pub(crate) fn take(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

pub(crate) struct GpuState {
    #[cfg(debug_assertions)]
    pub(crate) presented_frames: u64,
    #[cfg(debug_assertions)]
    pub(crate) presented_generation: Option<u64>,
    #[cfg(debug_assertions)]
    pub(crate) raw_initializations: u64,
    #[cfg(debug_assertions)]
    pub(crate) device_epoch: u64,
    pub(crate) loss: DeviceLossSignal,
    pub(crate) _instance: wgpu::Instance,
    pub(crate) window: Arc<Window>,
    pub(crate) surface: wgpu::Surface<'static>,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) adapter_name: String,
    pub(crate) adapter_backend: wgpu::Backend,
    pub(crate) upload_completions: UploadCompletions,
    pub(crate) config: wgpu::SurfaceConfiguration,
    pub(crate) size: PhysicalSize<u32>,
    pub(crate) bayer_compute: Option<rrrah_gpu::BayerDemosaicCompute>,
    pub(crate) gpu_histogram: Option<rrrah_gpu::GpuHistogram>,
    pub(crate) renderer: Option<RawRenderer>,
    pub(crate) raw_gpu_budget: Option<rrrah_core::MemoryBudget>,
    pub(crate) raw_upload_memory_budget: Option<rrrah_core::MemoryBudget>,
    pub(crate) raw_demosaic: Option<rrrah_gpu::GpuDemosaicAlgorithm>,
    pub(crate) raw_comparison: (f32, f32),
    pub(crate) raster: Option<rrrah_gpu::RasterRenderer>,
    pub(crate) raster_active: bool,
    pub(crate) raster_viewport: Option<raster_viewport::ResidentSource>,
    pub(crate) raster_region_error: Option<String>,
    pub(crate) viewport_worker: raster_lod_worker::LodWorker,
    pub(crate) storage_worker: raster_lod_worker::LodWorker,
    pub(crate) storage_pending: Option<(u64, u64)>,
    pub(crate) viewport_pending: Option<(u64, u64, [u32; 2])>,
    pub(crate) viewport_ready: Option<(u64, rrrah_core::DecodedRaster)>,
    pub(crate) viewport_generation: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) model: Option<rrrah_gpu::ModelRenderer>,
    pub(crate) glb: Option<glb_view::GlbViewport>,
    pub(crate) glb_preparer: Option<glb_view::GlbViewportPreparer>,
    pub(crate) model_active: bool,
    pub(crate) model_resize_retry: Option<(PhysicalSize<u32>, Instant)>,
    pub(crate) filmstrip: FilmstripRenderer,
    pub(crate) edit_panel_renderer: Option<HudRenderer>,
    pub(crate) edit_panel_cache: Option<(
        rrrah_gpu::EditPanel,
        rrrah_core::edit::EditState,
        Option<rrrah_core::histogram::Histogram>,
        [u32; 2],
    )>,
}

impl GpuState {
    pub(crate) fn update_comparison(&mut self, split: f32, baseline: f32) {
        self.raw_comparison = (split, baseline);
        if let Some(renderer) = &mut self.renderer {
            renderer.set_comparison(&self.queue, split, baseline);
        }
        if let Some(raster) = &mut self.raster {
            raster.set_comparison(&self.queue, split, baseline);
        }
    }

    pub(crate) fn upload_bayer_compute(
        &mut self,
        mosaic: &DecodedMosaic,
        algorithm: rrrah_gpu::GpuDemosaicAlgorithm,
        cancelled: impl FnMut() -> bool,
        histogram_cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<GpuUploadTimings> {
        let started = Instant::now();
        let gpu_budget = self
            .raw_gpu_budget
            .clone()
            .unwrap_or_else(|| rrrah_core::MemoryBudget::new(u64::MAX));
        let cpu_budget = self
            .raw_upload_memory_budget
            .clone()
            .unwrap_or_else(|| rrrah_core::MemoryBudget::new(u64::MAX));
        let compute = self
            .bayer_compute
            .get_or_insert_with(|| rrrah_gpu::BayerDemosaicCompute::new(&self.device));
        let mut cancelled = cancelled;
        let output = compute.execute_mosaic_resident(
            &self.queue,
            mosaic,
            algorithm,
            &gpu_budget,
            &cpu_budget,
            &mut cancelled,
        )?;
        let raster = self
            .raster
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Bayer compute requires linear/sRGB raster presentation"))?;
        raster.upload_bayer_resident(&self.device, &self.queue, &output, &mut cancelled)?;
        if self.config.color_space != wgpu::SurfaceColorSpace::ExtendedSrgbLinear {
            raster.set_raw_development(&self.queue, &rrrah_core::develop::MonotoneCurve::identity());
        }
        raster.set_comparison(&self.queue, self.raw_comparison.0, self.raw_comparison.1);
        let window = self.window.clone();
        let histogram = self.gpu_histogram.get_or_insert_with(|| {
            rrrah_gpu::GpuHistogram::new(
                &self.device,
                gpu_budget.clone(),
                Arc::new(move || window.request_redraw()),
            )
        });
        if let Err(error) = histogram.submit_bayer(&self.queue, &output, histogram_cancelled) {
            log::warn!("RAW GPU histogram unavailable: {error}");
        }

        let total = started.elapsed();
        log::info!(
            "viewer Bayer compute upload: algorithm={algorithm:?} sensor={}x{} total_ms={:.3}",
            mosaic.metadata.width,
            mosaic.metadata.height,
            total.as_secs_f64() * 1000.0
        );
        Ok(GpuUploadTimings {
            total,
            ..Default::default()
        })
    }

    pub(crate) fn prepare_raw_renderer(&mut self, view: ViewParameters) -> Result<()> {
        if self.renderer.is_some() {
            return Ok(());
        }
        let started = Instant::now();
        let mut renderer = match self.raw_gpu_budget.clone() {
            Some(budget) => RawRenderer::new_with_budget(&self.device, self.config.format, budget),
            None => RawRenderer::new(&self.device, self.config.format),
        };
        if self.config.color_space == wgpu::SurfaceColorSpace::ExtendedSrgbLinear {
            renderer.set_output_mode(&self.queue, rrrah_gpu::RawOutputMode::SceneLinear)?;
        }
        if let Some(budget) = self.raw_upload_memory_budget.clone() {
            renderer = renderer
                .with_upload_memory_budget(budget.clone())
                .with_upload_queue_budget(budget);
        }
        if let Some(algorithm) = self.raw_demosaic {
            renderer.set_demosaic_algorithm(&self.queue, algorithm);
        }
        renderer.set_comparison(&self.queue, self.raw_comparison.0, self.raw_comparison.1);
        renderer.update_view(&self.queue, view);
        self.renderer = Some(renderer);
        #[cfg(debug_assertions)]
        {
            self.raw_initializations = self.raw_initializations.saturating_add(1);
        }
        log::info!(
            "viewer lazy RAW setup: ms={:.3}",
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(())
    }

    pub(crate) fn poll_loss(&self) -> Option<String> {
        if let Err(error) = self.device.poll(wgpu::PollType::Poll) {
            self.loss
                .report(wgpu::DeviceLostReason::Unknown, error.to_string());
        }
        self.loss.take()
    }

    pub(crate) async fn new(
        display: OwnedDisplayHandle,
        window: Arc<Window>,
        gpu_budget: Option<rrrah_core::MemoryBudget>,
        upload_memory_budget: Option<rrrah_core::MemoryBudget>,
        backend: rrrah_gpu::GpuBackend,
        vendor: rrrah_gpu::GpuVendor,
    ) -> Result<Self> {
        let raster_gpu_budget = gpu_budget.clone();
        let raw_gpu_budget = gpu_budget.clone();
        let filmstrip_gpu_budget = gpu_budget;
        let setup_started = Instant::now();
        let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display));
        backend.configure(&mut descriptor)?;
        let instance = wgpu::Instance::new(descriptor);
        let surface = instance
            .create_surface(window.clone())
            .context("create wgpu surface")?;
        let adapter = vendor
            .request_adapter(
                &instance,
                &wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: Some(&surface),
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                },
            )
            .await
            .context("request GPU adapter")?;
        let info = adapter.get_info();
        #[cfg(debug_assertions)]
        edit_qualification::register_adapter(&info);
        log::info!(
            "GPU adapter: backend={:?} name={} vendor={:#06x} device={:#06x}",
            info.backend,
            info.name,
            info.vendor,
            info.device
        );
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_limits: viewer_device_limits(&adapter.limits()),
                required_features: adapter.features() & wgpu::Features::FLOAT32_FILTERABLE,
                ..Default::default()
            })
            .await
            .context("request GPU device")?;
        let device_ready = Instant::now();
        let loss = DeviceLossSignal::default();
        let callback_loss = loss.clone();
        let callback_window = window.clone();
        device.set_device_lost_callback(move |reason, message| {
            if callback_loss.report(reason, message) {
                callback_window.request_redraw();
            }
        });
        let capabilities = surface.get_capabilities(&adapter);
        let hdr_surface = match std::env::var("RRRAH_HDR_SURFACE").as_deref() {
            Ok("1") => true,
            Ok("0") | Err(_) => false,
            Ok(value) => anyhow::bail!("invalid RRRAH_HDR_SURFACE={value}; expected 0 or 1"),
        };
        let (surface_format, surface_color_space) = select_viewer_surface(&capabilities, hdr_surface)?;
        log::info!(
            "Viewer surface: hdr={} format={:?} color_space={:?}",
            hdr_surface,
            surface_format,
            surface_color_space
        );
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let raw_size = window.inner_size();
        let size = PhysicalSize::new(
            raw_size.width.clamp(1, max_dim),
            raw_size.height.clamp(1, max_dim),
        );
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            view_formats: vec![],
            alpha_mode: capabilities
                .alpha_modes
                .first()
                .copied()
                .context("surface has no compatible alpha modes")?,
            width: size.width,
            height: size.height,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            color_space: surface_color_space,
        };
        surface.configure(&device, &config);
        let raw_started = Instant::now();
        // RAW shaders are created only when a sensor mosaic actually arrives.
        let renderer = None;
        let raw_upload_memory_budget = upload_memory_budget.clone();
        let raster_started = Instant::now();
        let raster = (surface_format.is_srgb() || hdr_surface).then(|| {
            let raster = match (hdr_surface, raster_gpu_budget) {
                (true, Some(budget)) => {
                    rrrah_gpu::RasterRenderer::new_linear_hdr_with_budget(&device, budget)
                }
                (true, None) => rrrah_gpu::RasterRenderer::new_linear_hdr(&device),
                (false, Some(budget)) => {
                    rrrah_gpu::RasterRenderer::new_with_budget(&device, surface_format, budget)
                }
                (false, None) => rrrah_gpu::RasterRenderer::new(&device, surface_format),
            };
            match upload_memory_budget.clone() {
                Some(budget) => raster.with_upload_queue_budget(budget),
                None => raster,
            }
        });
        let filmstrip_started = Instant::now();
        let filmstrip =
            FilmstripRenderer::new(&device, surface_format, [size.width as f32, size.height as f32]);
        let filmstrip = match filmstrip_gpu_budget {
            Some(budget) => filmstrip.with_texture_budget(budget),
            None => filmstrip,
        };
        let filmstrip = match upload_memory_budget {
            Some(budget) => filmstrip.with_upload_queue_budget(budget),
            None => filmstrip,
        };
        log::info!(
            "viewer GPU setup: device_ms={:.3} surface_ms={:.3} raw_ms={:.3} raster_ms={:.3} filmstrip_ms={:.3} total_ms={:.3}",
            device_ready.duration_since(setup_started).as_secs_f64() * 1000.0,
            raw_started.duration_since(device_ready).as_secs_f64() * 1000.0,
            raster_started.duration_since(raw_started).as_secs_f64() * 1000.0,
            filmstrip_started.duration_since(raster_started).as_secs_f64() * 1000.0,
            filmstrip_started.elapsed().as_secs_f64() * 1000.0,
            setup_started.elapsed().as_secs_f64() * 1000.0,
        );
        Ok(Self {
            #[cfg(debug_assertions)]
            presented_frames: 0,
            #[cfg(debug_assertions)]
            presented_generation: None,
            #[cfg(debug_assertions)]
            raw_initializations: 0,
            #[cfg(debug_assertions)]
            device_epoch: gpu_recovery_probe::next_device_epoch(),
            loss,
            _instance: instance,
            window,
            surface,
            device,
            queue,
            adapter_name: info.name,
            adapter_backend: info.backend,
            upload_completions: UploadCompletions::default(),
            config,
            size,
            renderer,
            bayer_compute: None,
            gpu_histogram: None,
            raw_gpu_budget,
            raw_upload_memory_budget,
            raw_demosaic: None,
            raw_comparison: (0.0, 0.0),
            raster,
            raster_active: false,
            raster_viewport: None,
            raster_region_error: None,
            viewport_worker: raster_lod_worker::LodWorker::default(),
            storage_worker: raster_lod_worker::LodWorker::default(),
            storage_pending: None,
            viewport_pending: None,
            viewport_ready: None,
            viewport_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            model: None,
            glb: None,
            glb_preparer: None,
            model_active: false,
            model_resize_retry: None,
            filmstrip,
            edit_panel_renderer: None,
            edit_panel_cache: None,
        })
    }

    pub(crate) fn update_view(&mut self, view: ViewParameters) {
        if self.model_active {
            if let Some(glb) = self.glb.as_mut() {
                if let Err(e) = glb.update_view(
                    view.viewport[0] / view.viewport[1].max(1.),
                    0.65 + view.pan[0] * 0.01,
                    0.45 + view.pan[1] * 0.01,
                    view.zoom,
                ) {
                    log::debug!("GLB camera update deferred: {e}");
                }
            }
        }
        if let Some(model) = self
            .model
            .as_mut()
            .filter(|_| self.model_active && self.glb.is_none())
        {
            model.update_view(
                &self.queue,
                view.viewport[0] / view.viewport[1].max(1.),
                0.65 + view.pan[0] * 0.01,
                0.45 + view.pan[1] * 0.01,
                view.zoom,
            );
        }
        if let Some(renderer) = &mut self.renderer {
            renderer.update_view(&self.queue, view);
        }
        let identity = self
            .raster_viewport
            .as_ref()
            .filter(|_| self.raster_active)
            .map_or(0, |source| source.identity());
        self.viewport_generation
            .store(identity, std::sync::atomic::Ordering::Release);
        if self.storage_pending.is_some_and(|(_, source)| source != identity) {
            self.storage_worker.cancel();
            self.storage_pending = None;
        }
        if let Some(completed) = self.storage_worker.try_take() {
            if self.storage_pending == Some((completed.id, identity)) {
                self.storage_pending = None;
                match completed.into_swapped() {
                    Ok(swapped) => {
                        if self
                            .raster_viewport
                            .as_mut()
                            .is_some_and(|source| source.adopt_swapped(identity, swapped))
                        {
                            self.viewport_worker.cancel();
                            self.viewport_pending = None;
                            self.viewport_ready = None;
                            log::info!(
                                "Visible raster source migrated to segmented swap: identity={identity}"
                            );
                        }
                    }
                    Err(error) => log::warn!("visible raster swap retained source in RAM: {error}"),
                }
            }
        }
        if self
            .viewport_ready
            .as_ref()
            .is_some_and(|(source, _)| *source != identity)
        {
            self.viewport_ready = None;
        }
        if self
            .viewport_pending
            .is_some_and(|(_, source, _)| source != identity)
        {
            self.viewport_worker.cancel();
            self.viewport_pending = None;
        }
        if let Some(raster) = self.raster.as_mut() {
            if self.raster_active {
                if let Some(source) = self.raster_viewport.as_mut() {
                    if source.is_swapped() {
                        let token = GenerationToken::new(self.viewport_generation.clone(), identity);
                        match source.refresh_swapped(
                            raster,
                            &self.device,
                            &self.queue,
                            view,
                            &mut self.viewport_worker,
                            token,
                        ) {
                            Ok(uploaded) => {
                                self.raster_region_error = None;
                                if uploaded {
                                    self.upload_completions.track_submitted(&self.queue);
                                }
                            }
                            Err(error) => {
                                self.raster_region_error = Some(format!("Image region unavailable: {error}"))
                            }
                        }
                        raster.update_view(&self.queue, view);
                        return;
                    }
                    let needed = source.needs_lod(raster, &self.device, view).unwrap_or(false);
                    if let Some(completed) = self.viewport_worker.try_take() {
                        if self
                            .viewport_pending
                            .is_some_and(|(id, state, _)| id == completed.id && state == identity)
                        {
                            self.viewport_pending = None;
                            if needed {
                                match completed.into_frame() {
                                    Ok(lod) => self.viewport_ready = Some((identity, lod)),
                                    Err(error) => {
                                        self.raster_region_error =
                                            Some(format!("Image region unavailable: {error}"));
                                        raster.update_view(&self.queue, view);
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    if needed {
                        if let Some((_, lod)) = &self.viewport_ready {
                            match source.publish_lod(raster, &self.device, &self.queue, lod.clone()) {
                                Ok(()) => {
                                    self.viewport_ready = None;
                                    self.upload_completions.track_submitted(&self.queue);
                                }
                                Err(error) => {
                                    // Keep the prepared pixels: resource pressure must not
                                    // start a filter/wake/retry loop on the same image.
                                    self.raster_region_error =
                                        Some(format!("Image region unavailable: {error}"));
                                    raster.update_view(&self.queue, view);
                                    return;
                                }
                            }
                        }
                    } else {
                        self.viewport_ready = None;
                    }
                    if source.needs_lod(raster, &self.device, view).unwrap_or(false) {
                        // Do not replan against memory already owned by the active/result job.
                        if self.viewport_pending.is_none() {
                            match source.refresh_job(raster, &self.device, view) {
                                Ok(Some((pixels, size, budget))) => {
                                    let token =
                                        GenerationToken::new(self.viewport_generation.clone(), identity);
                                    match self.viewport_worker.submit(pixels, size, budget, identity, token) {
                                        Ok(id) => self.viewport_pending = Some((id, identity, size)),
                                        Err(error) => {
                                            self.raster_region_error =
                                                Some(format!("Image region unavailable: {error}"))
                                        }
                                    }
                                }
                                Err(error) => {
                                    self.raster_region_error =
                                        Some(format!("Image region unavailable: {error}"))
                                }
                                Ok(None) => {}
                            }
                        }
                        raster.update_view(&self.queue, view);
                        return;
                    }
                    if self.viewport_pending.take().is_some() {
                        self.viewport_worker.cancel();
                    }
                    match source.refresh_deferred(raster, &self.device, &self.queue, view) {
                        Ok(uploaded) => {
                            self.raster_region_error = None;
                            if uploaded {
                                self.upload_completions.track_submitted(&self.queue);
                            }
                        }
                        Err(error) => {
                            self.raster_region_error = Some(format!("Image region unavailable: {error}"));
                        }
                    }
                }
            }
            raster.update_view(&self.queue, view);
        }
    }

    pub(crate) fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            // A later nonzero resize supplies the current desired viewport.
            // Do not retry obsolete dimensions while the window is minimized.
            self.model_resize_retry = None;
            return;
        }
        let max_dim = self.device.limits().max_texture_dimension_2d.max(1);
        let size = PhysicalSize::new(size.width.clamp(1, max_dim), size.height.clamp(1, max_dim));
        // Admit the replacement depth attachment before changing the surface.
        // A refused resize must preserve the current model and compatible target.
        if self.model_active {
            if let Some(glb) = self.glb.as_mut() {
                if let Err(error) = glb.resize([size.width, size.height]) {
                    log::debug!("GLB viewport resize deferred: {error}");
                    self.model_resize_retry = matches!(error, glb_view::ViewError::Memory(_))
                        .then(|| (size, Instant::now() + Duration::from_millis(250)));
                    return;
                }
            } else if let Some(model) = self.model.as_mut() {
                if let Err(error) = model.resize(&self.device, [size.width, size.height]) {
                    log::debug!("model viewport resize deferred; retaining previous viewport: {error}");
                    self.model_resize_retry = matches!(error, rrrah_gpu::ModelUploadError::Memory(_))
                        .then(|| (size, Instant::now() + Duration::from_millis(250)));
                    return;
                }
            }
        }
        self.model_resize_retry = None;
        self.size = size;
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        self.filmstrip
            .resize(&self.queue, [size.width as f32, size.height as f32]);
    }

    pub(crate) fn render(&mut self, draw_strip: bool, draw_panel: bool) -> Option<FrameSubmitTimings> {
        let total_started = Instant::now();
        let surface_acquire_started = Instant::now();
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                self.window.request_redraw();
                return None;
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.window.request_redraw();
                return None;
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                log::debug!("viewer surface acquisition deferred: occluded");
                return None;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                log::warn!("viewer surface acquisition rejected by validation");
                return None;
            }
        };
        let surface_acquire = surface_acquire_started.elapsed();
        let frame_encode_started = Instant::now();
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Rrrah frame encoder"),
            });
        if self.model_active {
            if let Some(glb) = &self.glb {
                if let Err(error) = glb.encode(
                    &mut encoder,
                    &view,
                    wgpu::Color {
                        r: 0.012,
                        g: 0.014,
                        b: 0.018,
                        a: 1.,
                    },
                ) {
                    log::warn!("GLB frame rejected: {error}");
                    return None;
                }
            } else if let Some(model) = &self.model {
                model.encode(&mut encoder, &view);
            }
        } else if self.raster_active {
            if let Some(raster) = &self.raster {
                raster.encode(&mut encoder, &view);
            }
        } else if let Some(renderer) = &self.renderer {
            renderer.encode(&mut encoder, &view);
        } else {
            let _clear = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Rrrah empty viewport"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.012,
                            g: 0.014,
                            b: 0.018,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        if draw_strip {
            self.filmstrip.encode(&mut encoder, &view);
        }
        if draw_panel {
            if let Some(panel) = &self.edit_panel_renderer {
                panel.encode(&mut encoder, &view);
            }
        }
        let command_buffer = encoder.finish();
        let frame_encode = frame_encode_started.elapsed();
        let queue_submit_started = Instant::now();
        let mut resources = rrrah_gpu::GpuResourceLease::default();
        if self.model_active {
            if let Some(glb) = &self.glb {
                resources.extend(glb.resource_lease());
            } else if let Some(model) = &self.model {
                resources.extend(model.resource_lease());
            }
        } else if self.raster_active {
            if let Some(raster) = &self.raster {
                resources.extend(raster.resource_lease());
            }
        } else if let Some(renderer) = &self.renderer {
            resources.extend(renderer.resource_lease());
        }
        if draw_strip {
            resources.extend(self.filmstrip.resource_lease());
        }
        self.queue.submit([command_buffer]);
        if !resources.is_empty() {
            resources.retain_until_complete(&self.queue);
        }
        self.upload_completions.track_submitted(&self.queue);
        let queue_submit = queue_submit_started.elapsed();
        let present_request_started = Instant::now();
        self.window.pre_present_notify();
        self.queue.present(output);
        #[cfg(debug_assertions)]
        {
            self.presented_frames = self.presented_frames.saturating_add(1);
        }
        let present_request = present_request_started.elapsed();
        Some(FrameSubmitTimings {
            surface_acquire,
            frame_encode,
            queue_submit,
            present_request,
            total: total_started.elapsed(),
        })
    }

    pub(crate) fn render_library(&mut self, library: &mut rrrah_manager::LibrarySession) {
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                self.window.request_redraw();
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.window.request_redraw();
                return;
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                log::debug!("library surface acquisition deferred: occluded");
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                log::warn!("library surface acquisition rejected by validation");
                return;
            }
        };
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Rrrah library frame encoder"),
            });
        library.render_into(
            &self.device,
            &self.queue,
            &mut encoder,
            &view,
            (self.config.width, self.config.height),
        );
        self.queue.submit([encoder.finish()]);
        self.upload_completions.track_submitted(&self.queue);
        self.window.pre_present_notify();
        self.queue.present(output);
        #[cfg(debug_assertions)]
        {
            self.presented_frames = self.presented_frames.saturating_add(1);
        }
    }
}

// The portable default (8192) can be lower than the selected adapter's
// capability. Request its actual 2D extent; upload byte budgets still apply.
pub(crate) fn viewer_device_limits(supported: &wgpu::Limits) -> wgpu::Limits {
    wgpu::Limits {
        max_texture_dimension_2d: supported.max_texture_dimension_2d,
        max_buffer_size: supported.max_buffer_size.min(2 * 1024 * 1024 * 1024),
        ..Default::default()
    }
}

pub(crate) fn select_viewer_surface(
    capabilities: &wgpu::SurfaceCapabilities,
    hdr: bool,
) -> anyhow::Result<(wgpu::TextureFormat, wgpu::SurfaceColorSpace)> {
    if hdr {
        let supported = capabilities.format_capabilities.iter().any(|entry| {
            entry.format == wgpu::TextureFormat::Rgba16Float
                && entry
                    .color_spaces
                    .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
        });
        anyhow::ensure!(
            supported,
            "HDR surface requires RGBA16Float with ExtendedSrgbLinear support"
        );
        Ok((
            wgpu::TextureFormat::Rgba16Float,
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        ))
    } else {
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .or_else(|| capabilities.formats.first().copied())
            .context("surface has no compatible formats")?;
        Ok((format, wgpu::SurfaceColorSpace::Auto))
    }
}
