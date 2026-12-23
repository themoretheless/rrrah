//! Headless photo-manager commands: Apple Photos import and catalog reporting.
//!
//! These paths never open a window and never touch GPU state. They exist so a
//! library can be imported and inspected from a terminal (and from scripted
//! qualification runs) before the browser UI is involved.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use rrrah_catalog::{
    AssetFilter, Catalog, FileSource, ImportRequest, LinkPolicy, SortOrder, TagPolicy,
    snapshot::{self, LinkStrategy, SnapshotRequest},
};

#[derive(Debug, Clone)]
pub struct ImportCommand {
    pub catalog: PathBuf,
    pub manifest: PathBuf,
    pub library: PathBuf,
    pub exported: bool,
    pub write_metadata: bool,
    pub embed: bool,
    pub dry_run: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct StatsCommand {
    pub catalog: PathBuf,
    pub sample: u32,
}

#[derive(Debug, Clone)]
pub struct BackupCommand {
    pub catalog: PathBuf,
    pub destination: PathBuf,
    pub keep: usize,
    pub dry_run: bool,
    /// Copy unchanged files instead of hard-linking them to the previous
    /// snapshot; slower, but every snapshot is independent.
    pub copy: bool,
}

/// `~/Library/Application Support/org.rrrah.rrrah/catalog.sqlite` (or the
/// platform equivalent). Kept out of the cache directory on purpose: losing a
/// cache is harmless, losing the catalog is not.
#[must_use]
pub fn default_catalog_path() -> Option<PathBuf> {
    ProjectDirs::from("org", "rrrah", "rrrah").map(|dirs| dirs.data_dir().join("catalog.sqlite"))
}

pub fn resolve_catalog_path(explicit: Option<PathBuf>) -> Result<PathBuf> {
    match explicit.or_else(default_catalog_path) {
        Some(path) => Ok(path),
        None => bail!("no catalog path: pass --catalog <PATH>"),
    }
}

pub fn run_import(command: &ImportCommand) -> Result<()> {
    let payload = import_payload(command)?;
    println!("{}", serde_json::to_string_pretty(&payload)?);
    Ok(())
}

pub fn run_stats(command: &StatsCommand) -> Result<()> {
    let payload = stats_payload(command)?;
    println!("{}", serde_json::to_string_pretty(&payload)?);
    Ok(())
}

pub fn run_backup(command: &BackupCommand) -> Result<()> {
    let payload = backup_payload(command)?;
    println!("{}", serde_json::to_string_pretty(&payload)?);
    Ok(())
}

/// Verifies the newest snapshot and fails the process when it is damaged, so a
/// scripted backup check can rely on the exit code.
pub fn run_verify(destination: &Path) -> Result<()> {
    let report = snapshot::verify(destination)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "verification": report,
        }))?
    );
    if !report.ok {
        bail!(
            "snapshot verification failed: {} missing, {} mismatched",
            report.missing.len(),
            report.mismatched.len()
        );
    }
    Ok(())
}

/// Verifies the newest snapshot and restores its files plus a writable `lin`
/// catalog directory into `into`.
pub fn run_restore(backup: &Path, into: &Path) -> Result<()> {
    let report = snapshot::restore(backup, into)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "restore": report,
        }))?
    );
    Ok(())
}

fn backup_payload(command: &BackupCommand) -> Result<serde_json::Value> {
    if !command.catalog.exists() {
        bail!("catalog does not exist: {}", command.catalog.display());
    }
    if command.keep == 0 {
        bail!("--backup-keep must be at least 1");
    }
    let catalog = Catalog::open(&command.catalog)
        .with_context(|| format!("open catalog {}", command.catalog.display()))?;
    let report = snapshot::create(
        &catalog,
        &SnapshotRequest {
            destination: command.destination.clone(),
            keep: command.keep,
            dry_run: command.dry_run,
            strategy: if command.copy {
                LinkStrategy::Copy
            } else {
                LinkStrategy::Hardlink
            },
        },
    )?;
    Ok(serde_json::json!({
        "catalog": command.catalog.display().to_string(),
        "destination": command.destination.display().to_string(),
        "backup": report,
    }))
}

