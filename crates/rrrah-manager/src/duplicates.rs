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
//! [`DirectoryTrash`] or their own [`TrashSink`] implementation.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use rrrah_catalog::{
    AssetFilter, AssetRecord, Catalog, CatalogError, DuplicateGroup, MatchEvidence, SimilarGroup,
    SimilarSearchOptions,
};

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

/// Destination for a file removed from the library. Implementations must be
/// recoverable (the OS Trash in production, a directory in tests) and must
/// leave the original untouched when they return an error.
pub trait TrashSink {
    /// Moves `path` (a file or symlink) to the trash.
    fn trash(&self, path: &Path) -> Result<(), String>;
}

/// Production sink: the operating system's Trash/Recycle Bin (via the `trash`
/// crate). Files can be restored from Finder/Nautilus/the Recycle Bin.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTrash;

impl TrashSink for SystemTrash {
    fn trash(&self, path: &Path) -> Result<(), String> {
        trash::delete(path).map_err(|error| error.to_string())
    }
}

/// A recoverable trash directory instead of the OS Trash. Useful for tests and
/// scripted QA: removed files are moved into `root` under unique names.
#[allow(dead_code)] // test/QA sink; the window uses SystemTrash
#[derive(Debug, Clone)]
pub struct DirectoryTrash {
    root: PathBuf,
}

#[allow(dead_code)] // test/QA sink; the window uses SystemTrash
impl DirectoryTrash {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A free name inside the trash directory: `name`, then `name.1`,
    /// `name.2`, … Never returns an existing path, so a trashed file is never
    /// overwritten.
    fn unique_destination(&self, source: &Path) -> Result<PathBuf, String> {
        let Some(name) = source.file_name() else {
            return Err(format!(
                "cannot trash a path without a file name: {}",
                source.display()
            ));
        };
        let mut candidate = self.root.join(name);
        if destination_is_free(&candidate)? {
            return Ok(candidate);
        }
        let mut index: u64 = 1;
        loop {
            let mut numbered = name.to_os_string();
            numbered.push(format!(".{index}"));
            candidate = self.root.join(&numbered);
            if destination_is_free(&candidate)? {
                return Ok(candidate);
            }
            index = index
                .checked_add(1)
                .ok_or_else(|| format!("no free trash name for {}", source.display()))?;
        }
    }
}

impl TrashSink for DirectoryTrash {
    fn trash(&self, path: &Path) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|error| format!("create trash directory {}: {error}", self.root.display()))?;
        let metadata =
            fs::symlink_metadata(path).map_err(|error| format!("inspect {}: {error}", path.display()))?;
        let file_type = metadata.file_type();
        if file_type.is_dir() {
            return Err(format!("refusing to trash a directory: {}", path.display()));
        }
        if !file_type.is_file() && !file_type.is_symlink() {
            return Err(format!("refusing to trash a special file: {}", path.display()));
        }
        let destination = self.unique_destination(path)?;
        match fs::rename(path, &destination) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                if let Err(copy_error) = copy_across_volumes(path, &metadata, &destination) {
                    let _ = fs::remove_file(&destination);
                    return Err(format!(
                        "copy {} to trash {} failed: {copy_error}",
                        path.display(),
                        destination.display()
                    ));
                }
                if let Err(remove_error) = fs::remove_file(path) {
                    let _ = fs::remove_file(&destination);
                    return Err(format!(
                        "remove {} after copying to trash failed: {remove_error}",
                        path.display()
                    ));
                }
                Ok(())
            }
            Err(error) => Err(format!(
                "move {} to trash {} failed: {error}",
                path.display(),
                destination.display()
            )),
        }
    }
}

#[allow(dead_code)] // only reachable through DirectoryTrash
fn destination_is_free(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(format!("inspect trash candidate {}: {error}", path.display())),
    }
}

/// Cross-volume fallback for [`DirectoryTrash`]: copy the entry to the trash
/// volume (recreating symlinks) so the caller can remove the original only
/// after the copy succeeded.
#[cfg(unix)]
#[allow(dead_code)] // only reachable through DirectoryTrash
fn copy_across_volumes(source: &Path, metadata: &fs::Metadata, destination: &Path) -> std::io::Result<()> {
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(source)?;
        std::os::unix::fs::symlink(target, destination)
    } else {
        fs::copy(source, destination).map(|_| ())
    }
}

