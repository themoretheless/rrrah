mod input;
mod review;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use rrrah_catalog::{
    Catalog, SimilarSearchOptions, StoredGradientFeatures, StoredLocalFeatures, StoredPhashFeatures,
    StoredRankFeatures, StoredVisualHash, TagPolicy, project,
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{ModifiersState, PhysicalKey},
    window::{Window, WindowId},
};

use crate::{
    Cli, default_settings_path,
    duplicates::{DuplicateReview, ReviewKind, SystemTrash, TrashSink},
    edit::{Editor, EditorSeed},
    gpu::{GridRenderer, TextureId},
    jobs::{BackgroundJobs, DuplicateTarget, SimilarTarget, Wakeup},
    layout::{
        DuplicateAction, GRID_PADDING, Metrics, Rect, SettingsHit, SettingsLayout, duplicate_layout_in,
        header_settings_button,
    },
    settings::{AppSettings, SettingsModal},
    state::{self, LibraryState},
    thumbs::{THUMB_EDGE, ThumbJob, ThumbService},
    ui,
    visual_dedup::VisualHashService,
};

/// Resident thumbnail textures; older ones are dropped and re-decoded later.
pub(crate) const MAX_RESIDENT_TEXTURES: usize = 512;
pub(crate) const THUMBNAIL_WORKERS: usize = 4;
/// Longest edge of the split-screen duplicate previews. Larger than grid
/// thumbnails so differences (and metadata) are easy to judge.
pub(crate) const PREVIEW_EDGE: u32 = 1600;
pub(crate) const PREVIEW_WORKERS: usize = 2;

/// The editor seeds from the selected catalog row, so a save only touches what
/// the user can see.
pub(crate) fn editor_for_selected(state: &LibraryState) -> Option<Editor> {
    let asset = state.selected_asset()?;
    Some(Editor::new(&EditorSeed {
        asset_id: asset.id,
        uuid: asset.uuid.clone(),
        filename: asset
            .original_filename
            .clone()
            .unwrap_or_else(|| asset.rel_path.clone()),
        year: asset.year,
        city: asset.city.clone(),
        favorite: asset.favorite,
        rating: asset.rating,
    }))
}

/// Applies an editor to the catalog and rewrites the asset's sidecar.
pub fn apply_editor(catalog: &mut Catalog, editor: &Editor) -> Result<()> {
    let year = editor.year_value().map_err(anyhow::Error::msg)?;
    let clear = editor.clear_scope(year);
    catalog.set_year(editor.asset_id, year)?;
    match editor.city_value() {
        Some(city) => catalog.set_city(editor.asset_id, Some(city))?,
        None if clear.city => catalog.set_city(editor.asset_id, None)?,
        None => {}
    }
    if let Some(album) = editor.album_value() {
        catalog.add_album(editor.asset_id, album, "")?;
    }
    if let Some(keyword) = editor.keyword_value() {
        catalog.add_keyword(editor.asset_id, keyword)?;
    }
    catalog.set_favorite(editor.asset_id, editor.favorite)?;
    catalog.set_rating(editor.asset_id, editor.rating)?;
    project::write_tags(catalog, editor.asset_id, &TagPolicy::default(), clear)?;
    catalog.refresh_content_hash(editor.asset_id)?;
    Ok(())
}

pub(crate) struct GpuContext {
    pub(crate) _instance: wgpu::Instance,
    pub(crate) surface: wgpu::Surface<'static>,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) config: wgpu::SurfaceConfiguration,
}

impl GpuContext {
    fn new(display: winit::event_loop::OwnedDisplayHandle, window: Arc<Window>) -> Result<Self> {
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
            .unwrap_or(capabilities.formats[0]);
        let size = window.inner_size().max(winit::dpi::PhysicalSize::new(1, 1));
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            view_formats: vec![],
            alpha_mode: capabilities.alpha_modes[0],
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

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }
}

