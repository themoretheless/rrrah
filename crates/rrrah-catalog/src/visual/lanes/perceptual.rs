//! Perceptual fingerprint (dHash) and DCT frequency hash (pHash) lanes.
#![allow(clippy::too_many_arguments, clippy::too_many_lines, clippy::type_complexity)]

use rrrah_dedup::{
    HammingIndex,
    pixels::{Comparison, Fingerprint},
    visual::{VisualCandidate, VisualIndex},
};

use super::{EdgeMap, insert_edge};
use crate::{
    CatalogError,
    visual::{
        MatchEvidence, SimilarSearchOptions, StoredPhashFeatures, StoredVisualHash,
        codec::{FastBuildHasher, FastHashMap, FastHashSet},
        geometry::{aspect_compatible, color_sig_similarity, min_dihedral_dhash_distance, parallel_collect},
    },
};

#[allow(clippy::too_many_lines)]
pub(in crate::visual) fn run_visual_dhash_lane(
    edge_map: &mut EdgeMap,
    entries: &[(u64, Fingerprint)],
    hash_by_id: &FastHashMap<u64, &StoredVisualHash>,
    phash_by_id: &FastHashMap<u64, &StoredPhashFeatures>,
    opts: SimilarSearchOptions,
    max_search_radius: u32,
    retain_hits: bool,
    cancel: &(impl Fn() -> bool + Sync),
) -> Result<Option<Vec<(u64, Vec<VisualCandidate>)>>, CatalogError> {
    if entries.len() < 2 {
        return Ok(None);
    }
    let search_radius = if retain_hits {
        max_search_radius.max(opts.radius)
    } else {
        opts.radius
    };
    let clamped_radius = search_radius.min(256);
    let direct_all = clamped_radius == 256 || (clamped_radius / 4 >= 5 && entries.len() <= 2_048);

    let build_hits = |query_id: u64, cands: &[VisualCandidate]| {
        let mut hits = Vec::new();
        for &cand in cands.iter().take_while(|c| c.evidence.distance <= opts.radius) {
            if cand.id == query_id || !cand.evidence.informative {
                continue;
            }
            if cand.evidence.distance > 14 {
                if let (Some(lh), Some(rh)) = (hash_by_id.get(&query_id), hash_by_id.get(&cand.id))
                    && !aspect_compatible(lh, rh, opts.allow_transforms)
                {
                    continue;
                }
                if let (Some(lp), Some(rp)) = (phash_by_id.get(&query_id), phash_by_id.get(&cand.id))
                    && color_sig_similarity(&lp.color_sig, &rp.color_sig) < 65
                {
                    continue;
                }
            }
            let similarity_pct =
                u8::try_from(((256_u32.saturating_sub(cand.evidence.distance)) * 100) / 256).unwrap_or(100);
            hits.push((
                query_id,
                cand.id,
                cand.evidence.distance,
                MatchEvidence::Visual {
                    similarity_pct,
                    transformed: cand.evidence.right_transform != 0,
                },
            ));
        }
        hits
    };

    let per_entry = if direct_all {
        let mut seen_ids = FastHashSet::with_capacity_and_hasher(entries.len(), FastBuildHasher);
        let mut meta: Vec<(u64, bool)> = Vec::with_capacity(entries.len());
        let mut variants: Vec<[[u128; 2]; 8]> = Vec::with_capacity(entries.len());
        for (id, fp) in entries {
            if cancel() {
                return Ok(None);
            }
            if !seen_ids.insert(*id) {
                return Err(CatalogError::Invalid(
                    "visual index failed: duplicate application id".to_owned(),
                ));
            }
            let informative = fp.mean_linear_rgb.iter().all(|v| v.is_finite())
                && fp.luminance_stddev.is_finite()
                && fp.luminance_stddev > 0.001;
            meta.push((*id, informative));
            let packed = std::array::from_fn(|vi| {
                let w = &fp.variants[vi];
                [
                    u128::from(w[0]) | (u128::from(w[1]) << 64),
                    u128::from(w[2]) | (u128::from(w[3]) << 64),
                ]
            });
            variants.push(packed);
        }
        parallel_collect(entries, cancel, |q_idx, (query_id, _)| {
            let q0 = variants[q_idx][0];
            let q_inf = meta[q_idx].1;
            let mut cands = Vec::new();
            if opts.allow_transforms {
                for (&(other_id, other_inf), other_vars) in meta.iter().zip(variants.iter()) {
                    if cancel() {
                        return Err("visual search failed: operation cancelled".to_owned());
                    }
                    let mut min_distance = u32::MAX;
                    let mut best_transform = 0usize;
                    for (t, b) in other_vars.iter().enumerate() {
                        let d = (q0[0] ^ b[0]).count_ones() + (q0[1] ^ b[1]).count_ones();
                        if d < min_distance {
                            min_distance = d;
                            best_transform = t;
                            if min_distance == 0 {
                                break;
                            }
                        }
                    }
                    if min_distance <= clamped_radius {
                        cands.push(VisualCandidate {
                            id: other_id,
                            evidence: Comparison {
                                distance: min_distance,
                                right_transform: best_transform,
                                informative: q_inf && other_inf,
                            },
                        });
                    }
                }
            } else {
                for (&(other_id, other_inf), other_vars) in meta.iter().zip(variants.iter()) {
                    if cancel() {
                        return Err("visual search failed: operation cancelled".to_owned());
                    }
                    let b = other_vars[0];
                    let d = (q0[0] ^ b[0]).count_ones() + (q0[1] ^ b[1]).count_ones();
                    if d <= clamped_radius {
                        cands.push(VisualCandidate {
                            id: other_id,
                            evidence: Comparison {
                                distance: d,
                                right_transform: 0,
                                informative: q_inf && other_inf,
                            },
                        });
                    }
                }
            }
            cands.sort_unstable_by_key(|c| (c.evidence.distance, c.id));
            let hits = build_hits(*query_id, &cands);
            let retained = if retain_hits { cands } else { Vec::new() };
            Ok::<_, String>((hits, (*query_id, retained)))
        })
    } else {
        let index = match VisualIndex::new(entries.to_vec(), entries.len(), cancel) {
            Ok(idx) => idx,
            Err(_) if cancel() => return Ok(None),
            Err(e) => return Err(CatalogError::Invalid(format!("visual index failed: {e}"))),
        };
        parallel_collect(entries, cancel, |_, (query_id, fp)| {
            let cands = index
                .search(fp, search_radius, opts.allow_transforms, cancel)
                .map_err(|e| format!("visual search failed: {e}"))?;
            let hits = build_hits(*query_id, &cands);
            let retained = if retain_hits { cands } else { Vec::new() };
            Ok::<_, String>((hits, (*query_id, retained)))
        })
    };
    let mut cached_hits = if retain_hits {
        Some(Vec::with_capacity(per_entry.len()))
    } else {
        None
    };
    for res in per_entry {
        let (hits, entry_cands) = match res {
            Ok(pair) => pair,
            Err(_) if cancel() => return Ok(None),
            Err(e) => return Err(CatalogError::Invalid(e)),
        };
        for (q_id, c_id, dist, ev) in hits {
            insert_edge(edge_map, q_id, c_id, dist, ev);
        }
        if let Some(cache) = cached_hits.as_mut() {
            cache.push(entry_cands);
        }
    }
    Ok(cached_hits.or_else(|| retain_hits.then(Vec::new)))
}

