#![allow(
    clippy::assigning_clones,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use rrrah_catalog::Catalog;
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::PhysicalKey,
    window::{Window, WindowId},
};

use super::{GpuContext, ManagerApp, Mode, editor_for_selected};
use crate::{
    Cli, default_settings_path,
    gpu::GridRenderer,
    jobs::{DuplicateTarget, SimilarTarget, Wakeup},
    layout::{Metrics, SettingsLayout, duplicate_layout_in, header_settings_button},
    settings::AppSettings,
    state::LibraryState,
};

impl ApplicationHandler for ManagerApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let title = if self.catalog.is_read_only() {
            "Rrrah — Library (Read-Only Backup)"
        } else {
            "Rrrah — Library"
        };
        let attributes = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(
                f64::from(self.cli.width),
                f64::from(self.cli.height),
            ))
            .with_min_inner_size(LogicalSize::new(900.0, 600.0));
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::error!("library window creation failed: {error}");
                event_loop.exit();
                return;
            }
        };
        let gpu = match GpuContext::new(event_loop.owned_display_handle(), window.clone()) {
            Ok(gpu) => gpu,
            Err(error) => {
                log::error!("library GPU initialization failed: {error:#}");
                event_loop.exit();
                return;
            }
        };
        self.scale_factor = (window.scale_factor() as f32).max(1.0);
        let viewport = self.logical_viewport(gpu.config.width, gpu.config.height);
        let renderer = GridRenderer::new(&gpu.device, &gpu.queue, gpu.config.format, viewport);
        window.set_visible(true);
        window.focus_window();
        self.metrics = Metrics::compute_with_tile_min(viewport, self.settings.tile_size.min_width());
        let max_scroll = self.grid_max_scroll();
        self.state.scroll = self.state.scroll.clamp(0.0, max_scroll);
        if self.cli.edit
            && !self.catalog.is_read_only()
            && !matches!(self.mode, Mode::Duplicates(_))
            && let Some(editor) = editor_for_selected(&self.state)
        {
            self.mode = Mode::Edit(Box::new(editor));
        }
        self.gpu = Some(gpu);
        self.renderer = Some(renderer);
        self.window = Some(window);
        self.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                let size_px = if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size.width, size.height);
                    Some((gpu.config.width, gpu.config.height))
                } else {
                    None
                };
                if let Some((w, h)) = size_px {
                    let viewport = self.logical_viewport(w, h);
                    if let (Some(gpu), Some(renderer)) = (self.gpu.as_ref(), self.renderer.as_mut()) {
                        renderer.resize(&gpu.queue, viewport);
                    }
                    self.metrics =
                        Metrics::compute_with_tile_min(viewport, self.settings.tile_size.min_width());
                }
                self.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale_factor = (scale_factor as f32).max(1.0);
                if let Some((w, h)) = self.gpu.as_ref().map(|gpu| (gpu.config.width, gpu.config.height)) {
                    let viewport = self.logical_viewport(w, h);
                    if let (Some(gpu), Some(renderer)) = (self.gpu.as_ref(), self.renderer.as_mut()) {
                        renderer.resize(&gpu.queue, viewport);
                    }
                    self.metrics =
                        Metrics::compute_with_tile_min(viewport, self.settings.tile_size.min_width());
                }
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => self.render(),
            other => self.handle_input_event(&other),
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        let visual_changed = self.drain_visual_hashes();
        let jobs_changed = self.drain_background_jobs();
        if visual_changed || jobs_changed {
            self.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.cli.frames > 0 && self.frames >= self.cli.frames {
            event_loop.exit();
            return;
        }
        let visual_changed = self.drain_visual_hashes();
        let jobs_changed = self.drain_background_jobs();
        event_loop.set_control_flow(ControlFlow::Wait);
        // Thumbnails, split-screen previews, and background catalog jobs push
        // wakeup events directly through `EventLoopProxy`; only redraw when
        // new state arrived or explicit `--frames` capture requires more frames.
        if visual_changed || jobs_changed || (self.cli.frames > 0 && self.frames < self.cli.frames) {
            self.request_redraw();
        }
    }
}

