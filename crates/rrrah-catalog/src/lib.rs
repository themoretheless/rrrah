//! Library catalog for the rrrah photo manager.
//!
//! The catalog is the manager's index: it stores what a browser needs without
//! re-reading every file — capture time, place, albums, keywords, people and
//! the identity of each asset. Metadata written next to the files (XMP
//! sidecars) is a *projection* of the catalog plus what Apple already had; it
//! is never the only copy of a tag.
//!
//! Apple Photos import consumes the JSON emitted by
//! `osxphotos query --json`; the mapping between those keys and the catalog
//! columns is documented in `docs/PHOTO_MANAGER.md`.
//!
//! Nothing in this crate touches the network, a GPU or a window. Staging reads
//! and writes the filesystem; applying a staged import writes SQL rows in one
//! transaction.

pub mod apple;
pub mod catalog;
pub mod date;
pub mod embed;
pub mod error;
pub mod folder;
mod fsutil;
pub mod ingest;
pub mod project;
pub mod query;
pub mod schema;
pub mod snapshot;
pub mod tags;
pub mod visual;
pub mod xmp;

pub use catalog::{AssetTagEdit, Catalog, Counts, OrphanPruneStats, RootInfo, RootKind, TagEditOutcome};
pub use error::CatalogError;
pub use ingest::{FileSource, ImportReport, ImportRequest, LinkPolicy};
pub use query::{AssetFilter, AssetRecord, DuplicateGroup, FacetValue, Facets, MediaFilter, SortOrder};
pub use tags::{AssetTags, ClearScope, TagPolicy, TagSet};
pub use visual::{
    DEFAULT_SIMILAR_RADIUS, GRADIENT_FEATURE_RECIPE_VERSION, LOCAL_FEATURE_RECIPE_VERSION, MatchEvidence,
    PHASH_FEATURE_RECIPE_VERSION, RANK_FEATURE_RECIPE_VERSION, SimilarGroup, SimilarSearchOptions,
    StoredGradientFeatures, StoredLocalFeatures, StoredPhashFeatures, StoredRankFeatures, StoredVisualHash,
    compute_phash_and_color_sig,
};
pub use xmp::{SidecarOutcome, write_sidecar};

#[cfg(test)]
mod duplicate_tests;
