//! Incremental snapshot backups of the managed library.
//!
//! A snapshot is a directory that looks like a full copy of every library
//! root plus the catalog itself, but unchanged files are *hard links* to the
//! previous snapshot, so a new snapshot costs only the bytes that changed.
//! Each snapshot carries a manifest of path, size, modification time and
//! BLAKE3 hash, which makes the backup verifiable without trusting mtimes.
//!
//! The engine never deletes library files, never follows symlinks and never
//! writes inside a source root.
#![allow(clippy::manual_let_else, clippy::missing_errors_doc, clippy::too_many_lines)]

use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};

use crate::{
    catalog::{Catalog, RootInfo},
    date::utc_now_iso,
    error::{CatalogError, io_error},
};

pub const SNAPSHOT_SCHEMA: u32 = 1;
pub const DEFAULT_KEEP: usize = 10;
const MANIFEST_NAME: &str = "manifest.json";
const SNAPSHOTS_DIR: &str = "snapshots";
const CATALOG_DIR: &str = "catalog";
const MAX_FILES: usize = 5_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkStrategy {
    /// Unchanged files become hard links to the previous snapshot: cheap, but
    /// an in-place edit of a linked file also changes the older snapshot.
    #[default]
    Hardlink,
    /// Unchanged files are copied again: slower and larger, but every
    /// snapshot is independent and immune to in-place edits.
    Copy,
}

#[derive(Debug, Clone)]
pub struct SnapshotRequest {
    pub destination: PathBuf,
    pub keep: usize,
    pub dry_run: bool,
    pub strategy: LinkStrategy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SnapshotReport {
    pub snapshot: String,
    pub files_total: usize,
    pub files_copied: usize,
    pub files_reused: usize,
    pub skipped: usize,
    pub bytes_copied: u64,
    pub bytes_total: u64,
    pub catalog_bytes: u64,
    pub strategy: LinkStrategy,
    pub pruned: Vec<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    pub snapshot: String,
    pub files: usize,
    pub verified: usize,
    pub missing: Vec<String>,
    pub mismatched: Vec<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub path: String,
    pub bytes: u64,
    pub modified_ns: u64,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub schema: u32,
    pub created_at: String,
    pub roots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_hash: Option<String>,
    pub files: Vec<ManifestEntry>,
}

impl SnapshotManifest {
    fn entry_map(&self) -> HashMap<&str, &ManifestEntry> {
        self.files
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect()
    }
}

/// Creates one snapshot under `destination/snapshots/<timestamp>/`.
pub fn create(catalog: &Catalog, request: &SnapshotRequest) -> Result<SnapshotReport, CatalogError> {
    if request.keep == 0 {
        return Err(CatalogError::Invalid(
            "snapshot retention must be at least 1".to_owned(),
        ));
    }
    let destination = request.destination.clone();
    let roots = catalog.roots()?;
    if roots.is_empty() {
        return Err(CatalogError::Invalid(
            "catalog has no library roots to back up".to_owned(),
        ));
    }
    ensure_destination_outside_roots(&destination, &roots)?;
    if !request.dry_run {
        fs::create_dir_all(destination.join(SNAPSHOTS_DIR))
            .map_err(|error| io_error("create snapshot destination", &destination, error))?;
    }

    let previous = newest_snapshot(&destination);
    let previous_manifest = match &previous {
        Some(path) => read_manifest(path).ok(),
        None => None,
    };
    let previous_entries: HashMap<String, ManifestEntry> = previous_manifest
        .as_ref()
        .map(|manifest| {
            manifest
                .entry_map()
                .into_iter()
                .map(|(path, entry)| (path.to_owned(), entry.clone()))
                .collect()
        })
        .unwrap_or_default();

    let stamp = timestamp_label();
    let snapshot_dir = unique_snapshot_dir(&destination, &stamp);
    let mut report = SnapshotReport {
        snapshot: snapshot_dir.display().to_string(),
        dry_run: request.dry_run,
        strategy: request.strategy,
        ..SnapshotReport::default()
    };

    let mut work: Vec<(String, PathBuf)> = Vec::new();
    let mut walked = 0usize;
    for root in &roots {
        if !root.path.is_dir() {
            return Err(CatalogError::Invalid(format!(
                "library root {} is not a directory",
                root.path.display()
            )));
        }
        let prefix = format!("root-{}/", root.id);
        work.extend(collect_root_files(root, &prefix, &mut walked)?);
    }

    let mut files: Vec<ManifestEntry> = Vec::new();
    let build_result: Result<(), CatalogError> = (|| {
        if request.dry_run {
            for (path, source) in &work {
                let metadata = match fs::metadata(source) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        report.skipped += 1;
                        continue;
                    }
                    Err(error) => return Err(io_error("inspect snapshot source", source, error)),
                };
                if !metadata.is_file() {
                    report.skipped += 1;
                    continue;
                }
                report.files_total += 1;
                report.bytes_total += metadata.len();
                let modified_ns = modified_ns(&metadata);
                let unchanged = previous_entries
                    .get(path)
                    .is_some_and(|entry| entry.bytes == metadata.len() && entry.modified_ns == modified_ns);
                if unchanged && request.strategy == LinkStrategy::Hardlink {
                    report.files_reused += 1;
                } else {
                    report.files_copied += 1;
                    report.bytes_copied += metadata.len();
                }
                files.push(ManifestEntry {
                    path: path.clone(),
                    bytes: metadata.len(),
                    modified_ns,
                    hash: String::new(),
                });
            }
        } else {
            let workers = worker_count(work.len());
            let next = AtomicUsize::new(0);
            let previous_dir = previous.as_deref();
            let results: Vec<(usize, Result<FileOutcome, CatalogError>)> = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for _ in 0..workers {
                    handles.push(scope.spawn(|| {
                        let mut local = Vec::new();
                        loop {
                            let start = next.fetch_add(PARALLEL_CHUNK, Ordering::Relaxed);
                            if start >= work.len() {
                                break;
                            }
                            let end = (start + PARALLEL_CHUNK).min(work.len());
                            for (index, (path, source)) in work.iter().enumerate().take(end).skip(start) {
                                local.push((
                                    index,
                                    snapshot_file(
                                        path,
                                        source,
                                        &snapshot_dir,
                                        previous_dir,
                                        &previous_entries,
                                        request.strategy,
                                    ),
                                ));
                            }
                        }
                        local
                    }));
                }
                handles
                    .into_iter()
                    .flat_map(|handle| handle.join().unwrap_or_default())
                    .collect()
            });

