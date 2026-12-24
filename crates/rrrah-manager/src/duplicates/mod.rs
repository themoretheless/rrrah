//! Duplicate review state and safe duplicate removal.
//!
//! The review is built from the catalog's exact duplicate groups: assets that
//! share a non-empty BLAKE3 content hash (byte-identical files). The split
//! screen shows one pair at a time — the group's first asset on the left and
//! one challenger on the right. Deleting a side moves that file to the OS
//! Trash through a [`TrashSink`] and removes its catalog row; the other copy
//! stays in the library.
//!
//! The state machine is pure data plus catalog calls, so it is tested without
//! a window or a GPU. The production sink is [`SystemTrash`]; tests use
//! `DirectoryTrash` (test-only) or their own [`TrashSink`] implementation.
#![allow(clippy::assigning_clones, clippy::too_many_lines)]

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use rrrah_catalog::{
    AssetFilter, AssetRecord, Catalog, CatalogError, DuplicateGroup, MatchEvidence, SimilarGroup,
    SimilarSearchOptions,
};

mod trash;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub use trash::DirectoryTrash;
pub use trash::{SystemTrash, TrashSink};

/// Which half of the split screen an action targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    /// The copy that stays when this side is deleted.
    #[must_use]
    #[allow(dead_code)] // part of the review contract; the window works with Side directly
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Which kind of duplicate review is currently active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKind {
    Exact,
    Similar(SimilarSearchOptions),
}

/// Sensitivity preset for perceptual near-duplicate clustering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SimilarityPreset {
    Strict,
    Balanced,
    Loose,
    Ultra,
}

impl SimilarityPreset {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Strict => Self::Balanced,
            Self::Balanced => Self::Loose,
            Self::Loose => Self::Ultra,
            Self::Ultra => Self::Strict,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Strict => "STRICT",
            Self::Balanced => "BALANCED",
            Self::Loose => "LOOSE",
            Self::Ultra => "ULTRA",
        }
    }
}

#[derive(Debug, Clone)]
struct ReviewGroup {
    key: String,
    similarity_pct: Option<u8>,
    evidence: Option<MatchEvidence>,
    assets: Vec<AssetRecord>,
}

impl From<DuplicateGroup> for ReviewGroup {
    fn from(group: DuplicateGroup) -> Self {
        Self {
            key: group.content_hash,
            similarity_pct: None,
            evidence: None,
            assets: group.assets,
        }
    }
}

impl From<SimilarGroup> for ReviewGroup {
    fn from(group: SimilarGroup) -> Self {
        Self {
            key: group.key,
            similarity_pct: Some(group.similarity_pct),
            evidence: Some(group.evidence),
            assets: group.assets,
        }
    }
}

/// The pair currently shown on the split screen, with resolved paths and
/// progress counters for the header.
#[derive(Debug, Clone)]
pub struct DuplicatePairView {
    pub left: AssetRecord,
    pub right: AssetRecord,
    /// Resolved path of the left asset (root + relative path), if the root is
    /// registered in the catalog.
    pub left_path: Option<PathBuf>,
    /// Resolved path of the right asset, if the root is registered.
    pub right_path: Option<PathBuf>,
    /// Zero-based index of the current group among the remaining groups.
    pub group_index: usize,
    /// Number of groups still present in the review.
    pub group_total: usize,
    /// Number of copies in the current group.
    pub copies: usize,
    /// Zero-based index of the challenger shown on the right (`assets[1 + pair_index]`).
    pub pair_index: usize,
    /// Number of challengers in the current group (`copies - 1`).
    pub pair_total: usize,
    /// Perceptual similarity percentage (Present in Similar mode).
    pub similarity_pct: Option<u8>,
    /// Exact evidence class for this pair in Similar mode.
    pub evidence: Option<MatchEvidence>,
}

/// Review queue for exact or perceptual duplicate groups.
#[derive(Debug)]
pub struct DuplicateReview {
    kind: ReviewKind,
    groups: Vec<ReviewGroup>,
    roots: HashMap<i64, PathBuf>,
    initial_groups: usize,
    group_index: usize,
    pair_index: usize,
    removed: usize,
    trashed: usize,
    message: String,
    error: Option<String>,
}

impl DuplicateReview {
    pub fn from_exact_groups(groups: Vec<DuplicateGroup>, roots: HashMap<i64, PathBuf>) -> Self {
        let groups: Vec<ReviewGroup> = groups.into_iter().map(ReviewGroup::from).collect();
        Self {
            kind: ReviewKind::Exact,
            initial_groups: groups.len(),
            groups,
            roots,
            group_index: 0,
            pair_index: 0,
            removed: 0,
            trashed: 0,
            message: String::new(),
            error: None,
        }
    }

