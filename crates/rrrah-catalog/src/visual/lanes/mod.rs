//! Multi-lane similarity detectors and complete-link group clustering.

mod cluster;
mod geometry;
mod perceptual;

pub(super) use cluster::cluster_and_rank_groups;
pub(super) use geometry::{
    retrieve_brief_candidates, run_brief_geometry_lane, run_gradient_lane, run_joint_geometry_lane,
};
pub(super) use perceptual::{run_phash_lane, run_visual_dhash_lane};
use rrrah_dedup::visual::VisualCandidate;

use super::{
    MatchEvidence, SimilarSearchOptions, StoredLocalFeatures, StoredPhashFeatures, StoredRankFeatures,
    StoredVisualHash,
    codec::{FastBuildHasher, FastHashMap, FastHashSet},
    geometry::{
        aspect_compatible, color_sig_similarity, is_raw_asset, min_dihedral_dhash_distance,
        normalize_filename_stem, parent_dir_str, visual_rgb_dist,
    },
};
use crate::{AssetRecord, date::CaptureTime};

pub(super) type EdgeMap = FastHashMap<(u64, u64), (u32, MatchEvidence)>;

pub(super) fn insert_edge(edge_map: &mut EdgeMap, a: u64, b: u64, dist: u32, evidence: MatchEvidence) {
    let pair = if a < b { (a, b) } else { (b, a) };
    edge_map
        .entry(pair)
        .and_modify(|(best_dist, best_ev)| {
            if evidence.rank() > best_ev.rank() || (evidence.rank() == best_ev.rank() && dist < *best_dist) {
                *best_dist = dist;
                *best_ev = evidence;
            }
        })
        .or_insert((dist, evidence));
}

pub(super) fn run_exact_and_container_lanes(
    edge_map: &mut EdgeMap,
    include_local: bool,
    locals: &[StoredLocalFeatures],
    rank_rows: &[StoredRankFeatures],
    owned_pixel_digests: &[(i64, u32, u32, String)],
    owned_container_digests: &[(i64, String)],
) {
    let mut pixel_buckets: FastHashMap<(u32, u32, &str), Vec<u64>> =
        FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);
    if include_local {
        for local in locals {
            if local.width == 0 || local.height == 0 || local.pixel_digest.is_empty() {
                continue;
            }
            if let Ok(id) = u64::try_from(local.asset_id) {
                pixel_buckets
                    .entry((local.width, local.height, local.pixel_digest.as_str()))
                    .or_default()
                    .push(id);
            }
        }
    } else {
        for (asset_id, width, height, pixel_digest) in owned_pixel_digests {
            if *width == 0 || *height == 0 || pixel_digest.is_empty() {
                continue;
            }
            if let Ok(id) = u64::try_from(*asset_id) {
                pixel_buckets
                    .entry((*width, *height, pixel_digest.as_str()))
                    .or_default()
                    .push(id);
            }
        }
    }
    for bucket in pixel_buckets.values() {
        if bucket.len() < 2 {
            continue;
        }
        for i in 0..bucket.len() {
            for j in i + 1..bucket.len() {
                insert_edge(edge_map, bucket[i], bucket[j], 0, MatchEvidence::ExactPixels);
            }
        }
    }

    let mut container_buckets: FastHashMap<&str, Vec<u64>> =
        FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);
    if include_local {
        for rank_row in rank_rows {
            if rank_row.container_digest.is_empty() {
                continue;
            }
            if let Ok(id) = u64::try_from(rank_row.asset_id) {
                container_buckets
                    .entry(rank_row.container_digest.as_str())
                    .or_default()
                    .push(id);
            }
        }
    } else {
        for (asset_id, digest) in owned_container_digests {
            if digest.is_empty() {
                continue;
            }
            if let Ok(id) = u64::try_from(*asset_id) {
                container_buckets.entry(digest.as_str()).or_default().push(id);
            }
        }
    }
    for (digest, bucket) in container_buckets {
        if bucket.len() < 2 {
            continue;
        }
        let animated = digest.starts_with("anim:");
        for i in 0..bucket.len() {
            for j in i + 1..bucket.len() {
                insert_edge(
                    edge_map,
                    bucket[i],
                    bucket[j],
                    0,
                    MatchEvidence::ContainerSequence { animated },
                );
            }
        }
    }
}