#[cfg(not(unix))]
#[allow(dead_code)] // only reachable through DirectoryTrash
fn copy_across_volumes(source: &Path, metadata: &fs::Metadata, destination: &Path) -> std::io::Result<()> {
    if metadata.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "refusing to copy a symlink across volumes",
        ));
    }
    fs::copy(source, destination).map(|_| ())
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

    /// Keeps the higher-resolution / larger-file copy and moves the smaller one
    /// to trash. On exact quality ties, keeps the left anchor.
    pub fn delete_smaller(&mut self, catalog: &mut Catalog, trash: &dyn TrashSink) -> bool {
        let Some(pair) = self.current_pair() else {
            return self.fail("NO PAIR TO DELETE");
        };
        let quality = |asset: &AssetRecord| {
            (
                u64::from(asset.width.unwrap_or(0)) * u64::from(asset.height.unwrap_or(0)),
                asset.bytes.unwrap_or(0),
            )
        };
        let side = if quality(&pair.left) < quality(&pair.right) {
            Side::Left
        } else {
            Side::Right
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

        // Never touch a physical file that another catalog row points at.
        let all_assets = match catalog.query(&AssetFilter {
            include_hidden: true,
            limit: None,
            ..AssetFilter::default()
        }) {
            Ok(assets) => assets,
            Err(error) => return self.fail(format!("SHARED FILE CHECK FAILED: {error}")),
        };
        let target_shared = all_assets.iter().any(|asset| {
            asset.id != target.id && asset.root_id == target.root_id && asset.rel_path == target.rel_path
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
                        let sidecar_shared = all_assets.iter().any(|asset| {
                            asset.id != target.id
                                && asset.root_id == target.root_id
                                && asset.rel_path == sidecar_rel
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

        // Refresh the queue from the catalog so ordering and indices match the
        // rows that actually remain.
        let reloaded: Result<Vec<ReviewGroup>, CatalogError> = match self.kind {
            ReviewKind::Exact => catalog
                .duplicate_groups()
                .map(|groups| groups.into_iter().map(ReviewGroup::from).collect()),
            ReviewKind::Similar(options) => catalog
                .similar_groups_with_options(options)
                .map(|groups| groups.into_iter().map(ReviewGroup::from).collect()),
        };
        match reloaded {
            Ok(groups) => {
                self.groups = groups;
                let same_group = self
                    .groups
                    .iter()
                    .position(|group| group.key == old_key && group.assets.len() >= 2)
                    .or_else(|| {
                        (self.kind != ReviewKind::Exact).then(|| {
                            self.groups
                                .iter()
                                .position(|group| group.assets.iter().any(|a| a.id == other.id))
                        })?
                    });
                self.group_index = same_group.unwrap_or(old_group_index);
                self.pair_index = 0;
            }
            Err(error) => {
                self.remove_target_from_groups(target.id, old_group_index);
                self.error = Some(format!("CATALOG REFRESH FAILED: {error}"));
            }
        }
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

    /// Best-effort in-memory update when the post-delete catalog re-query
    /// fails: drop the removed row from its group and advance exactly like the
    /// successful rebuild would.
    fn remove_target_from_groups(&mut self, target_id: i64, group_index: usize) {
        let resolved = match self.groups.get_mut(group_index) {
            Some(group) => {
                group.assets.retain(|asset| asset.id != target_id);
                group.assets.len() < 2
            }
            None => false,
        };
        if resolved && group_index < self.groups.len() {
            self.groups.remove(group_index);
        }
        self.group_index = group_index;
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

fn asset_name(asset: &AssetRecord) -> String {
    if let Some(name) = asset.original_filename.as_deref().filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    Path::new(&asset.rel_path).file_name().map_or_else(
        || asset.rel_path.clone(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fs};

    use rrrah_catalog::{
        RootKind,
        date::CaptureTime,
        ingest::{AlbumDraft, AssetDraft, MediaFlags, PersonDraft, PlaceTags},
    };

    use super::*;

    fn library() -> (tempfile::TempDir, Catalog, PathBuf, i64) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("library");
        fs::create_dir_all(&root).unwrap();
        let catalog = Catalog::open(directory.path().join("catalog.sqlite")).unwrap();
        let root_id = catalog.root(&root, RootKind::AppleExport).unwrap();
        (directory, catalog, root, root_id)
    }

    fn write_photo(path: &Path, width: u32, height: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let image: image::ImageBuffer<image::Rgba<u8>, Vec<u8>> =
            image::ImageBuffer::from_fn(width, height, |x, y| {
                image::Rgba([(x % 255) as u8, (y % 255) as u8, 160, 255])
            });
        image.save(path).unwrap();
    }

    fn name_of(rel_path: &str) -> String {
        Path::new(rel_path)
            .file_name()
            .map_or_else(|| rel_path.to_owned(), |name| name.to_string_lossy().into_owned())
    }

    fn draft(uuid: &str, rel_path: &str, content_hash: Option<&str>) -> AssetDraft {
        AssetDraft {
            uuid: uuid.to_owned(),
            rel_path: PathBuf::from(rel_path),
            original_filename: name_of(rel_path),
            content_hash: content_hash.map(str::to_owned),
            bytes: Some(10),
            format: Some("png".to_owned()),
            width: Some(64),
            height: Some(48),
            capture: CaptureTime::parse("2021-04-05T10:00:00+04:00", None),
            gps: None,
            place: PlaceTags::default(),
            favorite: false,
            hidden: false,
            rating: None,
            media: MediaFlags::default(),
            uti: Some("public.png".to_owned()),
            date_added: None,
            date_modified: None,
            albums: Vec::new(),
            keywords: Vec::new(),
            persons: Vec::new(),
            sidecar_path: None,
        }
    }

    fn asset_id(catalog: &Catalog, uuid: &str) -> i64 {
        catalog
            .asset_id_by_uuid(uuid)
            .unwrap()
            .unwrap_or_else(|| panic!("asset {uuid} not found"))
    }

    fn trash_names(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(root)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn all_assets(catalog: &Catalog) -> Vec<AssetRecord> {
        catalog
            .query(&AssetFilter {
                include_hidden: true,
                limit: None,
                ..AssetFilter::default()
            })
            .unwrap()
    }

    fn write_group(root: &Path, paths: &[&str], width: u32, height: u32) {
        for rel_path in paths {
            write_photo(&root.join(rel_path), width, height);
        }
    }

    fn three_copy_group(hash: &str) -> Vec<AssetDraft> {
        vec![
            draft("A1", "2021/a1.png", Some(hash)),
            draft("A2", "2021/a2.png", Some(hash)),
            draft("A3", "2021/a3.png", Some(hash)),
        ]
    }

    struct FailingTrash {
        calls: RefCell<Vec<PathBuf>>,
    }

    impl FailingTrash {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl TrashSink for FailingTrash {
        fn trash(&self, path: &Path) -> Result<(), String> {
            self.calls.borrow_mut().push(path.to_path_buf());
            Err("trash is unavailable".to_owned())
        }
    }

    struct SidecarFailingTrash {
        inner: DirectoryTrash,
    }

    impl TrashSink for SidecarFailingTrash {
        fn trash(&self, path: &Path) -> Result<(), String> {
            if path.extension().is_some_and(|extension| extension == "xmp") {
                Err("sidecar is locked".to_owned())
            } else {
                self.inner.trash(path)
            }
        }
    }

    #[test]
    fn side_other_is_the_opposite_side() {
        assert_eq!(Side::Left.other(), Side::Right);
        assert_eq!(Side::Right.other(), Side::Left);
    }

    #[test]
    fn reviews_every_pair_and_skips_through_groups() {
        let (_directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png", "2021/a3.png"], 64, 48);
        write_group(&root, &["2022/b1.png", "2022/b2.png"], 80, 60);
        let mut drafts = vec![
            draft("A1", "2021/a1.png", Some("hash-z")),
            draft("A2", "2021/a2.png", Some("hash-z")),
            draft("A3", "2021/a3.png", Some("hash-z")),
            draft("B1", "2022/b1.png", Some("hash-a")),
            draft("B2", "2022/b2.png", Some("hash-a")),
        ];
        drafts[2].hidden = true;
        for item in &mut drafts[3..] {
            item.width = Some(80);
            item.height = Some(60);
        }
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        assert_eq!(review.initial_groups(), 2);
        assert_eq!(review.group_count(), 2);
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(review.error().is_none());
        assert!(review.message().is_empty());
        assert!(!review.is_finished());

        let pair = review.current_pair().unwrap();
        assert_eq!(pair.left.uuid, "A1");
        assert_eq!(pair.right.uuid, "A2");
        assert_eq!(pair.left_path, Some(root.join("2021/a1.png")));
        assert_eq!(pair.right_path, Some(root.join("2021/a2.png")));
        assert_eq!(pair.group_index, 0);
        assert_eq!(pair.group_total, 2);
        assert_eq!(pair.copies, 3);
        assert_eq!(pair.pair_index, 0);
        assert_eq!(pair.pair_total, 2);
        assert_eq!(pair.left.width, Some(64));
        assert_eq!(pair.left.height, Some(48));

        review.skip();
        assert_eq!(review.message(), "KEPT BOTH - NOTHING REMOVED");
        assert!(review.error().is_none());
        let pair = review.current_pair().unwrap();
        assert_eq!(pair.left.uuid, "A1");
        assert_eq!(pair.right.uuid, "A3");
        assert_eq!(pair.group_index, 0);
        assert_eq!(pair.pair_index, 1);
        assert_eq!(pair.copies, 3);
        assert_eq!(pair.pair_total, 2);
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);

        review.skip();
        let pair = review.current_pair().unwrap();
        assert_eq!(pair.left.uuid, "B1");
        assert_eq!(pair.right.uuid, "B2");
        assert_eq!(pair.group_index, 1);
        assert_eq!(pair.pair_index, 0);
        assert_eq!(pair.copies, 2);
        assert_eq!(pair.pair_total, 1);
        assert_eq!(pair.group_total, 2);
        assert_eq!(pair.left.width, Some(80));
        assert_eq!(pair.left.height, Some(60));
        assert_eq!(review.message(), "KEPT BOTH - NOTHING REMOVED");

        review.skip();
        assert!(review.current_pair().is_none());
        assert!(review.is_finished());
        assert_eq!(review.message(), "KEPT BOTH - NOTHING REMOVED");
        assert!(review.error().is_none());
        assert_eq!(review.initial_groups(), 2);
        assert_eq!(review.group_count(), 2);
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);

        review.skip();
        assert!(review.is_finished());
        assert_eq!(review.message(), "KEPT BOTH - NOTHING REMOVED");
    }

    #[test]
    fn delete_left_trashes_photo_removes_links_and_advances() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png", "2021/a3.png"], 64, 48);
        write_group(&root, &["2022/b1.png", "2022/b2.png"], 80, 60);
        let mut drafts = vec![
            draft("A1", "2021/a1.png", None),
            draft("A2", "2021/a2.png", None),
            draft("A3", "2021/a3.png", None),
            draft("B1", "2022/b1.png", None),
            draft("B2", "2022/b2.png", None),
        ];
        drafts[0].original_filename = "IMG_0001.png".to_owned();
        drafts[0].albums.push(AlbumDraft {
            uuid: Some("album-1".to_owned()),
            title: "Trips".to_owned(),
            folder_path: String::new(),
        });
        drafts[0].keywords.push("beach".to_owned());
        drafts[0].persons.push(PersonDraft {
            uuid: Some("person-1".to_owned()),
            name: "Alice".to_owned(),
        });
        for item in &mut drafts[3..] {
            item.width = Some(80);
            item.height = Some(60);
        }
        catalog.apply(root_id, &drafts).unwrap();
        for uuid in ["A1", "A2", "A3", "B1", "B2"] {
            let id = asset_id(&catalog, uuid);
            catalog.refresh_content_hash(id).unwrap();
        }

        let a1_bytes = fs::read(root.join("2021/a1.png")).unwrap();
        let a2_id = asset_id(&catalog, "A2");
        let mut review = DuplicateReview::load(&catalog).unwrap();
        assert_eq!(review.group_count(), 2);
        let pair = review.current_pair().unwrap();
        assert_eq!(pair.left.uuid, "A1");
        assert_eq!(pair.right.uuid, "A2");

        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);
        assert!(review.delete_left(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 1);
        assert_eq!(review.message(), "MOVED TO TRASH: IMG_0001.png (KEPT a2.png)");
        assert_eq!(review.group_count(), 2);
        assert_eq!(review.initial_groups(), 2);

        assert!(!root.join("2021/a1.png").exists());
        assert!(root.join("2021/a2.png").is_file());
        assert!(root.join("2021/a3.png").is_file());
        assert_eq!(trash_names(&trash_root), vec!["a1.png".to_owned()]);
        assert_eq!(fs::read(trash_root.join("a1.png")).unwrap(), a1_bytes);

        assert!(catalog.asset_id_by_uuid("A1").unwrap().is_none());
        assert_eq!(catalog.asset_id_by_uuid("A2").unwrap(), Some(a2_id));
        assert_eq!(catalog.counts().unwrap().assets, 4);
        assert_eq!(all_assets(&catalog).len(), 4);
        for filter in [
            AssetFilter {
                album: Some("Trips".to_owned()),
                ..AssetFilter::default()
            },
            AssetFilter {
                keyword: Some("beach".to_owned()),
                ..AssetFilter::default()
            },
            AssetFilter {
                person: Some("Alice".to_owned()),
                ..AssetFilter::default()
            },
        ] {
            assert!(
                catalog.query(&filter).unwrap().is_empty(),
                "asset links must be removed together with the row: {filter:?}"
            );
        }

        let next = review.current_pair().unwrap();
        assert_eq!(next.left.uuid, "A2");
        assert_eq!(next.right.uuid, "A3");
        assert_eq!(next.group_index, 0);
        assert_eq!(next.pair_index, 0);
        assert_eq!(next.copies, 2);
        assert_eq!(next.pair_total, 1);
        assert_eq!(next.group_total, 2);
        assert_eq!(next.left_path, Some(root.join("2021/a2.png")));
        assert_eq!(next.right_path, Some(root.join("2021/a3.png")));

        let catalog_path = directory.path().join("catalog.sqlite");
        drop(review);
        drop(catalog);
        let reopened = Catalog::open(&catalog_path).unwrap();
        assert_eq!(reopened.counts().unwrap().assets, 4);
        assert!(reopened.asset_id_by_uuid("A1").unwrap().is_none());
        assert!(reopened.asset_id_by_uuid("A2").unwrap().is_some());
        assert_eq!(reopened.duplicate_groups().unwrap().len(), 2);
    }

    #[test]
    fn delete_right_keeps_left_and_walks_challengers() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png", "2021/a3.png"], 64, 48);
        write_group(&root, &["2022/b1.png", "2022/b2.png"], 64, 48);
        let mut drafts = three_copy_group("dup-a");
        drafts.push(draft("B1", "2022/b1.png", Some("dup-b")));
        drafts.push(draft("B2", "2022/b2.png", Some("dup-b")));
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let trash = DirectoryTrash::new(directory.path().join("trash"));
        assert_eq!(review.current_pair().unwrap().left.uuid, "A1");
        assert_eq!(review.current_pair().unwrap().right.uuid, "A2");

        review.skip();
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A1", "A3"));
        assert_eq!(pair.pair_index, 1);
        assert_eq!(review.message(), "KEPT BOTH - NOTHING REMOVED");

        // Delete the challenger selected by skip: the anchor and A2 remain.
        assert!(review.delete_right(&mut catalog, &trash));
        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 1);
        assert_eq!(review.message(), "MOVED TO TRASH: a3.png (KEPT a1.png)");
        assert!(!root.join("2021/a3.png").exists());
        assert!(root.join("2021/a1.png").is_file());
        assert!(root.join("2021/a2.png").is_file());
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A1", "A2"));
        assert_eq!(pair.group_index, 0);
        assert_eq!(pair.pair_index, 0);
        assert_eq!(pair.copies, 2);
        assert_eq!(pair.pair_total, 1);
        assert_eq!(pair.group_total, 2);

        // Deleting the last challenger resolves the group and moves to B.
        assert!(review.delete_right(&mut catalog, &trash));
        assert!(review.error().is_none());
        assert_eq!(review.removed(), 2);
        assert_eq!(review.trashed(), 2);
        assert_eq!(review.message(), "MOVED TO TRASH: a2.png (KEPT a1.png)");
        assert!(!root.join("2021/a2.png").exists());
        assert!(root.join("2021/a1.png").is_file());
        assert_eq!(review.group_count(), 1);
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("B1", "B2"));
        assert_eq!(pair.group_index, 0);
        assert_eq!(pair.group_total, 1);
        assert_eq!(pair.copies, 2);
        assert_eq!(pair.pair_total, 1);

        // Resolving the last group finishes the review.
        assert!(review.delete_right(&mut catalog, &trash));
        assert!(review.error().is_none());
        assert_eq!(review.removed(), 3);
        assert_eq!(review.trashed(), 3);
        assert_eq!(review.message(), "MOVED TO TRASH: b2.png (KEPT b1.png)");
        assert!(!root.join("2022/b2.png").exists());
        assert!(root.join("2022/b1.png").is_file());
        assert!(root.join("2021/a1.png").is_file());
        assert_eq!(review.group_count(), 0);
        assert!(review.current_pair().is_none());
        assert!(review.is_finished());
        assert_eq!(
            trash_names(trash.root()),
            vec!["a2.png".to_owned(), "a3.png".to_owned(), "b2.png".to_owned()]
        );
        assert_eq!(catalog.counts().unwrap().assets, 2);

        // A finished review refuses further deletion and stays finished.
        assert!(!review.delete_left(&mut catalog, &trash));
        assert_eq!(review.error(), Some("NO PAIR TO DELETE"));
        assert_eq!(review.removed(), 3);
        assert_eq!(review.trashed(), 3);
        assert_eq!(catalog.counts().unwrap().assets, 2);
        assert_eq!(review.message(), "MOVED TO TRASH: b2.png (KEPT b1.png)");

        let error = review.error().map(str::to_owned);
        review.skip();
        assert_eq!(review.error(), error.as_deref());
        assert!(review.is_finished());
    }

    #[test]
    fn delete_right_first_challenger_keeps_anchor_and_shows_next() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png", "2021/a3.png"], 64, 48);
        catalog.apply(root_id, &three_copy_group("dup-a")).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let trash = DirectoryTrash::new(directory.path().join("trash"));
        assert!(review.delete_right(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 1);
        assert_eq!(review.message(), "MOVED TO TRASH: a2.png (KEPT a1.png)");
        assert!(!root.join("2021/a2.png").exists());
        assert!(root.join("2021/a1.png").is_file());
        assert!(root.join("2021/a3.png").is_file());
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A1", "A3"));
        assert_eq!(pair.group_index, 0);
        assert_eq!(pair.pair_index, 0);
        assert_eq!(pair.copies, 2);
        assert_eq!(pair.pair_total, 1);
        assert_eq!(review.group_count(), 1);

        assert!(review.delete_right(&mut catalog, &trash));
        assert!(review.error().is_none());
        assert_eq!(review.removed(), 2);
        assert_eq!(review.trashed(), 2);
        assert_eq!(review.message(), "MOVED TO TRASH: a3.png (KEPT a1.png)");
        assert!(root.join("2021/a1.png").is_file());
        assert!(review.is_finished());
        assert_eq!(review.group_count(), 0);
        assert_eq!(
            trash_names(trash.root()),
            vec!["a2.png".to_owned(), "a3.png".to_owned()]
        );
    }

    #[test]
    fn delete_left_after_skip_removes_anchor_and_promotes_next_copy() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png", "2021/a3.png"], 64, 48);
        catalog.apply(root_id, &three_copy_group("dup-a")).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        review.skip();
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A1", "A3"));
        assert_eq!(pair.pair_index, 1);
        let trash = DirectoryTrash::new(directory.path().join("trash"));
        assert!(review.delete_left(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 1);
        assert_eq!(review.message(), "MOVED TO TRASH: a1.png (KEPT a3.png)");
        assert!(!root.join("2021/a1.png").exists());
        assert!(root.join("2021/a2.png").is_file());
        assert!(root.join("2021/a3.png").is_file());
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A2", "A3"));
        assert_eq!(pair.group_index, 0);
        assert_eq!(pair.pair_index, 0);
        assert_eq!(pair.copies, 2);
        assert_eq!(pair.pair_total, 1);
        assert_eq!(pair.group_total, 1);
        assert_eq!(review.group_count(), 1);
        assert!(catalog.asset_id_by_uuid("A1").unwrap().is_none());
        assert!(catalog.asset_id_by_uuid("A2").unwrap().is_some());
        assert!(catalog.asset_id_by_uuid("A3").unwrap().is_some());
    }

    #[test]
    fn sidecar_moves_with_photo() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png"], 64, 48);
        let sidecar = root.join("2021/a1.png.xmp");
        let sidecar_bytes = b"<x:xmpmeta>sidecar</x:xmpmeta>";
        fs::write(&sidecar, sidecar_bytes).unwrap();
        let mut drafts = vec![
            draft("A1", "2021/a1.png", Some("dup-a")),
            draft("A2", "2021/a2.png", Some("dup-a")),
        ];
        drafts[0].sidecar_path = Some((sidecar.to_string_lossy().into_owned(), "sidecar-hash".to_owned()));
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);
        assert!(review.delete_left(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 1);
        assert_eq!(review.message(), "MOVED TO TRASH: a1.png (KEPT a2.png)");
        assert!(!root.join("2021/a1.png").exists());
        assert!(!sidecar.exists());
        assert!(root.join("2021/a2.png").is_file());
        assert_eq!(
            trash_names(&trash_root),
            vec!["a1.png".to_owned(), "a1.png.xmp".to_owned()]
        );
        assert_eq!(fs::read(trash_root.join("a1.png.xmp")).unwrap(), sidecar_bytes);
        assert!(catalog.asset_id_by_uuid("A1").unwrap().is_none());
        assert!(catalog.asset_id_by_uuid("A2").unwrap().is_some());
        assert_eq!(review.group_count(), 0);
        assert!(review.is_finished());
    }

    #[test]
    fn missing_file_is_removed_from_catalog_without_using_trash() {
        let (directory, mut catalog, root, root_id) = library();
        write_photo(&root.join("2021/a2.png"), 64, 48);
        let drafts = vec![
            draft("A1", "2021/a1.png", Some("dup-a")),
            draft("A2", "2021/a2.png", Some("dup-a")),
        ];
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);
        assert!(review.delete_left(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 0);
        assert_eq!(review.message(), "FILE MISSING - REMOVED FROM CATALOG: a1.png");
        assert!(review.message().contains("CATALOG"));
        assert!(!review.message().contains("MOVED TO TRASH"));
        assert!(!trash_root.exists(), "the trash sink must not be called");
        assert!(trash_names(&trash_root).is_empty());
        assert!(catalog.asset_id_by_uuid("A1").unwrap().is_none());
        assert!(catalog.asset_id_by_uuid("A2").unwrap().is_some());
        assert_eq!(catalog.counts().unwrap().assets, 1);
        assert!(root.join("2021/a2.png").is_file());
        assert_eq!(review.group_count(), 0);
        assert!(review.is_finished());
    }

    #[test]
    fn shared_file_guard_blocks_both_sides() {
        let (directory, mut catalog, root, root_id) = library();
        let shared = root.join("2021/shared.png");
        write_photo(&shared, 64, 48);
        let mut first = draft("A", "2021/shared.png", Some("dup-a"));
        first.original_filename = "A.png".to_owned();
        let mut second = draft("B", "2021/shared.png", Some("dup-a"));
        second.original_filename = "B.png".to_owned();
        catalog.apply(root_id, &[first, second]).unwrap();
        let bytes = fs::read(&shared).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let pair = review.current_pair().unwrap();
        assert_eq!(pair.left.uuid, "A");
        assert_eq!(pair.right.uuid, "B");
        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);

        assert!(!review.delete_left(&mut catalog, &trash));
        assert_eq!(review.error(), Some("SHARED FILE - NOT TRASHED: A.png"));
        assert!(shared.is_file());
        assert_eq!(fs::read(&shared).unwrap(), bytes);
        assert!(catalog.asset_id_by_uuid("A").unwrap().is_some());
        assert!(catalog.asset_id_by_uuid("B").unwrap().is_some());
        assert_eq!(catalog.counts().unwrap().assets, 2);
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(!trash_root.exists());
        assert!(review.message().is_empty());
        let same = review.current_pair().unwrap();
        assert_eq!(
            (
                same.left.uuid.as_str(),
                same.right.uuid.as_str(),
                same.group_index,
                same.pair_index
            ),
            ("A", "B", 0, 0)
        );

        assert!(!review.delete_right(&mut catalog, &trash));
        assert_eq!(review.error(), Some("SHARED FILE - NOT TRASHED: B.png"));
        assert!(shared.is_file());
        assert_eq!(catalog.counts().unwrap().assets, 2);
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(!trash_root.exists());
    }

    #[test]
    fn shared_file_guard_sees_assets_outside_the_duplicate_group() {
        let (directory, mut catalog, root, root_id) = library();
        write_photo(&root.join("2021/a.png"), 64, 48);
        write_photo(&root.join("2021/c.png"), 80, 60);
        let drafts = vec![
            draft("A", "2021/a.png", Some("dup-a")),
            draft("B", "2021/a.png", Some("dup-b")),
            draft("C", "2021/c.png", Some("dup-a")),
        ];
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        assert_eq!(review.group_count(), 1);
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A", "C"));
        let trash = DirectoryTrash::new(directory.path().join("trash"));

        assert!(!review.delete_left(&mut catalog, &trash));
        assert_eq!(review.error(), Some("SHARED FILE - NOT TRASHED: a.png"));
        assert!(root.join("2021/a.png").is_file());
        assert!(root.join("2021/c.png").is_file());
        assert_eq!(catalog.counts().unwrap().assets, 3);
        for uuid in ["A", "B", "C"] {
            assert!(catalog.asset_id_by_uuid(uuid).unwrap().is_some());
        }
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(trash_names(trash.root()).is_empty());
        let same = review.current_pair().unwrap();
        assert_eq!(
            (
                same.left.uuid.as_str(),
                same.right.uuid.as_str(),
                same.group_index,
                same.pair_index
            ),
            ("A", "C", 0, 0)
        );
    }

    #[test]
    fn trash_failure_leaves_pair_and_catalog_unchanged() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png", "2021/a3.png"], 64, 48);
        let mut drafts = three_copy_group("dup-a");
        drafts[0].keywords.push("keep-me".to_owned());
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let failing = FailingTrash::new();
        assert!(!review.delete_left(&mut catalog, &failing));

        assert_eq!(review.error(), Some("TRASH FAILED: trash is unavailable"));
        assert_eq!(failing.calls.borrow().len(), 1);
        assert_eq!(failing.calls.borrow()[0], root.join("2021/a1.png"));
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(review.message().is_empty());
        let pair = review.current_pair().unwrap();
        assert_eq!(
            (
                pair.left.uuid.as_str(),
                pair.right.uuid.as_str(),
                pair.group_index,
                pair.pair_index
            ),
            ("A1", "A2", 0, 0)
        );
        assert_eq!(catalog.counts().unwrap().assets, 3);
        for uuid in ["A1", "A2", "A3"] {
            assert!(catalog.asset_id_by_uuid(uuid).unwrap().is_some());
            assert!(root.join(format!("2021/{}.png", uuid.to_lowercase())).is_file());
        }
        let kept = catalog
            .query(&AssetFilter {
                keyword: Some("keep-me".to_owned()),
                ..AssetFilter::default()
            })
            .unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].uuid, "A1");

        // A later successful delete clears the recorded error and advances.
        let trash = DirectoryTrash::new(directory.path().join("trash"));
        assert!(review.delete_left(&mut catalog, &trash));
        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 1);
        assert_eq!(review.message(), "MOVED TO TRASH: a1.png (KEPT a2.png)");
        assert!(!root.join("2021/a1.png").exists());
        assert!(root.join("2021/a2.png").is_file());
        assert!(root.join("2021/a3.png").is_file());
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A2", "A3"));
        assert_eq!(pair.group_index, 0);
        assert_eq!(pair.pair_index, 0);
        assert_eq!(pair.copies, 2);
        assert_eq!(pair.pair_total, 1);
        assert_eq!(review.group_count(), 1);
        assert_eq!(catalog.counts().unwrap().assets, 2);
        assert!(
            catalog
                .query(&AssetFilter {
                    keyword: Some("keep-me".to_owned()),
                    ..AssetFilter::default()
                })
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn sidecar_trash_failure_is_a_non_fatal_warning() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png"], 64, 48);
        let sidecar = root.join("2021/a1.png.xmp");
        fs::write(&sidecar, b"sidecar").unwrap();
        let mut drafts = vec![
            draft("A1", "2021/a1.png", Some("dup-a")),
            draft("A2", "2021/a2.png", Some("dup-a")),
        ];
        drafts[0].sidecar_path = Some((sidecar.to_string_lossy().into_owned(), "sidecar-hash".to_owned()));
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let trash_root = directory.path().join("trash");
        let trash = SidecarFailingTrash {
            inner: DirectoryTrash::new(&trash_root),
        };
        assert!(review.delete_left(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.removed(), 1);
        assert_eq!(review.trashed(), 1);
        assert_eq!(
            review.message(),
            "MOVED TO TRASH: a1.png (KEPT a2.png) - SIDECAR TRASH FAILED: sidecar is locked"
        );
        assert!(!root.join("2021/a1.png").exists());
        assert!(sidecar.is_file(), "failed sidecar must stay in place");
        assert_eq!(fs::read(&sidecar).unwrap(), b"sidecar");
        assert_eq!(trash_names(&trash_root), vec!["a1.png".to_owned()]);
        assert!(catalog.asset_id_by_uuid("A1").unwrap().is_none());
        assert!(catalog.asset_id_by_uuid("A2").unwrap().is_some());
        assert_eq!(review.group_count(), 0);
        assert!(review.is_finished());
    }

    #[test]
    fn missing_library_root_refuses_deletion() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png"], 64, 48);
        let drafts = vec![
            draft("A1", "2021/a1.png", Some("dup-a")),
            draft("A2", "2021/a2.png", Some("dup-a")),
        ];
        catalog.apply(root_id, &drafts).unwrap();
        let mut review = DuplicateReview::load(&catalog).unwrap();
        fs::remove_dir_all(&root).unwrap();
        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);

        assert!(!review.delete_left(&mut catalog, &trash));
        assert_eq!(review.error(), Some("LIBRARY ROOT MISSING: a1.png"));
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(review.message().is_empty());
        assert_eq!(catalog.counts().unwrap().assets, 2);
        assert!(catalog.asset_id_by_uuid("A1").unwrap().is_some());
        assert!(catalog.asset_id_by_uuid("A2").unwrap().is_some());
        let pair = review.current_pair().unwrap();
        assert_eq!(
            (
                pair.left.uuid.as_str(),
                pair.right.uuid.as_str(),
                pair.group_index,
                pair.pair_index
            ),
            ("A1", "A2", 0, 0)
        );
        assert!(!trash_root.exists());

        // Keeping both clears the recorded error without touching the catalog.
        review.skip();
        assert!(review.error().is_none());
        assert_eq!(review.message(), "KEPT BOTH - NOTHING REMOVED");
        assert!(review.is_finished());
        assert_eq!(review.group_count(), 1);
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert_eq!(catalog.counts().unwrap().assets, 2);
    }

    #[test]
    fn directory_at_photo_path_is_refused() {
        let (directory, mut catalog, root, root_id) = library();
        let directory_at_path = root.join("2021/a1.png");
        fs::create_dir_all(&directory_at_path).unwrap();
        fs::write(directory_at_path.join("inside.txt"), b"keep").unwrap();
        write_photo(&root.join("2021/a2.png"), 64, 48);
        let drafts = vec![
            draft("A1", "2021/a1.png", Some("dup-a")),
            draft("A2", "2021/a2.png", Some("dup-a")),
        ];
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);
        assert!(!review.delete_left(&mut catalog, &trash));

        assert_eq!(review.error(), Some("NOT A FILE - NOT TRASHED: a1.png"));
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(directory_at_path.is_dir());
        assert!(directory_at_path.join("inside.txt").is_file());
        assert!(root.join("2021/a2.png").is_file());
        assert_eq!(catalog.counts().unwrap().assets, 2);
        assert!(!trash_root.exists());
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A1", "A2"));
    }

    #[test]
    fn empty_and_non_duplicate_libraries_are_finished() {
        let (directory, mut catalog, root, root_id) = library();
        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);

        let mut review = DuplicateReview::load(&catalog).unwrap();
        assert_eq!(review.initial_groups(), 0);
        assert_eq!(review.group_count(), 0);
        assert!(review.current_pair().is_none());
        assert!(review.is_finished());
        assert!(review.message().is_empty());
        assert!(review.error().is_none());
        review.skip();
        assert!(review.message().is_empty());
        assert!(review.error().is_none());
        assert!(!review.delete_left(&mut catalog, &trash));
        assert_eq!(review.error(), Some("NO PAIR TO DELETE"));
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert!(!review.delete_right(&mut catalog, &trash));
        assert_eq!(review.error(), Some("NO PAIR TO DELETE"));
        assert!(!trash_root.exists());
        assert_eq!(catalog.counts().unwrap().assets, 0);

        write_group(&root, &["2021/u.png", "2021/n.png"], 64, 48);
        let drafts = vec![
            draft("U", "2021/u.png", Some("unique")),
            draft("N", "2021/n.png", None),
        ];
        catalog.apply(root_id, &drafts).unwrap();
        let review = DuplicateReview::load(&catalog).unwrap();
        assert_eq!(review.initial_groups(), 0);
        assert_eq!(review.group_count(), 0);
        assert!(review.is_finished());
        assert_eq!(catalog.counts().unwrap().assets, 2);
    }

    #[test]
    fn stale_group_row_fails_cleanly_without_touching_the_file() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/a1.png", "2021/a2.png"], 64, 48);
        let drafts = vec![
            draft("A1", "2021/a1.png", Some("dup-a")),
            draft("A2", "2021/a2.png", Some("dup-a")),
        ];
        catalog.apply(root_id, &drafts).unwrap();
        let mut review = DuplicateReview::load(&catalog).unwrap();
        let a1_id = asset_id(&catalog, "A1");
        assert!(catalog.remove_asset(a1_id).unwrap());

        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);
        assert!(!review.delete_left(&mut catalog, &trash));
        let error = review.error().unwrap();
        assert!(
            error.starts_with("CATALOG LOOKUP FAILED: "),
            "unexpected error: {error}"
        );
        assert!(root.join("2021/a1.png").is_file());
        assert!(!trash_root.exists());
        assert_eq!(review.removed(), 0);
        assert_eq!(review.trashed(), 0);
        assert_eq!(catalog.counts().unwrap().assets, 1);
        let pair = review.current_pair().unwrap();
        assert_eq!((pair.left.uuid.as_str(), pair.right.uuid.as_str()), ("A1", "A2"));
    }

    #[test]
    fn missing_original_filename_falls_back_to_the_relative_path_name() {
        let (directory, mut catalog, root, root_id) = library();
        write_group(&root, &["2021/nested/deep.png", "2022/other.png"], 64, 48);
        let mut drafts = vec![
            draft("A1", "2021/nested/deep.png", Some("dup-a")),
            draft("A2", "2022/other.png", Some("dup-a")),
        ];
        drafts[0].original_filename = String::new();
        catalog.apply(root_id, &drafts).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);
        assert!(review.delete_left(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.message(), "MOVED TO TRASH: deep.png (KEPT other.png)");
        assert!(!root.join("2021/nested/deep.png").is_file());
        assert!(trash_root.join("deep.png").is_file());
    }

    #[test]
    fn resolves_paths_across_multiple_roots() {
        let directory = tempfile::tempdir().unwrap();
        let first_root = directory.path().join("library-one");
        let second_root = directory.path().join("library-two");
        fs::create_dir_all(&first_root).unwrap();
        fs::create_dir_all(&second_root).unwrap();
        write_photo(&first_root.join("2021/a.png"), 64, 48);
        write_photo(&second_root.join("2022/a.png"), 64, 48);
        let mut catalog = Catalog::open(directory.path().join("catalog.sqlite")).unwrap();
        let first_id = catalog.root(&first_root, RootKind::AppleExport).unwrap();
        let second_id = catalog.root(&second_root, RootKind::AppleExport).unwrap();
        let mut first = draft("A1", "2021/a.png", Some("dup-a"));
        first.original_filename = "first.png".to_owned();
        let mut second = draft("A2", "2022/a.png", Some("dup-a"));
        second.original_filename = "second.png".to_owned();
        catalog.apply(first_id, &[first]).unwrap();
        catalog.apply(second_id, &[second]).unwrap();

        let mut review = DuplicateReview::load(&catalog).unwrap();
        let pair = review.current_pair().unwrap();
        assert_eq!(pair.left.uuid, "A1");
        assert_eq!(pair.right.uuid, "A2");
        assert_eq!(pair.left_path, Some(first_root.join("2021/a.png")));
        assert_eq!(pair.right_path, Some(second_root.join("2022/a.png")));

        let trash_root = directory.path().join("trash");
        let trash = DirectoryTrash::new(&trash_root);
        assert!(review.delete_left(&mut catalog, &trash));

        assert!(review.error().is_none());
        assert_eq!(review.message(), "MOVED TO TRASH: first.png (KEPT second.png)");
        assert!(!first_root.join("2021/a.png").exists());
        assert!(second_root.join("2022/a.png").is_file());
        assert_eq!(trash_names(&trash_root), vec!["a.png".to_owned()]);
        assert!(catalog.asset_id_by_uuid("A1").unwrap().is_none());
        assert!(catalog.asset_id_by_uuid("A2").unwrap().is_some());
        assert_eq!(review.group_count(), 0);
        assert!(review.is_finished());
    }

    #[test]
    fn directory_trash_creates_root_and_avoids_name_collisions() {
        let directory = tempfile::tempdir().unwrap();
        let trash = DirectoryTrash::new(directory.path().join("nested/trash"));
        let sources = [
            (directory.path().join("one/photo.png"), b"first".as_slice()),
            (directory.path().join("two/photo.png"), b"second".as_slice()),
            (directory.path().join("three/photo.png"), b"third".as_slice()),
        ];
        for (path, content) in &sources {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        assert!(!trash.root().exists());
        for (path, _) in &sources {
            trash.trash(path).unwrap();
            assert!(!path.exists());
        }
        assert!(trash.root().is_dir());
        assert_eq!(
            trash_names(trash.root()),
            vec![
                "photo.png".to_owned(),
                "photo.png.1".to_owned(),
                "photo.png.2".to_owned()
            ]
        );
        assert_eq!(fs::read(trash.root().join("photo.png")).unwrap(), b"first");
        assert_eq!(fs::read(trash.root().join("photo.png.1")).unwrap(), b"second");
        assert_eq!(fs::read(trash.root().join("photo.png.2")).unwrap(), b"third");

        // A sidecar name is preserved and gets its own collision suffix.
        let first_sidecar = directory.path().join("one/photo.png.xmp");
        let second_sidecar = directory.path().join("two/photo.png.xmp");
        fs::write(&first_sidecar, b"xmp-one").unwrap();
        fs::write(&second_sidecar, b"xmp-two").unwrap();
        trash.trash(&first_sidecar).unwrap();
        trash.trash(&second_sidecar).unwrap();
        assert_eq!(
            trash_names(trash.root()),
            vec![
                "photo.png".to_owned(),
                "photo.png.1".to_owned(),
                "photo.png.2".to_owned(),
                "photo.png.xmp".to_owned(),
                "photo.png.xmp.1".to_owned()
            ]
        );
        assert_eq!(fs::read(trash.root().join("photo.png.xmp")).unwrap(), b"xmp-one");
        assert_eq!(
            fs::read(trash.root().join("photo.png.xmp.1")).unwrap(),
            b"xmp-two"
        );
    }

    #[test]
    fn directory_trash_refuses_directories_and_missing_sources() {
        let directory = tempfile::tempdir().unwrap();
        let trash = DirectoryTrash::new(directory.path().join("trash"));
        let folder = directory.path().join("folder");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("inside.txt"), b"keep").unwrap();

        let error = trash.trash(&folder).unwrap_err();
        assert!(error.contains("refusing to trash a directory"), "{error}");
        assert!(folder.is_dir());
        assert!(folder.join("inside.txt").is_file());
        assert!(trash_names(trash.root()).is_empty());

        let missing = directory.path().join("missing.png");
        let error = trash.trash(&missing).unwrap_err();
        assert!(error.contains("inspect"), "{error}");
        assert!(!missing.exists());
        assert!(trash_names(trash.root()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn directory_trash_moves_symlinks_without_touching_their_target() {
        let directory = tempfile::tempdir().unwrap();
        let trash = DirectoryTrash::new(directory.path().join("trash"));
        let target = directory.path().join("target.png");
        fs::write(&target, b"target bytes").unwrap();
        let link = directory.path().join("link.png");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        trash.trash(&link).unwrap();

        assert!(fs::symlink_metadata(&link).is_err());
        assert!(target.is_file());
        assert_eq!(fs::read(&target).unwrap(), b"target bytes");
        let moved = trash.root().join("link.png");
        assert!(fs::symlink_metadata(&moved).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&moved).unwrap(), target);
    }

    #[test]
    fn similar_review_load_and_delete_smaller_keeps_larger_resolution() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("lib");
        fs::create_dir_all(&library).unwrap();

        let write_grad = |name: &str, w: u32, h: u32| {
            let path = library.join(name);
            let img: image::ImageBuffer<image::Rgba<u8>, Vec<u8>> =
                image::ImageBuffer::from_fn(w, h, |x, y| {
                    let ux = ((x * 255) / w.max(1)) as u8;
                    let uy = ((y * 255) / h.max(1)) as u8;
                    image::Rgba([ux, uy, ((ux as u16 + uy as u16) / 2) as u8, 255])
                });
            img.save(&path).unwrap();
        };
        write_grad("hi.png", 160, 120);
        write_grad("lo.png", 80, 60);

        let mut catalog = Catalog::open(directory.path().join("catalog.lin")).unwrap();
        rrrah_catalog::folder::scan_folder_with_filter(&mut catalog, &library, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("png")
        })
        .unwrap();

        let items = catalog.assets_missing_visual_hash().unwrap();
        let hashes: Vec<_> = items
            .into_iter()
            .map(|(asset_id, path)| {
                let img = image::open(&path).unwrap().to_rgba8();
                let (w, h) = img.dimensions();
                let view =
                    rrrah_dedup::pixels::Rgba8View::new(w, h, img.as_raw(), u64::from(w) * u64::from(h))
                        .unwrap();
                let fp = view.fingerprint(|| false).unwrap();
                rrrah_catalog::StoredVisualHash {
                    asset_id,
                    recipe: rrrah_dedup::pixels::PIXEL_RECIPE_VERSION,
                    variants: fp.variants,
                    mean_linear_rgb: fp.mean_linear_rgb,
                    luminance_stddev: fp.luminance_stddev,
                    width: w,
                    height: h,
                }
            })
            .collect();
        catalog.upsert_visual_hashes(&hashes).unwrap();

        let mut review = DuplicateReview::load_similar(&catalog, SimilarSearchOptions::balanced()).unwrap();
        assert_eq!(review.group_count(), 1);
        let pair = review.current_pair().unwrap();
        assert_eq!(pair.left.original_filename.as_deref(), Some("hi.png"));
        assert_eq!(pair.right.original_filename.as_deref(), Some("lo.png"));
        assert!(pair.similarity_pct.unwrap() >= 90);

        let trash = DirectoryTrash::new(directory.path().join("trash"));
        assert!(review.delete_smaller(&mut catalog, &trash));
        assert!(review.is_finished());
        assert!(library.join("hi.png").exists());
        assert!(!library.join("lo.png").exists());
    }
}