            let mut ordered: Vec<Option<Result<FileOutcome, CatalogError>>> =
                (0..work.len()).map(|_| None).collect();
            for (index, result) in results {
                ordered[index] = Some(result);
            }
            for result in ordered {
                let Some(result) = result else {
                    return Err(CatalogError::Invalid(
                        "a snapshot worker terminated before finishing its files".to_owned(),
                    ));
                };
                match result? {
                    FileOutcome::Skipped => report.skipped += 1,
                    FileOutcome::Done {
                        entry,
                        copied,
                        bytes_copied,
                    } => {
                        report.files_total += 1;
                        report.bytes_total += entry.bytes;
                        if copied {
                            report.files_copied += 1;
                            report.bytes_copied += bytes_copied;
                        } else {
                            report.files_reused += 1;
                        }
                        files.push(entry);
                    }
                }
            }
        }

        if !request.dry_run {
            let catalog_target = snapshot_dir.join(CATALOG_DIR).join("catalog.lin");
            if let Some(parent) = catalog_target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| io_error("create snapshot catalog directory", parent, error))?;
            }
            backup_catalog(catalog, &catalog_target)?;
            report.catalog_bytes = fs::metadata(&catalog_target).map_or(0, |m| m.len());
            let catalog_hash = Some(crate::fsutil::hash_file(&catalog_target)?);
            let manifest = SnapshotManifest {
                schema: SNAPSHOT_SCHEMA,
                created_at: utc_now_iso(),
                roots: roots.iter().map(|root| root.path.display().to_string()).collect(),
                catalog_hash,
                files,
            };
            write_manifest(&snapshot_dir, &manifest)?;
            report.pruned = prune(&destination, request.keep)?;
        }
        Ok(())
    })();
    if build_result.is_err() && !request.dry_run {
        let _ = fs::remove_dir_all(&snapshot_dir);
    }
    build_result?;
    Ok(report)
}

/// Files per atomic work claim; large enough to amortise the counter, small
/// enough to keep workers balanced. Hard links and copies are syscall-heavy,
/// and APFS serialises a single thread's metadata operations, so several
/// workers measurably shorten a large snapshot (see `docs/PHOTO_MANAGER.md`).
const PARALLEL_CHUNK: usize = 16;
const PARALLEL_MIN_FILES: usize = 64;
const MAX_WORKERS: usize = 8;

fn worker_count(files: usize) -> usize {
    if files < PARALLEL_MIN_FILES {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_WORKERS)
}

fn modified_ns(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| {
            u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
        })
}

enum FileOutcome {
    Skipped,
    Done {
        entry: ManifestEntry,
        copied: bool,
        bytes_copied: u64,
    },
}