    pub fn from_similar_groups(
        options: SimilarSearchOptions,
        groups: Vec<SimilarGroup>,
        roots: HashMap<i64, PathBuf>,
    ) -> Self {
        let groups: Vec<ReviewGroup> = groups.into_iter().map(ReviewGroup::from).collect();
        Self {
            kind: ReviewKind::Similar(options),
            initial_groups: groups.len(),
            groups,
            roots,
            group_index: 0,
            pair_index: 0,
            removed: 0,
            trashed: 0,
            message: String::new(),
            error: None,
        }
    }

    /// Loads all exact duplicate groups from `catalog`.
    ///
    /// # Errors
    ///
    /// Returns the catalog error when the groups or roots cannot be queried.
    pub fn load(catalog: &Catalog) -> Result<Self, CatalogError> {
        let groups = catalog.duplicate_groups()?;
        let roots = root_map(catalog)?;
        Ok(Self::from_exact_groups(groups, roots))
    }

    /// Loads visually similar photo groups across all `rrrah-dedup` lanes.
    #[cfg(test)]
    pub fn load_similar(catalog: &Catalog, options: SimilarSearchOptions) -> Result<Self, CatalogError> {
        let groups = catalog.similar_groups_with_options(options)?;
        let roots = root_map(catalog)?;
        Ok(Self::from_similar_groups(options, groups, roots))
    }

    #[must_use]
    pub fn kind(&self) -> ReviewKind {
        self.kind
    }

    pub fn jump_to_group(&mut self, group_index: usize) {
        self.jump_to_pair(group_index, 0);
    }

    pub fn jump_to_pair(&mut self, group_index: usize, pair_index: usize) {
        if self.groups.is_empty() {
            self.group_index = 0;
            self.pair_index = 0;
            return;
        }
        self.group_index = group_index.min(self.groups.len() - 1);
        let max_pair = self.groups[self.group_index].assets.len().saturating_sub(2);
        self.pair_index = pair_index.min(max_pair);
        self.error = None;
    }

    /// Number of duplicate groups found when the review started.
    #[must_use]
    pub fn initial_groups(&self) -> usize {
        self.initial_groups
    }

    /// Number of duplicate groups still present in the catalog.
    #[must_use]
    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    /// Number of duplicate catalog rows removed during this review.
    #[must_use]
    pub fn removed(&self) -> usize {
        self.removed
    }

    /// Number of files moved to the trash during this review.
    #[must_use]
    pub fn trashed(&self) -> usize {
        self.trashed
    }

    /// Result of the last successful action, for the status line.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Last failure, if any. Cleared by the next successful action or skip.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The pair currently on the split screen, or `None` when the review is
    /// empty or finished.
    #[must_use]
    pub fn current_pair(&self) -> Option<DuplicatePairView> {
        let group = self.groups.get(self.group_index)?;
        let copies = group.assets.len();
        let right_index = 1 + self.pair_index;
        if copies < 2 || right_index >= copies {
            return None;
        }
        let left = group.assets[0].clone();
        let right = group.assets[right_index].clone();
        let left_path = self
            .roots
            .get(&left.root_id)
            .map(|root| root.join(&left.rel_path));
        let right_path = self
            .roots
            .get(&right.root_id)
            .map(|root| root.join(&right.rel_path));
        Some(DuplicatePairView {
            left,
            right,
            left_path,
            right_path,
            group_index: self.group_index,
            group_total: self.groups.len(),
            copies,
            pair_index: self.pair_index,
            pair_total: copies - 1,
            similarity_pct: group.similarity_pct,
            evidence: group.evidence,
        })
    }