pub(crate) struct ManagerApp {
    pub(crate) cli: Cli,
    pub(crate) catalog: Catalog,
    pub(crate) state: LibraryState,
    pub(crate) window: Option<Arc<Window>>,
    pub(crate) gpu: Option<GpuContext>,
    pub(crate) renderer: Option<GridRenderer>,
    pub(crate) thumbs: ThumbService,
    pub(crate) textures: HashMap<String, TextureId>,
    pub(crate) order: VecDeque<String>,
    pub(crate) requested: HashSet<String>,
    pub(crate) hover: Option<usize>,
    pub(crate) hover_lane: Option<usize>,
    /// Large split-screen previews for the duplicate review; kept separate
    /// from the 512-entry grid thumbnail cache.
    pub(crate) previews: ThumbService,
    pub(crate) preview_textures: HashMap<String, TextureId>,
    pub(crate) preview_requested: HashSet<String>,
    pub(crate) preview_failed: HashSet<String>,
    pub(crate) duplicate_hover: Option<DuplicateAction>,
    pub(crate) visual_dedup: VisualHashService,
    pub(crate) pending_visual_hashes: Vec<StoredVisualHash>,
    pub(crate) pending_local_features: Vec<StoredLocalFeatures>,
    pub(crate) pending_gradient_features: Vec<StoredGradientFeatures>,
    pub(crate) pending_phash_features: Vec<StoredPhashFeatures>,
    pub(crate) pending_rank_features: Vec<StoredRankFeatures>,
    pub(crate) visual_since_refresh: usize,
    pub(crate) jobs: BackgroundJobs,
    pub(crate) pending_review_dup_seq: Option<u64>,
    pub(crate) pending_review_sim_seq: Option<u64>,
    pub(crate) lane_review: Option<DuplicateReview>,
    pub(crate) busy_duplicates: bool,
    pub(crate) busy_similar: Option<String>,
    pub(crate) busy_similar_options: Option<SimilarSearchOptions>,
    pub(crate) busy_folder: Option<String>,
    pub(crate) editor_saving: bool,
    pub(crate) settings: AppSettings,
    pub(crate) settings_path: Option<PathBuf>,
    pub(crate) settings_modal: Option<SettingsModal>,
    pub(crate) settings_hover: Option<SettingsHit>,
    pub(crate) header_settings_hover: bool,
    pub(crate) catalog_label: String,
    pub(crate) settings_path_label: String,
    /// Files removed from the duplicate review go here (OS Trash in the app,
    /// a directory or fake sink in tests).
    pub(crate) trash: Box<dyn TrashSink>,
    pub(crate) cursor: [f32; 2],
    pub(crate) scale_factor: f32,
    pub(crate) metrics: Metrics,
    pub(crate) frames: u32,
    pub(crate) mode: Mode,
    pub(crate) modifiers: ModifiersState,
}

#[derive(Debug)]
pub(crate) enum Mode {
    Browse,
    Lightbox,
    Edit(Box<Editor>),
    Duplicates(Box<DuplicateReview>),
}

impl ManagerApp {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(cli: Cli, catalog: Catalog, state: LibraryState) -> Self {
        Self::new_with_wakeup(cli, catalog, state, Wakeup::none())
    }

    pub(crate) fn new_with_wakeup(
        cli: Cli,
        catalog: Catalog,
        mut state: LibraryState,
        wakeup: Wakeup,
    ) -> Self {
        let metrics = Metrics::compute([cli.width as f32, cli.height as f32]);
        let mode = if cli.duplicates {
            match DuplicateReview::load(&catalog) {
                Ok(review) => {
                    state.set_duplicate_groups(review.group_count() as u64);
                    Mode::Duplicates(Box::new(review))
                }
                Err(error) => {
                    log::warn!("duplicate scan failed: {error:#}");
                    state.message = format!("DUPLICATE SCAN FAILED: {error}");
                    Mode::Browse
                }
            }
        } else {
            Mode::Browse
        };
        let jobs = BackgroundJobs::spawn(catalog.clone(), wakeup.clone());
        let mut app = Self {
            cli,
            catalog,
            state,
            window: None,
            gpu: None,
            renderer: None,
            thumbs: ThumbService::spawn_with_wakeup(THUMBNAIL_WORKERS, THUMB_EDGE, wakeup.clone()),
            textures: HashMap::new(),
            order: VecDeque::new(),
            requested: HashSet::new(),
            hover: None,
            hover_lane: None,
            previews: ThumbService::spawn_with_wakeup(PREVIEW_WORKERS, PREVIEW_EDGE, wakeup.clone()),
            preview_textures: HashMap::new(),
            preview_requested: HashSet::new(),
            preview_failed: HashSet::new(),
            duplicate_hover: None,
            visual_dedup: VisualHashService::spawn_with_wakeup(wakeup),
            pending_visual_hashes: Vec::new(),
            pending_local_features: Vec::new(),
            pending_gradient_features: Vec::new(),
            pending_phash_features: Vec::new(),
            pending_rank_features: Vec::new(),
            visual_since_refresh: 0,
            jobs,
            pending_review_dup_seq: None,
            pending_review_sim_seq: None,
            lane_review: None,
            busy_duplicates: false,
            busy_similar: None,
            busy_similar_options: None,
            busy_folder: None,
            editor_saving: false,
            settings: AppSettings::default(),
            settings_path: None,
            settings_modal: None,
            settings_hover: None,
            header_settings_hover: false,
            catalog_label: "MEMORY / TEST".to_owned(),
            settings_path_label: "SESSION ONLY".to_owned(),
            trash: Box::new(SystemTrash),
            cursor: [0.0, 0.0],
            scale_factor: 1.0,
            metrics,
            frames: 0,
            mode,
            modifiers: ModifiersState::default(),
        };
        if matches!(app.mode, Mode::Browse) && app.state.is_lane_view() {
            app.rebuild_lane_review();
        }
        app
    }

