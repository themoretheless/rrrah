#![allow(clippy::match_same_arms, clippy::needless_pass_by_value)]
use std::{collections::HashSet, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use winit::window::Window;

use super::{MAX_RESIDENT_TEXTURES, ManagerApp, Mode};
use crate::{duplicates::DuplicateReview, gpu::GridRenderer, layout::Metrics, thumbs::ThumbJob, ui};

pub(crate) struct GpuContext {
    pub(crate) _instance: wgpu::Instance,
    pub(crate) surface: wgpu::Surface<'static>,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) config: wgpu::SurfaceConfiguration,
}

impl GpuContext {
    pub(super) fn new(display: winit::event_loop::OwnedDisplayHandle, window: Arc<Window>) -> Result<Self> {
        let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display));
        rrrah_gpu::GpuBackend::Auto
            .configure(&mut descriptor)
            .context("configure GPU backend")?;
        let instance = wgpu::Instance::new(descriptor);
        let surface = instance
            .create_surface(window.clone())
            .context("create wgpu surface")?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .context("no GPU adapter for the library window")?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .context("request library device")?;
        let capabilities = surface.get_capabilities(&adapter);
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .or_else(|| capabilities.formats.first().copied())
            .context("library surface reports no supported formats")?;
        let size = window.inner_size().max(winit::dpi::PhysicalSize::new(1, 1));
        let alpha_mode = capabilities
            .alpha_modes
            .first()
            .copied()
            .context("library surface reports no supported alpha modes")?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            view_formats: vec![],
            alpha_mode,
            width: size.width,
            height: size.height,
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        Ok(Self {
            _instance: instance,
            surface,
            device,
            queue,
            config,
        })
    }

    pub(super) fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }
}

impl ManagerApp {
    pub(crate) fn schedule_thumbnails(&mut self) {
        let visible = self.visible_indices();
        let visible_uuids: HashSet<String> = visible
            .iter()
            .filter_map(|&index| self.state.assets.get(index).map(|asset| asset.uuid.clone()))
            .collect();
        self.thumbs.set_desired(visible_uuids.clone());
        self.requested.retain(|uuid| visible_uuids.contains(uuid));
        for index in visible {
            let Some(asset) = self.state.assets.get(index) else {
                continue;
            };
            let uuid = asset.uuid.clone();
            if self.textures.contains_key(&uuid)
                || self.requested.contains(&uuid)
                || self.thumb_failed.contains(&uuid)
            {
                continue;
            }
            let Some(path) = self.state.asset_path(index) else {
                continue;
            };
            self.requested.insert(uuid.clone());
            self.thumbs.submit(ThumbJob { uuid, path });
        }
    }

    pub(crate) fn drain_thumbnails_on(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut GridRenderer,
    ) -> bool {
        let mut changed = false;
        while let Some(thumbnail) = self.thumbs.try_recv() {
            let id = renderer.upload(device, queue, thumbnail.width, thumbnail.height, &thumbnail.rgba);
            self.textures.insert(thumbnail.uuid.clone(), id);
            self.order.push_back(thumbnail.uuid.clone());
            self.requested.remove(&thumbnail.uuid);
            changed = true;
            while self.order.len() > MAX_RESIDENT_TEXTURES {
                if let Some(old) = self.order.pop_front()
                    && let Some(id) = self.textures.remove(&old)
                {
                    renderer.remove(id);
                }
            }
        }
        while let Some(uuid) = self.thumbs.try_recv_failure() {
            self.requested.remove(&uuid);
            self.thumb_failed.insert(uuid);
            changed = true;
        }
        changed
    }

