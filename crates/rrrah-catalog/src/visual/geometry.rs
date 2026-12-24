//! Geometric verification, MIH candidate retrieval, piecewise mesh warping,
//! parallel pair workers, and visual/filename comparison helpers.
#![allow(
    clippy::assigning_clones,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::items_after_statements,
    clippy::too_many_lines
)]

use std::sync::atomic::{AtomicUsize, Ordering};

use rrrah_core::MemoryBudget;
use rrrah_dedup::{
    geometry::{
        Correspondence, GeometryPolicy, JointProjectivePolicy, ProjectiveSamplingPolicy,
        verify_projective_sampled_joint_for_domains, verify_reflected_similarity, verify_similarity,
    },
    gradient::{GradientDescriptor, GradientFeature},
    local::Feature,
    piecewise_warp::{PiecewisePolicy, PiecewiseWarp},
    triangulation::{TriangulationPolicy, triangulate_targets},
};

use super::{
    MatchEvidence, StoredVisualHash,
    codec::{FastBuildHasher, FastHashMap, FastHashSet},
};
use crate::AssetRecord;

pub(super) fn color_sig_similarity(a: &[u8; 24], b: &[u8; 24]) -> u8 {
    let l1: u32 = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| u32::from(x.abs_diff(y)))
        .sum();
    u8::try_from(100_u32.saturating_sub(l1.saturating_mul(100) / 1530)).unwrap_or(0)
}

pub(super) fn visual_rgb_dist(a: &StoredVisualHash, b: &StoredVisualHash) -> f64 {
    let dr = a.mean_linear_rgb[0] - b.mean_linear_rgb[0];
    let dg = a.mean_linear_rgb[1] - b.mean_linear_rgb[1];
    let db = a.mean_linear_rgb[2] - b.mean_linear_rgb[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

pub(super) fn aspect_compatible(a: &StoredVisualHash, b: &StoredVisualHash, allow_transforms: bool) -> bool {
    if a.width == 0 || a.height == 0 || b.width == 0 || b.height == 0 {
        return true;
    }
    let ar_a = f64::from(a.width) / f64::from(a.height);
    let ar_b = f64::from(b.width) / f64::from(b.height);
    if (ar_a / ar_b).ln().abs() <= 0.22 {
        return true;
    }
    allow_transforms && (ar_a * ar_b).ln().abs() <= 0.22
}

pub(super) fn min_dihedral_dhash_distance(
    a: &StoredVisualHash,
    b: &StoredVisualHash,
    allow_transforms: bool,
) -> u32 {
    let max_variant = if allow_transforms { 8 } else { 1 };
    let mut best = u32::MAX;
    for variant in &b.variants[..max_variant] {
        let mut d = 0u32;
        for (wa, wb) in a.variants[0].iter().zip(variant.iter()) {
            d += (wa ^ wb).count_ones();
        }
        best = best.min(d);
    }
    best
}

fn asset_extension_upper(asset: &AssetRecord) -> Option<String> {
    let name = asset
        .original_filename
        .as_deref()
        .filter(|s| s.contains('.'))
        .unwrap_or(&asset.rel_path);
    let (_, ext) = name.rsplit_once('.')?;
    let trimmed = ext.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_uppercase())
}

pub(super) fn is_raw_asset(asset: &AssetRecord) -> bool {
    matches!(
        asset_extension_upper(asset).as_deref(),
        Some("CR3" | "CR2" | "DNG" | "NEF" | "ARW" | "RAF" | "ORF" | "RW2" | "PEF" | "SRW" | "RAW")
    )
}

pub(super) fn parent_dir_str(rel_path: &str) -> &str {
    match rel_path.rsplit_once('/') {
        Some((parent, _)) => parent,
        None => "",
    }
}

pub(super) fn normalize_filename_stem(asset: &AssetRecord) -> Option<String> {
    let raw_name = asset
        .original_filename
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| asset.rel_path.rsplit('/').next())?;
    let stem = raw_name
        .rsplit_once('.')
        .map_or(raw_name, |(base, _)| base)
        .to_ascii_lowercase();
    let mut cleaned = stem.trim().to_owned();
    const SUFFIXES: [&str; 22] = [
        " copy",
        "_copy",
        "-copy",
        "_edit",
        "_edited",
        "-edit",
        "_small",
        "_web",
        "_export",
        "_thumb",
        "_compressed",
        "_hdr",
        "-1",
        "-2",
        " (1)",
        " (2)",
        " (3)",
        " (4)",
        " (5)",
        " (6)",
        " (7)",
        " (8)",
    ];
    loop {
        let mut stripped = false;
        for suffix in SUFFIXES {
            if let Some(prefix) = cleaned.strip_suffix(suffix) {
                cleaned = prefix.trim_end().to_owned();
                stripped = true;
                break;
            }
        }
        if !stripped && let Some(prefix) = cleaned.strip_suffix(" (9)") {
            cleaned = prefix.trim_end().to_owned();
            stripped = true;
        }
        if !stripped {
            break;
        }
    }
    (cleaned.len() >= 4).then_some(cleaned)
}