    pub(crate) fn apply_persisted_settings(
        &mut self,
        settings: AppSettings,
        settings_path: Option<PathBuf>,
        catalog_path: &Path,
    ) {
        self.catalog_label = catalog_path.to_string_lossy().into_owned();
        self.settings_path_label = settings_path
            .as_ref()
            .map_or_else(|| "SESSION ONLY".to_owned(), |p| p.to_string_lossy().into_owned());
        self.settings_path = settings_path;
        self.settings = settings.sanitized();
        self.state.similar_options = self.settings.similar_options();
        self.recompute_metrics_preserve_viewport();
    }

    pub(crate) fn recompute_metrics_preserve_viewport(&mut self) {
        let viewport = match &self.gpu {
            Some(gpu) => self.logical_viewport(gpu.config.width, gpu.config.height),
            None => self.metrics.viewport,
        };
        self.metrics = Metrics::compute_with_tile_min(viewport, self.settings.tile_size.min_width());
    }

    pub(crate) fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    pub(crate) fn logical_viewport(&self, physical_width: u32, physical_height: u32) -> [f32; 2] {
        let scale = self.scale_factor.max(1.0);
        [
            (physical_width as f32 / scale).max(1.0),
            (physical_height as f32 / scale).max(1.0),
        ]
    }

    pub(crate) fn lanes_rect(&self) -> Rect {
        self.metrics.lanes_split().lanes_rect
    }

    pub(crate) fn browse_grid_metrics(&self) -> Metrics {
        self.metrics
            .browse_split_with_preview(self.settings.show_browse_preview)
            .grid
    }

    pub(crate) fn active_browse_preview_rect(&self) -> Option<Rect> {
        if matches!(self.mode, Mode::Browse | Mode::Edit(_))
            && !self.state.is_lane_view()
            && self.state.selected_asset().is_some()
        {
            self.metrics
                .browse_split_with_preview(self.settings.show_browse_preview)
                .preview_rect
        } else {
            None
        }
    }

    pub(crate) fn active_inline_review_rect(&self) -> Option<Rect> {
        if matches!(self.mode, Mode::Browse) && self.state.is_lane_view() && self.lane_review.is_some() {
            self.metrics.lanes_split().review_rect
        } else {
            None
        }
    }

    pub(crate) fn visible_indices(&self) -> Vec<usize> {
        if self.state.is_lane_view() {
            self.metrics
                .lanes_layout(&self.state.lane_specs())
                .visible_indices(self.lanes_rect(), self.state.scroll)
        } else {
            self.browse_grid_metrics()
                .visible_indices(self.state.scroll, self.state.assets.len())
        }
    }

    pub(crate) fn grid_max_scroll(&self) -> f32 {
        if self.state.is_lane_view() {
            self.metrics
                .lanes_layout(&self.state.lane_specs())
                .max_scroll(self.lanes_rect())
        } else {
            self.browse_grid_metrics().max_scroll(self.state.assets.len())
        }
    }

    pub(crate) fn grid_tile_at(&self, point: [f32; 2]) -> Option<usize> {
        if self.state.is_lane_view() {
            self.metrics.lanes_layout(&self.state.lane_specs()).tile_at(
                point,
                self.lanes_rect(),
                self.state.scroll,
            )
        } else {
            self.browse_grid_metrics()
                .tile_at(point, self.state.scroll, self.state.assets.len())
        }
    }

    pub(crate) fn refresh_busy_status(&mut self) {
        self.state.busy_status = if self.editor_saving {
            Some("SAVING TAGS...".to_owned())
        } else if let Some(folder) = &self.busy_folder {
            Some(folder.clone())
        } else if self.state.filter == state::Filter::Duplicates && self.busy_duplicates {
            Some("SCANNING DUPLICATES...".to_owned())
        } else if (self.state.filter == state::Filter::Similar
            || self.pending_review_sim_seq.is_some()
            || matches!(
                self.mode,
                Mode::Duplicates(ref review) if matches!(review.kind(), ReviewKind::Similar(_))
            ))
            && let Some(similar) = &self.busy_similar
        {
            Some(similar.clone())
        } else if self.pending_review_dup_seq.is_some() && self.busy_duplicates {
            Some("SCANNING DUPLICATES...".to_owned())
        } else {
            None
        };
    }