fn snapshot_file(
    path: &str,
    source: &Path,
    snapshot_dir: &Path,
    previous: Option<&Path>,
    previous_entries: &HashMap<String, ManifestEntry>,
    strategy: LinkStrategy,
) -> Result<FileOutcome, CatalogError> {
    let metadata = match fs::metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FileOutcome::Skipped);
        }
        Err(error) => return Err(io_error("inspect snapshot source", source, error)),
    };
    if !metadata.is_file() {
        return Ok(FileOutcome::Skipped);
    }
    let modified_ns = modified_ns(&metadata);
    let target = snapshot_dir.join(path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| io_error("create snapshot directory", parent, error))?;
    }
    let reusable = previous_entries.get(path).filter(|entry| {
        strategy == LinkStrategy::Hardlink
            && entry.bytes == metadata.len()
            && entry.modified_ns == modified_ns
    });
    if let Some(entry) = reusable {
        let previous_file = previous.map(|root| root.join(path)).filter(|file| file.is_file());
        if let Some(previous_file) = previous_file
            && fs::hard_link(&previous_file, &target).is_ok()
        {
            return Ok(FileOutcome::Done {
                entry: entry.clone(),
                copied: false,
                bytes_copied: 0,
            });
        }
    }
    let (hash, bytes_written) = copy_hashed(source, &target)?;
    Ok(FileOutcome::Done {
        entry: ManifestEntry {
            path: path.to_owned(),
            bytes: bytes_written,
            modified_ns,
            hash,
        },
        copied: true,
        bytes_copied: bytes_written,
    })
}

/// Verifies the newest snapshot under `destination` against its manifest.
pub fn verify(destination: &Path) -> Result<VerifyReport, CatalogError> {
    let snapshot = newest_snapshot(destination).ok_or_else(|| {
        CatalogError::Invalid(format!(
            "no snapshots under {}",
            destination.join(SNAPSHOTS_DIR).display()
        ))
    })?;
    let manifest = read_manifest(&snapshot)?;
    let mut report = VerifyReport {
        snapshot: snapshot.display().to_string(),
        files: manifest.files.len(),
        ..VerifyReport::default()
    };
    let workers = worker_count(manifest.files.len());
    let next = AtomicUsize::new(0);
    let results: Vec<(usize, Result<VerifyOutcome, CatalogError>)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let start = next.fetch_add(PARALLEL_CHUNK, Ordering::Relaxed);
                    if start >= manifest.files.len() {
                        break;
                    }
                    let end = (start + PARALLEL_CHUNK).min(manifest.files.len());
                    for (index, entry) in manifest.files.iter().enumerate().take(end).skip(start) {
                        local.push((index, verify_file(&snapshot, entry)));
                    }
                }
                local
            }));
        }
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_default())
            .collect()
    });
    let mut ordered: Vec<Option<Result<VerifyOutcome, CatalogError>>> =
        (0..manifest.files.len()).map(|_| None).collect();
    for (index, result) in results {
        ordered[index] = Some(result);
    }
    for (entry, result) in manifest.files.iter().zip(ordered) {
        let Some(result) = result else {
            return Err(CatalogError::Invalid(
                "a verify worker terminated before finishing its files".to_owned(),
            ));
        };
        match result? {
            VerifyOutcome::Verified => report.verified += 1,
            VerifyOutcome::Missing => report.missing.push(entry.path.clone()),
            VerifyOutcome::Mismatch => report.mismatched.push(entry.path.clone()),
        }
    }
    let catalog_copy = snapshot.join(CATALOG_DIR).join("catalog.lin");
    if !catalog_copy.is_file() {
        report.missing.push(catalog_copy.display().to_string());
    } else if let Some(expected) = &manifest.catalog_hash {
        let actual = crate::fsutil::hash_file(&catalog_copy)?;
        if &actual != expected {
            report.mismatched.push(catalog_copy.display().to_string());
        }
    }
    report.ok = report.missing.is_empty() && report.mismatched.is_empty();
    Ok(report)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreReport {
    pub snapshot: String,
    pub catalog_dir: String,
    pub files_restored: usize,
    pub bytes_restored: u64,
}

