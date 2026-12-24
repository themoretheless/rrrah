//! Library browser state: the current facet filter, the loaded page of
//! assets, the sidebar rows and the selection.
//!
//! The state is pure data plus catalog queries; it never touches a GPU or a
//! window handle, so selection, filtering and sidebar construction are tested
//! head-lessly.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::struct_excessive_bools
)]

mod lanes;
mod sidebar;

#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use anyhow::{Context, Result};
use rrrah_catalog::{
    AssetFilter, AssetRecord, Catalog, DuplicateGroup, RootInfo, SimilarGroup, SimilarSearchOptions,
    SortOrder,
};

pub(crate) use lanes::{asset_format_label, asset_quality_key, format_quality_rank};
use lanes::{populate_duplicate_grid_into, populate_similar_grid_into};
pub use sidebar::ascii_label;
use sidebar::{build_rows, folder_display_name, similar_row_label};

/// Upper bound on the assets held in memory for one filter. The catalog keeps
/// everything; the browser page is bounded so scrolling stays predictable.
pub const PAGE_LIMIT: u32 = 3000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    All,
    Favorites,
    Duplicates,
    Similar,
    MinRating(u8),
    Root(i64),
    Year(i32),
    Album(String),
    Country(String),
    City(String),
    Person(String),
    Keyword(String),
}

impl Filter {
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        self == other
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRow {
    pub label: String,
    pub count: u64,
    pub filter: Option<Filter>,
    /// A tool row ("Duplicates", …) rather than a facet filter. It opens its
    /// own screen instead of narrowing the grid.
    pub duplicates: bool,
    /// Tool row for perceptual near-duplicates (`rrrah-dedup`).
    pub similar: bool,
    /// Action row to pick and index a local folder into the catalog.
    pub add_folder: bool,
    /// Action row to open the application Settings modal.
    pub settings: bool,
}

impl SidebarRow {
    #[must_use]
    pub fn is_header(&self) -> bool {
        self.filter.is_none() && !self.duplicates && !self.similar && !self.add_folder && !self.settings
    }

    #[must_use]
    pub fn is_duplicates(&self) -> bool {
        self.duplicates
    }

    #[must_use]
    pub fn is_similar(&self) -> bool {
        self.similar
    }

    #[must_use]
    pub fn is_add_folder(&self) -> bool {
        self.add_folder
    }

    #[must_use]
    pub fn is_settings(&self) -> bool {
        self.settings
    }

    fn header(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            count: 0,
            filter: None,
            duplicates: false,
            similar: false,
            add_folder: false,
            settings: false,
        }
    }

    fn facet(label: String, count: u64, filter: Filter) -> Self {
        Self {
            label,
            count,
            filter: Some(filter),
            duplicates: false,
            similar: false,
            add_folder: false,
            settings: false,
        }
    }

    fn duplicates(count: u64) -> Self {
        Self {
            label: "Duplicates".to_owned(),
            count,
            filter: Some(Filter::Duplicates),
            duplicates: true,
            similar: false,
            add_folder: false,
            settings: false,
        }
    }

    fn similar(count: u64, progress: Option<(usize, usize)>) -> Self {
        Self {
            label: similar_row_label(progress),
            count,
            filter: Some(Filter::Similar),
            duplicates: false,
            similar: true,
            add_folder: false,
            settings: false,
        }
    }

    fn add_folder() -> Self {
        Self {
            label: "+ Add Folder...".to_owned(),
            count: 0,
            filter: None,
            duplicates: false,
            similar: false,
            add_folder: true,
            settings: false,
        }
    }