    pub(crate) fn schedule_thumbnails(&mut self) {
        for index in self.visible_indices() {
            let Some(asset) = self.state.assets.get(index) else {
                continue;
            };
            let uuid = asset.uuid.clone();
            if self.textures.contains_key(&uuid) || self.requested.contains(&uuid) {
                continue;
            }
            let Some(path) = self.state.asset_path(index) else {
                continue;
            };
            self.requested.insert(uuid.clone());
            self.thumbs.submit(ThumbJob { uuid, path });
        }
    }

    pub(crate) fn drain_thumbnails(&mut self, gpu: &GpuContext, renderer: &mut GridRenderer) -> bool {
        let mut changed = false;
        while let Some(thumbnail) = self.thumbs.try_recv() {
            let id = renderer.upload(
                &gpu.device,
                &gpu.queue,
                thumbnail.width,
                thumbnail.height,
                &thumbnail.rgba,
            );
            self.textures.insert(thumbnail.uuid.clone(), id);
            self.order.push_back(thumbnail.uuid.clone());
            self.requested.remove(&thumbnail.uuid);
            changed = true;
            while self.order.len() > MAX_RESIDENT_TEXTURES {
                if let Some(old) = self.order.pop_front() {
                    if let Some(id) = self.textures.remove(&old) {
                        renderer.remove(id);
                    }
                }
            }
        }
        while self.thumbs.try_recv_failure().is_some() {}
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
    pub(crate) fn drain_previews(&mut self, gpu: &GpuContext, renderer: &mut GridRenderer) -> bool {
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
            let id = renderer.upload(
                &gpu.device,
                &gpu.queue,
                thumbnail.width,
                thumbnail.height,
                &thumbnail.rgba,
            );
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
        let viewport = self.logical_viewport(gpu.config.width, gpu.config.height);
        self.metrics = Metrics::compute_with_tile_min(viewport, self.settings.tile_size.min_width());
        let duplicate_active = matches!(self.mode, Mode::Duplicates(_));
        let lightbox_active = matches!(self.mode, Mode::Lightbox);
        if !duplicate_active && !lightbox_active {
            self.schedule_thumbnails();
        }
        self.drain_thumbnails(&gpu, &mut renderer);
        self.sync_duplicate_previews(&mut renderer);
        self.drain_previews(&gpu, &mut renderer);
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
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Library frame"),
            });
        renderer.encode(&gpu.device, &gpu.queue, &mut encoder, &view);
        gpu.queue.submit([encoder.finish()]);
        frame.present();
        self.gpu = Some(gpu);
        self.renderer = Some(renderer);
        self.frames += 1;
        if self.cli.frames > 0 && self.frames >= self.cli.frames {
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }

    pub(crate) fn ensure_selected_visible(&mut self) {
        let metrics = self.metrics;
        if self.state.is_lane_view() {
            let lanes_rect = self.lanes_rect();
            let layout = metrics.lanes_layout(&self.state.lane_specs());
            if let Some(tile) = layout.tile_rect(self.state.selected, lanes_rect, self.state.scroll) {
                let header_top = layout
                    .lanes
                    .iter()
                    .find(|l| self.state.selected >= l.start && self.state.selected < l.start + l.len)
                    .map_or(tile.y, |l| {
                        l.screen_section(lanes_rect, self.state.scroll)
                            .map_or_else(|| l.screen_header(lanes_rect, self.state.scroll).y, |s| s.y)
                    });
                let top = header_top.min(tile.y);
                if top < lanes_rect.y + GRID_PADDING {
                    self.state.scroll -= lanes_rect.y + GRID_PADDING - top;
                } else if tile.bottom() > lanes_rect.bottom() - GRID_PADDING {
                    self.state.scroll += tile.bottom() - (lanes_rect.bottom() - GRID_PADDING);
                }
            }
            self.state.scroll = layout.clamp_scroll(self.state.scroll, lanes_rect);
            return;
        }
        let grid_metrics = self.browse_grid_metrics();
        let tile = grid_metrics.tile_rect(self.state.selected, self.state.scroll);
        if tile.y < grid_metrics.grid.y + GRID_PADDING {
            self.state.scroll -= grid_metrics.grid.y + GRID_PADDING - tile.y;
        } else if tile.bottom() > grid_metrics.grid.bottom() - GRID_PADDING {
            self.state.scroll += tile.bottom() - (grid_metrics.grid.bottom() - GRID_PADDING);
        }
        self.state.scroll = grid_metrics.clamp_scroll(self.state.scroll, self.state.assets.len());
    }