/// Verifies the newest snapshot in `backup_root` and restores both the library
/// files and a writable `lin` catalog directory into `target_dir`.
pub fn restore(backup_root: &Path, target_dir: &Path) -> Result<RestoreReport, CatalogError> {
    let verification = verify(backup_root)?;
    if !verification.ok {
        return Err(CatalogError::Invalid(format!(
            "backup verification failed ({} missing, {} mismatched); refusing to restore",
            verification.missing.len(),
            verification.mismatched.len()
        )));
    }
    let backup_canon = canonicalize_existing_ancestor(backup_root);
    let target_canon = canonicalize_existing_ancestor(target_dir);
    if target_canon.starts_with(&backup_canon) {
        return Err(CatalogError::Invalid(format!(
            "refusing to restore into {} inside backup root {}",
            target_dir.display(),
            backup_root.display()
        )));
    }
    if target_dir.exists() {
        if !target_dir.is_dir() {
            return Err(CatalogError::Invalid(format!(
                "restore target {} is not a directory",
                target_dir.display()
            )));
        }
        if fs::read_dir(target_dir)
            .map_err(|error| io_error("read restore target", target_dir, error))?
            .next()
            .is_some()
        {
            return Err(CatalogError::Invalid(format!(
                "refusing to restore into non-empty directory {}",
                target_dir.display()
            )));
        }
    }
    let snapshot = newest_snapshot(backup_root).ok_or_else(|| {
        CatalogError::Invalid(format!("no snapshots found under {}", backup_root.display()))
    })?;
    let manifest = read_manifest(&snapshot)?;

    fs::create_dir_all(target_dir).map_err(|error| io_error("create restore target", target_dir, error))?;
    let catalog_backup = snapshot.join(CATALOG_DIR).join("catalog.lin");
    let catalog_dir = target_dir.join(CATALOG_DIR);
    {
        let _db = lin::Db::import_backup_into_checked(&catalog_backup, &catalog_dir, false)?;
    }

    let mut files_restored = 0usize;
    let mut bytes_restored = 0u64;
    for entry in &manifest.files {
        let rel = Path::new(&entry.path);
        if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(CatalogError::Invalid(format!(
                "refusing non-normal manifest path {:?}",
                entry.path
            )));
        }
        let src = snapshot.join(rel);
        let metadata = fs::symlink_metadata(&src)
            .map_err(|error| io_error("inspect snapshot file for restore", &src, error))?;
        if !metadata.is_file() {
            return Err(CatalogError::Invalid(format!(
                "snapshot entry {} is not a regular file",
                src.display()
            )));
        }
        let dst = target_dir.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error("create restore parent", parent, error))?;
        }
        let (actual_hash, written) = copy_hashed(&src, &dst)?;
        if actual_hash != entry.hash {
            return Err(CatalogError::Invalid(format!(
                "hash mismatch while restoring {}",
                entry.path
            )));
        }
        files_restored += 1;
        bytes_restored += written;
    }

    Ok(RestoreReport {
        snapshot: snapshot.display().to_string(),
        catalog_dir: catalog_dir.display().to_string(),
        files_restored,
        bytes_restored,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerifyOutcome {
    Verified,
    Missing,
    Mismatch,
}

fn verify_file(snapshot: &Path, entry: &ManifestEntry) -> Result<VerifyOutcome, CatalogError> {
    let rel = Path::new(&entry.path);
    if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(CatalogError::Invalid(format!(
            "refusing non-normal manifest path {:?}",
            entry.path
        )));
    }
    let path = snapshot.join(rel);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => return Ok(VerifyOutcome::Missing),
    };
    if !metadata.is_file() {
        return Ok(VerifyOutcome::Mismatch);
    }
    if metadata.len() != entry.bytes {
        return Ok(VerifyOutcome::Mismatch);
    }
    let hash = crate::fsutil::hash_file(&path)?;
    Ok(if hash == entry.hash {
        VerifyOutcome::Verified
    } else {
        VerifyOutcome::Mismatch
    })
}

/// Newest snapshot directory, or `None` when the destination is empty.
#[must_use]
pub fn newest_snapshot(destination: &Path) -> Option<PathBuf> {
    snapshot_dirs(destination).pop()
}

fn snapshot_dirs(destination: &Path) -> Vec<PathBuf> {
    let directory = destination.join(SNAPSHOTS_DIR);
    let Ok(entries) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut snapshots: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| path.join(MANIFEST_NAME).is_file())
        .collect();
    snapshots.sort();
    snapshots
}

fn prune(destination: &Path, keep: usize) -> Result<Vec<String>, CatalogError> {
    let mut snapshots = snapshot_dirs(destination);
    let mut pruned = Vec::new();
    while snapshots.len() > keep {
        let oldest = snapshots.remove(0);
        fs::remove_dir_all(&oldest).map_err(|error| io_error("prune snapshot", &oldest, error))?;
        pruned.push(
            oldest
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
    }
    Ok(pruned)
}

fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(resolved) = cursor.canonicalize() {
            let mut full = resolved;
            for part in suffix.into_iter().rev() {
                full.push(part);
            }
            return full;
        }
        let Some(name) = cursor.file_name() else {
            return path.to_path_buf();
        };
        let Some(parent) = cursor.parent() else {
            return path.to_path_buf();
        };
        suffix.push(name.to_os_string());
        cursor = parent;
    }
}