pub(super) fn valid_grad_unit(d: &GradientDescriptor) -> bool {
    d.0.iter().all(|v| v.is_finite() && *v >= 0.0)
        && (d.0.iter().map(|v| v * v).sum::<f64>() - 1.0).abs() <= 1e-6
}

pub(super) fn features_domain(features: &[Feature]) -> (u32, u32) {
    let mut max_x = 0.0_f64;
    let mut max_y = 0.0_f64;
    for f in features {
        if f.position[0].is_finite() {
            max_x = max_x.max(f.position[0]);
        }
        if f.position[1].is_finite() {
            max_y = max_y.max(f.position[1]);
        }
    }
    let w = (max_x.ceil() as u32).saturating_add(4).max(32);
    let h = (max_y.ceil() as u32).saturating_add(4).max(32);
    (w, h)
}

pub(super) fn gradient_features_domain(features: &[GradientFeature]) -> (u32, u32) {
    let mut max_x = 0.0_f64;
    let mut max_y = 0.0_f64;
    for f in features {
        if f.position[0].is_finite() {
            max_x = max_x.max(f.position[0]);
        }
        if f.position[1].is_finite() {
            max_y = max_y.max(f.position[1]);
        }
    }
    let w = (max_x.ceil() as u32).saturating_add(4).max(32);
    let h = (max_y.ceil() as u32).saturating_add(4).max(32);
    (w, h)
}

pub(super) fn dedup_corrs(corrs: Vec<Correspondence>, max_points: usize) -> Vec<Correspondence> {
    let cap = corrs.len().min(max_points);
    let mut seen_src = FastHashSet::with_capacity_and_hasher(cap, FastBuildHasher);
    let mut seen_dst = FastHashSet::with_capacity_and_hasher(cap, FastBuildHasher);
    corrs
        .into_iter()
        .filter(|c| {
            seen_src.insert((c.source[0].to_bits(), c.source[1].to_bits()))
                && seen_dst.insert((c.target[0].to_bits(), c.target[1].to_bits()))
        })
        .take(max_points)
        .collect()
}

