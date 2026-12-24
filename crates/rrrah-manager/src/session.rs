//! Embeddable photo library session that renders onto a host `wgpu` surface.
#![allow(clippy::missing_errors_doc)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rrrah_catalog::Catalog;
use winit::event::WindowEvent;

use crate::{
    Cli,
    app::ManagerApp,
    default_settings_path,
    gpu::GridRenderer,
    jobs::Wakeup,
    layout::Metrics,
    settings::AppSettings,
    state::{self, LibraryState},
    thumbs::THUMB_EDGE,
};

/// Outcome of routing a window event through [`LibrarySession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryAction {
    None,
    Redraw,
    OpenInViewer {
        path: PathBuf,
        gallery: Vec<PathBuf>,
        gallery_index: usize,
    },
    Exit,
}

/// Configuration for opening an embedded [`LibrarySession`].
#[derive(Debug, Clone)]
pub struct LibraryLaunchOptions {
    pub catalog_path: PathBuf,
    pub startup_folders: Vec<PathBuf>,
    pub initial_filter: Option<state::Filter>,
    pub host_viewer: bool,
}

/// Stateful library browser attached to a host window and `wgpu::Device`.
pub struct LibrarySession {
    app: ManagerApp,
}

impl std::fmt::Debug for LibrarySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibrarySession")
            .field("catalog", &self.app.catalog_label)
            .field("assets", &self.app.state.assets.len())
            .field("host_viewer", &self.app.host_viewer)
            .finish()
    }
}

impl LibrarySession {
    pub fn open(options: LibraryLaunchOptions, wakeup: Wakeup) -> Result<Self> {
        let catalog = Catalog::open(&options.catalog_path)
            .with_context(|| format!("open catalog {}", options.catalog_path.display()))?;
        let mut state = LibraryState::new_fast(&catalog)?;
        if let Some(filter) = options.initial_filter
            && filter != state::Filter::All
        {
            state.set_filter(filter, &catalog)?;
        }
        catalog.warm_in_background();
        let cli = Cli {
            catalog: Some(options.catalog_path.clone()),
            folders: Vec::new(),
            positional_folders: Vec::new(),
            screenshot: None,
            width: 1600,
            height: 1000,
            edge: THUMB_EDGE,
            scroll: 0.0,
            frames: 0,
            filter: "all".to_owned(),
            edit: false,
            duplicates: false,
        };
        let mut app = ManagerApp::new_with_wakeup(cli, catalog, state, wakeup);
        app.host_viewer = options.host_viewer;
        let settings_path = default_settings_path();
        let loaded_settings = settings_path
            .as_deref()
            .map(AppSettings::load)
            .unwrap_or_default();
        app.apply_persisted_settings(loaded_settings, settings_path, &options.catalog_path);
        app.start_background_tasks(options.startup_folders);
        Ok(Self { app })
    }