fn import_payload(command: &ImportCommand) -> Result<serde_json::Value> {
    if !command.manifest.is_file() {
        bail!("manifest is not a regular file: {}", command.manifest.display());
    }
    let mut catalog = Catalog::open(&command.catalog)
        .with_context(|| format!("open catalog {}", command.catalog.display()))?;
    let request = ImportRequest {
        manifest: command.manifest.clone(),
        library_root: command.library.clone(),
        file_source: if command.exported {
            FileSource::ExportDir
        } else {
            FileSource::ManifestPaths
        },
        link: LinkPolicy::Copy,
        write_metadata: command.write_metadata,
        embed: command.embed,
        tags: TagPolicy::default(),
        limit: command.limit,
        dry_run: command.dry_run,
    };
    let (report, applied) = catalog.import(&request)?;
    let counts = catalog.counts()?;
    Ok(serde_json::json!({
        "catalog": command.catalog.display().to_string(),
        "import": report,
        "applied_assets": applied.assets,
        "totals": {
            "assets": counts.assets,
            "albums": counts.albums,
            "keywords": counts.keywords,
            "persons": counts.persons,
            "roots": counts.roots,
        },
    }))
}

fn stats_payload(command: &StatsCommand) -> Result<serde_json::Value> {
    if !command.catalog.exists() {
        bail!("catalog does not exist: {}", command.catalog.display());
    }
    let catalog = Catalog::open(&command.catalog)
        .with_context(|| format!("open catalog {}", command.catalog.display()))?;
    let counts = catalog.counts()?;
    let facets = catalog.facets()?;
    let sample = if command.sample == 0 {
        Vec::new()
    } else {
        catalog.query(&AssetFilter {
            limit: Some(command.sample),
            sort: SortOrder::CapturedNewestFirst,
            ..AssetFilter::default()
        })?
    };
    Ok(serde_json::json!({
        "catalog": command.catalog.display().to_string(),
        "schema_version": catalog.schema_version(),
        "totals": {
            "assets": counts.assets,
            "albums": counts.albums,
            "keywords": counts.keywords,
            "persons": counts.persons,
        },
        "facets": {
            "years": facet_json(&facets.years),
            "albums": facet_json(&facets.albums),
            "persons": facet_json(&facets.persons),
            "countries": facet_json(&facets.countries),
            "cities": facet_json(&facets.cities),
            "keywords": facet_json(&facets.keywords),
        },
        "sample": sample.iter().map(|asset| serde_json::json!({
            "uuid": asset.uuid,
            "path": asset.rel_path,
            "captured": asset.captured_local,
            "year": asset.year,
            "city": asset.city,
            "country": asset.country,
            "rating": asset.rating,
            "favorite": asset.favorite,
        })).collect::<Vec<_>>(),
    }))
}

fn facet_json(values: &[rrrah_catalog::FacetValue]) -> Vec<serde_json::Value> {
    values
        .iter()
        .map(|value| serde_json::json!({"label": value.label, "count": value.count}))
        .collect()
}

/// Path of the catalog browser binary that ships next to this executable.
#[must_use]
pub fn manager_binary_path(current_exe: &Path) -> PathBuf {
    current_exe.with_file_name(if cfg!(windows) {
        "rrrah-manager.exe"
    } else {
        "rrrah-manager"
    })
}

/// Starts the catalog browser window. The manager is a separate binary in the
/// same workspace so the viewer's event loop and GPU state stay untouched.
pub fn launch_manager(catalog: Option<PathBuf>) -> Result<()> {
    let executable = std::env::current_exe().context("locate the running rrrah binary")?;
    let manager = manager_binary_path(&executable);
    if !manager.is_file() {
        bail!(
            "{} is missing; build it with `cargo build -p rrrah-manager`",
            manager.display()
        );
    }
    let mut command = std::process::Command::new(&manager);
    if let Some(catalog) = catalog {
        command.arg("--catalog").arg(catalog);
    }
    let status = command
        .status()
        .with_context(|| format!("launch {}", manager.display()))?;
    if !status.success() {
        bail!("{} exited with {status}", manager.display());
    }
    Ok(())
}