fn ensure_destination_outside_roots(destination: &Path, roots: &[RootInfo]) -> Result<(), CatalogError> {
    let destination = canonicalize_existing_ancestor(destination);
    for root in roots {
        let source = root.path.canonicalize().unwrap_or_else(|_| root.path.clone());
        if destination.starts_with(&source) {
            return Err(CatalogError::Invalid(format!(
                "snapshot destination {} is inside library root {}",
                destination.display(),
                source.display()
            )));
        }
    }
    Ok(())
}

fn timestamp_label() -> String {
    let now = utc_now_iso();
    now.chars()
        .map(|ch| match ch {
            ':' | '-' => '-',
            other => other,
        })
        .collect::<String>()
        .trim_end_matches('Z')
        .to_owned()
}

fn unique_snapshot_dir(destination: &Path, stamp: &str) -> PathBuf {
    let base = destination.join(SNAPSHOTS_DIR);
    let mut candidate = base.join(stamp);
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = base.join(format!("{stamp}-{suffix}"));
        suffix += 1;
    }
    candidate
}

fn collect_root_files(
    root: &RootInfo,
    prefix: &str,
    walked: &mut usize,
) -> Result<Vec<(String, PathBuf)>, CatalogError> {
    let mut files = Vec::new();
    let mut stack = vec![root.path.clone()];
    while let Some(directory) = stack.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io_error("read snapshot directory", &directory, error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| io_error("read snapshot entry", &directory, error))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| io_error("inspect snapshot entry", &path, error))?;
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if entry_name_is_temporary(&path) {
                continue;
            }
            let relative = path.strip_prefix(&root.path).map_err(|_| {
                CatalogError::Invalid(format!("{} is outside {}", path.display(), root.path.display()))
            })?;
            *walked += 1;
            if *walked > MAX_FILES {
                return Err(CatalogError::Invalid(format!(
                    "snapshot scan of {} exceeded {MAX_FILES} files",
                    root.path.display()
                )));
            }
            files.push((format!("{prefix}{}", normalize_relative(relative)?), path));
        }
    }
    Ok(files)
}

fn entry_name_is_temporary(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.contains(".rrrah-tmp-") || name.contains(".rrrah-embed-"))
}

fn normalize_relative(path: &Path) -> Result<String, CatalogError> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => parts.push(value.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CatalogError::Invalid(format!(
                    "refusing to back up non-relative path {}",
                    path.display()
                )));
            }
        }
    }
    Ok(parts.join("/"))
}

fn copy_hashed(source: &Path, target: &Path) -> Result<(String, u64), CatalogError> {
    let mut input =
        fs::File::open(source).map_err(|error| io_error("open snapshot source", source, error))?;
    let mut output =
        fs::File::create(target).map_err(|error| io_error("create snapshot file", target, error))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut written = 0u64;
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|error| io_error("read snapshot source", source, error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .map_err(|error| io_error("write snapshot file", target, error))?;
        written += u64::try_from(read).unwrap_or(0);
    }
    // Payload durability is left to the OS flush, as with rsync; the
    // manifest is the commit record and is synced once in `write_manifest`.
    Ok((hasher.finalize().to_hex().to_string(), written))
}

fn backup_catalog(catalog: &Catalog, target: &Path) -> Result<(), CatalogError> {
    if target.exists() {
        fs::remove_file(target).map_err(|error| io_error("replace snapshot catalog", target, error))?;
    }
    catalog.export_backup(target).map_err(|error| {
        CatalogError::Invalid(format!(
            "catalog backup into {} failed: {error}",
            target.display()
        ))
    })?;
    Ok(())
}

