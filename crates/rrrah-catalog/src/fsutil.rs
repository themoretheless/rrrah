//! Shared filesystem primitives for catalog metadata writes.
//!
//! One place owns the atomic-write policy and the content hash so the
//! importer, the XMP writer, the embedded-metadata writer, the tag projection
//! and the snapshot engine cannot drift apart.
//!
//! Metadata writes publish through a temporary file plus `rename(2)` (readers
//! always see the old or the new file) but do **not** force an `fsync`:
//! on macOS `File::sync_all` issues `F_FULLFSYNC`, which costs about 5–10 ms
//! per file — seconds for a large import. Callers that need a durability
//! point (the snapshot manifest) sync the commit record themselves.

use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::error::{CatalogError, io_error};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically replaces `path` with `bytes`. `tag` only names the temporary
/// file so concurrent writers to different files never collide.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], tag: &str) -> Result<(), CatalogError> {
    write_atomic_inner(path, bytes, tag, false)
}

/// Atomically and durably replaces `path` with `bytes`, calling `sync_all` on
/// both the temporary file and (on Unix) its parent directory.
pub(crate) fn write_atomic_durable(path: &Path, bytes: &[u8], tag: &str) -> Result<(), CatalogError> {
    write_atomic_inner(path, bytes, tag, true)
}

fn write_atomic_inner(path: &Path, bytes: &[u8], tag: &str, durable: bool) -> Result<(), CatalogError> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut temporary_name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    temporary_name.push(format!(".rrrah-{tag}-{}-{stamp}-{seq}", std::process::id()));
    let temporary = directory.join(temporary_name);
    let mut created = false;
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create_new(&temporary)?;
        created = true;
        file.write_all(bytes)?;
        if durable {
            file.sync_all()?;
        }
        drop(file);
        if let Ok(metadata) = fs::metadata(path) {
            fs::set_permissions(&temporary, metadata.permissions())?;
        }
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        if durable && let Ok(dir_handle) = fs::File::open(directory) {
            let _ = dir_handle.sync_all();
        }
        Ok(())
    })();
    if result.is_err() && created {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| io_error("write metadata file", path, error))
}

/// BLAKE3 of a file, streamed through one 1 MiB buffer.
pub(crate) fn hash_file(path: &Path) -> Result<String, CatalogError> {
    let mut file = fs::File::open(path).map_err(|error| io_error("open for hashing", path, error))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| io_error("read for hashing", path, error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}
