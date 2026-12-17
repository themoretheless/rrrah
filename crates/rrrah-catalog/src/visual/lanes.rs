//! Multi-lane similarity detectors and complete-link group clustering.

use rrrah_core::MemoryBudget;
use rrrah_dedup::{
    HammingIndex,
    geometry::{
        GeometryPolicy, JointProjectivePolicy, ProjectiveSamplingPolicy,
        verify_projective_sampled_joint_for_domains,
    },
    gradient::{
        GradientCellRecipe, GradientDescriptor, GradientFeature, GradientMatchPolicy, match_gradients,
        reflect_gradient_descriptor,
    },
    gradient_index::GradientDescriptorIndex,
    groups::{GroupBudget, Pair, complete_link_groups},
    local::{Feature, MatchPolicy, match_features},
    local_index::{FileFeatureBudgets, descriptor_file_pairs},
    pixels::Fingerprint,
    visual::VisualIndex,
};

use super::{
    MatchEvidence, SimilarGroup, SimilarSearchOptions, StoredGradientFeatures, StoredLocalFeatures,
    StoredPhashFeatures, StoredRankFeatures, StoredVisualHash,
    codec::{FastBuildHasher, FastHashMap, FastHashSet},
    geometry::{
        aspect_compatible, color_sig_similarity, dedup_corrs, features_domain, gradient_features_domain,
        is_raw_asset, mih_brief_candidate_pairs, min_dihedral_dhash_distance, normalize_filename_stem,
        parallel_collect, parent_dir_str, valid_grad_unit, verify_corrs_geometry, verify_pairs_parallel,
        verify_piecewise_corrs, visual_rgb_dist,
    },
};
use crate::{AssetRecord, CatalogError, date::CaptureTime};

pub(super) type EdgeMap = FastHashMap<(u64, u64), (u32, MatchEvidence)>;