pub(in crate::visual) fn run_phash_lane(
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
    let max_variant = if opts.allow_transforms { 8 } else { 1 };
    let min_color_sim = if opts.phash_radius <= 8 { 80 } else { 72 };
    let max_dhash = (opts.radius.saturating_mul(2) + 12).min(64);
    let edge_ref = &*edge_map;
    let try_push_hit = |hits: &mut Vec<((u64, u64), u32, bool)>,
                        query_id: u64,
                        qrow: &StoredPhashFeatures,
                        vidx: usize,
                        cand_id: u64,
                        other: &StoredPhashFeatures,
                        dist: u32| {
        if cand_id == query_id {
            return;
        }
        let pair = if query_id < cand_id {
            (query_id, cand_id)
        } else {
            (cand_id, query_id)
        };
        if edge_ref.contains_key(&pair) {
            return;
        }
        if color_sig_similarity(&qrow.color_sig, &other.color_sig) < min_color_sim {
            return;
        }
        if let (Some(ha), Some(hb)) = (hash_by_id.get(&pair.0), hash_by_id.get(&pair.1))
            && (!aspect_compatible(ha, hb, opts.allow_transforms)
                || min_dihedral_dhash_distance(ha, hb, opts.allow_transforms) > max_dhash)
        {
            return;
        }
        hits.push((pair, dist, vidx != 0));
    };
    let per_query = if phash_entries.len() <= 4_096 {
        let target_hashes: Vec<u64> = phash_entries.iter().map(|(_, r)| r.variants[0]).collect();
        parallel_collect(&phash_entries, cancel, |_, &(query_id, qrow)| {
            let mut hits = Vec::new();
            for vidx in 0..max_variant {
                let qhash = qrow.variants[vidx];
                if !informative_phash(qhash) {
                    continue;
                }
                for (ti, &thash) in target_hashes.iter().enumerate() {
                    let dist = (qhash ^ thash).count_ones();
                    if dist <= opts.phash_radius {
                        let (cand_id, other) = phash_entries[ti];
                        try_push_hit(&mut hits, query_id, qrow, vidx, cand_id, other, dist);
                    }
                }
            }
            hits
        })
    } else {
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
        parallel_collect(&phash_entries, cancel, |_, &(query_id, qrow)| {
            let mut hits = Vec::new();
            for vidx in 0..max_variant {
                let qhash = qrow.variants[vidx];
                if !informative_phash(qhash) {
                    continue;
                }
                if let Ok(cands) = phash_index.search_with_cancel(qhash, opts.phash_radius, cancel) {
                    for cand in cands {
                        if let Some(other) = by_phash_id.get(&cand.id) {
                            try_push_hit(&mut hits, query_id, qrow, vidx, cand.id, other, cand.distance);
                        }
                    }
                }
            }
            hits
        })
    };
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