    pub(crate) fn open_editor(&mut self) {
        if let Some(editor) = editor_for_selected(&self.state) {
            self.mode = Mode::Edit(Box::new(editor));
            self.request_redraw();
        }
    }

    pub(crate) fn save_editor(&mut self) {
        if self.editor_saving {
            return;
        }
        let editor = match &self.mode {
            Mode::Edit(editor) => (**editor).clone(),
            Mode::Browse | Mode::Lightbox | Mode::Duplicates(_) => return,
        };
        self.editor_saving = true;
        self.refresh_busy_status();
        self.jobs.save_editor(editor);
        self.request_redraw();
    }

    pub(crate) fn add_folder_from_path(&mut self, path: PathBuf) {
        let dir = if path.is_file() {
            path.parent().unwrap_or(&path).to_path_buf()
        } else {
            path
        };
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dir.to_string_lossy().into_owned());
        self.busy_folder = Some(format!("SCANNING FOLDER {name}..."));
        self.refresh_busy_status();
        self.jobs.scan_folder(dir, true);
        self.request_redraw();
    }

    pub(crate) fn pick_and_add_folder(&mut self) {
        if self.jobs.pick_folder() {
            self.state.message = "SELECT A FOLDER...".to_owned();
        }
        self.request_redraw();
    }

    pub(crate) fn set_selected_rating(&mut self, rating: Option<u8>) {
        let Some(asset_id) = self.state.selected_asset().map(|asset| asset.id) else {
            return;
        };
        if let Err(error) = self.catalog.set_rating(asset_id, rating) {
            self.state.message = format!("RATING FAILED: {error}");
            return;
        }
        if let Some(asset) = self.state.assets.get_mut(self.state.selected) {
            asset.rating = rating;
        }
        self.state.message = match rating {
            Some(value) => format!("RATING SET TO {value}/5"),
            None => "RATING CLEARED".to_owned(),
        };
    }

    pub(crate) fn toggle_selected_favorite(&mut self) {
        let Some((asset_id, next)) = self
            .state
            .selected_asset()
            .map(|asset| (asset.id, !asset.favorite))
        else {
            return;
        };
        if let Err(error) = self.catalog.set_favorite(asset_id, next) {
            self.state.message = format!("FAVORITE FAILED: {error}");
            return;
        }
        if let Some(asset) = self.state.assets.get_mut(self.state.selected) {
            asset.favorite = next;
        }
        self.state.message = if next {
            "ADDED TO FAVORITES".to_owned()
        } else {
            "REMOVED FROM FAVORITES".to_owned()
        };
    }
}

impl ApplicationHandler for ManagerApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attributes = Window::default_attributes()
            .with_title("Rrrah — Library")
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
                    MouseScrollDelta::LineDelta(_, y) => (y * 90.0, y != 0.0),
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
                self.state.message = format!("DROP TO ADD FOLDER: {}", path.display());
                self.request_redraw();
            }
            WindowEvent::DroppedFile(path) => {
                self.add_folder_from_path(path);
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

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        let visual_changed = self.drain_visual_hashes();
        let jobs_changed = self.drain_background_jobs();
        if visual_changed || jobs_changed || !self.requested.is_empty() || !self.preview_requested.is_empty()
        {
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
        // wakeup events directly through `EventLoopProxy`; keep painting
        // until visible assets settle or requested frames complete.
        if visual_changed
            || jobs_changed
            || !self.requested.is_empty()
            || !self.preview_requested.is_empty()
            || (self.cli.frames > 0 && self.frames < self.cli.frames)
        {
            self.request_redraw();
        }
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
    if !startup_folders.is_empty() {
        app.busy_folder = Some("SCANNING STARTUP FOLDERS...".to_owned());
        for folder in startup_folders {
            app.jobs.scan_folder(folder, true);
        }
    }
    let sim_opts = app.similar_options();
    app.busy_duplicates = true;
    app.busy_similar = Some("COMPUTING SIMILAR...".to_owned());
    app.busy_similar_options = Some(sim_opts);
    app.refresh_busy_status();
    let _ = app.jobs.submit_duplicates(true, DuplicateTarget::CacheOnly);
    app.jobs.discover_missing_visual();
    let _ = app.jobs.submit_similar(sim_opts, SimilarTarget::CacheOnly);
    let res = event_loop.run_app(&mut app).context("run library window");
    app.flush_visual_hashes_sync_on_exit();
    res?;
    Ok(())
}