    /// True when there is no pair left to review (no duplicates, or finished).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.current_pair().is_none()
    }

    /// Keeps both copies and advances to the next pair.
    pub fn skip(&mut self) {
        let Some(group) = self.groups.get(self.group_index) else {
            return;
        };
        let copies = group.assets.len();
        let right_index = 1 + self.pair_index;
        if copies < 2 || right_index >= copies {
            return;
        }
        if self.pair_index + 2 < copies {
            self.pair_index += 1;
        } else {
            self.group_index += 1;
            self.pair_index = 0;
        }
        self.error = None;
        self.message = "KEPT BOTH - NOTHING REMOVED".to_owned();
    }

    /// Deletes the left copy: moves it to trash, removes its catalog row and
    /// advances to the next pair. Returns `true` when the catalog changed.
    #[allow(dead_code)] // contract API; the window calls delete_side
    pub fn delete_left(&mut self, catalog: &mut Catalog, trash: &dyn TrashSink) -> bool {
        self.delete_side(Side::Left, catalog, trash)
    }

    /// Deletes the right copy: moves it to trash, removes its catalog row and
    /// advances to the next pair. Returns `true` when the catalog changed.
    #[allow(dead_code)] // contract API; the window calls delete_side
    pub fn delete_right(&mut self, catalog: &mut Catalog, trash: &dyn TrashSink) -> bool {
        self.delete_side(Side::Right, catalog, trash)
    }

    /// Returns whichever side of the current pair has lower quality using the
    /// same `(pixels, bytes, format_quality_rank)` key shown in the UI.
    /// On exact quality ties, keeps the left anchor (returns [`Side::Right`]).
    #[must_use]
    pub fn smaller_side(&self) -> Option<Side> {
        let pair = self.current_pair()?;
        let side =
            if crate::state::asset_quality_key(&pair.left) < crate::state::asset_quality_key(&pair.right) {
                Side::Left
            } else {
                Side::Right
            };
        Some(side)
    }

    /// Keeps the higher-resolution / larger-file / higher-format-rank copy and
    /// moves the worse one to trash. On exact quality ties, keeps the left anchor.
    pub fn delete_smaller(&mut self, catalog: &mut Catalog, trash: &dyn TrashSink) -> bool {
        let Some(side) = self.smaller_side() else {
            return self.fail("NO PAIR TO DELETE");
        };
        self.delete_side(side, catalog, trash)
    }

    /// Deletes one side of the current pair.
    ///
    /// The file is moved to `trash` first and the catalog row is removed only
    /// after the move succeeds. A missing file whose library root still exists
    /// is removed from the catalog without touching the trash. A file still
    /// referenced by another catalog asset is never moved.
    pub fn delete_side(&mut self, side: Side, catalog: &mut Catalog, trash: &dyn TrashSink) -> bool {
        let Some(pair) = self.current_pair() else {
            return self.fail("NO PAIR TO DELETE");
        };
        let (target, other) = match side {
            Side::Left => (&pair.left, &pair.right),
            Side::Right => (&pair.right, &pair.left),
        };
        let target_name = asset_name(target);
        let other_name = asset_name(other);
        let old_group_index = pair.group_index;
        let old_key = self
            .groups
            .get(old_group_index)
            .map_or_else(String::new, |group| group.key.clone());

        // Resolve the physical path through the catalog root.
        let (root, rel_path) = match catalog.asset_location(target.id) {
            Ok(location) => location,
            Err(error) => return self.fail(format!("CATALOG LOOKUP FAILED: {error}")),
        };
        if !root.is_dir() {
            return self.fail(format!("LIBRARY ROOT MISSING: {target_name}"));
        }
        let path = root.join(&rel_path);

        // Never touch a physical file that another catalog row points at
        // (including overlapping/nested roots, symlinked roots, hardlinks, or
        // case-variant paths on case-insensitive filesystems).
        let roots_by_id = match root_map(catalog) {
            Ok(roots) => roots,
            Err(error) => return self.fail(format!("SHARED FILE CHECK FAILED: {error}")),
        };
        let all_assets = match catalog.query(&AssetFilter {
            include_hidden: true,
            limit: None,
            ..AssetFilter::default()
        }) {
            Ok(assets) => assets,
            Err(error) => return self.fail(format!("SHARED FILE CHECK FAILED: {error}")),
        };
        let target_meta = file_identity(&path);
        let target_canon = fs::canonicalize(&path).ok();
        let target_shared = all_assets.iter().any(|asset| {
            if asset.id == target.id {
                return false;
            }
            if asset.root_id == target.root_id && asset.rel_path == target.rel_path {
                return true;
            }
            let Some(other_root) = roots_by_id.get(&asset.root_id) else {
                return false;
            };
            let other_path = other_root.join(&asset.rel_path);
            same_physical_file(&other_path, &path, target_meta, target_canon.as_deref())
        });
        if target_shared {
            return self.fail(format!("SHARED FILE - NOT TRASHED: {target_name}"));
        }

        let mut sidecar_warning: Option<String> = None;
        let mut file_missing = false;
        if path.exists() {
            if path.is_dir() {
                return self.fail(format!("NOT A FILE - NOT TRASHED: {target_name}"));
            }
            if let Err(error) = trash.trash(&path) {
                return self.fail(format!("TRASH FAILED: {error}"));
            }
            self.trashed += 1;

            // The XMP sidecar travels with the photo. A sidecar problem is a
            // warning, not a reason to keep a duplicate catalog row.
            let sidecar_rel = format!("{}.xmp", target.rel_path);
            match rrrah_catalog::project::sidecar_path(catalog, target.id) {
                Ok(sidecar) if sidecar != path => {
                    if sidecar.exists() && !sidecar.is_dir() {
                        let sidecar_meta = file_identity(&sidecar);
                        let sidecar_canon = fs::canonicalize(&sidecar).ok();
                        let sidecar_shared = all_assets.iter().any(|asset| {
                            if asset.id == target.id {
                                return false;
                            }
                            if asset.root_id == target.root_id && asset.rel_path == sidecar_rel {
                                return true;
                            }
                            let Some(other_root) = roots_by_id.get(&asset.root_id) else {
                                return false;
                            };
                            let other_asset_path = other_root.join(&asset.rel_path);
                            if same_physical_file(
                                &other_asset_path,
                                &sidecar,
                                sidecar_meta,
                                sidecar_canon.as_deref(),
                            ) {
                                return true;
                            }
                            let other_sidecar_path = other_root.join(format!("{}.xmp", asset.rel_path));
                            same_physical_file(
                                &other_sidecar_path,
                                &sidecar,
                                sidecar_meta,
                                sidecar_canon.as_deref(),
                            )
                        });
                        if sidecar_shared {
                            sidecar_warning = Some("SIDECAR SHARED - NOT TRASHED".to_owned());
                        } else if let Err(error) = trash.trash(&sidecar) {
                            sidecar_warning = Some(format!("SIDECAR TRASH FAILED: {error}"));
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    sidecar_warning = Some(format!("SIDECAR LOOKUP FAILED: {error}"));
                }
            }
        } else {
            file_missing = true;
        }

        match catalog.remove_asset(target.id) {
            Err(error) => return self.fail(format!("CATALOG UPDATE FAILED: {error}")),
            Ok(false) => return self.fail(format!("CATALOG ROW NOT FOUND: {target_name}")),
            Ok(true) => {}
        }

        self.removed += 1;
        self.error = None;
        let mut message = if file_missing {
            format!("FILE MISSING - REMOVED FROM CATALOG: {target_name}")
        } else {
            format!("MOVED TO TRASH: {target_name} (KEPT {other_name})")
        };
        if let Some(warning) = &sidecar_warning {
            message.push_str(" - ");
            message.push_str(warning);
        }
        self.message = message;

        // Update the review queue in memory without blocking the UI thread on a
        // full synchronous duplicate/similarity re-cluster; the caller schedules
        // an asynchronous background refresh to reconcile ordering and new pairs.
        self.prune_target_from_groups(target.id, old_group_index, &old_key, other.id);
        match catalog.roots() {
            Ok(roots) => {
                self.roots = roots.into_iter().map(|root| (root.id, root.path)).collect();
            }
            Err(error) => {
                if self.error.is_none() {
                    self.error = Some(format!("CATALOG ROOTS REFRESH FAILED: {error}"));
                }
            }
        }
        true
    }

    /// Records a failure without touching counters, indices or the pair.
    fn fail(&mut self, message: impl Into<String>) -> bool {
        self.error = Some(message.into());
        false
    }

    /// Drops the removed asset from every review group in memory and advances
    /// cleanly to the surviving group (or next group if resolved).
    fn prune_target_from_groups(
        &mut self,
        target_id: i64,
        old_group_index: usize,
        old_key: &str,
        other_id: i64,
    ) {
        for group in &mut self.groups {
            group.assets.retain(|asset| asset.id != target_id);
        }
        self.groups.retain(|group| group.assets.len() >= 2);
        let same_group = self
            .groups
            .iter()
            .position(|group| group.key == old_key)
            .or_else(|| {
                (self.kind != ReviewKind::Exact).then(|| {
                    self.groups
                        .iter()
                        .position(|group| group.assets.iter().any(|a| a.id == other_id))
                })?
            });
        self.group_index = same_group.unwrap_or(old_group_index);
        self.pair_index = 0;
    }
}

fn root_map(catalog: &Catalog) -> Result<HashMap<i64, PathBuf>, CatalogError> {
    Ok(catalog
        .roots()?
        .into_iter()
        .map(|root| (root.id, root.path))
        .collect())
}

#[cfg(unix)]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn same_physical_file(
    candidate: &Path,
    target: &Path,
    target_id: Option<(u64, u64)>,
    target_canon: Option<&Path>,
) -> bool {
    if candidate == target {
        return true;
    }
    if let Some(tid) = target_id
        && let Some(cid) = file_identity(candidate)
        && cid == tid
    {
        return true;
    }
    if let Some(tcanon) = target_canon
        && let Ok(ccanon) = fs::canonicalize(candidate)
        && ccanon == tcanon
    {
        return true;
    }
    false
}

fn asset_name(asset: &AssetRecord) -> String {
    if let Some(name) = asset.original_filename.as_deref().filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    Path::new(&asset.rel_path).file_name().map_or_else(
        || asset.rel_path.clone(),
        |name| name.to_string_lossy().into_owned(),
    )
}
