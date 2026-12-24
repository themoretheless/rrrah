//! In-place indexing of local photo folders without copying source files.
#![allow(clippy::missing_errors_doc, clippy::too_many_lines)]

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    AssetFilter, Catalog, CatalogError, RootKind,
    date::{CaptureTime, iso_from_utc_seconds},
    error::io_error,
    ingest::{AssetDraft, MediaFlags, PlaceTags},
};

/// Summary returned after indexing a local folder root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderScanReport {
    pub root_id: i64,
    pub root: PathBuf,
    pub scanned: usize,
    pub added: usize,
    pub existing: usize,
    pub skipped: usize,
}

/// Scans `root` recursively and registers any supported images not yet present
/// under this root. Existing assets keep their UUIDs, ratings, favorites, and tags.
pub fn scan_folder_with_filter(
    catalog: &mut Catalog,
    root: &Path,
    is_supported: impl Fn(&Path) -> bool,
) -> Result<FolderScanReport, CatalogError> {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !canonical.is_dir() {
        return Err(CatalogError::Invalid(format!(
            "folder does not exist or is not a directory: {}",
            canonical.display()
        )));
    }
    let root_id = catalog.root(&canonical, RootKind::Folder)?;
    let existing_uuids = catalog.existing_uuids_for_root(root_id)?;

    let mut stack = vec![canonical.clone()];
    let mut drafts = Vec::new();
    let mut scanned = 0usize;
    let mut existing = 0usize;
    let mut skipped = 0usize;

    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            skipped += 1;
            continue;
        };
        let mut subdirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let name = entry.file_name();
            let name_lossy = name.to_string_lossy();
            if name_lossy.starts_with('.') || name_lossy.ends_with(".photoslibrary") {
                skipped += 1;
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                skipped += 1;
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                skipped += 1;
                continue;
            }
            if ft.is_dir() {
                subdirs.push(path);
            } else if ft.is_file() {
                files.push((path, meta));
            }
        }
        subdirs.sort();
        // Reverse push so ascending directories pop first in DFS order.
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));

        for (path, meta) in files {
            if !is_supported(&path) {
                skipped += 1;
                continue;
            }
            scanned += 1;
            let rel = path.strip_prefix(&canonical).unwrap_or(&path);
            let rel_str = normalize_rel_path(rel);
            let uuid = folder_asset_uuid(root_id, &rel_str);
            if existing_uuids.contains(&uuid) {
                existing += 1;
                continue;
            }

            let modified_secs = meta.modified().ok().and_then(system_time_unix_seconds);
            let capture = modified_secs.map(CaptureTime::from_utc_seconds);
            let date_iso = modified_secs.map(iso_from_utc_seconds);
            let original_filename = path
                .file_name()
                .map_or_else(|| rel_str.clone(), |n| n.to_string_lossy().into_owned());
            let format = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase);

            drafts.push(AssetDraft {
                uuid,
                rel_path: PathBuf::from(&rel_str),
                original_filename,
                content_hash: None,
                bytes: Some(meta.len()),
                format,
                width: None,
                height: None,
                capture,
                gps: None,
                place: PlaceTags::default(),
                favorite: false,
                hidden: false,
                rating: None,
                media: MediaFlags::default(),
                uti: None,
                date_added: date_iso.clone(),
                date_modified: date_iso,
                albums: Vec::new(),
                keywords: Vec::new(),
                persons: Vec::new(),
                sidecar_path: None,
            });
        }
    }

    let added = if drafts.is_empty() {
        0
    } else {
        let stats = catalog.apply(root_id, &drafts)?;
        usize::try_from(stats.assets).unwrap_or(drafts.len())
    };

    hash_size_duplicate_candidates(catalog)?;

    Ok(FolderScanReport {
        root_id,
        root: canonical,
        scanned,
        added,
        existing,
        skipped,
    })
}

/// Computes BLAKE3 `content_hash` only for assets whose byte size matches at
/// least one other asset in the catalog and that do not yet have a hash.
/// Unique-sized files cannot be byte-identical duplicates and are skipped.
pub fn hash_size_duplicate_candidates(catalog: &mut Catalog) -> Result<usize, CatalogError> {
    let assets = catalog.query(&AssetFilter {
        include_hidden: true,
        limit: None,
        ..AssetFilter::default()
    })?;
    let roots: HashMap<i64, PathBuf> = catalog.roots()?.into_iter().map(|r| (r.id, r.path)).collect();

    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (idx, asset) in assets.iter().enumerate() {
        if let Some(size) = asset.bytes {
            by_size.entry(size).or_default().push(idx);
        }
    }

    let mut candidates: Vec<(i64, PathBuf)> = Vec::new();
    for indices in by_size.values() {
        if indices.len() < 2 {
            continue;
        }
        for &idx in indices {
            let asset = &assets[idx];
            let needs_hash = asset.content_hash.as_deref().is_none_or(|h| h.trim().is_empty());
            if !needs_hash {
                continue;
            }
            if let Some(root) = roots.get(&asset.root_id) {
                candidates.push((asset.id, root.join(&asset.rel_path)));
            }
        }
    }

    if candidates.is_empty() {
        return Ok(0);
    }

    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .clamp(1, 8)
        .min(candidates.len());
    let next = AtomicUsize::new(0);
    let results: Vec<Vec<(i64, String)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                let mut buffer = vec![0u8; 256 * 1024];
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((asset_id, path)) = candidates.get(i) else {
                        break;
                    };
                    if let Some(hash) = hash_file_with_buffer(path, &mut buffer) {
                        local.push((*asset_id, hash));
                    }
                }
                local
            }));
        }
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let updates: Vec<(i64, String)> = results.into_iter().flatten().collect();
    catalog.set_content_hashes(&updates)
}

