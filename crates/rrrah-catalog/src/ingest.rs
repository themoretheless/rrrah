//! Apple Photos staging: metadata from the manifest, bytes from disk.
//!
//! Staging is deliberately separate from the database write. Copying files,
//! hashing them and writing sidecars happens first and may take minutes for a
//! real library; the catalog transaction that follows is short and either
//! lands completely or not at all.
#![allow(
    clippy::assigning_clones,
    clippy::case_sensitive_file_extension_comparisons,
    clippy::cast_possible_truncation,
    clippy::match_same_arms,
    clippy::missing_errors_doc,
    clippy::ref_option,
    clippy::struct_excessive_bools,
    clippy::too_many_lines
)]

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::Serialize;

use crate::{
    apple::{self, AppleManifestPhoto},
    catalog::{ApplyStats, Catalog, RootKind},
    date::CaptureTime,
    error::{CatalogError, io_error},
    tags::{self, TagPolicy, TagSet},
    xmp::{self, SidecarOutcome},
};

const MAX_REPORTED_FAILURES: usize = 64;
const MAX_SCANNED_FILES: usize = 5_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSource {
    /// Originals are copied out of the Photos library using each manifest
    /// entry's `path`. Cloud-only assets are skipped and counted.
    ManifestPaths,
    /// Files were already exported into the library root with a
    /// `<uuid>_<original name>` file name; nothing is copied.
    ExportDir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkPolicy {
    #[default]
    Copy,
    Hardlink,
}

#[derive(Debug, Clone)]
pub struct ImportRequest {
    pub manifest: PathBuf,
    pub library_root: PathBuf,
    pub file_source: FileSource,
    pub link: LinkPolicy,
    /// Write metadata next to/into the asset at all.
    pub write_metadata: bool,
    /// Embed XMP into JPEG/PNG; when false a sidecar is always used.
    pub embed: bool,
    pub tags: TagPolicy,
    pub limit: Option<usize>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportReport {
    pub manifest: String,
    pub library_root: String,
    pub entries: usize,
    pub placed: usize,
    pub reused: usize,
    pub skipped_cloud_only: usize,
    pub skipped_missing_file: usize,
    pub sidecars_written: usize,
    pub sidecars_unchanged: usize,
    pub embedded: usize,
    pub embedded_unchanged: usize,
    pub failure_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    pub dry_run: bool,
}

impl ImportReport {
    fn record_failure(&mut self, message: impl Into<String>) {
        self.failure_count += 1;
        if self.failures.len() < MAX_REPORTED_FAILURES {
            self.failures.push(message.into());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MediaFlags {
    pub is_video: bool,
    pub is_live: bool,
    pub is_edited: bool,
    pub has_raw: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceTags {
    pub name: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumDraft {
    pub uuid: Option<String>,
    pub title: String,
    pub folder_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonDraft {
    pub uuid: Option<String>,
    pub name: String,
}

/// One asset ready to be written to the catalog.
#[derive(Debug, Clone)]
pub struct AssetDraft {
    pub uuid: String,
    pub rel_path: PathBuf,
    pub original_filename: String,
    pub content_hash: Option<String>,
    pub bytes: Option<u64>,
    pub format: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub capture: Option<CaptureTime>,
    pub gps: Option<(f64, f64)>,
    pub place: PlaceTags,
    pub favorite: bool,
    pub hidden: bool,
    pub rating: Option<u8>,
    pub media: MediaFlags,
    pub uti: Option<String>,
    pub date_added: Option<String>,
    pub date_modified: Option<String>,
    pub albums: Vec<AlbumDraft>,
    pub keywords: Vec<String>,
    pub persons: Vec<PersonDraft>,
    pub sidecar_path: Option<(String, String)>,
}

#[derive(Debug)]
pub struct StagedImport {
    pub report: ImportReport,
    pub drafts: Vec<AssetDraft>,
}

/// Reads the manifest, places the bytes and writes sidecars. No database
/// connection is touched.
pub fn stage(request: &ImportRequest) -> Result<StagedImport, CatalogError> {
    let photos = apple::parse_manifest(&request.manifest)?;
    let mut report = ImportReport {
        manifest: request.manifest.display().to_string(),
        library_root: request.library_root.display().to_string(),
        entries: photos.len(),
        dry_run: request.dry_run,
        ..ImportReport::default()
    };
    let export_index = match request.file_source {
        FileSource::ExportDir => Some(scan_export_dir(&request.library_root)?),
        FileSource::ManifestPaths => None,
    };
    if !request.dry_run {
        fs::create_dir_all(&request.library_root)
            .map_err(|error| io_error("create library root", &request.library_root, error))?;
    }

    let mut drafts = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut staged: Vec<&AppleManifestPhoto> = Vec::new();
    for photo in &photos {
        if let Some(limit) = request.limit
            && staged.len() >= limit
        {
            break;
        }
        if photo.uuid.trim().is_empty() {
            report.record_failure("manifest entry without a uuid");
            continue;
        }
        if !seen.insert(photo.uuid.as_str()) {
            report.record_failure(format!("duplicate uuid {} in manifest", photo.uuid));
            continue;
        }
        staged.push(photo);
    }

    for photo in staged {
        match stage_one(photo, request, &export_index, &mut report) {
            Ok(Some(draft)) => drafts.push(draft),
            Ok(None) => {}
            Err(error) => report.record_failure(error.to_string()),
        }
    }
    report.failure_count += drafts
        .iter()
        .filter(|draft| draft.content_hash.is_none() && !request.dry_run)
        .count();
    Ok(StagedImport { report, drafts })
}

fn stage_one(
    photo: &AppleManifestPhoto,
    request: &ImportRequest,
    export_index: &Option<HashMap<String, PathBuf>>,
    report: &mut ImportReport,
) -> Result<Option<AssetDraft>, CatalogError> {
    validate_uuid(&photo.uuid)?;
    let capture = photo.capture_time(&request.manifest)?;
    let source = match export_index {
        Some(index) => index.get(&photo.uuid).cloned(),
        None => photo
            .original_path()
            .filter(|path| path.is_file())
            .map(Path::to_path_buf),
    };
    let Some(source) = source else {
        if photo.cloud_only() {
            report.skipped_cloud_only += 1;
        } else {
            report.skipped_missing_file += 1;
        }
        return Ok(None);
    };

    let original_filename = photo
        .best_filename()
        .map(str::to_owned)
        .or_else(|| source.file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| format!("{}.bin", photo.uuid));

    let (rel_path, placed) = if export_index.is_some() {
        (
            source
                .strip_prefix(&request.library_root)
                .map_or_else(|_| source.clone(), Path::to_path_buf),
            false,
        )
    } else {
        let rel_path = layout_path(&photo.uuid, capture.as_ref(), &original_filename);
        ensure_normal_relative_path(&rel_path)?;
        let destination = request.library_root.join(&rel_path);
        let placed = !destination.exists();
        if placed && !request.dry_run {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| io_error("create asset directory", parent, error))?;
            }
            place_file(&source, &destination, request.link)?;
        }
        (rel_path, placed)
    };
    if placed {
        report.placed += 1;
    } else {
        report.reused += 1;
    }

    let destination = request.library_root.join(&rel_path);
    let bytes = if request.dry_run {
        None
    } else {
        Some(
            fs::metadata(&destination)
                .map_err(|error| io_error("measure asset", &destination, error))?
                .len(),
        )
    };

    let mut draft = AssetDraft {
        uuid: photo.uuid.clone(),
        rel_path,
        format: Path::new(&original_filename)
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase()),
        original_filename,
        content_hash: None,
        bytes,
        width: photo.width,
        height: photo.height,
        capture,
        gps: photo.gps(),
        place: photo.place_tags(),
        favorite: photo.favorite,
        hidden: photo.hidden,
        rating: photo.rating,
        media: photo.media_flags(),
        uti: photo.uti.clone(),
        date_added: photo.date_added.clone(),
        date_modified: photo.date_modified.clone(),
        albums: photo.album_entries(),
        keywords: photo.keywords(),
        persons: photo.people(),
        sidecar_path: None,
    };

    if request.write_metadata && !request.dry_run {
        let tag_set: TagSet = tags::build(&draft, &request.tags);
        match write_metadata(&destination, &tag_set, request.embed)? {
            MetadataWrite::Embedded => report.embedded += 1,
            MetadataWrite::EmbeddedUnchanged => report.embedded_unchanged += 1,
            MetadataWrite::SidecarWritten => {
                report.sidecars_written += 1;
                let sidecar = xmp::sidecar_for(&destination);
                let hash = crate::fsutil::hash_file(&sidecar)?;
                draft.sidecar_path = Some((sidecar.display().to_string(), hash));
            }
            MetadataWrite::SidecarUnchanged => {
                report.sidecars_unchanged += 1;
                let sidecar = xmp::sidecar_for(&destination);
                let hash = crate::fsutil::hash_file(&sidecar)?;
                draft.sidecar_path = Some((sidecar.display().to_string(), hash));
            }
        }
    }
    // Hash and measure after metadata work: embedded XMP changes the bytes the
    // catalog identifies and stores.
    if !request.dry_run {
        draft.bytes = Some(
            fs::metadata(&destination)
                .map_err(|error| io_error("measure asset", &destination, error))?
                .len(),
        );
        draft.content_hash = Some(crate::fsutil::hash_file(&destination)?);
    }
    Ok(Some(draft))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetadataWrite {
    Embedded,
    EmbeddedUnchanged,
    SidecarWritten,
    SidecarUnchanged,
}

fn write_metadata(asset: &Path, tags: &TagSet, embed: bool) -> Result<MetadataWrite, CatalogError> {
    if embed {
        match crate::embed::embed(asset, tags)? {
            crate::embed::EmbedOutcome::Embedded { .. } => return Ok(MetadataWrite::Embedded),
            crate::embed::EmbedOutcome::Unchanged => {
                return Ok(MetadataWrite::EmbeddedUnchanged);
            }
            crate::embed::EmbedOutcome::Unsupported => {}
        }
    }
    match xmp::write_sidecar(&xmp::sidecar_for(asset), tags)? {
        SidecarOutcome::Written { .. } => Ok(MetadataWrite::SidecarWritten),
        SidecarOutcome::Unchanged => Ok(MetadataWrite::SidecarUnchanged),
    }
}

impl Catalog {
    /// Stages and applies one Apple Photos manifest. A dry run never opens a
    /// transaction and never writes a file.
    pub fn import(&mut self, request: &ImportRequest) -> Result<(ImportReport, ApplyStats), CatalogError> {
        if request.dry_run {
            let staged = stage(request)?;
            return Ok((staged.report, ApplyStats::default()));
        }
        let staged = stage(request)?;
        if staged.drafts.is_empty() {
            return Ok((staged.report, ApplyStats::default()));
        }
        let root_id = self.root(&request.library_root, RootKind::AppleExport)?;
        let stats = self.apply(root_id, &staged.drafts)?;
        Ok((staged.report, stats))
    }
}

pub(crate) fn validate_uuid(uuid: &str) -> Result<(), CatalogError> {
    if uuid.is_empty()
        || uuid.starts_with('.')
        || uuid.contains("..")
        || uuid
            .chars()
            .any(|ch| ch == '/' || ch == '\\' || ch == ':' || ch.is_ascii_control())
    {
        return Err(CatalogError::Invalid(format!(
            "invalid asset uuid {uuid:?}: contains disallowed path characters"
        )));
    }
    Ok(())
}

pub(crate) fn ensure_normal_relative_path(path: &Path) -> Result<(), CatalogError> {
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(CatalogError::Invalid(format!(
            "refusing non-normal relative asset path {}",
            path.display()
        )));
    }
    Ok(())
}

pub(crate) fn layout_path(uuid: &str, capture: Option<&CaptureTime>, filename: &str) -> PathBuf {
    let name = format!("{uuid}_{}", sanitize_filename(filename));
    match capture {
        Some(capture) => PathBuf::from(format!("{:04}", capture.local.year))
            .join(capture.local_date_iso())
            .join(name),
        None => PathBuf::from("undated").join(name),
    }
}

fn sanitize_filename(filename: &str) -> String {
    let mut out = String::with_capacity(filename.len());
    for ch in filename.chars() {
        if ch == '/' || ch == '\\' || ch == ':' || ch.is_control() {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim().trim_start_matches('.').trim();
    let mut sanitized: String = trimmed.chars().take(180).collect();
    if sanitized.is_empty() {
        sanitized = "unnamed".to_owned();
    }
    sanitized
}

fn place_file(source: &Path, destination: &Path, link: LinkPolicy) -> Result<(), CatalogError> {
    match link {
        LinkPolicy::Copy => copy_file(source, destination),
        LinkPolicy::Hardlink => match fs::hard_link(source, destination) {
            Ok(()) => Ok(()),
            Err(_) => copy_file(source, destination),
        },
    }
}

fn copy_file(source: &Path, destination: &Path) -> Result<(), CatalogError> {
    static COPY_SEQ: AtomicU64 = AtomicU64::new(0);
    let directory = destination.parent().unwrap_or_else(|| Path::new("."));
    let mut temp_name = destination
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    let seq = COPY_SEQ.fetch_add(1, Ordering::Relaxed);
    temp_name.push(format!(".rrrah-tmp-{}-{seq}", std::process::id()));
    let temporary = directory.join(temp_name);
    let mut created = false;
    let result = (|| -> std::io::Result<()> {
        let mut input = fs::File::open(source)?;
        let mut output = fs::File::create_new(&temporary)?;
        created = true;
        std::io::copy(&mut input, &mut output)?;
        output.flush()?;
        drop(output);
        fs::rename(&temporary, destination)?;
        Ok(())
    })();
    if result.is_err() && created {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| io_error("copy asset", source, error))
}

fn scan_export_dir(root: &Path) -> Result<HashMap<String, PathBuf>, CatalogError> {
    let mut index = HashMap::new();
    if !root.is_dir() {
        return Err(CatalogError::Invalid(format!(
            "export directory {} does not exist",
            root.display()
        )));
    }
    let mut stack = vec![root.to_path_buf()];
    let mut scanned = 0usize;
    while let Some(directory) = stack.pop() {
        let entries =
            fs::read_dir(&directory).map_err(|error| io_error("read export directory", &directory, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_error("read export entry", &directory, error))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| io_error("inspect export entry", &path, error))?;
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            scanned += 1;
            if scanned > MAX_SCANNED_FILES {
                return Err(CatalogError::Invalid(format!(
                    "export scan of {} exceeded {MAX_SCANNED_FILES} files",
                    root.display()
                )));
            }
            if let Some(uuid) = uuid_from_name(&path) {
                index.entry(uuid).or_insert(path);
            }
        }
    }
    Ok(index)
}

/// Extracts the 36-character uuid from `<uuid>_<name>` or `<uuid>.<ext>`.
/// Sidecars (`.xmp`, `.aae`) and Apple's hidden files are ignored.
fn uuid_from_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.') {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".xmp") || lower.ends_with(".aae") || lower.ends_with(".json") {
        return None;
    }
    if name.len() < 36 {
        return None;
    }
    let candidate = name.get(0..36)?;
    let bytes = candidate.as_bytes();
    let valid = bytes.iter().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => *byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    });
    if !valid {
        return None;
    }
    match name.as_bytes().get(36) {
        None => Some(candidate.to_owned()),
        Some(b'_' | b'.') => Some(candidate.to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_manifest(directory: &Path, json: &str) -> PathBuf {
        let path = directory.join("manifest.json");
        fs::write(&path, json).unwrap();
        path
    }

    fn library(directory: &Path) -> PathBuf {
        directory.join("library")
    }

    const UUID_A: &str = "11111111-2222-3333-4444-555555555555";
    const UUID_B: &str = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE";

    #[test]
    fn stages_manifest_paths_and_writes_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("IMG_0001.HEIC");
        fs::write(&source, b"fake heic").unwrap();
        let manifest = write_manifest(
            directory.path(),
            &format!(
                r#"[{{
                    "uuid": "{UUID_A}",
                    "original_filename": "IMG_0001.HEIC",
                    "date": "2023-05-17T09:30:00-04:00",
                    "tzoffset": -14400,
                    "path": "{}",
                    "location": [41.6938, 44.8015],
                    "place": {{"name": "Tbilisi", "names": {{"city": ["Tbilisi"], "country": ["Georgia"]}}, "country_code": "GE"}},
                    "albums": ["Trip"],
                    "album_info": [{{"uuid": "AL1", "title": "Trip", "folder_names": ["Travel"]}}],
                    "keywords": ["family"],
                    "person_info": [{{"uuid": "P1", "name": "Ana"}}],
                    "favorite": true
                }}]"#,
                source.display()
            ),
        );
        let library_root = library(directory.path());
        let request = ImportRequest {
            manifest,
            library_root: library_root.clone(),
            file_source: FileSource::ManifestPaths,
            link: LinkPolicy::Copy,
            write_metadata: true,
            embed: true,
            tags: TagPolicy::default(),
            limit: None,
            dry_run: false,
        };
        let staged = stage(&request).unwrap();
        assert_eq!(staged.report.placed, 1);
        assert_eq!(staged.report.sidecars_written, 1);
        assert_eq!(staged.drafts.len(), 1);
        let draft = &staged.drafts[0];
        assert_eq!(
            draft.rel_path,
            PathBuf::from(format!("2023/2023-05-17/{UUID_A}_IMG_0001.HEIC"))
        );
        assert_eq!(draft.format.as_deref(), Some("heic"));
        assert!(draft.content_hash.is_some());
        assert!(library_root.join(&draft.rel_path).exists());
        let sidecar = library_root.join(format!("2023/2023-05-17/{UUID_A}_IMG_0001.HEIC.xmp"));
        assert!(sidecar.exists());
        assert!(draft.sidecar_path.is_some());
    }

    #[test]
    fn reimport_reuses_files_and_sidecars() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("IMG_0001.JPG");
        fs::write(&source, b"jpg").unwrap();
        let manifest = write_manifest(
            directory.path(),
            &format!(
                r#"[{{"uuid": "{UUID_A}", "original_filename": "IMG_0001.JPG", "date": "2020-01-02T03:04:05Z", "path": "{}"}}]"#,
                source.display()
            ),
        );
        let request = ImportRequest {
            manifest,
            library_root: library(directory.path()),
            file_source: FileSource::ManifestPaths,
            link: LinkPolicy::Copy,
            write_metadata: true,
            embed: true,
            tags: TagPolicy::default(),
            limit: None,
            dry_run: false,
        };
        let first = stage(&request).unwrap();
        assert_eq!(first.report.placed, 1);
        let second = stage(&request).unwrap();
        assert_eq!(second.report.placed, 0);
        assert_eq!(second.report.reused, 1);
        assert_eq!(second.report.sidecars_unchanged, 1);
        assert_eq!(second.report.sidecars_written, 0);
    }

    #[test]
    fn reimport_into_a_catalog_without_metadata_or_relations_succeeds() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("IMG_0001.JPG");
        fs::write(&source, b"jpg").unwrap();
        let manifest = write_manifest(
            directory.path(),
            &format!(
                r#"[{{"uuid": "{UUID_A}", "original_filename": "IMG_0001.JPG", "date": "2020-01-02T03:04:05Z", "path": "{}"}}]"#,
                source.display()
            ),
        );
        let request = ImportRequest {
            manifest,
            library_root: library(directory.path()),
            file_source: FileSource::ManifestPaths,
            link: LinkPolicy::Copy,
            write_metadata: false,
            embed: false,
            tags: TagPolicy::default(),
            limit: None,
            dry_run: false,
        };
        let mut catalog = crate::Catalog::open(directory.path().join("catalog.sqlite")).unwrap();
        let (_, first) = catalog.import(&request).unwrap();
        assert_eq!(first.assets, 1);
        // No albums, keywords, people or sidecar rows exist for this asset;
        // Lin errors on deletes that match nothing, so the update path must
        // skip those statements.
        let (_, second) = catalog.import(&request).unwrap();
        assert_eq!(second.assets, 1);
        assert_eq!(catalog.counts().unwrap().assets, 1);
    }

    #[test]
    fn cloud_only_assets_are_counted_not_failed() {
        let directory = tempfile::tempdir().unwrap();
        let manifest = write_manifest(
            directory.path(),
            &format!(
                r#"[{{"uuid": "{UUID_A}", "original_filename": "IMG.HEIC", "date": "2020-01-02T03:04:05Z", "path": "/nonexistent/IMG.HEIC", "ismissing": true, "incloud": true}}]"#
            ),
        );
        let request = ImportRequest {
            manifest,
            library_root: library(directory.path()),
            file_source: FileSource::ManifestPaths,
            link: LinkPolicy::Copy,
            write_metadata: false,
            embed: true,
            tags: TagPolicy::default(),
            limit: None,
            dry_run: true,
        };
        let staged = stage(&request).unwrap();
        assert_eq!(staged.report.skipped_cloud_only, 1);
        assert_eq!(staged.report.skipped_missing_file, 0);
        assert!(staged.drafts.is_empty());
    }

    #[test]
    fn export_dir_indexes_uuid_prefixed_files() {
        let directory = tempfile::tempdir().unwrap();
        let root = library(directory.path());
        fs::create_dir_all(root.join("2023/05")).unwrap();
        fs::write(root.join(format!("2023/05/{UUID_A}_IMG_0001.HEIC")), b"x").unwrap();
        fs::write(root.join(format!("2023/05/{UUID_B}_IMG_0002.HEIC")), b"x").unwrap();
        fs::write(root.join(format!("2023/05/{UUID_A}_IMG_0001.HEIC.xmp")), b"x").unwrap();
        fs::write(root.join("2023/05/notes.txt"), b"x").unwrap();
        let index = scan_export_dir(&root).unwrap();
        assert_eq!(index.len(), 2);
        assert!(index.contains_key(UUID_A));
        assert!(index.contains_key(UUID_B));
    }

    #[test]
    fn duplicate_uuid_and_missing_uuid_are_reported() {
        let directory = tempfile::tempdir().unwrap();
        let manifest = write_manifest(
            directory.path(),
            &format!(
                r#"[{{"uuid": "{UUID_A}", "date": "2020-01-02T03:04:05Z"}},
                    {{"uuid": "{UUID_A}", "date": "2020-01-02T03:04:05Z"}},
                    {{"uuid": "", "date": "2020-01-02T03:04:05Z"}}]"#
            ),
        );
        let request = ImportRequest {
            manifest,
            library_root: library(directory.path()),
            file_source: FileSource::ManifestPaths,
            link: LinkPolicy::Copy,
            write_metadata: false,
            embed: true,
            tags: TagPolicy::default(),
            limit: None,
            dry_run: true,
        };
        let staged = stage(&request).unwrap();
        assert_eq!(staged.report.failure_count, 2);
    }

    #[test]
    fn sanitizes_path_separators() {
        assert_eq!(sanitize_filename("a/b:c\\d"), "a_b_c_d");
        assert_eq!(sanitize_filename("  .hidden  "), "hidden");
        assert_eq!(sanitize_filename(""), "unnamed");
    }

    fn real_jpeg() -> Vec<u8> {
        use image::{ExtendedColorType, ImageEncoder};
        let image: image::ImageBuffer<image::Rgb<u8>, Vec<u8>> =
            image::ImageBuffer::from_fn(24, 16, |x, y| image::Rgb([(x * 9) as u8, (y * 13) as u8, 70]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, 80)
            .write_image(image.as_raw(), 24, 16, ExtendedColorType::Rgb8)
            .unwrap();
        cursor.into_inner()
    }

    fn jpeg_import(directory: &Path, embed: bool) -> ImportRequest {
        let source = directory.join("IMG_0100.JPG");
        fs::write(&source, real_jpeg()).unwrap();
        let manifest = write_manifest(
            directory,
            &format!(
                r#"[{{"uuid": "{UUID_A}", "original_filename": "IMG_0100.JPG",
                     "date": "2021-07-01T12:00:00+04:00", "tzoffset": 14400,
                     "path": "{}", "albums": ["Summer"]}}]"#,
                source.display()
            ),
        );
        ImportRequest {
            manifest,
            library_root: library(directory),
            file_source: FileSource::ManifestPaths,
            link: LinkPolicy::Copy,
            write_metadata: true,
            embed,
            tags: TagPolicy::default(),
            limit: None,
            dry_run: false,
        }
    }

    #[test]
    fn embeds_metadata_into_jpeg_instead_of_a_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        let request = jpeg_import(directory.path(), true);
        let staged = stage(&request).unwrap();
        assert_eq!(staged.report.embedded, 1);
        assert_eq!(staged.report.sidecars_written, 0);
        let draft = &staged.drafts[0];
        let asset = request.library_root.join(&draft.rel_path);
        let bytes = fs::read(&asset).unwrap();
        assert!(
            bytes
                .windows(b"http://ns.adobe.com/xap/1.0/".len())
                .any(|window| window == b"http://ns.adobe.com/xap/1.0/"),
            "JPEG must carry embedded XMP"
        );
        assert!(!asset.with_extension("JPG.xmp").exists());
        assert!(draft.content_hash.is_some());
        let again = stage(&request).unwrap();
        assert_eq!(again.report.embedded_unchanged, 1);
        assert_eq!(again.report.embedded, 0);
    }

    #[test]
    fn no_embed_falls_back_to_a_sidecar() {
        let directory = tempfile::tempdir().unwrap();
        let request = jpeg_import(directory.path(), false);
        let staged = stage(&request).unwrap();
        assert_eq!(staged.report.embedded, 0);
        assert_eq!(staged.report.sidecars_written, 1);
        let draft = &staged.drafts[0];
        let asset = request.library_root.join(&draft.rel_path);
        assert!(draft.sidecar_path.is_some());
        let sidecar = asset.with_file_name(format!("{}.xmp", asset.file_name().unwrap().to_string_lossy()));
        assert!(sidecar.exists());
    }

    #[test]
    fn rejects_path_traversal_in_manifest_uuid() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("IMG_0101.JPG");
        fs::write(&source, real_jpeg()).unwrap();
        let manifest = write_manifest(
            directory.path(),
            &format!(
                r#"[{{"uuid": "../../escape", "original_filename": "IMG_0101.JPG",
                     "date": "2021-07-01T12:00:00Z", "path": "{}"}}]"#,
                source.display()
            ),
        );
        let request = ImportRequest {
            manifest,
            library_root: library(directory.path()),
            file_source: FileSource::ManifestPaths,
            link: LinkPolicy::Copy,
            write_metadata: false,
            embed: false,
            tags: TagPolicy::default(),
            limit: None,
            dry_run: false,
        };
        let staged = stage(&request).unwrap();
        assert!(staged.drafts.is_empty());
        assert_eq!(staged.report.failure_count, 1);
        assert!(
            staged
                .report
                .failures
                .iter()
                .any(|m| m.contains("invalid asset uuid"))
        );
    }
}
