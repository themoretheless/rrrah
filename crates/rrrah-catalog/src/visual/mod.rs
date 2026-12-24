//! Persistent perceptual fingerprints and multi-lane visually-similar grouping via `rrrah-dedup`.
#![allow(
    clippy::missing_errors_doc,
    clippy::struct_excessive_bools,
    clippy::too_many_lines
)]

mod codec;
mod geometry;
mod lanes;
mod storage;
#[cfg(test)]
mod tests;

use rrrah_dedup::{geometry::GeometryPolicy, gradient::GradientFeature, local::Feature, pixels::Fingerprint};

use codec::{FastBuildHasher, FastHashMap, FastHashSet};
pub use codec::{
    compute_phash_and_color_sig, decode_gradient_features, decode_local_features, decode_rank_features,
    decode_variants, encode_gradient_features, encode_local_features, encode_variants,
};
use lanes::{
    EdgeMap, cluster_and_rank_groups, retrieve_brief_candidates, run_brief_geometry_lane, run_burst_lane,
    run_color_scene_lane, run_exact_and_container_lanes, run_filename_lane, run_gradient_lane,
    run_joint_geometry_lane, run_phash_lane, run_visual_dhash_lane,
};

use crate::{AssetFilter, AssetRecord, Catalog, CatalogError};

/// Default Hamming distance threshold across the 256-bit perceptual recipe (~92.2% match).
pub const DEFAULT_SIMILAR_RADIUS: u32 = 20;
pub const LOCAL_FEATURE_RECIPE_VERSION: u32 = 2;
pub const GRADIENT_FEATURE_RECIPE_VERSION: u32 = 2;
pub const PHASH_FEATURE_RECIPE_VERSION: u32 = 1;
pub const RANK_FEATURE_RECIPE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchEvidence {
    ExactPixels,
    ContainerSequence {
        animated: bool,
    },
    Visual {
        similarity_pct: u8,
        transformed: bool,
    },
    FrequencyHash {
        similarity_pct: u8,
        transformed: bool,
    },
    LocalGeometry {
        inliers: usize,
        reflected: bool,
        projective: bool,
    },
    OrdinalGeometry {
        inliers: usize,
        reflected: bool,
        projective: bool,
    },
    GradientGeometry {
        inliers: usize,
        reflected: bool,
        projective: bool,
    },
    JointGeometry {
        inliers: usize,
        piecewise: bool,
    },
    ColorScene {
        similarity_pct: u8,
    },
    BurstSeries {
        delta_secs: u64,
    },
    FilenamePair {
        raw_jpeg: bool,
    },
}