    pub fn attach_gpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        size_px: (u32, u32),
        scale_factor: f32,
    ) {
        self.app.textures.clear();
        self.app.order.clear();
        self.app.requested.clear();
        self.app.thumb_failed.clear();
        self.app.preview_textures.clear();
        self.app.preview_requested.clear();
        self.app.preview_failed.clear();
        self.app.scale_factor = scale_factor.max(1.0);
        let viewport = self.app.logical_viewport(size_px.0.max(1), size_px.1.max(1));
        self.app.renderer = Some(GridRenderer::new(device, queue, format, viewport));
        self.app.metrics = Metrics::compute_with_tile_min(viewport, self.app.settings.tile_size.min_width());
        let max_scroll = self.app.grid_max_scroll();
        self.app.state.scroll = self.app.state.scroll.clamp(0.0, max_scroll);
    }

    pub fn detach_gpu(&mut self) {
        self.app.renderer = None;
        self.app.textures.clear();
        self.app.order.clear();
        self.app.requested.clear();
        self.app.preview_textures.clear();
        self.app.preview_requested.clear();
    }

    pub fn resize(&mut self, queue: &wgpu::Queue, size_px: (u32, u32), scale_factor: f32) {
        if size_px.0 == 0 || size_px.1 == 0 {
            return;
        }
        self.app.scale_factor = scale_factor.max(1.0);
        let viewport = self.app.logical_viewport(size_px.0, size_px.1);
        if let Some(renderer) = self.app.renderer.as_mut() {
            renderer.resize(queue, viewport);
        }
        self.app.metrics = Metrics::compute_with_tile_min(viewport, self.app.settings.tile_size.min_width());
        let max_scroll = self.app.grid_max_scroll();
        self.app.state.scroll = self.app.state.scroll.clamp(0.0, max_scroll);
    }

    pub fn handle_window_event(&mut self, event: &WindowEvent) -> LibraryAction {
        self.app.redraw_requested = false;
        if matches!(event, WindowEvent::CloseRequested) {
            return LibraryAction::Exit;
        }
        self.app.handle_input_event(event);
        if let Some((path, gallery, gallery_index)) = self.app.pending_open_in_viewer.take() {
            return LibraryAction::OpenInViewer {
                path,
                gallery,
                gallery_index,
            };
        }
        if std::mem::take(&mut self.app.redraw_requested) {
            LibraryAction::Redraw
        } else {
            LibraryAction::None
        }
    }

    pub fn poll_background(&mut self) -> bool {
        let visual = self.app.drain_visual_hashes();
        let jobs = self.app.drain_background_jobs();
        visual || jobs
    }

    pub fn render_into(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        size_px: (u32, u32),
    ) {
        self.app.render_into(device, queue, encoder, view, size_px);
    }

    pub fn select_path(&mut self, path: &Path) -> bool {
        let found = (0..self.app.state.assets.len())
            .find(|&i| self.app.state.asset_path(i).as_deref() == Some(path))
            .or_else(|| {
                let target = path.canonicalize().ok()?;
                (0..self.app.state.assets.len()).find(|&i| {
                    self.app
                        .state
                        .asset_path(i)
                        .and_then(|p| p.canonicalize().ok())
                        .as_ref()
                        == Some(&target)
                })
            });
        let Some(idx) = found else {
            return false;
        };
        self.app.state.select_single(idx);
        self.app.ensure_selected_visible();
        self.app.sync_lane_review_to_selection();
        self.app.request_redraw();
        true
    }

    #[must_use]
    pub fn selected_path(&self) -> Option<PathBuf> {
        self.app.state.asset_path(self.app.state.selected)
    }

    #[must_use]
    pub fn title(&self) -> &'static str {
        if self.app.catalog.is_read_only() {
            "Rrrah — Library (Read-Only Backup)"
        } else {
            "Rrrah — Library"
        }
    }

    pub fn on_exit(&mut self) {
        if !self.app.catalog.is_read_only() {
            self.app.flush_visual_hashes_sync_on_exit();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use rrrah_catalog::{
        Catalog, RootKind,
        date::CaptureTime,
        ingest::{AssetDraft, MediaFlags, PlaceTags},
    };
    use winit::keyboard::KeyCode;

    use super::*;
    use crate::app::Mode;

    fn write_png(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let img: image::ImageBuffer<image::Rgba<u8>, Vec<u8>> =
            image::ImageBuffer::from_pixel(16, 16, image::Rgba([120, 140, 160, 255]));
        img.save(path).unwrap();
    }

    fn make_draft(uuid: &str, filename: &str, captured: &str) -> AssetDraft {
        AssetDraft {
            uuid: uuid.to_owned(),
            rel_path: PathBuf::from(format!("2024/{uuid}_{filename}")),
            original_filename: filename.to_owned(),
            content_hash: None,
            bytes: Some(128),
            format: Some("png".into()),
            width: Some(16),
            height: Some(16),
            capture: CaptureTime::parse(captured, None),
            gps: None,
            place: PlaceTags::default(),
            favorite: false,
            hidden: false,
            rating: None,
            media: MediaFlags::default(),
            uti: Some("public.png".into()),
            date_added: None,
            date_modified: None,
            albums: Vec::new(),
            keywords: Vec::new(),
            persons: Vec::new(),
            sidecar_path: None,
        }
    }

    fn make_session(host_viewer: bool) -> (tempfile::TempDir, LibrarySession, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("library");
        let p1 = lib.join("2024/A_first.png");
        let p2 = lib.join("2024/B_second.png");
        write_png(&p1);
        write_png(&p2);
        let catalog_path = dir.path().join("catalog.lin");
        {
            let mut catalog = Catalog::open(&catalog_path).unwrap();
            let root = catalog.root(&lib, RootKind::Folder).unwrap();
            catalog
                .apply(
                    root,
                    &[
                        make_draft("A", "first.png", "2024-05-02T10:00:00Z"),
                        make_draft("B", "second.png", "2024-05-01T10:00:00Z"),
                    ],
                )
                .unwrap();
        }
        let session = LibrarySession::open(
            LibraryLaunchOptions {
                catalog_path,
                startup_folders: Vec::new(),
                initial_filter: None,
                host_viewer,
            },
            Wakeup::none(),
        )
        .unwrap();
        (dir, session, p1, p2)
    }

    #[test]
    fn host_viewer_enter_emits_open_in_viewer_with_gallery_and_index() {
        let (_dir, mut session, p1, p2) = make_session(true);
        assert!(session.select_path(&p2));
        session.app.handle_key(KeyCode::Enter, None);
        let (path, gallery, gallery_index) = session
            .app
            .pending_open_in_viewer
            .take()
            .expect("expected OpenInViewer request");
        assert_eq!(path, p2);
        assert_eq!(gallery.len(), 2);
        assert!(gallery.contains(&p1) && gallery.contains(&p2));
        assert_eq!(gallery[gallery_index], p2);
    }

    #[test]
    fn standalone_enter_opens_lightbox_instead_of_viewer() {
        let (_dir, mut session, _p1, _p2) = make_session(false);
        session.app.handle_key(KeyCode::Enter, None);
        assert!(session.app.pending_open_in_viewer.is_none());
        assert!(matches!(session.app.mode, Mode::Lightbox));
    }

    #[test]
    fn select_path_syncs_selection_back_from_viewer() {
        let (_dir, mut session, _p1, p2) = make_session(true);
        assert!(session.select_path(&p2));
        assert_eq!(session.selected_path(), Some(p2));
    }
}
