//! Library browser state: the current facet filter, the loaded page of
//! assets, the sidebar rows and the selection.
//!
//! The state is pure data plus catalog queries; it never touches a GPU or a
//! window handle, so selection, filtering and sidebar construction are tested
//! head-lessly.

use std::{collections::HashMap, path::PathBuf};

use anyhow::{Context, Result};
use rrrah_catalog::{
    AssetFilter, AssetRecord, Catalog, DuplicateGroup, Facets, MatchEvidence, RootInfo, SimilarGroup,
    SimilarSearchOptions, SortOrder,
};

/// Upper bound on the assets held in memory for one filter. The catalog keeps
/// everything; the browser page is bounded so scrolling stays predictable.
pub const PAGE_LIMIT: u32 = 3000;
const MAX_FACET_ROWS: usize = 200;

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

fn similar_row_label(progress: Option<(usize, usize)>) -> String {
    match progress {
        Some((done, total)) if total > 0 && done < total => format!("Similar ({done}/{total})"),
        _ => "Similar".to_owned(),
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
                    None => catalog.duplicate_groups()?,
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
                self.cached_duplicates = Some(groups);
            }
            Filter::Similar => {
                let groups = match self.cached_similar.take() {
                    Some((opts, cached)) if opts == self.similar_options => cached,
                    _ => catalog.similar_groups_with_options(self.similar_options)?,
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
                self.cached_similar = Some((self.similar_options, groups));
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
        }
        self.cached_similar = Some((options, groups));
    }

    pub fn switch_to_cached_duplicates(&mut self) -> bool {
        self.filter = Filter::Duplicates;
        self.selected = 0;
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
                    .map(|p| folder_display_name(p))
                    .unwrap_or_else(|| format!("#{id}"));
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

fn format_bytes_short(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} GB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MB", value / MIB)
    } else if value >= KIB {
        format!("{:.0} KB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn asset_format_label(asset: &AssetRecord) -> Option<String> {
    let source = asset
        .original_filename
        .as_deref()
        .filter(|name| name.contains('.'))
        .unwrap_or(&asset.rel_path);
    let (_, ext) = source.rsplit_once('.')?;
    let trimmed = ext.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_uppercase())
}

pub(crate) fn format_quality_rank(format: Option<&str>) -> u8 {
    match format.unwrap_or("").to_ascii_uppercase().as_str() {
        "CR3" | "CR2" | "DNG" | "NEF" | "ARW" | "RAF" | "ORF" | "RW2" | "PEF" | "SRW" | "RAW" => 4,
        "TIFF" | "TIF" | "PNG" | "BMP" => 3,
        "HEIC" | "HEIF" | "AVIF" | "WEBP" | "JXL" => 2,
        "JPEG" | "JPG" => 1,
        _ => 0,
    }
}

pub(crate) fn asset_quality_key(asset: &AssetRecord) -> (u64, u64, u8) {
    let pixels = u64::from(asset.width.unwrap_or(0)) * u64::from(asset.height.unwrap_or(0));
    let bytes = asset.bytes.unwrap_or(0);
    let format = asset_format_label(asset);
    (pixels, bytes, format_quality_rank(format.as_deref()))
}

fn populate_duplicate_grid_into(
    groups: &[DuplicateGroup],
    matching: &mut u64,
    badges: &mut HashMap<i64, String>,
    group_index: &mut HashMap<i64, usize>,
    assets: &mut Vec<AssetRecord>,
    lanes: &mut Vec<GridLane>,
) {
    *matching = groups.iter().map(|g| g.assets.len() as u64).sum();
    let mut flat = Vec::new();
    let mut emitted_section = false;
    for (gidx, group) in groups.iter().enumerate() {
        let badge = format!("G{} DUP", gidx + 1);
        let lane_start = flat.len();
        let bytes = group.assets.first().and_then(|a| a.bytes);
        for asset in &group.assets {
            if flat.len() >= PAGE_LIMIT as usize {
                break;
            }
            badges.insert(asset.id, badge.clone());
            group_index.insert(asset.id, gidx);
            flat.push(asset.clone());
        }
        let lane_len = flat.len().saturating_sub(lane_start);
        if lane_len > 0 {
            let section = if !emitted_section {
                emitted_section = true;
                Some("LANE 1 - EXACT BYTES (IDENTICAL FILES)".to_owned())
            } else {
                None
            };
            let copies = group.assets.len();
            let subtitle = bytes
                .map(|b| {
                    format!(
                        "SAVE {}",
                        format_bytes_short(b * (copies.saturating_sub(1) as u64))
                    )
                })
                .unwrap_or_else(|| "IDENTICAL BYTES".to_owned());
            lanes.push(GridLane {
                group_index: gidx,
                section,
                title: format!("GROUP {} - EXACT DUP - {copies} COPIES", gidx + 1),
                subtitle,
                accent_warm: false,
                start: lane_start,
                len: lane_len,
            });
        }
        if flat.len() >= PAGE_LIMIT as usize {
            break;
        }
    }
    *assets = flat;
}

fn populate_similar_grid_into(
    groups: &[SimilarGroup],
    matching: &mut u64,
    badges: &mut HashMap<i64, String>,
    group_index: &mut HashMap<i64, usize>,
    assets: &mut Vec<AssetRecord>,
    lanes: &mut Vec<GridLane>,
) {
    *matching = groups.iter().map(|g| g.assets.len() as u64).sum();
    let mut flat = Vec::new();
    let mut prev_lane_kind: Option<u8> = None;
    for (gidx, group) in groups.iter().enumerate() {
        let (lane_kind, section_label, short, title_desc, accent_warm) = match group.evidence {
            MatchEvidence::ExactPixels => (
                2u8,
                "LANE 2 - SAME PIXELS (IDENTICAL DECODED IMAGE)",
                "SAME PX".to_owned(),
                "SAME PIXELS".to_owned(),
                false,
            ),
            MatchEvidence::ContainerSequence { animated } => (
                3u8,
                "LANE 3 - ANIMATED / MULTIPAGE SEQUENCE",
                if animated {
                    "ANIM".to_owned()
                } else {
                    "PAGES".to_owned()
                },
                if animated {
                    "ANIMATION TIMELINE MATCH".to_owned()
                } else {
                    "MULTIPAGE SEQUENCE MATCH".to_owned()
                },
                false,
            ),
            MatchEvidence::Visual {
                similarity_pct,
                transformed,
            } => (
                4u8,
                "LANE 4 - VISUAL PERCEPTUAL (256-BIT DHASH)",
                format!("VIS {similarity_pct}%"),
                if transformed {
                    format!("VISUAL {similarity_pct}% ROT/FLIP")
                } else {
                    format!("VISUAL {similarity_pct}%")
                },
                false,
            ),
            MatchEvidence::FrequencyHash {
                similarity_pct,
                transformed,
            } => (
                5u8,
                "LANE 5 - FREQUENCY HASH (2D DCT PHASH)",
                format!("DCT {similarity_pct}%"),
                if transformed {
                    format!("DCT PHASH {similarity_pct}% ROT/FLIP")
                } else {
                    format!("DCT PHASH {similarity_pct}%")
                },
                false,
            ),
            MatchEvidence::LocalGeometry {
                inliers,
                reflected,
                projective,
            } => {
                let kind_note = if projective {
                    "PROJ"
                } else if reflected {
                    "FLIP"
                } else {
                    "CROP"
                };
                (
                    6u8,
                    "LANE 6 - PYRAMID LOCAL GEOMETRY (CROPS / ZOOMS / BRIEF)",
                    format!("CROP {inliers}P"),
                    format!("{kind_note} {inliers} INLIERS"),
                    true,
                )
            }
            MatchEvidence::OrdinalGeometry {
                inliers,
                reflected,
                projective,
            } => {
                let kind_note = if projective {
                    "ORD PROJ"
                } else if reflected {
                    "ORD FLIP"
                } else {
                    "ORDINAL"
                };
                (
                    7u8,
                    "LANE 7 - ORDINAL EXPOSURE-CALIBRATED RANK",
                    format!("RANK {inliers}P"),
                    format!("{kind_note} {inliers} INLIERS"),
                    true,
                )
            }
            MatchEvidence::GradientGeometry {
                inliers,
                reflected,
                projective,
            } => {
                let kind_note = if projective {
                    "GRAD PROJ"
                } else if reflected {
                    "GRAD FLIP"
                } else {
                    "GRAD"
                };
                (
                    8u8,
                    "LANE 8 - MULTISCALE GRADIENT GEOMETRY (TONE / PERSPECTIVE)",
                    format!("GRAD {inliers}P"),
                    format!("{kind_note} {inliers} INLIERS"),
                    true,
                )
            }
            MatchEvidence::JointGeometry { inliers, piecewise } => (
                9u8,
                "LANE 9 - JOINT / NON-RIGID PIECEWISE MESH",
                if piecewise {
                    format!("MESH {inliers}P")
                } else {
                    format!("JOINT {inliers}P")
                },
                if piecewise {
                    format!("NON-RIGID MESH {inliers}P")
                } else {
                    format!("JOINT PROJECTIVE {inliers}P")
                },
                true,
            ),
            MatchEvidence::ColorScene { similarity_pct } => (
                10u8,
                "LANE 10 - COLOR & SCENE SIMILARITY",
                format!("COLOR {similarity_pct}%"),
                format!("COLOR & SCENE {similarity_pct}%"),
                true,
            ),
            MatchEvidence::BurstSeries { delta_secs } => (
                11u8,
                "LANE 11 - BURST SERIES (TIME PROXIMITY)",
                format!("BURST {delta_secs}S"),
                format!("BURST SERIES ({delta_secs}S APART)"),
                true,
            ),
            MatchEvidence::FilenamePair { raw_jpeg } => (
                12u8,
                "LANE 12 - RAW+JPEG / FILENAME PAIRS",
                if raw_jpeg {
                    "RAW+JPG".to_owned()
                } else {
                    "NAME".to_owned()
                },
                if raw_jpeg {
                    "RAW + JPEG PAIR".to_owned()
                } else {
                    "FILENAME / COPY PAIR".to_owned()
                },
                false,
            ),
        };
        let best_key = group
            .assets
            .iter()
            .map(asset_quality_key)
            .max()
            .unwrap_or((0, 0, 0));
        let worst_key = group
            .assets
            .iter()
            .map(asset_quality_key)
            .min()
            .unwrap_or((0, 0, 0));
        let has_quality_diff = best_key > worst_key;
        let lane_start = flat.len();
        for asset in &group.assets {
            if flat.len() >= PAGE_LIMIT as usize {
                break;
            }
            let badge = if has_quality_diff {
                let key = asset_quality_key(asset);
                if key == best_key {
                    format!("G{} {short} BEST", gidx + 1)
                } else {
                    format!("G{} {short} LOW", gidx + 1)
                }
            } else {
                format!("G{} {short}", gidx + 1)
            };
            badges.insert(asset.id, badge);
            group_index.insert(asset.id, gidx);
            flat.push(asset.clone());
        }
        let lane_len = flat.len().saturating_sub(lane_start);
        if lane_len > 0 {
            let section = if prev_lane_kind != Some(lane_kind) {
                prev_lane_kind = Some(lane_kind);
                Some(section_label.to_owned())
            } else {
                None
            };
            let copies = group.assets.len();
            let subtitle = match (group.assets[0].width, group.assets[0].height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => format!("BEST {w}X{h}"),
                _ => "PRESS V TO COMPARE".to_owned(),
            };
            lanes.push(GridLane {
                group_index: gidx,
                section,
                title: format!("GROUP {} - {title_desc} - {copies} COPIES", gidx + 1),
                subtitle,
                accent_warm,
                start: lane_start,
                len: lane_len,
            });
        }
        if flat.len() >= PAGE_LIMIT as usize {
            break;
        }
    }
    *assets = flat;
}

fn folder_display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn build_rows(
    facets: &Facets,
    total: u64,
    favorites: u64,
    rated: u64,
    duplicates: u64,
    similar: u64,
    visual_progress: Option<(usize, usize)>,
    root_infos: &[RootInfo],
    root_counts: &HashMap<i64, u64>,
) -> Vec<SidebarRow> {
    let mut rows = vec![
        SidebarRow::header("LIBRARY"),
        SidebarRow::facet("All photos".to_owned(), total, Filter::All),
        SidebarRow::facet("Favorites".to_owned(), favorites, Filter::Favorites),
        SidebarRow::duplicates(duplicates),
        SidebarRow::similar(similar, visual_progress),
    ];
    if rated > 0 {
        rows.push(SidebarRow::facet("Rated".to_owned(), rated, Filter::MinRating(1)));
    }
    rows.push(SidebarRow::settings());
    rows.push(SidebarRow::header("FOLDERS"));
    for root in root_infos {
        let count = root_counts.get(&root.id).copied().unwrap_or(0);
        rows.push(SidebarRow::facet(
            folder_display_name(&root.path),
            count,
            Filter::Root(root.id),
        ));
    }
    rows.push(SidebarRow::add_folder());
    if !facets.years.is_empty() {
        rows.push(SidebarRow::header("YEARS"));
        for year in &facets.years {
            if let Ok(value) = year.label.parse::<i32>() {
                rows.push(SidebarRow::facet(
                    year.label.clone(),
                    year.count,
                    Filter::Year(value),
                ));
            }
        }
    }
    if !facets.albums.is_empty() {
        rows.push(SidebarRow::header("ALBUMS"));
        for album in facets.albums.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                album.label.clone(),
                album.count,
                Filter::Album(album.label.clone()),
            ));
        }
    }
    if !facets.countries.is_empty() || !facets.cities.is_empty() {
        rows.push(SidebarRow::header("PLACES"));
        for country in facets.countries.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                country.label.clone(),
                country.count,
                Filter::Country(country.label.clone()),
            ));
        }
        for city in facets.cities.iter().take(MAX_FACET_ROWS) {
            if facets.countries.iter().any(|country| country.label == city.label) {
                continue;
            }
            rows.push(SidebarRow::facet(
                city.label.clone(),
                city.count,
                Filter::City(city.label.clone()),
            ));
        }
    }
    if !facets.persons.is_empty() {
        rows.push(SidebarRow::header("PEOPLE"));
        for person in facets.persons.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                person.label.clone(),
                person.count,
                Filter::Person(person.label.clone()),
            ));
        }
    }
    if !facets.keywords.is_empty() {
        rows.push(SidebarRow::header("KEYWORDS"));
        for keyword in facets.keywords.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                keyword.label.clone(),
                keyword.count,
                Filter::Keyword(keyword.label.clone()),
            ));
        }
    }
    rows
}