impl MatchEvidence {
    pub(super) const fn rank(self) -> u8 {
        match self {
            Self::ExactPixels => 11,
            Self::ContainerSequence { .. } => 10,
            Self::Visual { .. } => 9,
            Self::FrequencyHash { .. } => 8,
            Self::LocalGeometry { .. } => 7,
            Self::OrdinalGeometry { .. } => 6,
            Self::GradientGeometry { .. } => 5,
            Self::JointGeometry { .. } => 4,
            Self::ColorScene { .. } => 3,
            Self::BurstSeries { .. } => 2,
            Self::FilenamePair { .. } => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimilarSearchOptions {
    pub radius: u32,
    pub phash_radius: u32,
    pub allow_transforms: bool,
    pub include_local: bool,
    pub local_max_distance: u32,
    pub min_inliers: usize,
    pub include_color_scene: bool,
    pub include_bursts: bool,
    pub burst_window_secs: u64,
    pub include_filename_pairs: bool,
}

impl SimilarSearchOptions {
    #[must_use]
    pub const fn strict() -> Self {
        Self {
            radius: 10,
            phash_radius: 4,
            allow_transforms: true,
            include_local: true,
            local_max_distance: 28,
            min_inliers: 9,
            include_color_scene: false,
            include_bursts: false,
            burst_window_secs: 3,
            include_filename_pairs: true,
        }
    }

    #[must_use]
    pub const fn balanced() -> Self {
        Self {
            radius: DEFAULT_SIMILAR_RADIUS,
            phash_radius: 6,
            allow_transforms: true,
            include_local: true,
            local_max_distance: 36,
            min_inliers: 8,
            include_color_scene: false,
            include_bursts: false,
            burst_window_secs: 5,
            include_filename_pairs: true,
        }
    }

    #[must_use]
    pub const fn loose() -> Self {
        Self {
            radius: 30,
            phash_radius: 9,
            allow_transforms: true,
            include_local: true,
            local_max_distance: 46,
            min_inliers: 6,
            include_color_scene: true,
            include_bursts: true,
            burst_window_secs: 12,
            include_filename_pairs: true,
        }
    }

    #[must_use]
    pub const fn ultra() -> Self {
        Self {
            radius: 42,
            phash_radius: 12,
            allow_transforms: true,
            include_local: true,
            local_max_distance: 54,
            min_inliers: 5,
            include_color_scene: true,
            include_bursts: true,
            burst_window_secs: 30,
            include_filename_pairs: true,
        }
    }
}

impl Default for SimilarSearchOptions {
    fn default() -> Self {
        Self::balanced()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPhashFeatures {
    pub asset_id: i64,
    pub recipe: u32,
    pub variants: [u64; 8],
    pub color_sig: [u8; 24],
}

#[derive(Debug, Clone)]
pub struct StoredLocalFeatures {
    pub asset_id: i64,
    pub recipe: u32,
    pub width: u32,
    pub height: u32,
    pub pixel_digest: String,
    pub features: Vec<Feature>,
}

#[derive(Debug, Clone)]
pub struct StoredRankFeatures {
    pub asset_id: i64,
    pub recipe: u32,
    pub width: u32,
    pub height: u32,
    pub container_digest: String,
    pub features: Vec<Feature>,
}

#[derive(Debug, Clone)]
pub struct StoredGradientFeatures {
    pub asset_id: i64,
    pub recipe: u32,
    pub width: u32,
    pub height: u32,
    pub features: Vec<GradientFeature>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredVisualHash {
    pub asset_id: i64,
    pub recipe: u32,
    pub variants: [[u64; 4]; 8],
    pub mean_linear_rgb: [f64; 3],
    pub luminance_stddev: f64,
    pub width: u32,
    pub height: u32,
}

impl StoredVisualHash {
    #[must_use]
    pub fn to_fingerprint(&self) -> Fingerprint {
        Fingerprint {
            variants: self.variants,
            mean_linear_rgb: self.mean_linear_rgb,
            luminance_stddev: self.luminance_stddev,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SimilarGroup {
    pub key: String,
    pub max_distance: u32,
    pub similarity_pct: u8,
    pub transformed: bool,
    pub evidence: MatchEvidence,
    pub assets: Vec<AssetRecord>,
}

impl Catalog {
    /// Fast perceptual grouping (Lanes 2, 3, 4, 7, 8, 9).
    pub fn visual_duplicate_groups(
        &self,
        radius: u32,
        allow_transforms: bool,
    ) -> Result<Vec<SimilarGroup>, CatalogError> {
        self.similar_groups_with_options(SimilarSearchOptions {
            radius,
            allow_transforms,
            include_local: false,
            ..SimilarSearchOptions::balanced()
        })
    }

    /// Multi-lane similar grouping.
    ///
    /// Pure byte-identical groups already shown in Exact Duplicates are excluded.
    pub fn similar_groups_with_options(
        &self,
        opts: SimilarSearchOptions,
    ) -> Result<Vec<SimilarGroup>, CatalogError> {
        self.similar_groups_with_options_cancel(opts, || false)
    }

    pub fn similar_groups_with_options_cancel(
        &self,
        opts: SimilarSearchOptions,
        cancel: impl Fn() -> bool + Sync,
    ) -> Result<Vec<SimilarGroup>, CatalogError> {
        if cancel() {
            return Ok(Vec::new());
        }
        let hashes = self.load_visual_hashes()?;
        if cancel() {
            return Ok(Vec::new());
        }
        let phash_rows = self.load_phash_features()?;
        if cancel() {
            return Ok(Vec::new());
        }
        let (locals, rank_rows, gradients, owned_pixel_digests, owned_container_digests) =
            if opts.include_local {
                let locals = self.load_local_features()?;
                if cancel() {
                    return Ok(Vec::new());
                }
                let rank_rows = self.load_rank_features()?;
                if cancel() {
                    return Ok(Vec::new());
                }
                let gradients = self.load_gradient_features()?;
                if cancel() {
                    return Ok(Vec::new());
                }
                (locals, rank_rows, gradients, Vec::new(), Vec::new())
            } else {
                let pixel_digests = self.load_pixel_digests()?;
                if cancel() {
                    return Ok(Vec::new());
                }
                let container_digests = self.load_container_digests()?;
                if cancel() {
                    return Ok(Vec::new());
                }
                (
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    pixel_digests,
                    container_digests,
                )
            };
        let all_assets = self.query(&AssetFilter {
            include_hidden: true,
            limit: None,
            ..AssetFilter::default()
        })?;
        if cancel() {
            return Ok(Vec::new());
        }
        let by_id: FastHashMap<i64, &AssetRecord> =
            all_assets.iter().map(|asset| (asset.id, asset)).collect();
        let non_video_count = all_assets.iter().filter(|a| !a.is_video && !a.hidden).count();
        let has_pixel_digests =
            !owned_pixel_digests.is_empty() || locals.iter().any(|l| !l.pixel_digest.is_empty());
        let has_container_digests =
            !owned_container_digests.is_empty() || rank_rows.iter().any(|r| !r.container_digest.is_empty());
        if hashes.len() < 2
            && !has_pixel_digests
            && !has_container_digests
            && phash_rows.len() < 2
            && locals.len() < 2
            && rank_rows.len() < 2
            && gradients.len() < 2
            && ((!opts.include_bursts && !opts.include_filename_pairs) || non_video_count < 2)
        {
            return Ok(Vec::new());
        }

        let mut all_ids_set: FastHashSet<u64> = FastHashSet::with_capacity_and_hasher(0, FastBuildHasher);
        for h in &hashes {
            if let Ok(id) = u64::try_from(h.asset_id) {
                all_ids_set.insert(id);
            }
        }
        for (asset_id, _, _, _) in &owned_pixel_digests {
            if let Ok(id) = u64::try_from(*asset_id) {
                all_ids_set.insert(id);
            }
        }
        for (asset_id, _) in &owned_container_digests {
            if let Ok(id) = u64::try_from(*asset_id) {
                all_ids_set.insert(id);
            }
        }
        for p in &phash_rows {
            if let Ok(id) = u64::try_from(p.asset_id) {
                all_ids_set.insert(id);
            }
        }
        for l in &locals {
            if let Ok(id) = u64::try_from(l.asset_id) {
                all_ids_set.insert(id);
            }
        }
        for r in &rank_rows {
            if let Ok(id) = u64::try_from(r.asset_id) {
                all_ids_set.insert(id);
            }
        }
        for g in &gradients {
            if let Ok(id) = u64::try_from(g.asset_id) {
                all_ids_set.insert(id);
            }
        }
        let hash_by_id: FastHashMap<u64, &StoredVisualHash> = hashes
            .iter()
            .filter_map(|h| u64::try_from(h.asset_id).ok().map(|id| (id, h)))
            .collect();
        let phash_by_id: FastHashMap<u64, &StoredPhashFeatures> = phash_rows
            .iter()
            .filter_map(|p| u64::try_from(p.asset_id).ok().map(|id| (id, p)))
            .collect();

        let mut edge_map: EdgeMap = FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);
        run_exact_and_container_lanes(
            &mut edge_map,
            opts.include_local,
            &locals,
            &rank_rows,
            &owned_pixel_digests,
            &owned_container_digests,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        let entries: Vec<(u64, Fingerprint)> = hashes
            .iter()
            .filter_map(|h| u64::try_from(h.asset_id).ok().map(|id| (id, h.to_fingerprint())))
            .collect();
        let need_grad_visual = opts.include_local
            && gradients
                .iter()
                .filter(|g| g.features.len() >= opts.min_inliers)
                .count()
                >= 2;
        let need_color_visual = opts.include_color_scene;
        let retain_visual_hits = need_grad_visual || need_color_visual;
        let grad_relaxed_radius = if need_grad_visual {
            opts.radius.saturating_mul(2).clamp(48, 84)
        } else {
            0
        };
        let color_relaxed_radius = if need_color_visual {
            (opts.radius + 14).clamp(28, 48)
        } else {
            0
        };
        let max_visual_radius = opts.radius.max(grad_relaxed_radius).max(color_relaxed_radius);
        let visual_hits = run_visual_dhash_lane(
            &mut edge_map,
            &entries,
            &hash_by_id,
            &phash_by_id,
            opts,
            max_visual_radius,
            retain_visual_hits,
            &cancel,
        )?;
        if cancel() {
            return Ok(Vec::new());
        }

        run_phash_lane(&mut edge_map, &phash_rows, &hash_by_id, opts, &cancel);
        if cancel() {
            return Ok(Vec::new());
        }

        let geom_policy = GeometryPolicy {
            tolerance: 4.0,
            min_inliers: opts.min_inliers,
            max_points: 64,
            max_hypotheses: 4096,
        };
        let feature_docs: Vec<(u64, &[Feature])> = if opts.include_local && locals.len() >= 2 {
            locals
                .iter()
                .filter(|item| item.features.len() >= opts.min_inliers)
                .filter_map(|item| {
                    u64::try_from(item.asset_id)
                        .ok()
                        .map(|id| (id, item.features.as_slice()))
                })
                .collect()
        } else {
            Vec::new()
        };
        let rank_docs: Vec<(u64, &[Feature])> = if opts.include_local && rank_rows.len() >= 2 {
            rank_rows
                .iter()
                .filter(|item| item.features.len() >= opts.min_inliers)
                .filter_map(|item| {
                    u64::try_from(item.asset_id)
                        .ok()
                        .map(|id| (id, item.features.as_slice()))
                })
                .collect()
        } else {
            Vec::new()
        };
        let (retrieved_brief_pairs, retrieved_rank_pairs) =
            if opts.include_local && feature_docs.len() >= 2 && rank_docs.len() >= 2 {
                std::thread::scope(|scope| {
                    let h = scope.spawn(|| retrieve_brief_candidates(&rank_docs, opts, &cancel));
                    let brief = retrieve_brief_candidates(&feature_docs, opts, &cancel);
                    let rank = h.join().unwrap_or_default();
                    (brief, rank)
                })
            } else {
                (
                    retrieve_brief_candidates(&feature_docs, opts, &cancel),
                    retrieve_brief_candidates(&rank_docs, opts, &cancel),
                )
            };
        if cancel() {
            return Ok(Vec::new());
        }
        run_brief_geometry_lane(
            &mut edge_map,
            &feature_docs,
            &retrieved_brief_pairs,
            opts,
            geom_policy,
            200,
            |inliers, reflected, projective| MatchEvidence::LocalGeometry {
                inliers,
                reflected,
                projective,
            },
            &cancel,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        run_brief_geometry_lane(
            &mut edge_map,
            &rank_docs,
            &retrieved_rank_pairs,
            opts,
            geom_policy,
            210,
            |inliers, reflected, projective| MatchEvidence::OrdinalGeometry {
                inliers,
                reflected,
                projective,
            },
            &cancel,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        let (lane5_pairs, grad_by_id) = run_gradient_lane(
            &mut edge_map,
            &gradients,
            &feature_docs,
            &retrieved_brief_pairs,
            &retrieved_rank_pairs,
            visual_hits.as_deref(),
            opts,
            geom_policy,
            &cancel,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        run_joint_geometry_lane(
            &mut edge_map,
            &locals,
            &rank_rows,
            &grad_by_id,
            &retrieved_brief_pairs,
            &retrieved_rank_pairs,
            &lane5_pairs,
            opts,
            geom_policy,
            &cancel,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        let strong_matched: FastHashSet<u64> = edge_map.keys().flat_map(|&(a, b)| [a, b]).collect();
        let digest_by_id: FastHashMap<u64, &str> = if opts.include_local {
            locals
                .iter()
                .filter(|l| l.width > 0 && l.height > 0 && !l.pixel_digest.is_empty())
                .filter_map(|l| {
                    u64::try_from(l.asset_id)
                        .ok()
                        .map(|uid| (uid, l.pixel_digest.as_str()))
                })
                .collect()
        } else {
            owned_pixel_digests
                .iter()
                .filter(|(_, w, h, d)| *w > 0 && *h > 0 && !d.is_empty())
                .filter_map(|(id, _, _, d)| u64::try_from(*id).ok().map(|uid| (uid, d.as_str())))
                .collect()
        };

        run_color_scene_lane(
            &mut edge_map,
            visual_hits.as_deref(),
            &hash_by_id,
            &phash_by_id,
            opts,
            &cancel,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        run_burst_lane(
            &mut edge_map,
            &all_assets,
            &strong_matched,
            &hash_by_id,
            &phash_by_id,
            &digest_by_id,
            opts,
            &cancel,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        run_filename_lane(
            &mut edge_map,
            &all_assets,
            &strong_matched,
            &hash_by_id,
            opts,
            &cancel,
        );
        if cancel() {
            return Ok(Vec::new());
        }

        cluster_and_rank_groups(&edge_map, all_ids_set, &by_id, &cancel)
    }
}