pub(super) fn verify_corrs_geometry(
    corrs: Vec<Correspondence>,
    geom_policy: GeometryPolicy,
    allow_reflected: bool,
    domains: Option<((u32, u32), (u32, u32))>,
    cancel: &impl Fn() -> bool,
) -> Option<(usize, bool, bool)> {
    if cancel() || corrs.len() < geom_policy.min_inliers {
        return None;
    }
    let deduped = dedup_corrs(corrs, geom_policy.max_points);
    if deduped.len() < geom_policy.min_inliers {
        return None;
    }
    if let Ok(Some(geom)) = verify_similarity(&deduped, geom_policy, cancel)
        && geom.inliers.len() >= geom_policy.min_inliers
    {
        let scale = geom.transform.a.hypot(geom.transform.b);
        if scale.is_finite() && (0.25..=4.0).contains(&scale) {
            return Some((geom.inliers.len(), false, false));
        }
    }
    if allow_reflected
        && !cancel()
        && let Ok(Some(geom)) = verify_reflected_similarity(&deduped, geom_policy, cancel)
        && geom.similarity.inliers.len() >= geom_policy.min_inliers.max(8)
    {
        let scale = geom.similarity.transform.a.hypot(geom.similarity.transform.b);
        if scale.is_finite() && (0.25..=4.0).contains(&scale) {
            return Some((geom.similarity.inliers.len(), true, false));
        }
    }
    let proj_min = geom_policy.min_inliers.max(10);
    if !cancel() && deduped.len() >= proj_min {
        let sampling = ProjectiveSamplingPolicy {
            trials: 256,
            seed: 0x9e37_79b9_7f4a_7c15,
        };
        let (src_dom, dst_dom) =
            domains.unwrap_or((corr_domain(&deduped, false), corr_domain(&deduped, true)));
        let joint_policy = JointProjectivePolicy {
            target: GeometryPolicy {
                min_inliers: proj_min,
                ..geom_policy
            },
            source_tolerance: geom_policy.tolerance,
            maximum_projection_checks: (geom_policy.max_points as u64) * 2 * 257,
        };
        if let Ok(Some(proj)) = verify_projective_sampled_joint_for_domains(
            &deduped,
            joint_policy,
            sampling,
            src_dom,
            dst_dom,
            cancel,
        ) && proj.inliers.len() >= proj_min
        {
            return Some((proj.inliers.len(), false, true));
        }
    }
    None
}

fn corr_domain(corrs: &[Correspondence], target: bool) -> (u32, u32) {
    let mut max_x = 0.0_f64;
    let mut max_y = 0.0_f64;
    for c in corrs {
        let p = if target { c.target } else { c.source };
        if p[0].is_finite() {
            max_x = max_x.max(p[0]);
        }
        if p[1].is_finite() {
            max_y = max_y.max(p[1]);
        }
    }
    let w = (max_x.ceil() as u32).saturating_add(4).max(32);
    let h = (max_y.ceil() as u32).saturating_add(4).max(32);
    (w, h)
}

fn triangle_twice_area(tri: [[f64; 2]; 3]) -> f64 {
    ((tri[1][0] - tri[0][0]) * (tri[2][1] - tri[0][1]) - (tri[1][1] - tri[0][1]) * (tri[2][0] - tri[0][0]))
        .abs()
}

pub(super) fn verify_piecewise_corrs(
    corrs: &[Correspondence],
    src_dom: (u32, u32),
    dst_dom: (u32, u32),
    cancel: &impl Fn() -> bool,
) -> Option<usize> {
    let pts: Vec<Correspondence> = corrs
        .iter()
        .copied()
        .filter(|c| {
            c.source[0] >= 0.0
                && c.source[1] >= 0.0
                && c.source[0] < f64::from(src_dom.0)
                && c.source[1] < f64::from(src_dom.1)
                && c.target[0] >= 0.0
                && c.target[1] >= 0.0
                && c.target[0] < f64::from(dst_dom.0)
                && c.target[1] < f64::from(dst_dom.1)
        })
        .take(32)
        .collect();
    if pts.len() < 12 {
        return None;
    }
    let budget = MemoryBudget::new(2 * 1024 * 1024);
    let faces = triangulate_targets(
        &pts,
        dst_dom,
        TriangulationPolicy {
            maximum_points: 32,
            maximum_triangles: 128,
            maximum_predicate_tests: 50_000,
        },
        &budget,
        cancel,
    )
    .ok()?;
    let warp = PiecewiseWarp::from_triangles(
        &pts,
        &faces,
        src_dom,
        dst_dom,
        PiecewisePolicy {
            maximum_points: 32,
            maximum_triangles: 128,
            maximum_pair_tests: 32_768,
            minimum_twice_area: 16.0,
        },
        &budget,
        cancel,
    )
    .ok()?;
    let tris = warp.triangles();
    if tris.len() < 8 {
        return None;
    }
    let mut min_ratio = f64::INFINITY;
    let mut max_ratio = 0.0_f64;
    for t in tris {
        let sa = triangle_twice_area(t.source);
        let da = triangle_twice_area(t.target);
        if sa <= 1.0 || da <= 1.0 {
            return None;
        }
        let ratio = da / sa;
        if !(0.40..=2.5).contains(&ratio) {
            return None;
        }
        min_ratio = min_ratio.min(ratio);
        max_ratio = max_ratio.max(ratio);
    }
    if min_ratio <= 0.0 || max_ratio / min_ratio > 2.0 {
        return None;
    }
    Some(pts.len())
}