fn write_manifest(snapshot: &Path, manifest: &SnapshotManifest) -> Result<(), CatalogError> {
    let path = snapshot.join(MANIFEST_NAME);
    let temporary = snapshot.join(format!("{MANIFEST_NAME}.tmp-{}", std::process::id()));
    let json = serde_json::to_vec_pretty(manifest)
        .map_err(|error| CatalogError::Invalid(format!("serialize snapshot manifest failed: {error}")))?;
    // One F_FULLFSYNC for the commit record of the whole snapshot instead of
    // one per copied payload file.
    let result = (|| -> Result<(), CatalogError> {
        let mut file = fs::File::create(&temporary)
            .map_err(|error| io_error("write snapshot manifest", &temporary, error))?;
        file.write_all(&json)
            .map_err(|error| io_error("write snapshot manifest", &temporary, error))?;
        file.sync_all()
            .map_err(|error| io_error("sync snapshot manifest", &temporary, error))?;
        drop(file);
        fs::rename(&temporary, &path).map_err(|error| io_error("publish snapshot manifest", &path, error))?;
        if let Ok(handle) = fs::File::open(snapshot) {
            let _ = handle.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn read_manifest(snapshot: &Path) -> Result<SnapshotManifest, CatalogError> {
    let path = snapshot.join(MANIFEST_NAME);
    let bytes = fs::read(&path).map_err(|error| io_error("read snapshot manifest", &path, error))?;
    let manifest: SnapshotManifest = serde_json::from_slice(&bytes)
        .map_err(|error| CatalogError::Invalid(format!("{}: {error}", path.display())))?;
    if manifest.schema != SNAPSHOT_SCHEMA {
        return Err(CatalogError::Invalid(format!(
            "{} uses snapshot schema {}, expected {SNAPSHOT_SCHEMA}",
            path.display(),
            manifest.schema
        )));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use super::*;
    use crate::{
        catalog::{Catalog, RootKind},
        date::CaptureTime,
        ingest::AssetDraft,
    };

    fn draft(uuid: &str, rel_path: &str) -> AssetDraft {
        AssetDraft {
            uuid: uuid.to_owned(),
            rel_path: PathBuf::from(rel_path),
            original_filename: "photo.jpg".to_owned(),
            content_hash: None,
            bytes: Some(4),
            format: Some("jpeg".into()),
            width: None,
            height: None,
            capture: CaptureTime::parse("2020-01-01T00:00:00Z", None),
            gps: None,
            place: crate::ingest::PlaceTags::default(),
            favorite: false,
            hidden: false,
            rating: None,
            media: crate::ingest::MediaFlags::default(),
            uti: None,
            date_added: None,
            date_modified: None,
            albums: Vec::new(),
            keywords: Vec::new(),
            persons: Vec::new(),
            sidecar_path: None,
        }
    }

    fn prepared(directory: &Path) -> Catalog {
        let library = directory.join("library");
        fs::create_dir_all(library.join("2020")).unwrap();
        fs::write(library.join("a.jpg"), b"aaaa").unwrap();
        fs::write(library.join("2020/b.jpg"), b"bbbbbb").unwrap();
        let mut catalog = Catalog::open(directory.join("catalog.sqlite")).unwrap();
        let root = catalog.root(&library, RootKind::AppleExport).unwrap();
        catalog
            .apply(root, &[draft("A", "a.jpg"), draft("B", "2020/b.jpg")])
            .unwrap();
        catalog
    }

    fn request(destination: &Path) -> SnapshotRequest {
        SnapshotRequest {
            destination: destination.to_path_buf(),
            keep: DEFAULT_KEEP,
            dry_run: false,
            strategy: LinkStrategy::Hardlink,
        }
    }

    #[cfg(unix)]
    fn inode(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).unwrap().ino()
    }

    #[test]
    fn first_snapshot_copies_everything_and_backs_up_the_catalog() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let report = create(&catalog, &request(&destination)).unwrap();
        assert_eq!(report.files_total, 2);
        assert_eq!(report.files_copied, 2);
        assert_eq!(report.files_reused, 0);
        assert_eq!(report.bytes_copied, 10);
        assert!(report.catalog_bytes > 0);
        assert!(report.pruned.is_empty());
        let snapshot = PathBuf::from(&report.snapshot);
        assert!(snapshot.join("root-1/a.jpg").is_file());
        assert!(snapshot.join("root-1/2020/b.jpg").is_file());
        assert!(snapshot.join(CATALOG_DIR).join("catalog.lin").is_file());
        let manifest = read_manifest(&snapshot).unwrap();
        assert_eq!(manifest.schema, SNAPSHOT_SCHEMA);
        assert_eq!(manifest.files.len(), 2);
        assert!(manifest.files.iter().all(|entry| entry.hash.len() == 64));
        let restored = Catalog::open(snapshot.join(CATALOG_DIR).join("catalog.lin")).unwrap();
        assert_eq!(restored.counts().unwrap().assets, 2);
    }

    #[test]
    fn second_snapshot_reuses_unchanged_files() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let first = create(&catalog, &request(&destination)).unwrap();
        let second = create(&catalog, &request(&destination)).unwrap();
        assert_ne!(first.snapshot, second.snapshot);
        assert_eq!(second.files_copied, 0);
        assert_eq!(second.files_reused, 2);
        assert_eq!(second.bytes_copied, 0);
        #[cfg(unix)]
        {
            let first_root = PathBuf::from(&first.snapshot).join("root-1/a.jpg");
            let second_root = PathBuf::from(&second.snapshot).join("root-1/a.jpg");
            assert_eq!(
                inode(&first_root),
                inode(&second_root),
                "unchanged file must be linked"
            );
        }
    }

    #[test]
    fn changed_file_is_copied_again_with_a_new_hash() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let first = create(&catalog, &request(&destination)).unwrap();
        fs::write(directory.path().join("library/a.jpg"), b"aaaa-changed").unwrap();
        let second = create(&catalog, &request(&destination)).unwrap();
        assert_eq!(second.files_copied, 1);
        assert_eq!(second.files_reused, 1);
        let first_manifest = read_manifest(Path::new(&first.snapshot)).unwrap();
        let second_manifest = read_manifest(Path::new(&second.snapshot)).unwrap();
        let old_hash = first_manifest
            .files
            .iter()
            .find(|entry| entry.path.ends_with("a.jpg"))
            .unwrap()
            .hash
            .clone();
        let new_hash = second_manifest
            .files
            .iter()
            .find(|entry| entry.path.ends_with("a.jpg"))
            .unwrap()
            .hash
            .clone();
        assert_ne!(old_hash, new_hash);
        #[cfg(unix)]
        {
            let first_a = Path::new(&first.snapshot).join("root-1/a.jpg");
            let second_a = Path::new(&second.snapshot).join("root-1/a.jpg");
            assert_ne!(inode(&first_a), inode(&second_a));
            let first_b = Path::new(&first.snapshot).join("root-1/2020/b.jpg");
            let second_b = Path::new(&second.snapshot).join("root-1/2020/b.jpg");
            assert_eq!(inode(&first_b), inode(&second_b));
        }
    }

    #[test]
    fn retention_prunes_the_oldest_snapshots() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let mut reports = Vec::new();
        for _ in 0..4 {
            reports.push(
                create(
                    &catalog,
                    &SnapshotRequest {
                        destination: destination.clone(),
                        keep: 2,
                        dry_run: false,
                        strategy: LinkStrategy::Hardlink,
                    },
                )
                .unwrap(),
            );
        }
        assert!(reports[0].pruned.is_empty());
        assert_eq!(reports[3].pruned.len(), 1);
        let remaining = snapshot_dirs(&destination);
        assert_eq!(remaining.len(), 2);
        assert!(
            !remaining
                .iter()
                .any(|path| path.display().to_string() == reports[0].snapshot)
        );
    }

    #[test]
    fn verify_passes_then_reports_corruption_and_missing_files() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let report = create(&catalog, &request(&destination)).unwrap();
        let ok = verify(&destination).unwrap();
        assert!(ok.ok);
        assert_eq!(ok.verified, 2);
        assert!(ok.missing.is_empty() && ok.mismatched.is_empty());

        let snapshot = PathBuf::from(&report.snapshot);
        fs::write(snapshot.join("root-1/a.jpg"), b"tampered").unwrap();
        let tampered = verify(&destination).unwrap();
        assert!(!tampered.ok);
        assert_eq!(tampered.mismatched.len(), 1);
        assert!(tampered.mismatched[0].ends_with("a.jpg"));

        fs::remove_file(snapshot.join("root-1/2020/b.jpg")).unwrap();
        let mut broken = verify(&destination).unwrap();
        broken.missing.sort();
        assert_eq!(broken.missing.len(), 1);
        assert!(broken.missing[0].ends_with("b.jpg"));
    }

    #[test]
    fn destination_inside_a_library_root_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let error = create(&catalog, &request(&directory.path().join("library/backup")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("inside library root"), "{error}");
    }

    #[test]
    fn dry_run_writes_nothing_and_counts_reuse() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let dry = create(
            &catalog,
            &SnapshotRequest {
                destination: destination.clone(),
                keep: DEFAULT_KEEP,
                dry_run: true,
                strategy: LinkStrategy::Hardlink,
            },
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.files_total, 2);
        assert_eq!(dry.files_copied, 2);
        assert!(!destination.exists(), "a dry run must not create the destination");
        assert!(newest_snapshot(&destination).is_none());
        create(&catalog, &request(&destination)).unwrap();
        let dry_again = create(
            &catalog,
            &SnapshotRequest {
                destination: destination.clone(),
                keep: DEFAULT_KEEP,
                dry_run: true,
                strategy: LinkStrategy::Hardlink,
            },
        )
        .unwrap();
        assert_eq!(dry_again.files_reused, 2);
        assert_eq!(dry_again.files_copied, 0);
    }

    #[test]
    fn copy_strategy_keeps_snapshots_independent() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let request = |dry_run| SnapshotRequest {
            destination: destination.clone(),
            keep: DEFAULT_KEEP,
            dry_run,
            strategy: LinkStrategy::Copy,
        };
        let first = create(&catalog, &request(false)).unwrap();
        let second = create(&catalog, &request(false)).unwrap();
        assert_eq!(second.files_copied, 2);
        assert_eq!(second.bytes_copied, 10);
        #[cfg(unix)]
        {
            let first_a = Path::new(&first.snapshot).join("root-1/a.jpg");
            let second_a = Path::new(&second.snapshot).join("root-1/a.jpg");
            assert_ne!(inode(&first_a), inode(&second_a), "copy mode must not link");
        }
        assert_eq!(first.strategy, LinkStrategy::Copy);
    }

    #[test]
    fn retention_zero_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let error = create(
            &catalog,
            &SnapshotRequest {
                destination: directory.path().join("backup"),
                keep: 0,
                dry_run: false,
                strategy: LinkStrategy::Hardlink,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("retention"), "{error}");
    }

    #[test]
    fn verify_rejects_traversal_manifest_paths() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshots/s1");
        fs::create_dir_all(&snapshot).unwrap();
        let entry = ManifestEntry {
            path: "../escape".to_owned(),
            bytes: 0,
            modified_ns: 0,
            hash: String::new(),
        };
        let err = verify_file(&snapshot, &entry).unwrap_err();
        assert!(err.to_string().contains("non-normal"), "{err}");
    }

    #[test]
    fn verify_detects_tampered_catalog_backup() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let report = create(&catalog, &request(&destination)).unwrap();
        let snapshot = PathBuf::from(&report.snapshot);
        let manifest = read_manifest(&snapshot).unwrap();
        assert!(manifest.catalog_hash.as_deref().is_some_and(|h| h.len() == 64));
        let ok = verify(&destination).unwrap();
        assert!(ok.ok);

        let catalog_backup = snapshot.join(CATALOG_DIR).join("catalog.lin");
        fs::write(&catalog_backup, b"corrupted catalog backup").unwrap();
        let tampered = verify(&destination).unwrap();
        assert!(!tampered.ok);
        assert_eq!(tampered.mismatched, vec![catalog_backup.display().to_string()]);
    }

    #[test]
    fn backup_catalog_opens_read_only_and_rejects_mutations() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        assert!(!catalog.is_read_only());
        let destination = directory.path().join("backup");
        let report = create(&catalog, &request(&destination)).unwrap();
        let backup_file = PathBuf::from(&report.snapshot)
            .join(CATALOG_DIR)
            .join("catalog.lin");
        let before = fs::read(&backup_file).unwrap();

        let mut restored = Catalog::open(&backup_file).unwrap();
        assert!(restored.is_read_only());
        assert_eq!(restored.counts().unwrap().assets, 2);

        for (label, err) in [
            ("set_rating", restored.set_rating(1, Some(5)).unwrap_err()),
            ("add_album", restored.add_album(1, "Trip", "").unwrap_err()),
            ("set_year", restored.set_year(1, Some(2025)).unwrap_err()),
            ("remove_asset", restored.remove_asset(1).unwrap_err()),
            (
                "root",
                restored.root(directory.path(), RootKind::Folder).unwrap_err(),
            ),
            (
                "upsert_visual_hashes",
                restored.upsert_visual_hashes(&[]).unwrap_err(),
            ),
        ] {
            assert!(
                err.to_string().contains("read-only backup"),
                "{label}: unexpected error {err}"
            );
        }
        assert_eq!(fs::read(&backup_file).unwrap(), before);
    }

    #[test]
    fn restore_verifies_and_materializes_writable_catalog_and_files() {
        let directory = tempfile::tempdir().unwrap();
        let catalog = prepared(directory.path());
        let destination = directory.path().join("backup");
        let backup = create(&catalog, &request(&destination)).unwrap();

        let target = directory.path().join("restored");
        let report = restore(&destination, &target).unwrap();
        assert_eq!(report.files_restored, 2);
        assert_eq!(report.bytes_restored, 10);
        assert_eq!(
            fs::read(target.join("root-1/a.jpg")).unwrap(),
            fs::read(directory.path().join("library/a.jpg")).unwrap()
        );
        assert_eq!(
            fs::read(target.join("root-1/2020/b.jpg")).unwrap(),
            fs::read(directory.path().join("library/2020/b.jpg")).unwrap()
        );

        let mut restored = Catalog::open(&report.catalog_dir).unwrap();
        assert!(!restored.is_read_only());
        assert_eq!(restored.counts().unwrap().assets, 2);
        restored.set_rating(1, Some(5)).unwrap();
        drop(restored);
        let reopened = Catalog::open(&report.catalog_dir).unwrap();
        assert_eq!(reopened.tag_snapshot(1).unwrap().rating, Some(5));

        let non_empty_err = restore(&destination, &target).unwrap_err();
        assert!(non_empty_err.to_string().contains("non-empty"), "{non_empty_err}");

        let catalog_backup = PathBuf::from(&backup.snapshot)
            .join(CATALOG_DIR)
            .join("catalog.lin");
        fs::write(&catalog_backup, b"corrupted").unwrap();
        let target2 = directory.path().join("restored-bad");
        let verify_err = restore(&destination, &target2).unwrap_err();
        assert!(
            verify_err.to_string().contains("verification failed"),
            "{verify_err}"
        );
        assert!(!target2.exists());
    }
}
