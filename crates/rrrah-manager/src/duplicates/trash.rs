//! Trash sinks used by duplicate review to move removed files safely.

use std::{
    fs,
    path::{Path, PathBuf},
};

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