/// The browser's font is a 5x7 ASCII bitmap, so labels are transliterated for
/// display only. The catalog keeps the original Unicode names.
#[must_use]
pub fn ascii_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'А' => out.push('A'),
            'Б' => out.push('B'),
            'В' => out.push('V'),
            'Г' => out.push('G'),
            'Д' => out.push('D'),
            'Е' | 'Ё' => out.push('E'),
            'Ж' => out.push_str("Zh"),
            'З' => out.push('Z'),
            'И' => out.push('I'),
            'Й' => out.push('J'),
            'К' => out.push('K'),
            'Л' => out.push('L'),
            'М' => out.push('M'),
            'Н' => out.push('N'),
            'О' => out.push('O'),
            'П' => out.push('P'),
            'Р' => out.push('R'),
            'С' => out.push('S'),
            'Т' => out.push('T'),
            'У' => out.push('U'),
            'Ф' => out.push('F'),
            'Х' => out.push('H'),
            'Ц' => out.push_str("Ts"),
            'Ч' => out.push_str("Ch"),
            'Ш' => out.push_str("Sh"),
            'Щ' => out.push_str("Shch"),
            'Ъ' | 'Ь' => {}
            'Ы' => out.push('Y'),
            'Э' => out.push('E'),
            'Ю' => out.push_str("Yu"),
            'Я' => out.push_str("Ya"),
            'а' => out.push('a'),
            'б' => out.push('b'),
            'в' => out.push('v'),
            'г' => out.push('g'),
            'д' => out.push('d'),
            'е' | 'ё' => out.push('e'),
            'ж' => out.push_str("zh"),
            'з' => out.push('z'),
            'и' => out.push('i'),
            'й' => out.push('j'),
            'к' => out.push('k'),
            'л' => out.push('l'),
            'м' => out.push('m'),
            'н' => out.push('n'),
            'о' => out.push('o'),
            'п' => out.push('p'),
            'р' => out.push('r'),
            'с' => out.push('s'),
            'т' => out.push('t'),
            'у' => out.push('u'),
            'ф' => out.push('f'),
            'х' => out.push('h'),
            'ц' => out.push_str("ts"),
            'ч' => out.push_str("ch"),
            'ш' => out.push_str("sh"),
            'щ' => out.push_str("shch"),
            'ъ' | 'ь' => {}
            'ы' => out.push('y'),
            'э' => out.push('e'),
            'ю' => out.push_str("yu"),
            'я' => out.push_str("ya"),
            '—' | '–' => out.push('-'),
            '«' | '»' | '“' | '”' => out.push('"'),
            '’' | '‘' => out.push('\''),
            other if other.is_ascii() => out.push(other),
            other if other.is_whitespace() => out.push(' '),
            _ => out.push('?'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use rrrah_catalog::{
        date::CaptureTime,
        ingest::{AlbumDraft, AssetDraft, MediaFlags, PersonDraft, PlaceTags},
    };

    fn draft(uuid: &str, year: i32, city: Option<&str>, favorite: bool) -> AssetDraft {
        AssetDraft {
            uuid: uuid.to_owned(),
            rel_path: PathBuf::from(format!("{year}/{uuid}.jpg")),
            original_filename: format!("{uuid}.jpg"),
            content_hash: None,
            bytes: Some(1),
            format: Some("jpeg".into()),
            width: Some(1),
            height: Some(1),
            capture: CaptureTime::parse(&format!("{year}-06-01T10:00:00Z"), None),
            gps: city.map(|_| (41.0, 44.0)),
            place: PlaceTags {
                name: city.map(str::to_owned),
                city: city.map(str::to_owned),
                state: None,
                country: city.map(|_| "Georgia".to_owned()),
                country_code: Some("GE".into()),
            },
            favorite,
            hidden: false,
            rating: None,
            media: MediaFlags::default(),
            uti: None,
            date_added: None,
            date_modified: None,
            albums: vec![AlbumDraft {
                uuid: None,
                title: "Trip".into(),
                folder_path: "Travel".into(),
            }],
            keywords: vec!["family".into()],
            persons: vec![PersonDraft {
                uuid: None,
                name: "Ana".into(),
            }],
            sidecar_path: None,
        }
    }

    fn catalog() -> Catalog {
        let mut catalog = Catalog::open_in_memory().unwrap();
        let root = catalog
            .root(Path::new("/library"), rrrah_catalog::RootKind::AppleExport)
            .unwrap();
        catalog
            .apply(
                root,
                &[
                    draft("A", 2020, Some("Tbilisi"), true),
                    draft("B", 2021, Some("Batumi"), false),
                    draft("C", 2021, None, false),
                ],
            )
            .unwrap();
        catalog
    }

    #[test]
    fn sidebar_rows_start_with_all_and_favorites() {
        let catalog = catalog();
        let state = LibraryState::new(&catalog).unwrap();
        assert_eq!(state.rows[0].label, "LIBRARY");
        assert!(state.rows[0].is_header());
        assert_eq!(state.rows[1].label, "All photos");
        assert_eq!(state.rows[1].count, 3);
        assert_eq!(state.rows[2].label, "Favorites");
        assert_eq!(state.rows[2].count, 1);
        assert!(state.rows.iter().any(|row| row.label == "YEARS"));
        assert!(state.rows.iter().any(|row| row.label == "ALBUMS"));
        assert!(state.rows.iter().any(|row| row.label == "Ana"));
    }

    #[test]
    fn filtering_narrows_the_page_and_resets_selection() {
        let catalog = catalog();
        let mut state = LibraryState::new(&catalog).unwrap();
        assert_eq!(state.assets.len(), 3);
        state.set_filter(Filter::Year(2021), &catalog).unwrap();
        assert_eq!(state.assets.len(), 2);
        assert_eq!(state.matching, 2);
        assert_eq!(state.selected, 0);
        assert_eq!(state.filter_label(), "YEAR 2021");
        state.set_filter(Filter::City("Batumi".into()), &catalog).unwrap();
        assert_eq!(state.assets.len(), 1);
        assert_eq!(state.assets[0].uuid, "B");
        state.set_filter(Filter::Favorites, &catalog).unwrap();
        assert_eq!(state.assets.len(), 1);
        assert_eq!(state.assets[0].uuid, "A");
        state.set_filter(Filter::Person("Ana".into()), &catalog).unwrap();
        assert_eq!(state.assets.len(), 3);
        state.set_filter(Filter::All, &catalog).unwrap();
        assert_eq!(state.assets.len(), 3);
    }

    #[test]
    fn activating_a_header_does_nothing() {
        let catalog = catalog();
        let mut state = LibraryState::new(&catalog).unwrap();
        assert!(!state.activate_row(0, &catalog).unwrap());
        assert_eq!(state.filter, Filter::All);
        let year_row = state
            .rows
            .iter()
            .position(|row| row.filter == Some(Filter::Year(2020)))
            .unwrap();
        assert!(state.activate_row(year_row, &catalog).unwrap());
        assert_eq!(state.filter, Filter::Year(2020));
        assert_eq!(state.assets.len(), 1);
    }

    #[test]
    fn duplicates_row_is_a_tool_row_with_the_group_count() {
        let mut catalog = Catalog::open_in_memory().unwrap();
        let root = catalog
            .root(Path::new("/library"), rrrah_catalog::RootKind::AppleExport)
            .unwrap();
        let mut a = draft("A", 2020, Some("Tbilisi"), true);
        a.content_hash = Some("same-bytes".into());
        let mut duplicate = draft("D", 2020, None, false);
        duplicate.rel_path = PathBuf::from("2020/D.jpg");
        duplicate.content_hash = Some("same-bytes".into());
        let mut b = draft("B", 2021, None, false);
        b.content_hash = Some("unique".into());
        catalog.apply(root, &[a, duplicate, b]).unwrap();

        let mut state = LibraryState::new(&catalog).unwrap();
        let row = state
            .rows
            .iter()
            .find(|row| row.is_duplicates())
            .expect("duplicates row");
        assert_eq!(row.label, "Duplicates");
        assert_eq!(row.count, 1, "one exact-duplicate group");
        assert!(!row.is_header());
        assert_eq!(state.rows[3].label, "Duplicates");
        let row_index = state.rows.iter().position(|row| row.is_duplicates()).unwrap();
        assert!(
            state.activate_row(row_index, &catalog).unwrap(),
            "activating Duplicates filters the grid to duplicate photos only"
        );
        assert_eq!(state.filter, Filter::Duplicates);
        assert_eq!(state.assets.len(), 2, "only the 2 duplicate assets are shown");
        assert!(state.assets.iter().all(|a| a.uuid != "B"));
        assert!(state.asset_badges.contains_key(&state.assets[0].id));
        state.set_duplicate_groups(7);
        assert_eq!(state.duplicate_groups, 7);
        assert_eq!(
            state.rows.iter().find(|row| row.is_duplicates()).unwrap().count,
            7
        );
    }

    #[test]
    fn similar_row_filters_grid_to_similar_assets() {
        use rrrah_catalog::{LOCAL_FEATURE_RECIPE_VERSION, StoredLocalFeatures};

        let mut catalog = Catalog::open_in_memory().unwrap();
        let root = catalog
            .root(Path::new("/library"), rrrah_catalog::RootKind::Folder)
            .unwrap();
        let mut s1 = draft("S1", 2020, None, false);
        s1.content_hash = Some("h1".into());
        s1.width = Some(100);
        s1.height = Some(100);
        let mut s2 = draft("S2", 2020, None, false);
        s2.rel_path = PathBuf::from("2020/S2.png");
        s2.content_hash = Some("h2".into());
        s2.width = Some(100);
        s2.height = Some(100);
        let mut u = draft("U", 2021, None, false);
        u.rel_path = PathBuf::from("2021/U.png");
        u.content_hash = Some("h3".into());
        u.width = Some(100);
        u.height = Some(100);
        catalog.apply(root, &[s1, s2, u]).unwrap();

        let id1 = catalog.asset_id_by_uuid("S1").unwrap().unwrap();
        let id2 = catalog.asset_id_by_uuid("S2").unwrap().unwrap();
        let id3 = catalog.asset_id_by_uuid("U").unwrap().unwrap();
        catalog
            .upsert_local_features(&[
                StoredLocalFeatures {
                    asset_id: id1,
                    recipe: LOCAL_FEATURE_RECIPE_VERSION,
                    width: 100,
                    height: 100,
                    pixel_digest: "same-pixels".into(),
                    features: vec![],
                },
                StoredLocalFeatures {
                    asset_id: id2,
                    recipe: LOCAL_FEATURE_RECIPE_VERSION,
                    width: 100,
                    height: 100,
                    pixel_digest: "same-pixels".into(),
                    features: vec![],
                },
                StoredLocalFeatures {
                    asset_id: id3,
                    recipe: LOCAL_FEATURE_RECIPE_VERSION,
                    width: 100,
                    height: 100,
                    pixel_digest: "different".into(),
                    features: vec![],
                },
            ])
            .unwrap();

        let mut state = LibraryState::new(&catalog).unwrap();
        let row_index = state.rows.iter().position(|row| row.is_similar()).unwrap();
        assert!(state.activate_row(row_index, &catalog).unwrap());
        assert_eq!(state.filter, Filter::Similar);
        assert_eq!(state.assets.len(), 2);
        assert!(state.assets.iter().all(|a| a.uuid != "U"));
        assert!(
            state
                .asset_badges
                .get(&id1)
                .is_some_and(|b| b.contains("SAME PX"))
        );
    }

    #[test]
    fn selection_moves_by_grid_rows() {
        let catalog = catalog();
        let mut state = LibraryState::new(&catalog).unwrap();
        state.move_selection(1, 0, 2);
        assert_eq!(state.selected, 1);
        state.move_selection(0, 1, 2);
        assert_eq!(state.selected, 2);
        state.move_selection(0, 1, 2);
        assert_eq!(state.selected, 2, "clamped at the last asset");
        state.move_selection(-5, -5, 2);
        assert_eq!(state.selected, 0, "clamped at the first asset");
    }

    #[test]
    fn asset_path_uses_the_registered_root() {
        let catalog = catalog();
        let state = LibraryState::new(&catalog).unwrap();
        let path = state.asset_path(0).unwrap();
        assert!(path.starts_with("/library"));
        assert!(path.to_string_lossy().ends_with(".jpg"));
    }

    #[test]
    fn scrolling_is_clamped() {
        let catalog = catalog();
        let mut state = LibraryState::new(&catalog).unwrap();
        state.scroll_by(-100.0, 50.0);
        assert_eq!(state.scroll, 50.0);
        state.scroll_by(1000.0, 50.0);
        assert_eq!(state.scroll, 0.0);
        state.sidebar_scroll_by(-20.0, 10.0);
        assert_eq!(state.sidebar_scroll, 10.0);
    }

    #[test]
    fn labels_transliterate_for_the_bitmap_font() {
        assert_eq!(ascii_label("Грузия 2023"), "Gruziya 2023");
        assert_eq!(ascii_label("Щука"), "Shchuka");
        assert_eq!(ascii_label("Ёлка"), "Elka");
        assert_eq!(ascii_label("naïve"), "na?ve");
        assert_eq!(ascii_label("Tokyo"), "Tokyo");
    }

    #[test]
    fn folders_and_rating_rows_filter_assets() {
        let mut catalog = catalog();
        let folder = Path::new("/photos/vacation");
        let second_root = catalog.root(folder, rrrah_catalog::RootKind::Folder).unwrap();
        let mut item = draft("D", 2022, None, false);
        item.rating = Some(5);
        catalog.apply(second_root, &[item]).unwrap();

        let mut state = LibraryState::new(&catalog).unwrap();
        assert!(state.rows.iter().any(|row| row.label == "FOLDERS"));
        assert!(state.rows.iter().any(|row| row.is_add_folder()));
        assert!(
            state
                .rows
                .iter()
                .any(|row| row.label == "vacation" && row.count == 1)
        );
        assert!(
            state
                .rows
                .iter()
                .any(|row| row.filter == Some(Filter::MinRating(1)) && row.count == 1)
        );

        state.set_filter(Filter::Root(second_root), &catalog).unwrap();
        assert_eq!(state.assets.len(), 1);
        assert_eq!(state.assets[0].uuid, "D");
        assert_eq!(state.filter_label(), "FOLDER vacation");

        state.set_filter(Filter::MinRating(1), &catalog).unwrap();
        assert_eq!(state.assets.len(), 1);
        assert_eq!(state.assets[0].uuid, "D");
    }

    #[test]
    fn duplicate_and_similar_filters_populate_lanes_and_navigate_between_them() {
        use rrrah_catalog::{LOCAL_FEATURE_RECIPE_VERSION, StoredLocalFeatures};

        let mut catalog = Catalog::open_in_memory().unwrap();
        let root = catalog
            .root(Path::new("/library"), rrrah_catalog::RootKind::Folder)
            .unwrap();
        let mut a1 = draft("A1", 2020, None, false);
        a1.content_hash = Some("dup-a".into());
        a1.bytes = Some(2048);
        let mut a2 = draft("A2", 2020, None, false);
        a2.rel_path = PathBuf::from("2020/A2.jpg");
        a2.content_hash = Some("dup-a".into());
        a2.bytes = Some(2048);

        let mut b1 = draft("B1", 2021, None, false);
        b1.content_hash = Some("dup-b".into());
        b1.bytes = Some(1024);
        let mut b2 = draft("B2", 2021, None, false);
        b2.rel_path = PathBuf::from("2021/B2.jpg");
        b2.content_hash = Some("dup-b".into());
        b2.bytes = Some(1024);

        let mut s1 = draft("S1", 2022, None, false);
        s1.content_hash = Some("h1".into());
        let mut s2 = draft("S2", 2022, None, false);
        s2.rel_path = PathBuf::from("2022/S2.jpg");
        s2.content_hash = Some("h2".into());

        catalog.apply(root, &[a1, a2, b1, b2, s1, s2]).unwrap();
        let sid1 = catalog.asset_id_by_uuid("S1").unwrap().unwrap();
        let sid2 = catalog.asset_id_by_uuid("S2").unwrap().unwrap();
        catalog
            .upsert_local_features(&[
                StoredLocalFeatures {
                    asset_id: sid1,
                    recipe: LOCAL_FEATURE_RECIPE_VERSION,
                    width: 64,
                    height: 48,
                    pixel_digest: "px".into(),
                    features: vec![],
                },
                StoredLocalFeatures {
                    asset_id: sid2,
                    recipe: LOCAL_FEATURE_RECIPE_VERSION,
                    width: 64,
                    height: 48,
                    pixel_digest: "px".into(),
                    features: vec![],
                },
            ])
            .unwrap();

        let mut state = LibraryState::new(&catalog).unwrap();
        assert!(!state.is_lane_view());
        assert!(state.lanes.is_empty());

        assert!(state.switch_to_cached_duplicates());
        assert!(state.is_lane_view());
        assert_eq!(state.lanes.len(), 2);
        assert!(
            state.lanes[0]
                .section
                .as_deref()
                .is_some_and(|s| s.contains("LANE 1"))
        );
        assert!(state.lanes[1].section.is_none());
        assert_eq!(state.lanes[0].start, 0);
        assert_eq!(state.lanes[0].len, 2);
        assert_eq!(state.lanes[1].start, 2);
        assert_eq!(state.lanes[1].len, 2);

        assert_eq!(state.selected, 0);
        state.move_selection_in_lanes(0, 1, 4);
        assert_eq!(state.selected, 2, "ArrowDown steps into the second lane");
        state.move_selection_in_lanes(0, -1, 4);
        assert_eq!(state.selected, 0, "ArrowUp steps back to the first lane");

        assert!(state.switch_to_cached_similar(SimilarSearchOptions::balanced()));
        assert_eq!(state.lanes.len(), 1);
        assert!(
            state.lanes[0]
                .section
                .as_deref()
                .is_some_and(|s| s.contains("LANE 2 - SAME PIXELS"))
        );

        state.set_filter(Filter::All, &catalog).unwrap();
        assert!(!state.is_lane_view());
        assert!(state.lanes.is_empty());
    }
}
