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
};

use crate::error::{CatalogError, io_error};

/// Atomically replaces `path` with `bytes`. `tag` only names the temporary
/// file so concurrent writers to different files never collide.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], tag: &str) -> Result<(), CatalogError> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let mut temporary_name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    temporary_name.push(format!(".rrrah-{tag}-{}-{stamp}", std::process::id()));
    let temporary = directory.join(temporary_name);
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create_new(&temporary)?;
        file.write_all(bytes)?;
        drop(file);
        if let Ok(metadata) = fs::metadata(path) {
            fs::set_permissions(&temporary, metadata.permissions())?;
        }
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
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