pub fn ensure_library(path: &Path) -> Result<()> {
    if path.exists() && !path.is_dir() {
        bail!("library root is not a directory: {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const UUID: &str = "11111111-2222-3333-4444-555555555555";

    #[test]
    fn imports_and_reports_totals() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("IMG_0001.JPG");
        fs::write(&source, b"jpeg").unwrap();
        let manifest = directory.path().join("manifest.json");
        fs::write(
            &manifest,
            format!(
                r#"[{{"uuid": "{UUID}", "original_filename": "IMG_0001.JPG",
                     "date": "2019-08-01T12:00:00+02:00", "path": "{}",
                     "albums": ["Summer"],
                     "place": {{"name": "Batumi", "names": {{"city": ["Batumi"], "country": ["Georgia"]}}}}}}]"#,
                source.display()
            ),
        )
        .unwrap();
        let command = ImportCommand {
            catalog: directory.path().join("catalog.sqlite"),
            manifest,
            library: directory.path().join("library"),
            exported: false,
            write_metadata: true,
            embed: true,
            dry_run: false,
            limit: None,
        };
        let payload = import_payload(&command).unwrap();
        assert_eq!(payload["applied_assets"], 1);
        assert_eq!(payload["totals"]["assets"], 1);
        assert_eq!(payload["totals"]["albums"], 1);
        assert_eq!(payload["import"]["sidecars_written"], 1);

        let stats = stats_payload(&StatsCommand {
            catalog: command.catalog.clone(),
            sample: 5,
        })
        .unwrap();
        assert_eq!(stats["totals"]["assets"], 1);
        assert_eq!(stats["facets"]["years"][0]["label"], "2019");
        assert_eq!(stats["sample"][0]["city"], "Batumi");
    }

    #[test]
    fn dry_run_writes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("IMG.JPG");
        fs::write(&source, b"jpeg").unwrap();
        let manifest = directory.path().join("manifest.json");
        fs::write(
            &manifest,
            format!(
                r#"[{{"uuid": "{UUID}", "original_filename": "IMG.JPG", "date": "2020-01-01T00:00:00Z", "path": "{}"}}]"#,
                source.display()
            ),
        )
        .unwrap();
        let library = directory.path().join("library");
        let payload = import_payload(&ImportCommand {
            catalog: directory.path().join("catalog.sqlite"),
            manifest,
            library: library.clone(),
            exported: false,
            write_metadata: true,
            embed: true,
            dry_run: true,
            limit: None,
        })
        .unwrap();
        assert_eq!(payload["import"]["dry_run"], true);
        assert!(!library.exists());
        assert_eq!(payload["totals"]["assets"], 0);
    }

    #[test]
    fn manager_binary_sits_next_to_the_viewer() {
        let path = manager_binary_path(Path::new("/opt/rrrah/bin/rrrah"));
        assert_eq!(
            path,
            PathBuf::from(if cfg!(windows) {
                "/opt/rrrah/bin/rrrah-manager.exe"
            } else {
                "/opt/rrrah/bin/rrrah-manager"
            })
        );
    }

    #[test]
    fn backup_creates_incremental_snapshots_and_verify_fails_on_damage() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library");
        fs::create_dir_all(&library).unwrap();
        fs::write(library.join("photo.jpg"), b"photo-bytes").unwrap();
        let catalog_path = directory.path().join("catalog.sqlite");
        let catalog = Catalog::open(&catalog_path).unwrap();
        catalog
            .root(&library, rrrah_catalog::RootKind::AppleExport)
            .unwrap();
        drop(catalog);
        let destination = directory.path().join("backup");

        let command = BackupCommand {
            catalog: catalog_path.clone(),
            destination: destination.clone(),
            keep: 5,
            dry_run: false,
            copy: false,
        };
        let first = backup_payload(&command).unwrap();
        assert_eq!(first["backup"]["files_copied"], 1);
        assert_eq!(first["backup"]["files_reused"], 0);
        run_verify(&destination).unwrap();

        let second = backup_payload(&command).unwrap();
        assert_eq!(second["backup"]["files_copied"], 0);
        assert_eq!(second["backup"]["files_reused"], 1);
        assert_eq!(second["backup"]["bytes_copied"], 0);

        let snapshot = PathBuf::from(second["backup"]["snapshot"].as_str().unwrap());
        fs::write(snapshot.join("root-1/photo.jpg"), b"tampered").unwrap();
        let error = run_verify(&destination).unwrap_err().to_string();
        assert!(error.contains("verification failed"), "{error}");
    }

    #[test]
    fn backup_rejects_missing_catalog_and_zero_retention() {
        let directory = tempfile::tempdir().unwrap();
        let error = backup_payload(&BackupCommand {
            catalog: directory.path().join("missing.sqlite"),
            destination: directory.path().join("backup"),
            keep: 5,
            dry_run: true,
            copy: false,
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("catalog does not exist"), "{error}");

        let catalog_path = directory.path().join("catalog.sqlite");
        Catalog::open(&catalog_path).unwrap();
        let error = backup_payload(&BackupCommand {
            catalog: catalog_path,
            destination: directory.path().join("backup"),
            keep: 0,
            dry_run: true,
            copy: false,
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("at least 1"), "{error}");
    }

    #[test]
    fn launch_reports_a_missing_manager_binary() {
        let error = launch_manager(Some(PathBuf::from("/nonexistent/catalog.sqlite")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("cargo build -p rrrah-manager"), "{error}");
    }

    #[test]
    fn missing_manifest_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let error = import_payload(&ImportCommand {
            catalog: directory.path().join("catalog.sqlite"),
            manifest: directory.path().join("missing.json"),
            library: directory.path().join("library"),
            exported: false,
            write_metadata: false,
            embed: true,
            dry_run: true,
            limit: None,
        })
        .unwrap_err();
        assert!(error.to_string().contains("manifest"));
    }
}