fn insert_edge(edge_map: &mut EdgeMap, a: u64, b: u64, dist: u32, evidence: MatchEvidence) {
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

pub(super) fn run_visual_dhash_lane(
    edge_map: &mut EdgeMap,
    entries: &[(u64, Fingerprint)],
    hash_by_id: &FastHashMap<u64, &StoredVisualHash>,
    phash_by_id: &FastHashMap<u64, &StoredPhashFeatures>,
    opts: SimilarSearchOptions,
    cancel: &(impl Fn() -> bool + Sync),
) -> Result<Option<VisualIndex>, CatalogError> {
    if entries.len() < 2 {
        return Ok(None);
    }
    let index = match VisualIndex::new(entries.to_vec(), entries.len(), cancel) {
        Ok(idx) => idx,
        Err(_) if cancel() => return Ok(None),
        Err(e) => return Err(CatalogError::Invalid(format!("visual index failed: {e}"))),
    };
    let per_entry = parallel_collect(entries, cancel, |_, (query_id, fp)| {
        let cands = index
            .search(fp, opts.radius, opts.allow_transforms, cancel)
            .map_err(|e| format!("visual search failed: {e}"))?;
        let mut hits = Vec::new();
        for cand in cands {
            if cand.id == *query_id || !cand.evidence.informative {
                continue;
            }
            if cand.evidence.distance > 14 {
                if let (Some(lh), Some(rh)) = (hash_by_id.get(query_id), hash_by_id.get(&cand.id))
                    && !aspect_compatible(lh, rh, opts.allow_transforms)
                {
                    continue;
                }
                if let (Some(lp), Some(rp)) = (phash_by_id.get(query_id), phash_by_id.get(&cand.id))
                    && color_sig_similarity(&lp.color_sig, &rp.color_sig) < 65
                {
                    continue;
                }
            }
            let similarity_pct =
                u8::try_from(((256_u32.saturating_sub(cand.evidence.distance)) * 100) / 256).unwrap_or(100);
            hits.push((
                *query_id,
                cand.id,
                cand.evidence.distance,
                MatchEvidence::Visual {
                    similarity_pct,
                    transformed: cand.evidence.right_transform != 0,
                },
            ));
        }
        Ok::<_, String>(hits)
    });
    for res in per_entry {
        let hits = match res {
            Ok(h) => h,
            Err(_) if cancel() => return Ok(None),
            Err(e) => return Err(CatalogError::Invalid(e)),
        };
        for (q_id, c_id, dist, ev) in hits {
            insert_edge(edge_map, q_id, c_id, dist, ev);
        }
    }
    Ok(Some(index))
}

pub(super) fn run_phash_lane(
    edge_map: &mut EdgeMap,
    phash_rows: &[StoredPhashFeatures],
    hash_by_id: &FastHashMap<u64, &StoredVisualHash>,
    opts: SimilarSearchOptions,
    cancel: &(impl Fn() -> bool + Sync),
) {
    if opts.phash_radius == 0 || phash_rows.len() < 2 {
        return;
    }
    let informative_phash = |h: u64| -> bool {
        let ones = h.count_ones();
        h != 0 && (4..=60).contains(&ones)
    };
    let phash_entries: Vec<(u64, &StoredPhashFeatures)> = phash_rows
        .iter()
        .filter(|p| informative_phash(p.variants[0]))
        .filter_map(|p| u64::try_from(p.asset_id).ok().map(|id| (id, p)))
        .collect();
    if phash_entries.len() < 2 {
        return;
    }
    let mut phash_index = HammingIndex::new();
    let mut by_phash_id: FastHashMap<u64, &StoredPhashFeatures> =
        FastHashMap::with_capacity_and_hasher(phash_entries.len(), FastBuildHasher);
    for &(id, row) in &phash_entries {
        if cancel() {
            return;
        }
        let _ = phash_index.insert_with_cancel(id, row.variants[0], cancel);
        by_phash_id.insert(id, row);
    }
    let max_variant = if opts.allow_transforms { 8 } else { 1 };
    let per_query = parallel_collect(&phash_entries, cancel, |_, &(query_id, qrow)| {
        let mut hits = Vec::new();
        for vidx in 0..max_variant {
            let qhash = qrow.variants[vidx];
            if !informative_phash(qhash) {
                continue;
            }
            if let Ok(cands) = phash_index.search_with_cancel(qhash, opts.phash_radius, cancel) {
                for cand in cands {
                    if cand.id == query_id {
                        continue;
                    }
                    let pair = if query_id < cand.id {
                        (query_id, cand.id)
                    } else {
                        (cand.id, query_id)
                    };
                    if edge_map.contains_key(&pair) {
                        continue;
                    }
                    let Some(other) = by_phash_id.get(&cand.id) else {
                        continue;
                    };
                    let min_color_sim = if opts.phash_radius <= 8 { 80 } else { 72 };
                    if color_sig_similarity(&qrow.color_sig, &other.color_sig) < min_color_sim {
                        continue;
                    }
                    if let (Some(ha), Some(hb)) = (hash_by_id.get(&pair.0), hash_by_id.get(&pair.1)) {
                        let max_dhash = (opts.radius.saturating_mul(2) + 12).min(64);
                        if !aspect_compatible(ha, hb, opts.allow_transforms)
                            || min_dihedral_dhash_distance(ha, hb, opts.allow_transforms) > max_dhash
                        {
                            continue;
                        }
                    }
                    hits.push((pair, cand.distance, vidx != 0));
                }
            }
        }
        hits
    });
    if cancel() {
        return;
    }
    let mut phash_best: FastHashMap<(u64, u64), (u32, bool)> =
        FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);
    for hits in per_query {
        for (pair, dist, transformed) in hits {
            phash_best
                .entry(pair)
                .and_modify(|(best_d, best_t)| {
                    if dist < *best_d || (dist == *best_d && !transformed) {
                        *best_d = dist;
                        *best_t = transformed;
                    }
                })
                .or_insert((dist, transformed));
        }
    }
    for ((left_id, right_id), (dist, transformed)) in phash_best {
        let similarity_pct = u8::try_from(((64_u32.saturating_sub(dist)) * 100) / 64).unwrap_or(100);
        insert_edge(
            edge_map,
            left_id,
            right_id,
            dist,
            MatchEvidence::FrequencyHash {
                similarity_pct,
                transformed,
            },
        );
    }
}