fn hash_file_with_buffer(path: &Path, buffer: &mut [u8]) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    loop {
        let read = file.read(buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(hasher.finalize().to_hex().to_string())
}

fn normalize_rel_path(rel: &Path) -> String {
    let mut parts = Vec::new();
    for component in rel.components() {
        if let std::path::Component::Normal(seg) = component {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    if parts.is_empty() {
        rel.to_string_lossy().into_owned()
    } else {
        parts.join("/")
    }
}

fn folder_asset_uuid(root_id: i64, rel_path: &str) -> String {
    let digest = blake3::hash(format!("folder:{root_id}:{rel_path}").as_bytes());
    let b = digest.as_bytes();
    let mut hex = String::with_capacity(36);
    for (idx, byte) in b[..16].iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            hex.push('-');
        }
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn system_time_unix_seconds(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
    }
}

/// Ensures missing directory errors match other catalog IO errors when needed.
#[allow(dead_code)]
fn dir_error(path: &Path, error: std::io::Error) -> CatalogError {
    io_error("scan folder", path, error)
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::AssetFilter;

    fn supported(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "png"))
    }

    #[test]
    fn scans_nested_folders_skips_hidden_and_preserves_edits() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("photos");
        let sub = root.join("trip");
        let hidden_dir = root.join(".hidden");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&hidden_dir).unwrap();

        fs::write(root.join("a.jpg"), b"img1").unwrap();
        fs::write(sub.join("b.PNG"), b"img2").unwrap();
        fs::write(root.join(".DS_Store"), b"junk").unwrap();
        fs::write(hidden_dir.join("secret.jpg"), b"hidden").unwrap();
        fs::write(root.join("notes.txt"), b"text").unwrap();

        let mut catalog = Catalog::open_in_memory().unwrap();
        let first = scan_folder_with_filter(&mut catalog, &root, supported).unwrap();
        assert_eq!(first.scanned, 2);
        assert_eq!(first.added, 2);
        assert_eq!(first.existing, 0);

        let assets = catalog.query(&AssetFilter::default()).unwrap();
        assert_eq!(assets.len(), 2);
        let first_id = assets[0].id;
        catalog.set_rating(first_id, Some(5)).unwrap();
        catalog.add_keyword(first_id, "travel").unwrap();

        // Add one new image and re-scan: existing edits must be preserved.
        fs::write(sub.join("c.jpg"), b"img3").unwrap();
        let second = scan_folder_with_filter(&mut catalog, &root, supported).unwrap();
        assert_eq!(second.scanned, 3);
        assert_eq!(second.added, 1);
        assert_eq!(second.existing, 2);

        let assets_after = catalog.query(&AssetFilter::default()).unwrap();
        assert_eq!(assets_after.len(), 3);
        let edited = assets_after.iter().find(|a| a.id == first_id).unwrap();
        assert_eq!(edited.rating, Some(5));
        assert_eq!(catalog.keywords_of(first_id).unwrap(), vec!["travel"]);
    }

    #[test]
    fn size_bucketed_hashing_finds_duplicates_and_skips_unique_sizes() {
        let dir = tempdir().unwrap();
        let f1 = dir.path().join("folder1");
        let f2 = dir.path().join("folder2");
        fs::create_dir_all(&f1).unwrap();
        fs::create_dir_all(&f2).unwrap();

        let dup_bytes = b"identical-image-payload-1234";
        let unique_bytes = b"unique-payload-with-different-length";
        fs::write(f1.join("copy1.jpg"), dup_bytes).unwrap();
        fs::write(f1.join("copy2.jpg"), dup_bytes).unwrap();
        fs::write(f1.join("unique.jpg"), unique_bytes).unwrap();
        fs::write(f2.join("copy3.jpg"), dup_bytes).unwrap();

        let mut catalog = Catalog::open_in_memory().unwrap();
        scan_folder_with_filter(&mut catalog, &f1, supported).unwrap();
        scan_folder_with_filter(&mut catalog, &f2, supported).unwrap();

        let groups = catalog.duplicate_groups().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].assets.len(), 3);

        let all = catalog.query(&AssetFilter::default()).unwrap();
        let unique = all
            .iter()
            .find(|a| a.original_filename.as_deref() == Some("unique.jpg"))
            .unwrap();
        assert_eq!(unique.content_hash, None);
    }
}
