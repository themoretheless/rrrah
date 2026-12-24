//! Complete-link clustering and evidence ranking for similarity groups.
#![allow(clippy::cast_sign_loss, clippy::match_same_arms, clippy::too_many_lines)]

use rrrah_dedup::groups::{GroupBudget, Pair, complete_link_groups};

use super::EdgeMap;
use crate::{
    AssetRecord, CatalogError,
    visual::{
        MatchEvidence, SimilarGroup,
        codec::{FastHashMap, FastHashSet},
    },
};

pub(in crate::visual) fn cluster_and_rank_groups(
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