/// 16-band Multi-Index Hashing (MIH) candidate retriever over 256-bit BRIEF descriptors.
/// Processes one 16-bit band at a time so memory stays O(N) (< 15 MB) even for large libraries.
pub(super) fn mih_brief_candidate_pairs(
    feature_docs: &[(u64, &[Feature])],
    allow_transforms: bool,
    min_votes: u16,
    max_pairs: usize,
    cancel: &(impl Fn() -> bool + Sync),
) -> Vec<(u64, u64)> {
    const MIH_FEATURES_PER_DOC: usize = 48;
    const MIH_MAX_BUCKET_DOCS: usize = 64;

    if feature_docs.len() < 2 || max_pairs == 0 || cancel() {
        return Vec::new();
    }

    #[inline]
    fn band_16(desc: &[u64; 4], band: usize) -> u16 {
        let word = desc[band / 4];
        ((word >> ((band % 4) * 16)) & 0xFFFF) as u16
    }

    const NO_DOC: u32 = 0x00FF_FFFF;

    struct BandCsr {
        state: Vec<u32>,
        offsets: Vec<u32>,
        used_codes: Vec<u16>,
        compact_entries: Vec<u32>,
        wide_entries: Vec<(u16, u32)>,
        flat_docs: Vec<u32>,
        compact: bool,
    }

    impl BandCsr {
        fn new(doc_count: usize, allow_transforms: bool) -> Self {
            assert!(
                doc_count < NO_DOC as usize,
                "doc_count exceeds 24-bit BandCsr limit"
            );
            let cap = doc_count
                .saturating_mul(if allow_transforms { 32 } else { 12 })
                .min(262_144);
            let compact = u16::try_from(doc_count).is_ok();
            Self {
                state: vec![NO_DOC; 65_536],
                offsets: vec![u32::MAX; 65_536],
                used_codes: Vec::with_capacity(16_384),
                compact_entries: if compact {
                    Vec::with_capacity(cap)
                } else {
                    Vec::new()
                },
                wide_entries: if compact {
                    Vec::new()
                } else {
                    Vec::with_capacity(cap)
                },
                flat_docs: Vec::new(),
                compact,
            }
        }

        fn process_band(
            &mut self,
            band: usize,
            feature_docs: &[(u64, &[Feature])],
            allow_transforms: bool,
            mut emit_bucket: impl FnMut(&[u32]),
        ) {
            for (doc_idx, (_doc_id, feats)) in feature_docs.iter().enumerate() {
                let d = doc_idx as u32;
                let mut push_code = |code: u16| {
                    let c = usize::from(code);
                    let st = self.state[c];
                    if (st & NO_DOC) == d {
                        return;
                    }
                    let cnt = st >> 24;
                    if cnt == 0 {
                        self.used_codes.push(code);
                    }
                    if cnt <= MIH_MAX_BUCKET_DOCS as u32 {
                        self.state[c] = ((cnt + 1) << 24) | d;
                        if cnt < MIH_MAX_BUCKET_DOCS as u32 {
                            if self.compact {
                                self.compact_entries.push((u32::from(code) << 16) | d);
                            } else {
                                self.wide_entries.push((code, d));
                            }
                        }
                    } else {
                        self.state[c] = (cnt << 24) | d;
                    }
                };
                for feat in feats.iter().take(MIH_FEATURES_PER_DOC) {
                    push_code(band_16(&feat.descriptor, band));
                    if allow_transforms {
                        for qt in &feat.quarter_turns {
                            push_code(band_16(qt, band));
                        }
                    }
                }
            }

            let mut total_valid = 0_u32;
            for &code in &self.used_codes {
                let c = usize::from(code);
                let cnt = self.state[c] >> 24;
                if (2..=MIH_MAX_BUCKET_DOCS as u32).contains(&cnt) {
                    self.offsets[c] = total_valid;
                    total_valid += cnt;
                } else {
                    self.offsets[c] = u32::MAX;
                }
            }
            if total_valid > 0 {
                self.flat_docs.resize(total_valid as usize, 0);
                if self.compact {
                    for &packed in &self.compact_entries {
                        let c = (packed >> 16) as usize;
                        let pos = self.offsets[c];
                        if pos != u32::MAX {
                            self.flat_docs[pos as usize] = packed & 0xFFFF;
                            self.offsets[c] = pos + 1;
                        }
                    }
                } else {
                    for &(code, d) in &self.wide_entries {
                        let c = usize::from(code);
                        let pos = self.offsets[c];
                        if pos != u32::MAX {
                            self.flat_docs[pos as usize] = d;
                            self.offsets[c] = pos + 1;
                        }
                    }
                }
                for &code in &self.used_codes {
                    let c = usize::from(code);
                    let end = self.offsets[c];
                    if end != u32::MAX {
                        let cnt = (self.state[c] >> 24) as usize;
                        let start = (end as usize) - cnt;
                        emit_bucket(&self.flat_docs[start..end as usize]);
                    }
                }
            }
            for code in self.used_codes.drain(..) {
                self.state[usize::from(code)] = NO_DOC;
            }
            self.compact_entries.clear();
            self.wide_entries.clear();
        }
    }

    const MIH_DENSE_LIMIT: usize = 4_096;

    let n = feature_docs.len();
    let use_dense = n <= MIH_DENSE_LIMIT;

    let mut row_starts = if use_dense {
        let mut starts = Vec::with_capacity(n + 1);
        let mut acc = 0usize;
        for a in 0..n {
            starts.push(acc);
            acc += n - 1 - a;
        }
        starts.push(acc);
        starts
    } else {
        Vec::new()
    };
    let total_dense_pairs = row_starts.last().copied().unwrap_or(0);
    let mut dense_votes: Vec<u16> = Vec::new();
    let mut pair_votes: FastHashMap<u64, u16> = FastHashMap::with_capacity_and_hasher(0, FastBuildHasher);

    if use_dense && n >= 64 {
        let workers = std::thread::available_parallelism().map_or(2, |c| (c.get() / 2).clamp(2, 4));
        let bands: [usize; 16] = std::array::from_fn(|i| i);
        let chunk_len = bands.len().div_ceil(workers).max(1);
        let row_starts_ref = &row_starts;
        let parts: Vec<Option<Vec<u16>>> = std::thread::scope(|scope| {
            let handles: Vec<_> = bands
                .chunks(chunk_len)
                .map(|band_slice| {
                    scope.spawn(move || {
                        let mut csr = BandCsr::new(n, allow_transforms);
                        let mut local_votes = vec![0_u16; total_dense_pairs];
                        for &band in band_slice {
                            if cancel() {
                                return None;
                            }
                            csr.process_band(band, feature_docs, allow_transforms, |bucket| {
                                for i in 0..bucket.len() {
                                    let a = bucket[i] as usize;
                                    let base = a + 1;
                                    let row = &mut local_votes[row_starts_ref[a]..row_starts_ref[a + 1]];
                                    for &b_u32 in &bucket[i + 1..] {
                                        let idx = (b_u32 as usize) - base;
                                        row[idx] = row[idx].saturating_add(1);
                                    }
                                }
                            });
                        }
                        Some(local_votes)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        if cancel() || parts.iter().any(Option::is_none) {
            return Vec::new();
        }
        let mut iter = parts.into_iter().flatten();
        if let Some(first) = iter.next() {
            dense_votes = first;
            for part in iter {
                for (dst, &v) in dense_votes.iter_mut().zip(part.iter()) {
                    *dst = dst.saturating_add(v);
                }
            }
        }
    } else if use_dense {
        dense_votes = vec![0; total_dense_pairs];
        let mut csr = BandCsr::new(n, allow_transforms);
        for band in 0..16 {
            if cancel() {
                return Vec::new();
            }
            csr.process_band(band, feature_docs, allow_transforms, |bucket| {
                for i in 0..bucket.len() {
                    let a = bucket[i] as usize;
                    let base = a + 1;
                    let row = &mut dense_votes[row_starts[a]..row_starts[a + 1]];
                    for &b_u32 in &bucket[i + 1..] {
                        let idx = (b_u32 as usize) - base;
                        row[idx] = row[idx].saturating_add(1);
                    }
                }
            });
        }
    } else {
        let mut csr = BandCsr::new(n, allow_transforms);
        for band in 0..16 {
            if cancel() {
                return Vec::new();
            }
            csr.process_band(band, feature_docs, allow_transforms, |bucket| {
                for i in 0..bucket.len() {
                    let a_hi = u64::from(bucket[i]) << 32;
                    for &b in &bucket[i + 1..] {
                        *pair_votes.entry(a_hi | u64::from(b)).or_insert(0) += 1;
                    }
                }
            });
        }
    }
    let _ = &mut row_starts;

    if cancel() {
        return Vec::new();
    }

    let min_v = min_votes.max(2);
    let mut hist = [0usize; 65];
    if use_dense {
        for &v in &dense_votes {
            if v >= 2 {
                hist[usize::from(v.min(64))] += 1;
            }
        }
    } else {
        if pair_votes.is_empty() {
            return Vec::new();
        }
        for &v in pair_votes.values() {
            if v >= 2 {
                hist[usize::from(v.min(64))] += 1;
            }
        }
    }

    let total_strong: usize = hist[usize::from(min_v.min(64))..].iter().sum();
    if total_strong == 0 && (min_v <= 2 || hist[2..usize::from(min_v.min(64))].iter().all(|&c| c == 0)) {
        return Vec::new();
    }

    let strong_cutoff: u16 = if total_strong <= max_pairs {
        min_v
    } else {
        let mut acc = 0usize;
        let mut cutoff = 64u16;
        let min_idx = usize::from(min_v.min(64));
        for v in (min_idx..=64).rev() {
            acc += hist[v];
            if acc >= max_pairs {
                cutoff = v as u16;
                break;
            }
        }
        cutoff
    };

    let need_weak = total_strong < 128 && total_strong < max_pairs && min_v > 2;
    let weak_cap = if need_weak {
        max_pairs.saturating_sub(total_strong)
    } else {
        0
    };
    let weak_cutoff: u16 = if need_weak {
        let min_idx = usize::from(min_v.min(64));
        let total_weak: usize = hist[2..min_idx].iter().sum();
        if total_weak == 0 {
            u16::MAX
        } else if total_weak <= weak_cap {
            2
        } else {
            let mut acc = 0usize;
            let mut cutoff = 2u16;
            for v in (2..min_idx).rev() {
                acc += hist[v];
                if acc >= weak_cap {
                    cutoff = v as u16;
                    break;
                }
            }
            cutoff
        }
    } else {
        u16::MAX
    };

    let mut strong: Vec<(u16, u64, u64)> =
        Vec::with_capacity(total_strong.min(max_pairs.saturating_mul(2).max(1024)));
    let mut weak: Vec<(u16, u64, u64)> = if need_weak && weak_cutoff < min_v {
        Vec::with_capacity(weak_cap.min(4096))
    } else {
        Vec::new()
    };

    if use_dense {
        let min_collect = if need_weak && weak_cutoff < min_v {
            weak_cutoff
        } else {
            strong_cutoff
        };
        for a in 0..n {
            let doc_a = feature_docs[a].0;
            let row = &dense_votes[row_starts[a]..row_starts[a + 1]];
            for (offset, &votes) in row.iter().enumerate() {
                if votes < min_collect {
                    continue;
                }
                let doc_b = feature_docs[a + 1 + offset].0;
                if votes >= strong_cutoff {
                    strong.push((votes, doc_a, doc_b));
                } else if need_weak && votes < min_v && votes >= weak_cutoff {
                    weak.push((votes, doc_a, doc_b));
                }
            }
        }
    } else {
        for (packed, votes) in pair_votes {
            if votes >= strong_cutoff {
                let a = (packed >> 32) as usize;
                let b = (packed & 0xFFFF_FFFF) as usize;
                strong.push((votes, feature_docs[a].0, feature_docs[b].0));
            } else if need_weak && votes >= weak_cutoff && votes < min_v {
                let a = (packed >> 32) as usize;
                let b = (packed & 0xFFFF_FFFF) as usize;
                weak.push((votes, feature_docs[a].0, feature_docs[b].0));
            }
        }
    }

    let sort_desc = |x: &(u16, u64, u64), y: &(u16, u64, u64)| {
        y.0.cmp(&x.0)
            .then_with(|| x.1.cmp(&y.1))
            .then_with(|| x.2.cmp(&y.2))
    };
    if strong.len() > max_pairs {
        strong.select_nth_unstable_by(max_pairs, sort_desc);
        strong.truncate(max_pairs);
    }
    strong.sort_unstable_by(sort_desc);
    let mut out: Vec<(u64, u64)> = strong.into_iter().map(|(_, a, b)| (a, b)).collect();
    if out.len() < 128 && out.len() < max_pairs && !weak.is_empty() {
        let remaining = max_pairs.saturating_sub(out.len());
        if weak.len() > remaining {
            weak.select_nth_unstable_by(remaining, sort_desc);
            weak.truncate(remaining);
        }
        weak.sort_unstable_by(sort_desc);
        out.extend(weak.into_iter().map(|(_, a, b)| (a, b)));
    }
    out
}

pub(super) fn parallel_collect<T, R, F>(items: &[T], cancel: &(impl Fn() -> bool + Sync), f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(usize, &T) -> R + Sync,
{
    if items.is_empty() || cancel() {
        return Vec::new();
    }
    if items.len() < 32 {
        return items
            .iter()
            .enumerate()
            .take_while(|_| !cancel())
            .map(|(i, item)| f(i, item))
            .collect();
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .clamp(2, 8)
        .min(items.len());
    let chunk_size = items.len().div_ceil(workers).max(1);
    let chunks: Vec<Vec<R>> = std::thread::scope(|scope| {
        let f_ref = &f;
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .enumerate()
            .map(|(ci, chunk)| {
                let base = ci * chunk_size;
                scope.spawn(move || {
                    let mut local = Vec::with_capacity(chunk.len());
                    for (offset, item) in chunk.iter().enumerate() {
                        if cancel() {
                            break;
                        }
                        local.push(f_ref(base + offset, item));
                    }
                    local
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let total: usize = chunks.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for mut chunk in chunks {
        out.append(&mut chunk);
    }
    out
}

pub(super) fn verify_pairs_parallel<F>(
    pairs: &[(u64, u64)],
    cancel: &(impl Fn() -> bool + Sync),
    verify: F,
) -> Vec<(u64, u64, u32, MatchEvidence)>
where
    F: Fn(u64, u64) -> Option<(u32, MatchEvidence)> + Sync,
{
    if pairs.is_empty() || cancel() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .clamp(1, 8)
        .min(pairs.len());
    let next = AtomicUsize::new(0);
    let per_worker: Vec<Vec<(u64, u64, u32, MatchEvidence)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    if cancel() {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(left_id, right_id)) = pairs.get(idx) else {
                        break;
                    };
                    if let Some((sort_dist, evidence)) = verify(left_id, right_id) {
                        local.push((left_id, right_id, sort_dist, evidence));
                    }
                }
                local
            }));
        }
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    per_worker.into_iter().flatten().collect()
}
