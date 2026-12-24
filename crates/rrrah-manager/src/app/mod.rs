#![allow(
    clippy::assigning_clones,
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::struct_excessive_bools
)]
mod events;
mod input;
mod render;
mod review;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
pub(crate) use events::run_window;
use render::GpuContext;
use rrrah_catalog::{
    AssetTagEdit, Catalog, SimilarSearchOptions, StoredGradientFeatures, StoredLocalFeatures,
    StoredPhashFeatures, StoredRankFeatures, StoredVisualHash, TagPolicy, project,
};
use winit::{keyboard::ModifiersState, window::Window};

use crate::{
    Cli,
    duplicates::{DuplicateReview, ReviewKind, SystemTrash, TrashSink},
    edit::{Editor, EditorSeed},
    gpu::{GridRenderer, TextureId},
    jobs::{BackgroundJobs, Wakeup},
    layout::{DuplicateAction, GRID_PADDING, Metrics, Rect, SettingsHit},
    settings::{AppSettings, SettingsModal},
    state::{self, LibraryState},
    thumbs::{THUMB_EDGE, ThumbService},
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
    let city = match editor.city_value() {
        Some(city) => Some(Some(city.to_owned())),
        None if clear.city => Some(None),
        None => None,
    };
    let edit = AssetTagEdit {
        year: Some(year),
        city,
        add_album: editor.album_value().map(str::to_owned),
        remove_album: editor.album_remove_value().map(str::to_owned),
        add_keyword: editor.keyword_value().map(str::to_owned),
        remove_keyword: editor.keyword_remove_value().map(str::to_owned),
        favorite: Some(editor.favorite),
        rating: Some(editor.rating),
    };
    let outcome = catalog.apply_tag_edit(editor.asset_id, &edit)?;
    if outcome.year_changed {
        let _ = catalog.relocate_for_capture_year(editor.asset_id)?;
    }
    project::write_tags_with_removals(
        catalog,
        editor.asset_id,
        &TagPolicy::default(),
        clear,
        &outcome.removed_flat,
        &outcome.removed_hierarchical,
    )?;
    catalog.refresh_content_hash(editor.asset_id)?;
    Ok(())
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
    pub(crate) thumb_failed: HashSet<String>,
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
    pub(crate) latest_save_seq: u64,
    pub(crate) saving_editor: Option<(u64, i64)>,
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
    pub(crate) host_viewer: bool,
    pub(crate) pending_open_in_viewer: Option<(PathBuf, Vec<PathBuf>, usize)>,
    pub(crate) redraw_requested: bool,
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
        if catalog.is_read_only() && state.message.is_empty() {
            state.message = "READ-ONLY BACKUP (EDITING DISABLED)".to_owned();
        }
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
            thumb_failed: HashSet::new(),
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
            latest_save_seq: 0,
            saving_editor: None,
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
            host_viewer: false,
            pending_open_in_viewer: None,
            redraw_requested: false,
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

    pub(crate) fn request_redraw(&mut self) {
        self.redraw_requested = true;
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

    pub(crate) fn ensure_writable_ui(&mut self) -> bool {
        if self.catalog.is_read_only() {
            self.state.message = "READ-ONLY BACKUP: RESTORE TO A DIRECTORY BEFORE EDITING".to_owned();
            self.request_redraw();
            return false;
        }
        true
    }

    pub(crate) fn open_editor(&mut self) {
        if !self.ensure_writable_ui() {
            return;
        }
        if let Some(editor) = editor_for_selected(&self.state) {
            self.mode = Mode::Edit(Box::new(editor));
            self.request_redraw();
        }
    }

    pub(crate) fn save_editor(&mut self) {
        if !self.ensure_writable_ui() || self.editor_saving {
            return;
        }
        let editor = match &self.mode {
            Mode::Edit(editor) => (**editor).clone(),
            Mode::Browse | Mode::Lightbox | Mode::Duplicates(_) => return,
        };
        self.latest_save_seq = self.latest_save_seq.wrapping_add(1).max(1);
        let save_seq = self.latest_save_seq;
        self.editor_saving = true;
        self.saving_editor = Some((save_seq, editor.asset_id));
        self.refresh_busy_status();
        self.jobs.save_editor(save_seq, editor);
        self.request_redraw();
    }

    pub(crate) fn add_folder_from_path(&mut self, path: PathBuf) {
        if !self.ensure_writable_ui() {
            return;
        }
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
        if !self.ensure_writable_ui() {
            return;
        }
        if self.jobs.pick_folder() {
            self.state.message = "SELECT A FOLDER...".to_owned();
        }
        self.request_redraw();
    }

    pub(crate) fn set_selected_rating(&mut self, rating: Option<u8>) {
        if !self.ensure_writable_ui() {
            return;
        }
        let ids = self.state.effective_selected_ids();
        if ids.is_empty() {
            return;
        }
        if let Err(error) = self.catalog.set_rating_batch(&ids, rating) {
            self.state.message = format!("RATING FAILED: {error}");
            return;
        }
        let id_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
        for asset in &mut self.state.assets {
            if id_set.contains(&asset.id) {
                asset.rating = rating;
            }
        }
        self.state.message = match (ids.len(), rating) {
            (1, Some(value)) => format!("RATING SET TO {value}/5"),
            (1, None) => "RATING CLEARED".to_owned(),
            (n, Some(value)) => format!("RATING SET TO {value}/5 FOR {n} PHOTOS"),
            (n, None) => format!("RATING CLEARED FOR {n} PHOTOS"),
        };
    }

    pub(crate) fn toggle_selected_favorite(&mut self) {
        if !self.ensure_writable_ui() {
            return;
        }
        let ids = self.state.effective_selected_ids();
        if ids.is_empty() {
            return;
        }
        let next = self
            .state
            .selected_asset()
            .filter(|asset| ids.contains(&asset.id))
            .or_else(|| self.state.assets.iter().find(|asset| asset.id == ids[0]))
            .is_some_and(|asset| !asset.favorite);
        if let Err(error) = self.catalog.set_favorite_batch(&ids, next) {
            self.state.message = format!("FAVORITE FAILED: {error}");
            return;
        }
        let id_set: std::collections::HashSet<i64> = ids.iter().copied().collect();
        for asset in &mut self.state.assets {
            if id_set.contains(&asset.id) {
                asset.favorite = next;
            }
        }
        self.state.message = match (ids.len(), next) {
            (1, true) => "ADDED TO FAVORITES".to_owned(),
            (1, false) => "REMOVED FROM FAVORITES".to_owned(),
            (n, true) => format!("ADDED {n} PHOTOS TO FAVORITES"),
            (n, false) => format!("REMOVED {n} PHOTOS FROM FAVORITES"),
        };
    }
}