pub(super) fn retrieve_brief_candidates(
    docs: &[(u64, &[Feature])],
    opts: SimilarSearchOptions,
    cancel: &(impl Fn() -> bool + Sync),
) -> Vec<(u64, u64)> {
    if !opts.include_local || docs.len() < 2 {
        return Vec::new();
    }
    let total_features: usize = docs.iter().map(|(_, f)| f.len()).sum();
    if total_features <= 8_192 {
        let budgets = FileFeatureBudgets {
            max_files: docs.len().max(1),
            max_features: total_features.max(1),
            max_hits: total_features.saturating_mul(256).max(4096),
            max_pair_counts: 2_000_000,
            max_pairs: 250_000,
        };
        descriptor_file_pairs(
            docs.iter().map(|(id, f)| (*id, (*f).to_vec())),
            opts.local_max_distance,
            opts.min_inliers,
            budgets,
            cancel,
        )
        .map(|retrieval| retrieval.pairs)
        .unwrap_or_default()
    } else {
        mih_brief_candidate_pairs(docs, opts.allow_transforms, 3, 4_096, cancel)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_brief_geometry_lane<F>(
    edge_map: &mut EdgeMap,
    docs: &[(u64, &[Feature])],
    candidates: &[(u64, u64)],
    opts: SimilarSearchOptions,
    geom_policy: GeometryPolicy,
    base_sort_dist: u32,
    make_evidence: F,
    cancel: &(impl Fn() -> bool + Sync),
) where
    F: Fn(usize, bool, bool) -> MatchEvidence + Sync,
{
    if candidates.is_empty() || cancel() {
        return;
    }
    let by_doc_id: FastHashMap<u64, &[Feature]> = docs.iter().copied().collect();
    let domains: FastHashMap<u64, (u32, u32)> = docs
        .iter()
        .map(|&(id, feats)| (id, features_domain(feats)))
        .collect();
    let pairs: Vec<(u64, u64)> = candidates
        .iter()
        .copied()
        .filter(|&(left_id, right_id)| {
            let key = if left_id < right_id {
                (left_id, right_id)
            } else {
                (right_id, left_id)
            };
            !edge_map.contains_key(&key)
        })
        .collect();
    if pairs.is_empty() {
        return;
    }
    let match_policy = MatchPolicy {
        max_comparisons: 65_536,
        max_distance: opts.local_max_distance,
    };
    let verified = verify_pairs_parallel(&pairs, cancel, |left_id, right_id| {
        let (Some(lf), Some(rf)) = (by_doc_id.get(&left_id), by_doc_id.get(&right_id)) else {
            return None;
        };
        let corrs = match_features(lf, rf, match_policy, cancel).ok()?;
        let src_dom = domains.get(&left_id).copied().unwrap_or((256, 256));
        let dst_dom = domains.get(&right_id).copied().unwrap_or((256, 256));
        let (inliers, reflected, projective) = verify_corrs_geometry(
            corrs,
            geom_policy,
            opts.allow_transforms,
            Some((src_dom, dst_dom)),
            cancel,
        )?;
        let sort_dist = base_sort_dist.saturating_sub(u32::try_from(inliers.min(50) * 3).unwrap_or(150));
        Some((sort_dist, make_evidence(inliers, reflected, projective)))
    });
    if cancel() {
        return;
    }
    for (left_id, right_id, sort_dist, evidence) in verified {
        insert_edge(edge_map, left_id, right_id, sort_dist, evidence);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_gradient_lane<'a>(
    edge_map: &mut EdgeMap,
    gradients: &'a [StoredGradientFeatures],
    feature_docs: &[(u64, &[Feature])],
    retrieved_brief_pairs: &[(u64, u64)],
    retrieved_rank_pairs: &[(u64, u64)],
    visual_index: Option<&VisualIndex>,
    entries: &[(u64, Fingerprint)],
    opts: SimilarSearchOptions,
    geom_policy: GeometryPolicy,
    cancel: &(impl Fn() -> bool + Sync),
) -> (Vec<(u64, u64)>, FastHashMap<u64, &'a [GradientFeature]>) {
    let grad_by_id: FastHashMap<u64, &[GradientFeature]> = if opts.include_local && gradients.len() >= 2 {
        gradients
            .iter()
            .filter(|g| g.features.len() >= opts.min_inliers)
            .filter_map(|g| {
                u64::try_from(g.asset_id)
                    .ok()
                    .map(|id| (id, g.features.as_slice()))
            })
            .collect()
    } else {
        FastHashMap::with_capacity_and_hasher(0, FastBuildHasher)
    };
    let mut lane5_candidates: FastHashSet<(u64, u64)> =
        FastHashSet::with_capacity_and_hasher(0, FastBuildHasher);
    if grad_by_id.len() < 2 {
        return (Vec::new(), grad_by_id);
    }
    let mut grad_docs: Vec<(u64, &[GradientFeature])> =
        grad_by_id.iter().map(|(&id, feats)| (id, *feats)).collect();
    grad_docs.sort_unstable_by_key(|&(id, _)| id);

    let per_asset = (65_536 / grad_docs.len().max(1)).clamp(4, 12);
    let mut index_entries: Vec<(u64, GradientDescriptor)> = Vec::new();
    for (doc_pos, &(_asset_id, feats)) in grad_docs.iter().enumerate() {
        for (fi, feat) in feats.iter().take(per_asset).enumerate() {
            if valid_grad_unit(&feat.descriptor) {
                let packed = ((doc_pos as u64) << 8) | (fi as u64 & 0xff);
                index_entries.push((packed, feat.descriptor));
            }
        }
    }
    if index_entries.len() >= 4 {
        let budget = MemoryBudget::new(16 * 1024 * 1024);
        if let Ok(grad_index) = GradientDescriptorIndex::new(
            &index_entries,
            GradientCellRecipe::Interpolated,
            65_536,
            &budget,
            cancel,
        ) {
            let per_doc_hits = parallel_collect(&grad_docs, cancel, |doc_pos, &(query_asset_id, feats)| {
                let mut local_hits: FastHashMap<u64, usize> =
                    FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);
                for feat in feats.iter().take(4) {
                    if !valid_grad_unit(&feat.descriptor) {
                        continue;
                    }
                    if let Ok(cands) = grad_index.search(
                        &feat.descriptor,
                        GradientCellRecipe::Interpolated,
                        0.36,
                        1024,
                        24,
                        cancel,
                    ) {
                        for cand in cands {
                            let cand_pos = usize::try_from(cand.id >> 8).unwrap_or(usize::MAX);
                            if cand_pos == doc_pos {
                                continue;
                            }
                            if let Some(&(cand_asset_id, _)) = grad_docs.get(cand_pos) {
                                *local_hits.entry(cand_asset_id).or_default() += 1;
                            }
                        }
                    }
                    if opts.allow_transforms
                        && let Ok(cands) = grad_index.search_reflected(
                            &feat.descriptor,
                            GradientCellRecipe::Interpolated,
                            0.36,
                            1024,
                            24,
                            128,
                            cancel,
                        )
                    {
                        for cand in cands {
                            let cand_pos = usize::try_from(cand.id >> 8).unwrap_or(usize::MAX);
                            if cand_pos == doc_pos {
                                continue;
                            }
                            if let Some(&(cand_asset_id, _)) = grad_docs.get(cand_pos) {
                                *local_hits.entry(cand_asset_id).or_default() += 1;
                            }
                        }
                    }
                }
                (query_asset_id, local_hits)
            });
            let mut pair_hits: FastHashMap<(u64, u64), usize> =
                FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);
            'merge_grad: for (query_asset_id, local_hits) in per_doc_hits {
                if cancel() || lane5_candidates.len() >= 4096 {
                    break;
                }
                for (cand_asset_id, count) in local_hits {
                    let pair = if query_asset_id < cand_asset_id {
                        (query_asset_id, cand_asset_id)
                    } else {
                        (cand_asset_id, query_asset_id)
                    };
                    let total = pair_hits.entry(pair).or_default();
                    *total += count;
                    if *total >= 2 && !edge_map.contains_key(&pair) {
                        lane5_candidates.insert(pair);
                        if lane5_candidates.len() >= 4096 {
                            break 'merge_grad;
                        }
                    }
                }
            }
        }
    }

    if lane5_candidates.len() < 4096 {
        if let Some(index) = visual_index {
            let relaxed_radius = opts.radius.saturating_mul(2).clamp(48, 84);
            let per_entry = parallel_collect(entries, cancel, |_, (query_id, fp)| {
                if !grad_by_id.contains_key(query_id) {
                    return Vec::new();
                }
                let Ok(cands) = index.search(fp, relaxed_radius, opts.allow_transforms, cancel) else {
                    return Vec::new();
                };
                let mut pairs = Vec::new();
                for cand in cands {
                    if cand.id == *query_id
                        || !cand.evidence.informative
                        || !grad_by_id.contains_key(&cand.id)
                    {
                        continue;
                    }
                    let pair = if *query_id < cand.id {
                        (*query_id, cand.id)
                    } else {
                        (cand.id, *query_id)
                    };
                    pairs.push(pair);
                }
                pairs
            });
            'merge_relaxed: for pairs in per_entry {
                if cancel() || lane5_candidates.len() >= 4096 {
                    break;
                }
                for pair in pairs {
                    if !edge_map.contains_key(&pair) {
                        lane5_candidates.insert(pair);
                        if lane5_candidates.len() >= 4096 {
                            break 'merge_relaxed;
                        }
                    }
                }
            }
        } else if grad_by_id.len() <= 64 {
            let mut ids: Vec<u64> = grad_by_id.keys().copied().collect();
            ids.sort_unstable();
            for i in 0..ids.len() {
                for j in i + 1..ids.len() {
                    let pair = (ids[i], ids[j]);
                    if !edge_map.contains_key(&pair) {
                        lane5_candidates.insert(pair);
                    }
                }
            }
        }
    }
    if lane5_candidates.len() < 4096 {
        for &(a, b) in retrieved_brief_pairs.iter().chain(retrieved_rank_pairs) {
            let pair = if a < b { (a, b) } else { (b, a) };
            if !edge_map.contains_key(&pair)
                && grad_by_id.contains_key(&pair.0)
                && grad_by_id.contains_key(&pair.1)
            {
                lane5_candidates.insert(pair);
                if lane5_candidates.len() >= 4096 {
                    break;
                }
            }
        }
    }
    let total_local_features: usize = feature_docs.iter().map(|(_, f)| f.len()).sum();
    if lane5_candidates.len() < 4096 && feature_docs.len() >= 2 && total_local_features <= 8_192 {
        let budgets = FileFeatureBudgets {
            max_files: feature_docs.len().max(1),
            max_features: total_local_features.max(1),
            max_hits: total_local_features.saturating_mul(256).max(4096),
            max_pair_counts: 2_000_000,
            max_pairs: 250_000,
        };
        if let Ok(retrieval) = descriptor_file_pairs(
            feature_docs.iter().map(|(id, f)| (*id, (*f).to_vec())),
            opts.local_max_distance.saturating_add(12),
            3,
            budgets,
            cancel,
        ) {
            for (a, b) in retrieval.pairs {
                let pair = if a < b { (a, b) } else { (b, a) };
                if !edge_map.contains_key(&pair)
                    && grad_by_id.contains_key(&pair.0)
                    && grad_by_id.contains_key(&pair.1)
                {
                    lane5_candidates.insert(pair);
                    if lane5_candidates.len() >= 4096 {
                        break;
                    }
                }
            }
        }
    }

    let mut lane5_pairs: Vec<(u64, u64)> = lane5_candidates.into_iter().collect();
    lane5_pairs.sort_unstable();
    if !lane5_pairs.is_empty() && !cancel() {
        let grad_domains: FastHashMap<u64, (u32, u32)> = grad_docs
            .iter()
            .map(|&(id, feats)| (id, gradient_features_domain(feats)))
            .collect();
        let grad_match_policy = GradientMatchPolicy {
            max_comparisons: 16_384,
            max_squared_distance: 0.42,
            squared_ratio: 0.62,
        };
        let grad_geom_policy = GeometryPolicy {
            min_inliers: geom_policy.min_inliers.min(7),
            ..geom_policy
        };
        let reflected_by_id: FastHashMap<u64, Vec<GradientFeature>> = if opts.allow_transforms {
            let mut unique_lefts: Vec<u64> = lane5_pairs.iter().map(|&(l, _)| l).collect();
            unique_lefts.sort_unstable();
            unique_lefts.dedup();
            parallel_collect(&unique_lefts, cancel, |_, &left_id| {
                let reflected = grad_by_id
                    .get(&left_id)
                    .map(|lg| {
                        lg.iter()
                            .filter_map(|feat| {
                                reflect_gradient_descriptor(&feat.descriptor, cancel)
                                    .ok()
                                    .map(|descriptor| GradientFeature {
                                        position: feat.position,
                                        descriptor,
                                    })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                (left_id, reflected)
            })
            .into_iter()
            .collect()
        } else {
            FastHashMap::with_capacity_and_hasher(0, FastBuildHasher)
        };
        let verified = verify_pairs_parallel(&lane5_pairs, cancel, |left_id, right_id| {
            let (Some(lg), Some(rg)) = (grad_by_id.get(&left_id), grad_by_id.get(&right_id)) else {
                return None;
            };
            let src_dom = grad_domains.get(&left_id).copied().unwrap_or((256, 256));
            let dst_dom = grad_domains.get(&right_id).copied().unwrap_or((256, 256));
            if let Ok(corrs) = match_gradients(lg, rg, grad_match_policy, cancel)
                && let Some((inliers, _reflected, projective)) =
                    verify_corrs_geometry(corrs, grad_geom_policy, false, Some((src_dom, dst_dom)), cancel)
            {
                let sort_dist = 220u32.saturating_sub(u32::try_from(inliers.min(50) * 3).unwrap_or(150));
                return Some((
                    sort_dist,
                    MatchEvidence::GradientGeometry {
                        inliers,
                        reflected: false,
                        projective,
                    },
                ));
            }
            if opts.allow_transforms
                && !cancel()
                && let Some(reflected_left) = reflected_by_id.get(&left_id)
                && reflected_left.len() >= geom_policy.min_inliers
                && let Ok(corrs) = match_gradients(reflected_left, rg, grad_match_policy, cancel)
                && let Some((inliers, _, projective)) =
                    verify_corrs_geometry(corrs, grad_geom_policy, true, Some((src_dom, dst_dom)), cancel)
            {
                let sort_dist = 225u32.saturating_sub(u32::try_from(inliers.min(50) * 3).unwrap_or(150));
                return Some((
                    sort_dist,
                    MatchEvidence::GradientGeometry {
                        inliers,
                        reflected: true,
                        projective,
                    },
                ));
            }
            None
        });
        if !cancel() {
            for (left_id, right_id, sort_dist, evidence) in verified {
                insert_edge(edge_map, left_id, right_id, sort_dist, evidence);
            }
        }
    }
    (lane5_pairs, grad_by_id)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_joint_geometry_lane(
    edge_map: &mut EdgeMap,
    locals: &[StoredLocalFeatures],
    rank_rows: &[StoredRankFeatures],
    grad_by_id: &FastHashMap<u64, &[GradientFeature]>,
    retrieved_brief_pairs: &[(u64, u64)],
    retrieved_rank_pairs: &[(u64, u64)],
    lane5_pairs: &[(u64, u64)],
    opts: SimilarSearchOptions,
    geom_policy: GeometryPolicy,
    cancel: &(impl Fn() -> bool + Sync),
) {
    if !opts.include_local || (locals.is_empty() && rank_rows.is_empty() && grad_by_id.is_empty()) || cancel()
    {
        return;
    }
    let joint_local_by_id: FastHashMap<u64, &[Feature]> = locals
        .iter()
        .filter(|item| item.features.len() >= 3)
        .filter_map(|item| {
            u64::try_from(item.asset_id)
                .ok()
                .map(|id| (id, item.features.as_slice()))
        })
        .collect();
    let joint_rank_by_id: FastHashMap<u64, &[Feature]> = rank_rows
        .iter()
        .filter(|item| item.features.len() >= 3)
        .filter_map(|item| {
            u64::try_from(item.asset_id)
                .ok()
                .map(|id| (id, item.features.as_slice()))
        })
        .collect();
    let mut joint_pool: FastHashSet<(u64, u64)> = FastHashSet::with_capacity_and_hasher(0, FastBuildHasher);
    let consider_joint_pair = |joint_pool: &mut FastHashSet<(u64, u64)>, a: u64, b: u64| {
        if joint_pool.len() >= 512 {
            return;
        }
        let pair = if a < b { (a, b) } else { (b, a) };
        if pair.0 == pair.1 || edge_map.contains_key(&pair) {
            return;
        }
        let sources =
            usize::from(joint_local_by_id.contains_key(&pair.0) && joint_local_by_id.contains_key(&pair.1))
                + usize::from(
                    joint_rank_by_id.contains_key(&pair.0) && joint_rank_by_id.contains_key(&pair.1),
                )
                + usize::from(grad_by_id.contains_key(&pair.0) && grad_by_id.contains_key(&pair.1));
        if sources >= 2 {
            joint_pool.insert(pair);
        }
    };
    for &(a, b) in retrieved_brief_pairs
        .iter()
        .chain(retrieved_rank_pairs)
        .chain(lane5_pairs)
    {
        consider_joint_pair(&mut joint_pool, a, b);
    }
    for (by_id, max_dist) in [
        (&joint_local_by_id, opts.local_max_distance),
        (&joint_rank_by_id, opts.local_max_distance),
    ] {
        if joint_pool.len() < 512 && by_id.len() >= 2 {
            let total: usize = by_id.values().map(|f| f.len()).sum();
            if total <= 8_192 {
                let budgets = FileFeatureBudgets {
                    max_files: by_id.len().max(1),
                    max_features: total.max(1),
                    max_hits: total.saturating_mul(256).max(4096),
                    max_pair_counts: 2_000_000,
                    max_pairs: 250_000,
                };
                if let Ok(retrieval) = descriptor_file_pairs(
                    by_id.iter().map(|(&id, f)| (id, (*f).to_vec())),
                    max_dist,
                    3,
                    budgets,
                    cancel,
                ) {
                    for (a, b) in retrieval.pairs {
                        consider_joint_pair(&mut joint_pool, a, b);
                    }
                }
            }
        }
    }
    if joint_pool.is_empty() || cancel() {
        return;
    }
    let mut joint_pairs: Vec<(u64, u64)> = joint_pool.into_iter().collect();
    joint_pairs.sort_unstable();
    let match_policy = MatchPolicy {
        max_comparisons: 65_536,
        max_distance: opts.local_max_distance.saturating_add(8),
    };
    let grad_match_policy = GradientMatchPolicy {
        max_comparisons: 16_384,
        max_squared_distance: 0.42,
        squared_ratio: 0.62,
    };
    let verified = verify_pairs_parallel(&joint_pairs, cancel, |left_id, right_id| {
        let mut raw_corrs = Vec::new();
        let mut src_dom = (32u32, 32u32);
        let mut dst_dom = (32u32, 32u32);
        let merge_dom = |acc: (u32, u32), d: (u32, u32)| (acc.0.max(d.0), acc.1.max(d.1));
        if let (Some(lf), Some(rf)) = (joint_local_by_id.get(&left_id), joint_local_by_id.get(&right_id)) {
            src_dom = merge_dom(src_dom, features_domain(lf));
            dst_dom = merge_dom(dst_dom, features_domain(rf));
            if let Ok(c) = match_features(lf, rf, match_policy, cancel) {
                raw_corrs.extend(c);
            }
        }
        if let (Some(lr), Some(rr)) = (joint_rank_by_id.get(&left_id), joint_rank_by_id.get(&right_id)) {
            src_dom = merge_dom(src_dom, features_domain(lr));
            dst_dom = merge_dom(dst_dom, features_domain(rr));
            if let Ok(c) = match_features(lr, rr, match_policy, cancel) {
                raw_corrs.extend(c);
            }
        }
        if let (Some(lg), Some(rg)) = (grad_by_id.get(&left_id), grad_by_id.get(&right_id)) {
            src_dom = merge_dom(src_dom, gradient_features_domain(lg));
            dst_dom = merge_dom(dst_dom, gradient_features_domain(rg));
            if let Ok(c) = match_gradients(lg, rg, grad_match_policy, cancel) {
                raw_corrs.extend(c);
            }
        }
        let joint_min = geom_policy.min_inliers.max(10);
        let deduped = dedup_corrs(raw_corrs, geom_policy.max_points);
        if deduped.len() < joint_min {
            return None;
        }
        let joint_policy = JointProjectivePolicy {
            target: GeometryPolicy {
                min_inliers: joint_min,
                ..geom_policy
            },
            source_tolerance: geom_policy.tolerance,
            maximum_projection_checks: (geom_policy.max_points as u64) * 2 * 257,
        };
        let sampling = ProjectiveSamplingPolicy {
            trials: 256,
            seed: 0x9e37_79b9_7f4a_7c15,
        };
        if let Ok(Some(proj)) = verify_projective_sampled_joint_for_domains(
            &deduped,
            joint_policy,
            sampling,
            src_dom,
            dst_dom,
            cancel,
        ) && proj.inliers.len() >= joint_min
        {
            let inliers = proj.inliers.len();
            let sort_dist = 230u32.saturating_sub(u32::try_from(inliers.min(50) * 3).unwrap_or(150));
            return Some((
                sort_dist,
                MatchEvidence::JointGeometry {
                    inliers,
                    piecewise: false,
                },
            ));
        }
        if deduped.len() >= 12
            && let Some(pts_count) = verify_piecewise_corrs(&deduped, src_dom, dst_dom, cancel)
        {
            let sort_dist = 240u32.saturating_sub(u32::try_from(pts_count.min(40) * 3).unwrap_or(120));
            return Some((
                sort_dist,
                MatchEvidence::JointGeometry {
                    inliers: pts_count,
                    piecewise: true,
                },
            ));
        }
        None
    });
    if cancel() {
        return;
    }
    for (left_id, right_id, sort_dist, evidence) in verified {
        insert_edge(edge_map, left_id, right_id, sort_dist, evidence);
    }
}

pub(super) fn run_color_scene_lane(
    edge_map: &mut EdgeMap,
    visual_index: Option<&VisualIndex>,
    entries: &[(u64, Fingerprint)],
    hash_by_id: &FastHashMap<u64, &StoredVisualHash>,
    phash_by_id: &FastHashMap<u64, &StoredPhashFeatures>,
    opts: SimilarSearchOptions,
    cancel: &(impl Fn() -> bool + Sync),
) {
    let Some(index) = visual_index else {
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
    let per_entry = parallel_collect(entries, cancel, |_, (query_id, fp)| {
        let Some(left_hash) = hash_by_id.get(query_id) else {
            return Vec::new();
        };
        let Ok(cands) = index.search(fp, relaxed_radius, opts.allow_transforms, cancel) else {
            return Vec::new();
        };
        let mut hits = Vec::new();
        for cand in cands {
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
            hits.push((
                pair,
                cand.evidence.distance,
                MatchEvidence::ColorScene { similarity_pct },
            ));
        }
        hits
    });
    let mut color_added = 0usize;
    'merge_color: for hits in per_entry {
        if cancel() || color_added >= 8192 {
            break;
        }
        for (pair, dist, ev) in hits {
            if edge_map.contains_key(&pair) {
                continue;
            }
            insert_edge(edge_map, pair.0, pair.1, dist, ev);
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

pub(super) fn cluster_and_rank_groups(
    edge_map: &EdgeMap,
    mut all_ids_set: FastHashSet<u64>,
    by_id: &FastHashMap<i64, &AssetRecord>,
    cancel: &impl Fn() -> bool,
) -> Result<Vec<SimilarGroup>, CatalogError> {
    if cancel() || edge_map.is_empty() {
        return Ok(Vec::new());
    }
    for &(a, b) in edge_map.keys() {
        all_ids_set.insert(a);
        all_ids_set.insert(b);
    }
    let mut ids: Vec<u64> = all_ids_set.into_iter().collect();
    ids.sort_unstable();
    let mut pairs: Vec<Pair> = edge_map
        .keys()
        .map(|&(left, right)| Pair { left, right })
        .collect();
    pairs.sort_unstable_by_key(|p| (p.left, p.right));
    let budget = GroupBudget {
        max_entries: ids.len().max(1),
        max_pairs: pairs.len().max(1),
        max_pair_checks: (pairs.len() as u64).saturating_mul(64).max(10_000),
    };
    let grouping = match complete_link_groups(ids, pairs, budget, cancel) {
        Ok(grouping) => grouping,
        Err(_) if cancel() => return Ok(Vec::new()),
        Err(e) => return Err(CatalogError::Invalid(format!("visual grouping failed: {e}"))),
    };
    if cancel() {
        return Ok(Vec::new());
    }

    let mut groups = Vec::new();
    for member_ids in grouping.groups {
        if member_ids.len() < 2 {
            continue;
        }
        let mut assets: Vec<AssetRecord> = member_ids
            .iter()
            .filter_map(|&id| {
                i64::try_from(id)
                    .ok()
                    .and_then(|aid| by_id.get(&aid).copied())
                    .cloned()
            })
            .filter(|asset| !asset.is_video)
            .collect();
        if assets.len() < 2 {
            continue;
        }

        // Skip pure byte-identical groups already handled by Exact Duplicates.
        let first_hash = assets[0].content_hash.as_deref().filter(|h| !h.trim().is_empty());
        if let Some(exact_hash) = first_hash
            && assets
                .iter()
                .all(|a| a.content_hash.as_deref() == Some(exact_hash))
        {
            continue;
        }

        let mut max_distance = 0u32;
        let mut best_evidence: Option<MatchEvidence> = None;
        for i in 0..assets.len() {
            for j in i + 1..assets.len() {
                let a = assets[i].id as u64;
                let b = assets[j].id as u64;
                let key = if a < b { (a, b) } else { (b, a) };
                if let Some(&(dist, ev)) = edge_map.get(&key) {
                    max_distance = max_distance.max(dist);
                    if best_evidence.is_none_or(|cur| ev.rank() > cur.rank()) {
                        best_evidence = Some(ev);
                    }
                }
            }
        }
        let evidence = best_evidence.unwrap_or(MatchEvidence::Visual {
            similarity_pct: 90,
            transformed: false,
        });
        let (similarity_pct, transformed) = match evidence {
            MatchEvidence::ExactPixels | MatchEvidence::ContainerSequence { .. } => (100, false),
            MatchEvidence::Visual {
                similarity_pct,
                transformed,
            } => (similarity_pct, transformed),
            MatchEvidence::FrequencyHash {
                similarity_pct,
                transformed,
            } => (similarity_pct, transformed),
            MatchEvidence::LocalGeometry {
                inliers, reflected, ..
            }
            | MatchEvidence::OrdinalGeometry {
                inliers, reflected, ..
            } => {
                let pct = u8::try_from((75 + inliers.min(20)).min(99)).unwrap_or(95);
                (pct, reflected)
            }
            MatchEvidence::GradientGeometry {
                inliers,
                reflected,
                projective,
            } => {
                let pct = u8::try_from((75 + inliers.min(20)).min(99)).unwrap_or(95);
                (pct, reflected || projective)
            }
            MatchEvidence::JointGeometry { inliers, piecewise } => {
                let pct = u8::try_from((75 + inliers.min(20)).min(99)).unwrap_or(95);
                (pct, piecewise)
            }
            MatchEvidence::ColorScene { similarity_pct } => (similarity_pct, false),
            MatchEvidence::BurstSeries { .. } => (80, false),
            MatchEvidence::FilenamePair { .. } => (85, false),
        };

        // Put highest-resolution / largest copy first (LEFT in split screen).
        assets.sort_by(|a, b| {
            let pa = u64::from(a.width.unwrap_or(0)) * u64::from(a.height.unwrap_or(0));
            let pb = u64::from(b.width.unwrap_or(0)) * u64::from(b.height.unwrap_or(0));
            pb.cmp(&pa)
                .then_with(|| b.bytes.unwrap_or(0).cmp(&a.bytes.unwrap_or(0)))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
                .then_with(|| a.uuid.cmp(&b.uuid))
        });

        let key = format!(
            "sim:{}",
            assets
                .iter()
                .map(|a| a.id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        groups.push(SimilarGroup {
            key,
            max_distance,
            similarity_pct,
            transformed,
            evidence,
            assets,
        });
    }

    groups.sort_by(|a, b| {
        b.evidence
            .rank()
            .cmp(&a.evidence.rank())
            .then_with(|| a.max_distance.cmp(&b.max_distance))
            .then_with(|| a.assets[0].rel_path.cmp(&b.assets[0].rel_path))
            .then_with(|| a.key.cmp(&b.key))
    });
    Ok(groups)
}