    /// UUIDs and paths of the current split-screen pair or full-size lightbox asset.
    pub(crate) fn current_preview_sources(&self) -> Vec<(String, Option<PathBuf>)> {
        match &self.mode {
            Mode::Duplicates(review) => review
                .current_pair()
                .map(|pair| {
                    vec![
                        (pair.left.uuid, pair.left_path),
                        (pair.right.uuid, pair.right_path),
                    ]
                })
                .unwrap_or_default(),
            Mode::Lightbox => self
                .state
                .selected_asset()
                .map(|asset| vec![(asset.uuid.clone(), self.state.asset_path(self.state.selected))])
                .unwrap_or_default(),
            Mode::Browse if self.state.is_lane_view() => self
                .lane_review
                .as_ref()
                .and_then(DuplicateReview::current_pair)
                .map(|pair| {
                    vec![
                        (pair.left.uuid, pair.left_path),
                        (pair.right.uuid, pair.right_path),
                    ]
                })
                .unwrap_or_default(),
            Mode::Browse | Mode::Edit(_) => {
                if !self.state.is_lane_view() && self.active_browse_preview_rect().is_some() {
                    self.state
                        .selected_asset()
                        .map(|asset| vec![(asset.uuid.clone(), self.state.asset_path(self.state.selected))])
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Keeps the preview texture cache in sync with the current pair: drops
    /// stale previews, requests missing ones and remembers undecodable files.
    pub(crate) fn sync_duplicate_previews(&mut self, renderer: &mut GridRenderer) {
        let sources = self.current_preview_sources();
        let desired: HashSet<String> = sources.iter().map(|(uuid, _)| uuid.clone()).collect();
        self.previews.set_desired(desired.clone());
        let stale: Vec<String> = self
            .preview_textures
            .keys()
            .filter(|uuid| !desired.contains(*uuid))
            .cloned()
            .collect();
        for uuid in stale {
            if let Some(id) = self.preview_textures.remove(&uuid) {
                renderer.remove(id);
            }
        }
        if sources.is_empty() {
            self.preview_requested.clear();
            self.preview_failed.clear();
            return;
        }
        self.preview_requested.retain(|uuid| desired.contains(uuid));
        self.preview_failed.retain(|uuid| desired.contains(uuid));
        for (uuid, path) in sources {
            if self.preview_textures.contains_key(&uuid)
                || self.preview_requested.contains(&uuid)
                || self.preview_failed.contains(&uuid)
            {
                continue;
            }
            let Some(path) = path else {
                self.preview_failed.insert(uuid);
                continue;
            };
            self.preview_requested.insert(uuid.clone());
            self.previews.submit(ThumbJob { uuid, path });
        }
    }

    /// Uploads finished split-screen previews and records failures. Results
    /// for a pair that is no longer shown are discarded.
    pub(crate) fn drain_previews_on(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut GridRenderer,
    ) -> bool {
        let desired: HashSet<String> = self
            .current_preview_sources()
            .into_iter()
            .map(|(uuid, _)| uuid)
            .collect();
        let mut changed = false;
        while let Some(thumbnail) = self.previews.try_recv() {
            self.preview_requested.remove(&thumbnail.uuid);
            if !desired.contains(&thumbnail.uuid) {
                continue;
            }
            if let Some(old) = self.preview_textures.remove(&thumbnail.uuid) {
                renderer.remove(old);
            }
            let id = renderer.upload(device, queue, thumbnail.width, thumbnail.height, &thumbnail.rgba);
            self.preview_textures.insert(thumbnail.uuid.clone(), id);
            self.preview_failed.remove(&thumbnail.uuid);
            changed = true;
        }
        while let Some(uuid) = self.previews.try_recv_failure() {
            self.preview_requested.remove(&uuid);
            if desired.contains(&uuid) && self.preview_failed.insert(uuid) {
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn clear_duplicate_previews(&mut self) {
        if let Some(renderer) = self.renderer.as_mut() {
            for (_, id) in self.preview_textures.drain() {
                renderer.remove(id);
            }
        } else {
            self.preview_textures.clear();
        }
        self.preview_requested.clear();
        self.preview_failed.clear();
        self.duplicate_hover = None;
    }

    pub(crate) fn render(&mut self) {
        let (Some(gpu), Some(mut renderer)) = (self.gpu.take(), self.renderer.take()) else {
            return;
        };
        let frame = match gpu.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                frame
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                self.gpu = Some(gpu);
                self.renderer = Some(renderer);
                return;
            }
            other => {
                log::debug!("library surface unavailable: {other:?}");
                self.gpu = Some(gpu);
                self.renderer = Some(renderer);
                return;
            }
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Library frame"),
            });
        self.renderer = Some(renderer);
        self.render_into(
            &gpu.device,
            &gpu.queue,
            &mut encoder,
            &view,
            (gpu.config.width, gpu.config.height),
        );
        renderer = if let Some(renderer) = self.renderer.take() {
            renderer
        } else {
            self.gpu = Some(gpu);
            return;
        };
        gpu.queue.submit([encoder.finish()]);
        frame.present();
        self.gpu = Some(gpu);
        self.renderer = Some(renderer);
        self.frames += 1;
        if self.cli.frames > 0
            && self.frames >= self.cli.frames
            && let Some(window) = &self.window
        {
            window.request_redraw();
        }
    }

    pub(crate) fn render_into(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        size_px: (u32, u32),
    ) {
        let Some(mut renderer) = self.renderer.take() else {
            return;
        };
        let viewport = self.logical_viewport(size_px.0, size_px.1);
        self.metrics = Metrics::compute_with_tile_min(viewport, self.settings.tile_size.min_width());
        let duplicate_active = matches!(self.mode, Mode::Duplicates(_));
        let lightbox_active = matches!(self.mode, Mode::Lightbox);
        if !duplicate_active && !lightbox_active {
            self.schedule_thumbnails();
        }
        self.drain_thumbnails_on(device, queue, &mut renderer);
        self.sync_duplicate_previews(&mut renderer);
        self.drain_previews_on(device, queue, &mut renderer);
        let (editor, duplicates, textures) = match &self.mode {
            Mode::Edit(editor) => (Some(editor.as_ref()), None, &self.textures),
            Mode::Duplicates(review) => (None, Some(review.as_ref()), &self.preview_textures),
            Mode::Lightbox => (None, None, &self.textures),
            Mode::Browse => (None, None, &self.textures),
        };
        let modal_open = self.settings_modal.is_some();
        ui::build(
            &mut renderer,
            &ui::UiInput {
                state: &self.state,
                metrics: &self.metrics,
                textures,
                hover: if modal_open
                    || self.header_settings_hover
                    || duplicate_active
                    || lightbox_active
                    || self
                        .active_inline_review_rect()
                        .is_some_and(|rect| rect.contains(self.cursor))
                    || self
                        .active_browse_preview_rect()
                        .is_some_and(|rect| rect.contains(self.cursor))
                {
                    None
                } else {
                    self.hover
                },
                hover_lane: if modal_open || duplicate_active || lightbox_active || !self.state.is_lane_view()
                {
                    None
                } else {
                    self.hover_lane
                },
                editor,
                duplicates,
                failed_previews: &self.preview_failed,
                duplicate_hover: if !modal_open
                    && (duplicate_active || self.active_inline_review_rect().is_some())
                {
                    self.duplicate_hover
                } else {
                    None
                },
                lightbox: lightbox_active,
                lane_review: if duplicate_active || lightbox_active || !self.state.is_lane_view() {
                    None
                } else {
                    self.lane_review.as_ref()
                },
                preview_textures: &self.preview_textures,
                settings: &self.settings,
                settings_modal: self.settings_modal.as_ref(),
                settings_hover: self.settings_hover,
                header_settings_hover: self.header_settings_hover,
                catalog_label: &self.catalog_label,
                settings_path_label: &self.settings_path_label,
            },
        );
        renderer.encode(device, queue, encoder, view);
        self.renderer = Some(renderer);
    }
}