impl ManagerApp {
    pub(crate) fn handle_input_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self.scale_factor.max(1.0);
                self.cursor = [position.x as f32 / scale, position.y as f32 / scale];
                if self.settings_modal.is_some() {
                    let next_settings_hover =
                        SettingsLayout::compute(self.metrics.viewport).hit_test(self.cursor);
                    if next_settings_hover != self.settings_hover
                        || self.hover.is_some()
                        || self.hover_lane.is_some()
                        || self.duplicate_hover.is_some()
                        || self.header_settings_hover
                    {
                        self.settings_hover = next_settings_hover;
                        self.hover = None;
                        self.hover_lane = None;
                        self.duplicate_hover = None;
                        self.header_settings_hover = false;
                        self.request_redraw();
                    }
                    return;
                }
                let header_settings_hover = header_settings_button(self.metrics.header).contains(self.cursor);
                let duplicate_active = matches!(self.mode, Mode::Duplicates(_));
                let lightbox_active = matches!(self.mode, Mode::Lightbox);
                let inline_review_rect = self.active_inline_review_rect();
                let over_inline_review = inline_review_rect.is_some_and(|rect| rect.contains(self.cursor));
                let over_browse_preview = self
                    .active_browse_preview_rect()
                    .is_some_and(|rect| rect.contains(self.cursor));
                let hover = if header_settings_hover
                    || duplicate_active
                    || lightbox_active
                    || over_inline_review
                    || over_browse_preview
                {
                    None
                } else {
                    self.grid_tile_at(self.cursor)
                };
                let hover_lane = if !header_settings_hover
                    && !duplicate_active
                    && !lightbox_active
                    && self.state.is_lane_view()
                    && !over_inline_review
                {
                    self.metrics.lanes_layout(&self.state.lane_specs()).lane_at(
                        self.cursor,
                        self.lanes_rect(),
                        self.state.scroll,
                    )
                } else {
                    None
                };
                let duplicate_hover = if duplicate_active {
                    self.metrics.duplicate_layout().action_at(self.cursor)
                } else if let Some(review_rect) = inline_review_rect {
                    duplicate_layout_in(review_rect).action_at(self.cursor)
                } else {
                    None
                };
                if hover != self.hover
                    || hover_lane != self.hover_lane
                    || duplicate_hover != self.duplicate_hover
                    || header_settings_hover != self.header_settings_hover
                {
                    self.hover = hover;
                    self.hover_lane = hover_lane;
                    self.duplicate_hover = duplicate_hover;
                    self.header_settings_hover = header_settings_hover;
                    self.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let scale = self.scale_factor.max(1.0);
                let (delta_y, vertical) = match delta {
                    MouseScrollDelta::LineDelta(_, y) => (y * 90.0, *y != 0.0),
                    MouseScrollDelta::PixelDelta(position) => (position.y as f32 / scale, position.y != 0.0),
                };
                self.handle_wheel(delta_y, vertical);
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => self.handle_click(self.cursor),
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::HoveredFile(path) => {
                if self.catalog.is_read_only() {
                    self.state.message = "READ-ONLY BACKUP: CANNOT ADD FOLDER".to_owned();
                } else {
                    self.state.message = format!("DROP TO ADD FOLDER: {}", path.display());
                }
                self.request_redraw();
            }
            WindowEvent::DroppedFile(path) => {
                self.add_folder_from_path(path.clone());
                self.request_redraw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed
                    && let PhysicalKey::Code(code) = event.physical_key
                {
                    self.handle_key(code, event.text.as_deref());
                }
            }
            _ => {}
        }
    }

    pub(crate) fn start_background_tasks(&mut self, startup_folders: Vec<PathBuf>) {
        let read_only = self.catalog.is_read_only();
        if !startup_folders.is_empty() && !read_only {
            self.busy_folder = Some("SCANNING STARTUP FOLDERS...".to_owned());
            for folder in startup_folders {
                self.jobs.scan_folder(folder, true);
            }
        }
        let sim_opts = self.similar_options();
        self.busy_duplicates = true;
        self.busy_similar = Some("COMPUTING SIMILAR...".to_owned());
        self.busy_similar_options = Some(sim_opts);
        self.refresh_busy_status();
        let _ = self
            .jobs
            .submit_duplicates(!read_only, DuplicateTarget::CacheOnly);
        if !read_only {
            self.jobs.discover_missing_visual();
        }
        let _ = self.jobs.submit_similar(sim_opts, SimilarTarget::CacheOnly);
    }
}

pub(crate) fn run_window(
    cli: Cli,
    catalog: Catalog,
    state: LibraryState,
    startup_folders: Vec<PathBuf>,
    catalog_path: &Path,
) -> Result<()> {
    let event_loop = EventLoop::<()>::with_user_event()
        .build()
        .context("create library event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut state = state;
    state.scroll = cli.scroll.max(0.0);
    let wakeup = Wakeup::new(event_loop.create_proxy());
    let mut app = ManagerApp::new_with_wakeup(cli, catalog, state, wakeup);
    let settings_path = default_settings_path();
    let loaded_settings = settings_path
        .as_deref()
        .map(AppSettings::load)
        .unwrap_or_default();
    app.apply_persisted_settings(loaded_settings, settings_path, catalog_path);
    let read_only = app.catalog.is_read_only();
    app.start_background_tasks(startup_folders);
    let res = event_loop.run_app(&mut app).context("run library window");
    if !read_only {
        app.flush_visual_hashes_sync_on_exit();
    }
    res?;
    Ok(())
}