pub(super) fn run_color_scene_lane(
    edge_map: &mut EdgeMap,
    visual_hits: Option<&[(u64, Vec<VisualCandidate>)]>,
    hash_by_id: &FastHashMap<u64, &StoredVisualHash>,
    phash_by_id: &FastHashMap<u64, &StoredPhashFeatures>,
    opts: SimilarSearchOptions,
    cancel: &(impl Fn() -> bool + Sync),
) {
    let Some(cached_hits) = visual_hits else {
        return;
    };
    if !opts.include_color_scene || cancel() {
        return;
    }
    let relaxed_radius = (opts.radius + 14).clamp(28, 48);
    let color_tol = if opts.radius <= 10 {
        0.03
    } else if opts.radius <= 20 {
        0.045
    } else if opts.radius <= 30 {
        0.07
    } else {
        0.10
    };
    let mut color_added = 0usize;
    'merge_color: for (query_id, cands) in cached_hits {
        if cancel() || color_added >= 8192 {
            break;
        }
        let Some(left_hash) = hash_by_id.get(query_id) else {
            continue;
        };
        for cand in cands.iter().take_while(|c| c.evidence.distance <= relaxed_radius) {
            if cand.id == *query_id || !cand.evidence.informative {
                continue;
            }
            let pair = if *query_id < cand.id {
                (*query_id, cand.id)
            } else {
                (cand.id, *query_id)
            };
            if edge_map.contains_key(&pair) {
                continue;
            }
            let Some(right_hash) = hash_by_id.get(&cand.id) else {
                continue;
            };
            if !aspect_compatible(left_hash, right_hash, opts.allow_transforms) {
                continue;
            }
            if visual_rgb_dist(left_hash, right_hash) > color_tol
                || (left_hash.luminance_stddev - right_hash.luminance_stddev).abs() > color_tol
            {
                continue;
            }
            if let (Some(lp), Some(rp)) = (phash_by_id.get(&pair.0), phash_by_id.get(&pair.1))
                && color_sig_similarity(&lp.color_sig, &rp.color_sig) < 82
            {
                continue;
            }
            let similarity_pct =
                u8::try_from(((256_u32.saturating_sub(cand.evidence.distance)) * 100) / 256).unwrap_or(100);
            insert_edge(
                edge_map,
                pair.0,
                pair.1,
                cand.evidence.distance,
                MatchEvidence::ColorScene { similarity_pct },
            );
            color_added += 1;
            if color_added >= 8192 {
                break 'merge_color;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_burst_lane(
    edge_map: &mut EdgeMap,
    all_assets: &[AssetRecord],
    strong_matched: &FastHashSet<u64>,
    hash_by_id: &FastHashMap<u64, &StoredVisualHash>,
    phash_by_id: &FastHashMap<u64, &StoredPhashFeatures>,
    digest_by_id: &FastHashMap<u64, &str>,
    opts: SimilarSearchOptions,
    cancel: &impl Fn() -> bool,
) {
    if !opts.include_bursts || opts.burst_window_secs == 0 || cancel() {
        return;
    }
    let mut timed: Vec<(i64, u64, &AssetRecord)> = all_assets
        .iter()
        .filter(|asset| !asset.hidden && !asset.is_video)
        .filter_map(|asset| {
            let ts = asset
                .captured_at
                .as_deref()
                .and_then(|s| CaptureTime::parse(s, None))
                .map(|ct| ct.utc_seconds)?;
            let id = u64::try_from(asset.id).ok()?;
            Some((ts, id, asset))
        })
        .collect();
    timed.sort_unstable_by_key(|&(ts, id, _)| (ts, id));
    let window = i64::try_from(opts.burst_window_secs).unwrap_or(i64::MAX);
    for i in 0..timed.len() {
        if cancel() {
            return;
        }
        let (ts_a, id_a, asset_a) = timed[i];
        if strong_matched.contains(&id_a) {
            continue;
        }
        for &(ts_b, id_b, asset_b) in timed.iter().skip(i + 1).take(16) {
            let delta = ts_b - ts_a;
            if delta > window {
                break;
            }
            if strong_matched.contains(&id_b) {
                continue;
            }
            let pair = if id_a < id_b { (id_a, id_b) } else { (id_b, id_a) };
            if edge_map.contains_key(&pair) {
                continue;
            }
            let delta_secs = delta.max(0) as u64;
            let pass = match (hash_by_id.get(&id_a), hash_by_id.get(&id_b)) {
                (Some(ha), Some(hb)) => {
                    let color_ok = phash_by_id
                        .get(&id_a)
                        .zip(phash_by_id.get(&id_b))
                        .is_none_or(|(pa, pb)| color_sig_similarity(&pa.color_sig, &pb.color_sig) >= 76);
                    min_dihedral_dhash_distance(ha, hb, opts.allow_transforms) <= 48
                        && visual_rgb_dist(ha, hb) <= 0.065
                        && (ha.luminance_stddev - hb.luminance_stddev).abs() <= 0.065
                        && aspect_compatible(ha, hb, opts.allow_transforms)
                        && color_ok
                }
                _ => {
                    let conflicting_pixels = digest_by_id
                        .get(&id_a)
                        .zip(digest_by_id.get(&id_b))
                        .is_some_and(|(da, db)| da != db);
                    !conflicting_pixels && delta_secs <= 3 && asset_a.root_id == asset_b.root_id
                }
            };
            if pass {
                let sort_dist = u32::try_from(100 + delta_secs.min(60) * 2).unwrap_or(220);
                insert_edge(
                    edge_map,
                    pair.0,
                    pair.1,
                    sort_dist,
                    MatchEvidence::BurstSeries { delta_secs },
                );
            }
        }
    }
}

pub(super) fn run_filename_lane(
    edge_map: &mut EdgeMap,
    all_assets: &[AssetRecord],
    strong_matched: &FastHashSet<u64>,
    hash_by_id: &FastHashMap<u64, &StoredVisualHash>,
    opts: SimilarSearchOptions,
    cancel: &impl Fn() -> bool,
) {
    if !opts.include_filename_pairs || cancel() {
        return;
    }
    let mut by_stem: FastHashMap<String, Vec<&AssetRecord>> =
        FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);
    for asset in all_assets {
        if asset.hidden || asset.is_video {
            continue;
        }
        if let Some(stem) = normalize_filename_stem(asset) {
            by_stem.entry(stem).or_default().push(asset);
        }
    }
    for bucket in by_stem.values() {
        if cancel() {
            return;
        }
        if bucket.len() < 2 || bucket.len() > 16 {
            continue;
        }
        for i in 0..bucket.len() {
            let a = bucket[i];
            let Ok(id_a) = u64::try_from(a.id) else {
                continue;
            };
            if strong_matched.contains(&id_a) {
                continue;
            }
            for &b in &bucket[i + 1..] {
                let Ok(id_b) = u64::try_from(b.id) else {
                    continue;
                };
                if strong_matched.contains(&id_b) {
                    continue;
                }
                let pair = if id_a < id_b { (id_a, id_b) } else { (id_b, id_a) };
                if edge_map.contains_key(&pair) {
                    continue;
                }
                let same_folder =
                    a.root_id == b.root_id && parent_dir_str(&a.rel_path) == parent_dir_str(&b.rel_path);
                let same_date = a.local_date.is_some() && a.local_date == b.local_date;
                let raw_jpeg = is_raw_asset(a) != is_raw_asset(b);
                let match_pair = match (hash_by_id.get(&id_a), hash_by_id.get(&id_b)) {
                    (Some(ha), Some(hb)) => {
                        let dist = min_dihedral_dhash_distance(ha, hb, opts.allow_transforms);
                        if raw_jpeg {
                            dist <= 84
                        } else {
                            (same_folder || same_date)
                                && dist <= 56
                                && aspect_compatible(ha, hb, opts.allow_transforms)
                        }
                    }
                    _ => {
                        if raw_jpeg {
                            same_folder || same_date
                        } else {
                            same_folder
                        }
                    }
                };
                if match_pair {
                    let sort_dist = if raw_jpeg { 150 } else { 190 };
                    insert_edge(
                        edge_map,
                        pair.0,
                        pair.1,
                        sort_dist,
                        MatchEvidence::FilenamePair { raw_jpeg },
                    );
                }
            }
        }
    }
}
