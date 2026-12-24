//! Geometric matching lanes: BRIEF/ordinal local features, gradient descriptors,
//! and joint projective/piecewise verification.
#![allow(clippy::too_many_lines, clippy::type_complexity)]

use rrrah_core::MemoryBudget;
use rrrah_dedup::{
    geometry::{
        GeometryPolicy, JointProjectivePolicy, ProjectiveSamplingPolicy,
        verify_projective_sampled_joint_for_domains,
    },
    gradient::{
        GradientCellRecipe, GradientDescriptor, GradientFeature, GradientMatchPolicy,
        ValidatedGradientFeatures, match_gradients, match_validated_gradients, reflect_gradient_descriptor,
    },
    gradient_index::GradientDescriptorIndex,
    local::{Feature, MatchPolicy, match_features},
    local_index::{FileFeatureBudgets, descriptor_file_pairs},
    visual::VisualCandidate,
};

use super::{EdgeMap, insert_edge};
use crate::visual::{
    MatchEvidence, SimilarSearchOptions, StoredGradientFeatures, StoredLocalFeatures, StoredRankFeatures,
    codec::{FastBuildHasher, FastHashMap, FastHashSet},
    geometry::{
        dedup_corrs, features_domain, gradient_features_domain, mih_brief_candidate_pairs, parallel_collect,
        valid_grad_unit, verify_corrs_geometry, verify_pairs_parallel, verify_piecewise_corrs,
    },
};

pub(in crate::visual) fn retrieve_brief_candidates(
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
pub(in crate::visual) fn run_brief_geometry_lane<F>(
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

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(in crate::visual) fn run_gradient_lane<'a>(
    edge_map: &mut EdgeMap,
    gradients: &'a [StoredGradientFeatures],
    feature_docs: &[(u64, &[Feature])],
    retrieved_brief_pairs: &[(u64, u64)],
    retrieved_rank_pairs: &[(u64, u64)],
    visual_hits: Option<&[(u64, Vec<VisualCandidate>)]>,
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

    let unit_max_bin = |d: &GradientDescriptor| -> Option<f64> {
        let mut norm_sq = 0.0_f64;
        let mut peak = 0.0_f64;
        for &v in &d.0 {
            if !v.is_finite() || v < 0.0 {
                return None;
            }
            norm_sq += v * v;
            if v > peak {
                peak = v;
            }
        }
        ((norm_sq - 1.0).abs() <= 1e-6).then_some(peak)
    };
    let per_asset = (65_536 / grad_docs.len().max(1)).clamp(4, 12);
    let mut valid_count = 0usize;
    let mut max_bin = 0.0_f64;
    for &(_asset_id, feats) in &grad_docs {
        for feat in feats.iter().take(per_asset) {
            if let Some(peak) = unit_max_bin(&feat.descriptor) {
                valid_count += 1;
                if peak > max_bin {
                    max_bin = peak;
                }
            }
        }
    }
    let can_skip_grad_index = valid_count > 1024 && max_bin < 0.6_f64;
    let index_entries: Vec<(u64, GradientDescriptor)> = if valid_count >= 4 && !can_skip_grad_index {
        let mut entries = Vec::with_capacity(valid_count);
        for (doc_pos, &(_asset_id, feats)) in grad_docs.iter().enumerate() {
            for (fi, feat) in feats.iter().take(per_asset).enumerate() {
                if valid_grad_unit(&feat.descriptor) {
                    let packed = ((doc_pos as u64) << 8) | (fi as u64 & 0xff);
                    entries.push((packed, feat.descriptor));
                }
            }
        }
        entries
    } else {
        Vec::new()
    };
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
        if let Some(cached_hits) = visual_hits {
            let relaxed_radius = opts.radius.saturating_mul(2).clamp(48, 84);
            'merge_relaxed: for (query_id, cands) in cached_hits {
                if cancel() || lane5_candidates.len() >= 4096 {
                    break;
                }
                if !grad_by_id.contains_key(query_id) {
                    continue;
                }
                for cand in cands.iter().take_while(|c| c.evidence.distance <= relaxed_radius) {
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
        let validated_grad_by_id: FastHashMap<u64, ValidatedGradientFeatures<'_>> =
            parallel_collect(&grad_docs, cancel, |_, &(id, feats)| {
                (id, ValidatedGradientFeatures::new(feats, cancel).ok())
            })
            .into_iter()
            .filter_map(|(id, v)| v.map(|validated| (id, validated)))
            .collect();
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
        let validated_reflected_by_id: FastHashMap<u64, ValidatedGradientFeatures<'_>> =
            if opts.allow_transforms {
                reflected_by_id
                    .iter()
                    .filter_map(|(&id, feats)| {
                        ValidatedGradientFeatures::new(feats, cancel)
                            .ok()
                            .map(|validated| (id, validated))
                    })
                    .collect()
            } else {
                FastHashMap::with_capacity_and_hasher(0, FastBuildHasher)
            };
        let verified = verify_pairs_parallel(&lane5_pairs, cancel, |left_id, right_id| {
            let (Some(&lg), Some(&rg)) = (
                validated_grad_by_id.get(&left_id),
                validated_grad_by_id.get(&right_id),
            ) else {
                return None;
            };
            let src_dom = grad_domains.get(&left_id).copied().unwrap_or((256, 256));
            let dst_dom = grad_domains.get(&right_id).copied().unwrap_or((256, 256));
            if let Ok(corrs) = match_validated_gradients(lg, rg, grad_match_policy, cancel)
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
                && let Some(&reflected_left) = validated_reflected_by_id.get(&left_id)
                && reflected_left.as_slice().len() >= geom_policy.min_inliers
                && let Ok(corrs) = match_validated_gradients(reflected_left, rg, grad_match_policy, cancel)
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
pub(in crate::visual) fn run_joint_geometry_lane(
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
