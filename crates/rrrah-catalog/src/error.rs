//! Typed catalog errors; no path is ever dropped from an I/O failure.

use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("catalog database: {0}")]
    Lin(#[from] lin::Error),
    #[error("{operation} {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("manifest {path} is not valid JSON: {source}")]
    ManifestJson {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("manifest {path}: {message}")]
    Manifest { path: PathBuf, message: String },
    #[error("xmp sidecar {path}: {message}")]
    Xmp { path: PathBuf, message: String },
    #[error("catalog schema {found} is newer than supported schema {supported}")]
    SchemaTooNew { found: u32, supported: u32 },
    #[error("{0}")]
    Invalid(String),
}

pub fn io_error(operation: &'static str, path: &Path, source: std::io::Error) -> CatalogError {
    CatalogError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

pub fn manifest_error(path: &Path, message: impl Into<String>) -> CatalogError {
    CatalogError::Manifest {
        path: path.to_owned(),
        message: message.into(),
    }
}