    fn settings() -> Self {
        Self {
            label: "Settings".to_owned(),
            count: 0,
            filter: None,
            duplicates: false,
            similar: false,
            add_folder: false,
            settings: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridLane {
    pub group_index: usize,
    pub section: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub accent_warm: bool,
    pub start: usize,
    pub len: usize,
}

#[derive(Debug)]
pub struct LibraryState {
    pub filter: Filter,
    pub assets: Vec<AssetRecord>,
    pub rows: Vec<SidebarRow>,
    pub roots: HashMap<i64, PathBuf>,
    pub root_infos: Vec<RootInfo>,
    pub root_counts: HashMap<i64, u64>,
    /// Index of the highlighted sidebar row (0 = "all photos").
    pub selected_row: usize,
    /// Index into [`Self::assets`] of the selected tile.
    pub selected: usize,
    /// Multi-selected asset IDs (always a subset of currently loaded assets).
    pub selected_ids: HashSet<i64>,
    /// Anchor index into [`Self::assets`] for Shift+click range selection.
    pub selection_anchor: Option<usize>,
    pub scroll: f32,
    pub sidebar_scroll: f32,
    /// Total assets matching the filter, which may exceed the loaded page.
    pub matching: u64,
    pub library_total: u64,
    /// Number of exact duplicate groups currently in the catalog.
    pub duplicate_groups: u64,
    /// Number of perceptual similar groups currently detected in the catalog.
    pub similar_groups: u64,
    /// Active similarity clustering options for `Filter::Similar`.
    pub similar_options: SimilarSearchOptions,
    /// Cached exact duplicate groups from background or previous computation.
    pub cached_duplicates: Option<Vec<DuplicateGroup>>,
    /// Cached perceptual similar groups alongside the options that produced them.
    pub cached_similar: Option<(SimilarSearchOptions, Vec<SimilarGroup>)>,
    /// Short non-blocking status banner while background jobs compute.
    pub busy_status: Option<String>,
    /// Per-asset badge shown on tile corner in Duplicates/Similar grids.
    pub asset_badges: HashMap<i64, String>,
    /// Maps each displayed asset in Duplicates/Similar grids to its 0-based group index.
    pub asset_group_index: HashMap<i64, usize>,
    /// Optional background visual-fingerprinting progress `(done, total)`.
    pub visual_progress: Option<(usize, usize)>,
    /// Swimlanes populated when viewing `Filter::Duplicates` or `Filter::Similar`.
    pub lanes: Vec<GridLane>,
    pub message: String,
}

impl LibraryState {
    pub fn new(catalog: &Catalog) -> Result<Self> {
        let mut state = Self::new_unloaded(catalog)?;
        let dup_groups = catalog.duplicate_groups()?;
        let sim_groups = catalog
            .similar_groups_with_options(state.similar_options)
            .unwrap_or_default();
        state.duplicate_groups = u64::try_from(dup_groups.len()).unwrap_or(u64::MAX);
        state.similar_groups = u64::try_from(sim_groups.len()).unwrap_or(u64::MAX);
        state.cached_duplicates = Some(dup_groups);
        state.cached_similar = Some((state.similar_options, sim_groups));
        state.reload(catalog)?;
        Ok(state)
    }

    /// Fast window startup: loads only the active filter page and facets without
    /// scanning duplicate or perceptual groups synchronously.
    pub fn new_fast(catalog: &Catalog) -> Result<Self> {
        let mut state = Self::new_unloaded(catalog)?;
        state.reload(catalog)?;
        Ok(state)
    }

    fn new_unloaded(catalog: &Catalog) -> Result<Self> {
        let root_infos = catalog.roots()?;
        let roots = root_infos
            .iter()
            .map(|root| (root.id, root.path.clone()))
            .collect();
        Ok(Self {
            filter: Filter::All,
            assets: Vec::new(),
            rows: Vec::new(),
            roots,
            root_infos,
            root_counts: HashMap::new(),
            selected_row: 0,
            selected: 0,
            selected_ids: HashSet::new(),
            selection_anchor: None,
            scroll: 0.0,
            sidebar_scroll: 0.0,
            matching: 0,
            library_total: 0,
            duplicate_groups: 0,
            similar_groups: 0,
            similar_options: SimilarSearchOptions::balanced(),
            cached_duplicates: None,
            cached_similar: None,
            busy_status: None,
            asset_badges: HashMap::new(),
            asset_group_index: HashMap::new(),
            visual_progress: None,
            lanes: Vec::new(),
            message: String::new(),
        })
    }

    /// Rebuilds the page, the facets and the sidebar from the catalog.
    pub fn reload(&mut self, catalog: &Catalog) -> Result<()> {
        self.reload_inner(catalog, true)
    }

    /// Rebuilds the page, the facets and the sidebar without running synchronous
    /// duplicate or similarity clustering on the UI thread.
    pub fn reload_cached_only(&mut self, catalog: &Catalog) -> Result<()> {
        self.reload_inner(catalog, false)
    }

    fn reload_inner(&mut self, catalog: &Catalog, allow_sync_dedup: bool) -> Result<()> {
        let facets = catalog.facets()?;
        let counts = catalog.counts()?;
        self.root_infos = catalog.roots()?;
        self.roots = self
            .root_infos
            .iter()
            .map(|root| (root.id, root.path.clone()))
            .collect();
        self.root_counts = catalog.root_counts()?;
        let favorites = catalog.count(&AssetFilter {
            favorite: Some(true),
            ..AssetFilter::default()
        })?;
        let rated = catalog.count(&AssetFilter {
            min_rating: Some(1),
            ..AssetFilter::default()
        })?;
        self.asset_badges.clear();
        self.asset_group_index.clear();
        self.lanes.clear();
        match self.filter {
            Filter::Duplicates => {
                let groups = match self.cached_duplicates.take() {
                    Some(cached) => cached,
                    None if allow_sync_dedup => catalog.duplicate_groups()?,
                    None => Vec::new(),
                };
                self.duplicate_groups = u64::try_from(groups.len()).unwrap_or(u64::MAX);
                populate_duplicate_grid_into(
                    &groups,
                    &mut self.matching,
                    &mut self.asset_badges,
                    &mut self.asset_group_index,
                    &mut self.assets,
                    &mut self.lanes,
                );
                self.cached_duplicates = if groups.is_empty() && !allow_sync_dedup {
                    None
                } else {
                    Some(groups)
                };
            }
            Filter::Similar => {
                let groups = match self.cached_similar.take() {
                    Some((opts, cached)) if opts == self.similar_options => cached,
                    _ if allow_sync_dedup => catalog.similar_groups_with_options(self.similar_options)?,
                    _ => Vec::new(),
                };
                self.similar_groups = u64::try_from(groups.len()).unwrap_or(u64::MAX);
                populate_similar_grid_into(
                    &groups,
                    &mut self.matching,
                    &mut self.asset_badges,
                    &mut self.asset_group_index,
                    &mut self.assets,
                    &mut self.lanes,
                );
                self.cached_similar = if groups.is_empty() && !allow_sync_dedup {
                    None
                } else {
                    Some((self.similar_options, groups))
                };
            }
            _ => {
                let query = self.query();
                self.matching = catalog.count(&query)?;
                self.assets = catalog
                    .query(&AssetFilter {
                        limit: Some(PAGE_LIMIT),
                        sort: SortOrder::CapturedNewestFirst,
                        ..query
                    })
                    .with_context(|| format!("query assets for {}", self.filter_label()))?;
            }
        }
        self.library_total = counts.assets;
        self.rows = build_rows(
            &facets,
            counts.assets,
            favorites,
            rated,
            self.duplicate_groups,
            self.similar_groups,
            self.visual_progress,
            &self.root_infos,
            &self.root_counts,
        );
        self.selected_row = self
            .rows
            .iter()
            .position(|row| row.filter.as_ref() == Some(&self.filter))
            .unwrap_or(0);
        if self.selected >= self.assets.len() {
            self.selected = self.assets.len().saturating_sub(1);
        }
        self.retain_multi_selection();
        self.scroll = 0.0;
        self.message.clear();
        Ok(())
    }

    pub fn apply_duplicate_groups(&mut self, groups: Vec<DuplicateGroup>) {
        self.set_duplicate_groups(u64::try_from(groups.len()).unwrap_or(u64::MAX));
        if self.filter == Filter::Duplicates {
            self.asset_badges.clear();
            self.asset_group_index.clear();
            self.lanes.clear();
            populate_duplicate_grid_into(
                &groups,
                &mut self.matching,
                &mut self.asset_badges,
                &mut self.asset_group_index,
                &mut self.assets,
                &mut self.lanes,
            );
            if self.selected >= self.assets.len() {
                self.selected = self.assets.len().saturating_sub(1);
            }
            self.retain_multi_selection();
        }
        self.cached_duplicates = Some(groups);
    }

    pub fn apply_similar_groups(&mut self, options: SimilarSearchOptions, groups: Vec<SimilarGroup>) {
        self.set_similar_groups(u64::try_from(groups.len()).unwrap_or(u64::MAX));
        if self.filter == Filter::Similar && self.similar_options == options {
            self.asset_badges.clear();
            self.asset_group_index.clear();
            self.lanes.clear();
            populate_similar_grid_into(
                &groups,
                &mut self.matching,
                &mut self.asset_badges,
                &mut self.asset_group_index,
                &mut self.assets,
                &mut self.lanes,
            );
            if self.selected >= self.assets.len() {
                self.selected = self.assets.len().saturating_sub(1);
            }
            self.retain_multi_selection();
        }
        self.cached_similar = Some((options, groups));
    }

    pub fn switch_to_cached_duplicates(&mut self) -> bool {
        self.filter = Filter::Duplicates;
        self.selected = 0;
        self.clear_multi_select();
        self.scroll = 0.0;
        self.asset_badges.clear();
        self.asset_group_index.clear();
        self.lanes.clear();
        self.selected_row = self
            .rows
            .iter()
            .position(|row| row.filter.as_ref() == Some(&self.filter))
            .unwrap_or(0);
        if let Some(groups) = self.cached_duplicates.as_deref() {
            populate_duplicate_grid_into(
                groups,
                &mut self.matching,
                &mut self.asset_badges,
                &mut self.asset_group_index,
                &mut self.assets,
                &mut self.lanes,
            );
            true
        } else {
            self.matching = 0;
            self.assets.clear();
            false
        }
    }

    pub fn switch_to_cached_similar(&mut self, options: SimilarSearchOptions) -> bool {
        self.filter = Filter::Similar;
        self.similar_options = options;
        self.selected = 0;
        self.clear_multi_select();
        self.scroll = 0.0;
        self.asset_badges.clear();
        self.asset_group_index.clear();
        self.lanes.clear();
        self.selected_row = self
            .rows
            .iter()
            .position(|row| row.filter.as_ref() == Some(&self.filter))
            .unwrap_or(0);
        if let Some((cached_opts, groups)) = &self.cached_similar
            && *cached_opts == options
        {
            populate_similar_grid_into(
                groups,
                &mut self.matching,
                &mut self.asset_badges,
                &mut self.asset_group_index,
                &mut self.assets,
                &mut self.lanes,
            );
            true
        } else {
            self.matching = 0;
            self.assets.clear();
            false
        }
    }

    pub fn prune_deleted_asset(&mut self, asset_id: i64) {
        if let Some(mut groups) = self.cached_duplicates.take() {
            for group in &mut groups {
                group.assets.retain(|a| a.id != asset_id);
            }
            groups.retain(|g| g.assets.len() >= 2);
            self.set_duplicate_groups(u64::try_from(groups.len()).unwrap_or(u64::MAX));
            if self.filter == Filter::Duplicates {
                self.asset_badges.clear();
                self.asset_group_index.clear();
                self.lanes.clear();
                populate_duplicate_grid_into(
                    &groups,
                    &mut self.matching,
                    &mut self.asset_badges,
                    &mut self.asset_group_index,
                    &mut self.assets,
                    &mut self.lanes,
                );
                if self.selected >= self.assets.len() {
                    self.selected = self.assets.len().saturating_sub(1);
                }
                self.retain_multi_selection();
            }
            self.cached_duplicates = Some(groups);
        }
        if let Some((opts, mut groups)) = self.cached_similar.take() {
            for group in &mut groups {
                group.assets.retain(|a| a.id != asset_id);
            }
            groups.retain(|g| g.assets.len() >= 2);
            self.set_similar_groups(u64::try_from(groups.len()).unwrap_or(u64::MAX));
            if self.filter == Filter::Similar && self.similar_options == opts {
                self.asset_badges.clear();
                self.asset_group_index.clear();
                self.lanes.clear();
                populate_similar_grid_into(
                    &groups,
                    &mut self.matching,
                    &mut self.asset_badges,
                    &mut self.asset_group_index,
                    &mut self.assets,
                    &mut self.lanes,
                );
                if self.selected >= self.assets.len() {
                    self.selected = self.assets.len().saturating_sub(1);
                }
                self.retain_multi_selection();
            }
            self.cached_similar = Some((opts, groups));
        }
    }

    /// Updates the cached duplicate-group count (used after deleting a
    /// duplicate, so the sidebar and grid stay in sync without an extra scan).
    pub fn set_duplicate_groups(&mut self, count: u64) {
        self.duplicate_groups = count;
        if let Some(row) = self.rows.iter_mut().find(|row| row.duplicates) {
            row.count = count;
        }
    }

    pub fn set_similar_groups(&mut self, count: u64) {
        self.similar_groups = count;
        if let Some(row) = self.rows.iter_mut().find(|row| row.similar) {
            row.count = count;
        }
    }

    pub fn set_visual_progress(&mut self, progress: Option<(usize, usize)>) {
        self.visual_progress = progress;
        if let Some(row) = self.rows.iter_mut().find(|row| row.similar) {
            row.label = similar_row_label(progress);
        }
    }

    #[must_use]
    pub fn query(&self) -> AssetFilter {
        match &self.filter {
            Filter::All | Filter::Duplicates | Filter::Similar => AssetFilter::default(),
            Filter::Favorites => AssetFilter {
                favorite: Some(true),
                ..AssetFilter::default()
            },
            Filter::MinRating(min) => AssetFilter {
                min_rating: Some(*min),
                ..AssetFilter::default()
            },
            Filter::Root(root_id) => AssetFilter {
                root_id: Some(*root_id),
                ..AssetFilter::default()
            },
            Filter::Year(year) => AssetFilter {
                year: Some(*year),
                ..AssetFilter::default()
            },
            Filter::Album(album) => AssetFilter {
                album: Some(album.clone()),
                ..AssetFilter::default()
            },
            Filter::Country(country) => AssetFilter {
                country: Some(country.clone()),
                ..AssetFilter::default()
            },
            Filter::City(city) => AssetFilter {
                city: Some(city.clone()),
                ..AssetFilter::default()
            },
            Filter::Person(person) => AssetFilter {
                person: Some(person.clone()),
                ..AssetFilter::default()
            },
            Filter::Keyword(keyword) => AssetFilter {
                keyword: Some(keyword.clone()),
                ..AssetFilter::default()
            },
        }
    }

    pub fn set_filter(&mut self, filter: Filter, catalog: &Catalog) -> Result<()> {
        if self.filter == filter {
            return Ok(());
        }
        self.filter = filter;
        self.selected = 0;
        self.clear_multi_select();
        self.reload(catalog)
    }

    #[must_use]
    pub fn filter_label(&self) -> String {
        match &self.filter {
            Filter::All => "ALL PHOTOS".to_owned(),
            Filter::Favorites => "FAVORITES".to_owned(),
            Filter::Duplicates => format!("DUPLICATES ({} GROUPS)", self.duplicate_groups),
            Filter::Similar => format!(
                "SIMILAR ({} GROUPS, R={})",
                self.similar_groups, self.similar_options.radius
            ),
            Filter::MinRating(min) => format!("RATED {min}+"),
            Filter::Root(id) => {
                let name = self
                    .roots
                    .get(id)
                    .map_or_else(|| format!("#{id}"), |p| folder_display_name(p));
                format!("FOLDER {}", ascii_label(&name))
            }
            Filter::Year(year) => format!("YEAR {year}"),
            Filter::Album(album) => format!("ALBUM {}", ascii_label(album)),
            Filter::Country(country) => format!("COUNTRY {}", ascii_label(country)),
            Filter::City(city) => format!("CITY {}", ascii_label(city)),
            Filter::Person(person) => format!("PERSON {}", ascii_label(person)),
            Filter::Keyword(keyword) => format!("KEYWORD {}", ascii_label(keyword)),
        }
    }

    /// Absolute path of a loaded asset, or `None` when its root is unknown.
    #[must_use]
    pub fn asset_path(&self, index: usize) -> Option<PathBuf> {
        let asset = self.assets.get(index)?;
        let root = self.roots.get(&asset.root_id)?;
        Some(root.join(&asset.rel_path))
    }

    #[must_use]
    pub fn selected_asset(&self) -> Option<&AssetRecord> {
        self.assets.get(self.selected)
    }

    #[must_use]
    pub fn is_selected_asset(&self, asset_id: i64) -> bool {
        self.selected_ids.contains(&asset_id)
    }

    /// Returns the IDs targeted by batch actions: all multi-selected assets
    /// (in displayed order), or the focused asset when no multi-selection is active.
    #[must_use]
    pub fn effective_selected_ids(&self) -> Vec<i64> {
        if !self.selected_ids.is_empty() {
            let ids: Vec<i64> = self
                .assets
                .iter()
                .filter(|asset| self.selected_ids.contains(&asset.id))
                .map(|asset| asset.id)
                .collect();
            if !ids.is_empty() {
                return ids;
            }
        }
        self.selected_asset()
            .map(|asset| vec![asset.id])
            .unwrap_or_default()
    }

    pub fn select_single(&mut self, index: usize) {
        if index >= self.assets.len() {
            return;
        }
        self.selected = index;
        self.selected_ids.clear();
        self.selection_anchor = Some(index);
    }

    pub fn toggle_select(&mut self, index: usize) {
        let Some(asset_id) = self.assets.get(index).map(|asset| asset.id) else {
            return;
        };
        if self.selected_ids.is_empty()
            && let Some(current_id) = self.selected_asset().map(|asset| asset.id)
        {
            self.selected_ids.insert(current_id);
        }
        if !self.selected_ids.remove(&asset_id) {
            self.selected_ids.insert(asset_id);
        }
        self.selected = index;
        self.selection_anchor = Some(index);
    }

    pub fn select_range(&mut self, index: usize) {
        if index >= self.assets.len() {
            return;
        }
        let anchor = self
            .selection_anchor
            .unwrap_or(self.selected)
            .min(self.assets.len().saturating_sub(1));
        let (start, end) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        self.selected_ids.clear();
        for asset in &self.assets[start..=end] {
            self.selected_ids.insert(asset.id);
        }
        self.selected = index;
        self.selection_anchor = Some(anchor);
    }

    pub fn select_all(&mut self) {
        self.selected_ids.clear();
        for asset in &self.assets {
            self.selected_ids.insert(asset.id);
        }
        if !self.assets.is_empty() && self.selection_anchor.is_none() {
            self.selection_anchor = Some(self.selected);
        }
    }

    pub fn clear_multi_select(&mut self) {
        self.selected_ids.clear();
        self.selection_anchor = None;
    }

    fn retain_multi_selection(&mut self) {
        if !self.selected_ids.is_empty() {
            let live: HashSet<i64> = self.assets.iter().map(|asset| asset.id).collect();
            self.selected_ids.retain(|id| live.contains(id));
        }
        if let Some(anchor) = self.selection_anchor
            && anchor >= self.assets.len()
        {
            self.selection_anchor = (!self.assets.is_empty()).then_some(self.selected);
        }
    }

    #[must_use]
    pub fn is_lane_view(&self) -> bool {
        !self.lanes.is_empty()
    }

    #[must_use]
    pub fn lane_specs(&self) -> Vec<crate::layout::LaneSpec> {
        self.lanes
            .iter()
            .map(|lane| crate::layout::LaneSpec {
                has_section: lane.section.is_some(),
                len: lane.len,
            })
            .collect()
    }

    /// Moves the selection by grid cells, clamping at the edges.
    pub fn move_selection(&mut self, delta_columns: i32, delta_rows: i32, columns: usize) {
        if self.assets.is_empty() || columns == 0 {
            return;
        }
        let columns = columns.max(1);
        let last = self.assets.len() - 1;
        let column = self.selected % columns;
        let row = self.selected / columns;
        let new_column = (column as i64 + i64::from(delta_columns)).clamp(0, columns as i64 - 1);
        let new_row = (row as i64 + i64::from(delta_rows)).max(0);
        let index = new_row * columns as i64 + new_column;
        self.selected = index.clamp(0, last as i64) as usize;
    }

    pub fn move_selection_in_lanes(&mut self, delta_columns: i32, delta_rows: i32, columns: usize) {
        if self.lanes.is_empty() || self.assets.is_empty() || columns == 0 {
            self.move_selection(delta_columns, delta_rows, columns);
            return;
        }
        let columns = columns.max(1);
        if delta_columns != 0 {
            let max_idx = self.assets.len().saturating_sub(1) as i64;
            self.selected = (self.selected as i64 + i64::from(delta_columns)).clamp(0, max_idx) as usize;
            return;
        }
        if delta_rows == 0 {
            return;
        }
        let lidx = self
            .lanes
            .iter()
            .position(|lane| self.selected >= lane.start && self.selected < lane.start + lane.len)
            .unwrap_or(0);
        let lane = &self.lanes[lidx];
        let local = self
            .selected
            .saturating_sub(lane.start)
            .min(lane.len.saturating_sub(1));
        let col = local % columns;
        let row = local / columns;
        let lane_rows = lane.len.max(1).div_ceil(columns);
        if delta_rows > 0 {
            if row + 1 < lane_rows {
                let target = ((row + 1) * columns + col).min(lane.len.saturating_sub(1));
                self.selected = lane.start + target;
            } else if lidx + 1 < self.lanes.len() {
                let next = &self.lanes[lidx + 1];
                let target = col.min(next.len.saturating_sub(1));
                self.selected = next.start + target;
            }
        } else if row > 0 {
            let target = ((row - 1) * columns + col).min(lane.len.saturating_sub(1));
            self.selected = lane.start + target;
        } else if lidx > 0 {
            let prev = &self.lanes[lidx - 1];
            let prev_rows = prev.len.max(1).div_ceil(columns);
            let target = ((prev_rows - 1) * columns + col).min(prev.len.saturating_sub(1));
            self.selected = prev.start + target;
        }
    }

    pub fn scroll_by(&mut self, delta: f32, max_scroll: f32) {
        self.scroll = (self.scroll - delta).clamp(0.0, max_scroll.max(0.0));
    }

    pub fn sidebar_scroll_by(&mut self, delta: f32, max_scroll: f32) {
        self.sidebar_scroll = (self.sidebar_scroll - delta).clamp(0.0, max_scroll.max(0.0));
    }

    /// Chooses the sidebar row under a point, ignoring section headers.
    pub fn activate_row(&mut self, index: usize, catalog: &Catalog) -> Result<bool> {
        let Some(row) = self.rows.get(index) else {
            return Ok(false);
        };
        let Some(filter) = row.filter.clone() else {
            return Ok(false);
        };
        self.set_filter(filter, catalog)?;
        Ok(true)
    }
}
