//! Native corner/BRIEF primitives with separate quarter-turn and oriented
//! recipes. Geometric correspondences remain candidates; continuous scale
//! normalization and broad real-image qualification remain separate work.
use crate::{geometry::Correspondence, linear::LinearRgbaView};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureRecipe {
    QuarterTurnBriefV1,
    OrientedBriefV1,
    OrientedScaleBriefV1,
    RankOrientedScaleBriefV1,
}
impl FeatureRecipe {
    pub(crate) fn has_scale_variants(self) -> bool {
        matches!(self, Self::OrientedScaleBriefV1 | Self::RankOrientedScaleBriefV1)
    }
}
#[derive(Debug, Clone, Copy)]
pub struct Feature {
    pub recipe: FeatureRecipe,
    pub position: [f64; 2],
    pub descriptor: [u64; 4],
    /// Additional recipe-specific variants: quarter turns for legacy BRIEF,
    /// repeated orientation for `OrientedBriefV1`, patch scales for scale BRIEF.
    pub quarter_turns: [[u64; 4]; 3],
}
#[derive(Debug, Clone, Copy)]
pub struct LocalPolicy {
    pub max_pixels: u64,
    pub max_candidates: usize,
    pub max_features: usize,
    pub minimum_corner_score: f64,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocalError {
    #[error("invalid feature policy or coordinates")]
    Invalid,
    #[error("native gradient candidates require opaque sampled pixels")]
    UnsupportedPixels,
    #[error("local feature extraction/matching exceeds supplied budget")]
    Budget,
    #[error("local feature extraction/matching cancelled")]
    Cancelled,
}

/// Extract deterministic strongest nonmax-suppressed corners and 256-bit BRIEF.
/// Quarter-turn patch variants are evaluated during matching.
/// Gray values are premultiplied linear-light luminance, with no HDR clipping.
/// Feature limit is an explicit top-response sampling policy, not exhaustive
/// detection. Arbitrary-angle and scale compensation are not yet implemented.
///
/// # Errors
/// Returns invalid policy, allocation/pixel/candidate budgets or cancellation.
pub fn extract(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    extract_selected(image, policy, None, &cancel)
}

fn validate_grid(grid: Option<(usize, usize, usize)>, max_features: usize) -> Result<(), LocalError> {
    if let Some((columns, rows, max_per_cell)) = grid {
        if columns == 0 || rows == 0 || max_per_cell == 0 {
            return Err(LocalError::Invalid);
        }
        let cells = columns.checked_mul(rows).ok_or(LocalError::Budget)?;
        if cells > max_features {
            return Err(LocalError::Budget);
        }
    }
    Ok(())
}

/// Native corner/BRIEF extraction with an independent quota per spatial cell.
/// Uses the same score ordering and suppression as `extract`; it performs no
/// orientation reassignment. Grid admission precedes image allocation.
///
/// # Errors
/// Invalid grid/policy, pixel/candidate/feature budgets or cancellation.
pub fn extract_spatial(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    columns: usize,
    rows: usize,
    max_per_cell: usize,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    validate_grid(Some((columns, rows, max_per_cell)), policy.max_features)?;
    extract_selected(image, policy, Some((columns, rows, max_per_cell)), &cancel)
}

/// Spatial quotas bound how many strong corners one region can contribute.
/// Cells are normalized to image dimensions; source coordinates and BRIEF
/// semantics are unchanged. Geometry/pixels must still confirm candidates.
///
/// # Errors
/// Invalid grid/threshold, pixel/candidate/feature budgets or cancellation.
pub fn extract_spatial_oriented(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    columns: usize,
    rows: usize,
    max_per_cell: usize,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    validate_grid(Some((columns, rows, max_per_cell)), policy.max_features)?;
    let (gray, w, h, selected) =
        detect_corners_with_gray(image, policy, Some((columns, rows, max_per_cell)), &cancel, false)?;
    oriented_from_corners(
        &gray,
        w,
        h,
        &selected,
        &[0.75, 1.0, 1.25, 1.5],
        FeatureRecipe::OrientedScaleBriefV1,
        &cancel,
    )
}

pub(crate) fn detect_corners_with_gray_and_opacity(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    grid: Option<(usize, usize, usize)>,
    cancel: &impl Fn() -> bool,
) -> Result<(Vec<f64>, usize, usize, Vec<(usize, usize)>, bool), LocalError> {
    detect_corners_with_gray_inner(image, policy, grid, cancel, false)
}

pub(crate) fn extract_multiscale_oriented_from_gray(
    gray: &[f64],
    w: usize,
    h: usize,
    policy: LocalPolicy,
    recipe: FeatureRecipe,
    cancel: &impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    if !policy.minimum_corner_score.is_finite() || policy.minimum_corner_score < 0.0 {
        return Err(LocalError::Invalid);
    }
    let selected = detect_corners_from_gray(gray, w, h, policy, None, cancel)?;
    oriented_from_corners(gray, w, h, &selected, &[0.75, 1.0, 1.25, 1.5], recipe, cancel)
}

// Grow detector buffers fallibly, requesting no more elements than the
// admitted count. An allocation failure discards the extraction result.
pub(crate) fn reserve_slot<T>(items: &mut Vec<T>, limit: usize) -> Result<(), LocalError> {
    if items.len() >= limit {
        return Err(LocalError::Budget);
    }
    if items.len() == items.capacity() {
        let next = items.capacity().saturating_mul(2).max(4).min(limit);
        items
            .try_reserve_exact(next - items.len())
            .map_err(|_| LocalError::Budget)?;
    }
    Ok(())
}

fn extract_selected(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    grid: Option<(usize, usize, usize)>,
    cancel: &impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    let (gray, w, _h, selected) = detect_corners_with_gray(image, policy, grid, cancel, false)?;
    let mut features = Vec::new();
    features
        .try_reserve_exact(selected.len())
        .map_err(|_| LocalError::Budget)?;
    for (x, y) in selected {
        let variants = descriptors(&gray, w, x, y, cancel)?;
        features.push(Feature {
            recipe: FeatureRecipe::QuarterTurnBriefV1,
            position: [
                f64::from(u32::try_from(x).map_err(|_| LocalError::Invalid)?),
                f64::from(u32::try_from(y).map_err(|_| LocalError::Invalid)?),
            ],
            descriptor: variants[0],
            quarter_turns: [variants[1], variants[2], variants[3]],
        });
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(features)
}

fn detect_corners_with_gray(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    grid: Option<(usize, usize, usize)>,
    cancel: &impl Fn() -> bool,
    reflected: bool,
) -> Result<(Vec<f64>, usize, usize, Vec<(usize, usize)>), LocalError> {
    let (gray, w, h, selected, _all_opaque) =
        detect_corners_with_gray_inner(image, policy, grid, cancel, reflected)?;
    Ok((gray, w, h, selected))
}

fn detect_corners_with_gray_inner(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    grid: Option<(usize, usize, usize)>,
    cancel: &impl Fn() -> bool,
    reflected: bool,
) -> Result<(Vec<f64>, usize, usize, Vec<(usize, usize)>, bool), LocalError> {
    validate_grid(grid, policy.max_features)?;
    if !policy.minimum_corner_score.is_finite() || policy.minimum_corner_score < 0.0 {
        return Err(LocalError::Invalid);
    }
    let (width, height) = image.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels > policy.max_pixels {
        return Err(LocalError::Budget);
    }
    let length = usize::try_from(pixels).map_err(|_| LocalError::Budget)?;
    let samples = image.samples_rgba();
    if samples.len() != length {
        return Err(LocalError::Invalid);
    }
    let mut gray = Vec::new();
    gray.try_reserve_exact(length).map_err(|_| LocalError::Budget)?;
    let w = usize::try_from(width).map_err(|_| LocalError::Budget)?;
    let h = usize::try_from(height).map_err(|_| LocalError::Budget)?;
    let mut all_opaque = true;
    if !reflected {
        for raw in samples {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let p = LinearRgbaView::canonical_rgba(raw);
            if p[3].to_bits() != 1.0_f32.to_bits() {
                all_opaque = false;
            }
            gray.push(
                (f64::from(p[0]) * 0.2126 + f64::from(p[1]) * 0.7152 + f64::from(p[2]) * 0.0722)
                    * f64::from(p[3]),
            );
        }
    } else {
        for row in samples.chunks_exact(w) {
            for raw in row.iter().rev() {
                if cancel() {
                    return Err(LocalError::Cancelled);
                }
                let p = LinearRgbaView::canonical_rgba(raw);
                if p[3].to_bits() != 1.0_f32.to_bits() {
                    all_opaque = false;
                }
                gray.push(
                    (f64::from(p[0]) * 0.2126 + f64::from(p[1]) * 0.7152 + f64::from(p[2]) * 0.0722)
                        * f64::from(p[3]),
                );
            }
        }
    }
    let selected = detect_corners_from_gray(&gray, w, h, policy, grid, cancel)?;
    Ok((gray, w, h, selected, all_opaque))
}

fn fill_hsum_row(gray: &[f64], w: usize, sy: usize, hsum_dst: &mut [[f64; 3]]) {
    let row = sy * w;
    let prev_row = (sy - 1) * w;
    let next_row = (sy + 1) * w;
    let grad_at = |sx: usize| {
        let gx = (gray[row + sx + 1] - gray[row + sx - 1]) * 0.5;
        let gy = (gray[next_row + sx] - gray[prev_row + sx]) * 0.5;
        [gx * gx, gy * gy, gx * gy]
    };
    let mut g0 = grad_at(9);
    let mut g1 = grad_at(10);
    for (offset, dst) in hsum_dst.iter_mut().enumerate() {
        let g2 = grad_at(11 + offset);
        *dst = [
            g0[0] + g1[0] + g2[0],
            g0[1] + g1[1] + g2[1],
            g0[2] + g1[2] + g2[2],
        ];
        g0 = g1;
        g1 = g2;
    }
}

#[allow(clippy::too_many_lines)] // Keep detector scores, suppression and spatial admission together.
fn detect_corners_from_gray(
    gray: &[f64],
    w: usize,
    h: usize,
    policy: LocalPolicy,
    grid: Option<(usize, usize, usize)>,
    cancel: &impl Fn() -> bool,
) -> Result<Vec<(usize, usize)>, LocalError> {
    let _ = u32::try_from(w).map_err(|_| LocalError::Budget)?;
    let _ = u32::try_from(h).map_err(|_| LocalError::Budget)?;
    let mut corners: Vec<(u64, u32, u32)> = Vec::new();
    if w > 20 && h > 20 {
        let inner_w = w - 20;
        let reserve_cap = (inner_w.saturating_mul(h - 20) / 4)
            .min(policy.max_candidates)
            .min(16_384);
        if reserve_cap > 0 {
            corners
                .try_reserve_exact(reserve_cap)
                .map_err(|_| LocalError::Budget)?;
        }
        let mut hsum0 = Vec::new();
        hsum0.try_reserve_exact(inner_w).map_err(|_| LocalError::Budget)?;
        hsum0.resize(inner_w, [0.0_f64; 3]);
        let mut hsum1 = Vec::new();
        hsum1.try_reserve_exact(inner_w).map_err(|_| LocalError::Budget)?;
        hsum1.resize(inner_w, [0.0_f64; 3]);
        let mut hsum2 = Vec::new();
        hsum2.try_reserve_exact(inner_w).map_err(|_| LocalError::Budget)?;
        hsum2.resize(inner_w, [0.0_f64; 3]);
        let mut hsum = [hsum0, hsum1, hsum2];

        fill_hsum_row(gray, w, 9, &mut hsum[9 % 3]);
        fill_hsum_row(gray, w, 10, &mut hsum[10 % 3]);

        let score_limit_2 = 2.0 * policy.minimum_corner_score;
        for y in 10..h - 10 {
            fill_hsum_row(gray, w, y + 1, &mut hsum[(y + 1) % 3]);
            let r0 = &hsum[(y - 1) % 3];
            let r1 = &hsum[y % 3];
            let r2 = &hsum[(y + 1) % 3];
            for k in 0..inner_w {
                if cancel() {
                    return Err(LocalError::Cancelled);
                }
                let t0 = r0[k][0] + r1[k][0] + r2[k][0];
                let t1 = r0[k][1] + r1[k][1] + r2[k][1];
                let trace = t0 + t1;
                if trace <= score_limit_2 {
                    continue;
                }
                let t2 = r0[k][2] + r1[k][2] + r2[k][2];
                let diff = t0 - t1;
                let cross = 2.0 * t2;
                let m = diff.abs().max(cross.abs());
                let mag = if m > 1e-100 && m < 1e100 {
                    (diff * diff + cross * cross).sqrt()
                } else {
                    diff.hypot(cross)
                };
                let score = (trace - mag) * 0.5;
                if score <= policy.minimum_corner_score {
                    continue;
                }
                if corners.len() >= policy.max_candidates {
                    return Err(LocalError::Budget);
                }
                reserve_slot(&mut corners, policy.max_candidates)?;
                corners.push((!score.to_bits(), y as u32, (k + 10) as u32));
            }
        }
    }

    let mut selected: Vec<(usize, usize)> = Vec::new();
    let mut occupancy = if let Some((columns, rows, _)) = grid {
        let total = columns.checked_mul(rows).ok_or(LocalError::Budget)?;
        let mut counts = Vec::new();
        counts.try_reserve_exact(total).map_err(|_| LocalError::Budget)?;
        counts.resize(total, 0usize);
        Some(counts)
    } else {
        None
    };
    let mut full_cells = 0usize;
    let total_cells = grid.map_or(0, |(columns, rows, _)| columns * rows);

    let cell_of = |x: usize, y: usize| -> Result<Option<usize>, LocalError> {
        if let Some((columns, rows, _)) = grid {
            let cy = y.checked_mul(rows).ok_or(LocalError::Budget)? / h;
            let cx = x.checked_mul(columns).ok_or(LocalError::Budget)? / w;
            Ok(Some(
                cy.checked_mul(columns)
                    .and_then(|v| v.checked_add(cx))
                    .ok_or(LocalError::Budget)?,
            ))
        } else {
            Ok(None)
        }
    };

    let mut remaining = corners.as_mut_slice();
    let mut chunk_size = if grid.is_some() {
        policy.max_features.saturating_mul(24).clamp(512, 4096)
    } else {
        policy.max_features.saturating_mul(24).clamp(256, 2048)
    };

    while !remaining.is_empty() && selected.len() < policy.max_features {
        let (head, tail) = if remaining.len() > chunk_size {
            remaining.select_nth_unstable(chunk_size - 1);
            remaining.split_at_mut(chunk_size)
        } else {
            remaining.sort_unstable();
            (&mut *remaining, &mut [][..])
        };
        if !tail.is_empty() {
            head.sort_unstable();
        }
        for &(_, y_u32, x_u32) in head.iter() {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            if selected.len() >= policy.max_features {
                break;
            }
            let x = x_u32 as usize;
            let y = y_u32 as usize;
            let cell = cell_of(x, y)?;
            if let (Some(index), Some((_, _, quota)), Some(counts)) = (cell, grid, &occupancy)
                && counts[index] >= quota
            {
                continue;
            }
            if selected
                .iter()
                .any(|&(sx, sy)| sx.abs_diff(x) <= 3 && sy.abs_diff(y) <= 3)
            {
                continue;
            }
            reserve_slot(&mut selected, policy.max_features)?;
            selected.push((x, y));
            if let (Some(index), Some((_, _, quota)), Some(counts)) = (cell, grid, &mut occupancy) {
                counts[index] += 1;
                if counts[index] == quota {
                    full_cells += 1;
                }
            }
        }
        if tail.is_empty()
            || selected.len() >= policy.max_features
            || (grid.is_some() && full_cells >= total_cells)
        {
            break;
        }
        if let (Some((_, _, quota)), Some(counts)) = (grid, &occupancy)
            && full_cells > 0
        {
            let mut write = 0usize;
            for read in 0..tail.len() {
                let item = tail[read];
                let cell = cell_of(item.2 as usize, item.1 as usize)?.expect("grid implies cell");
                if counts[cell] < quota {
                    tail[write] = item;
                    write += 1;
                }
            }
            remaining = &mut tail[..write];
        } else {
            remaining = tail;
        }
        chunk_size = chunk_size.saturating_mul(2);
    }

    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(selected)
}
fn offset(seed: &mut u64) -> (i32, i32) {
    let mut next = || {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        i32::try_from(*seed % 17).unwrap_or(0) - 8
    };
    (next(), next())
}

#[derive(Debug, Clone, Copy)]
pub struct MatchPolicy {
    /// Maximum feature pairs; each pair evaluates at most 16 descriptor variants.
    pub max_comparisons: u64,
    pub max_distance: u32,
}
#[inline(always)]
fn pack_u128_pair(w: &[u64; 4]) -> [u128; 2] {
    [
        u128::from(w[0]) | (u128::from(w[1]) << 64),
        u128::from(w[2]) | (u128::from(w[3]) << 64),
    ]
}

#[inline(always)]
fn hamming256_u128(a: &[u128; 2], b: &[u128; 2]) -> u32 {
    (a[0] ^ b[0]).count_ones() + (a[1] ^ b[1]).count_ones()
}

#[inline(always)]
fn hamming256_bounded(a: &[u128; 2], b: &[u128; 2], cutoff: u32) -> u32 {
    let d0 = (a[0] ^ b[0]).count_ones();
    if d0 >= cutoff {
        return cutoff;
    }
    d0 + (a[1] ^ b[1]).count_ones()
}

#[inline(always)]
fn min_hamming_1x4_u128(av: &[u128; 2], bs: &[[u128; 2]; 4]) -> u32 {
    let d0 = hamming256_u128(av, &bs[0]);
    let d1 = hamming256_u128(av, &bs[1]);
    let d2 = hamming256_u128(av, &bs[2]);
    let d3 = hamming256_u128(av, &bs[3]);
    d0.min(d1).min(d2).min(d3)
}

#[inline(always)]
fn min_hamming_1x4_bounded(av: &[u128; 2], bs: &[[u128; 2]; 4], cutoff: u32) -> u32 {
    let mut best = cutoff;
    for b in bs {
        let d = hamming256_bounded(av, b, best);
        if d < best {
            best = d;
        }
    }
    best
}

#[inline(always)]
fn min_hamming_4x4_u128(av: &[[u128; 2]; 4], bs: &[[u128; 2]; 4]) -> u32 {
    let d0 = min_hamming_1x4_u128(&av[0], bs);
    let d1 = min_hamming_1x4_u128(&av[1], bs);
    let d2 = min_hamming_1x4_u128(&av[2], bs);
    let d3 = min_hamming_1x4_u128(&av[3], bs);
    d0.min(d1).min(d2).min(d3)
}

#[inline(always)]
fn min_hamming_4x4_bounded(av: &[[u128; 2]; 4], bs: &[[u128; 2]; 4], cutoff: u32) -> u32 {
    let mut best = cutoff;
    for a in av {
        for b in bs {
            let d = hamming256_bounded(a, b, best);
            if d < best {
                best = d;
            }
        }
    }
    best
}

#[inline]
fn run_match_loop(
    left: &[Feature],
    right_packed: &[[[u128; 2]; 4]],
    l: &mut [(u32, u32, usize)],
    r: &mut [(u32, u32, usize)],
    cutoff: u32,
    has_scale_variants: bool,
    cancel: &impl Fn() -> bool,
) -> Result<(), LocalError> {
    if has_scale_variants {
        let use_bounded = cutoff <= 52;
        for (i, a) in left.iter().enumerate() {
            let av = [
                pack_u128_pair(&a.descriptor),
                pack_u128_pair(&a.quarter_turns[0]),
                pack_u128_pair(&a.quarter_turns[1]),
                pack_u128_pair(&a.quarter_turns[2]),
            ];
            let mut best_i = (u32::MAX, u32::MAX, 0);
            if use_bounded {
                for (j, bs) in right_packed.iter().enumerate() {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                    let distance = min_hamming_4x4_bounded(&av, bs, cutoff);
                    if distance < cutoff {
                        update(&mut best_i, distance, j);
                        update(&mut r[j], distance, i);
                    }
                }
            } else {
                for (j, bs) in right_packed.iter().enumerate() {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                    let distance = min_hamming_4x4_u128(&av, bs);
                    if distance < cutoff {
                        update(&mut best_i, distance, j);
                        update(&mut r[j], distance, i);
                    }
                }
            }
            l[i] = best_i;
        }
    } else {
        let use_bounded = cutoff <= 52;
        for (i, a) in left.iter().enumerate() {
            let av = pack_u128_pair(&a.descriptor);
            let mut best_i = (u32::MAX, u32::MAX, 0);
            if use_bounded {
                for (j, bs) in right_packed.iter().enumerate() {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                    let distance = min_hamming_1x4_bounded(&av, bs, cutoff);
                    if distance < cutoff {
                        update(&mut best_i, distance, j);
                        update(&mut r[j], distance, i);
                    }
                }
            } else {
                for (j, bs) in right_packed.iter().enumerate() {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                    let distance = min_hamming_1x4_u128(&av, bs);
                    if distance < cutoff {
                        update(&mut best_i, distance, j);
                        update(&mut r[j], distance, i);
                    }
                }
            }
            l[i] = best_i;
        }
    }
    Ok(())
}

/// Mutual unique nearest descriptors with a strict 3/4 ambiguity ratio on both
/// sides. Equal nearest distances never produce a correspondence. Distance is
/// recipe-specific evidence and needs calibration on a real image corpus.
/// Both inputs must carry the same recipe; mixed recipes are rejected.
///
/// # Errors
/// Returns comparison-budget excess or cancellation without partial matches.
pub fn match_features(
    left: &[Feature],
    right: &[Feature],
    policy: MatchPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Correspondence>, LocalError> {
    const STACK_CAP: usize = 64;

    if cancel() {
        return Err(LocalError::Cancelled);
    }
    if left.is_empty() || right.is_empty() {
        return Ok(Vec::new());
    }

    let comparisons = u64::try_from(left.len())
        .ok()
        .and_then(|a| u64::try_from(right.len()).ok().and_then(|b| a.checked_mul(b)))
        .ok_or(LocalError::Budget)?;
    if comparisons > policy.max_comparisons {
        return Err(LocalError::Budget);
    }
    let recipe = left[0].recipe;
    for feature in left.iter().chain(right) {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        if feature.recipe != recipe {
            return Err(LocalError::Invalid);
        }
    }

    let mut l_stack = [(u32::MAX, u32::MAX, 0); STACK_CAP];
    let mut l_heap = Vec::new();
    let l: &mut [(u32, u32, usize)] = if left.len() <= STACK_CAP {
        &mut l_stack[..left.len()]
    } else {
        l_heap
            .try_reserve_exact(left.len())
            .map_err(|_| LocalError::Budget)?;
        l_heap.resize(left.len(), (u32::MAX, u32::MAX, 0));
        &mut l_heap
    };

    let mut r_stack = [(u32::MAX, u32::MAX, 0); STACK_CAP];
    let mut r_heap = Vec::new();
    let r: &mut [(u32, u32, usize)] = if right.len() <= STACK_CAP {
        &mut r_stack[..right.len()]
    } else {
        r_heap
            .try_reserve_exact(right.len())
            .map_err(|_| LocalError::Budget)?;
        r_heap.resize(right.len(), (u32::MAX, u32::MAX, 0));
        &mut r_heap
    };

    let mut right_stack = [[[0_u128; 2]; 4]; STACK_CAP];
    let mut right_heap = Vec::new();
    let right_packed: &mut [[[u128; 2]; 4]] = if right.len() <= STACK_CAP {
        &mut right_stack[..right.len()]
    } else {
        right_heap
            .try_reserve_exact(right.len())
            .map_err(|_| LocalError::Budget)?;
        right_heap.resize(right.len(), [[0; 2]; 4]);
        &mut right_heap
    };
    for (dst, feat) in right_packed.iter_mut().zip(right.iter()) {
        *dst = [
            pack_u128_pair(&feat.descriptor),
            pack_u128_pair(&feat.quarter_turns[0]),
            pack_u128_pair(&feat.quarter_turns[1]),
            pack_u128_pair(&feat.quarter_turns[2]),
        ];
    }

    let cutoff: u32 = u32::try_from((u64::from(policy.max_distance) * 4) / 3 + 1).unwrap_or(u32::MAX);
    run_match_loop(
        left,
        right_packed,
        l,
        r,
        cutoff,
        recipe.has_scale_variants(),
        &cancel,
    )?;

    let mut matches = Vec::new();
    for (i, &(distance, second, j)) in l.iter().enumerate() {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        if distance > policy.max_distance || u64::from(distance) * 4 >= u64::from(second) * 3 {
            continue;
        }
        let (reverse, next, index) = r[j];
        if index == i && u64::from(reverse) * 4 < u64::from(next) * 3 {
            reserve_slot(&mut matches, left.len().min(right.len()))?;
            matches.push(Correspondence {
                source: left[i].position,
                target: right[j].position,
            });
        }
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(matches)
}
fn update(best: &mut (u32, u32, usize), distance: u32, index: usize) {
    if distance < best.0 {
        *best = (distance, best.0, index);
    } else {
        best.1 = best.1.min(distance);
    }
}

fn rotate(x: i32, y: i32, turn: usize) -> (i32, i32) {
    match turn {
        0 => (x, y),
        1 => (-y, x),
        2 => (-x, -y),
        _ => (y, -x),
    }
}

fn descriptors(
    gray: &[f64],
    w: usize,
    x: usize,
    y: usize,
    cancel: &impl Fn() -> bool,
) -> Result<[[u64; 4]; 4], LocalError> {
    let mut variants = [[0; 4]; 4];
    let mut seed = 0x4d59_5df4_d0f3_3173_u64;
    for bit in 0..256 {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        let (ax, ay) = offset(&mut seed);
        let (bx, by) = offset(&mut seed);
        let sample = |dx: i32, dy: i32| -> Result<f64, LocalError> {
            let sx = x.checked_add_signed(dx as isize).ok_or(LocalError::Invalid)?;
            let sy = y.checked_add_signed(dy as isize).ok_or(LocalError::Invalid)?;
            gray.get(sy * w + sx).copied().ok_or(LocalError::Invalid)
        };
        for (turn, descriptor) in variants.iter_mut().enumerate() {
            let (ax, ay) = rotate(ax, ay, turn);
            let (bx, by) = rotate(bx, by, turn);
            if sample(ax, ay)? < sample(bx, by)? {
                descriptor[bit / 64] |= 1 << (bit % 64);
            }
        }
    }
    Ok(variants)
}

/// Extract local-intensity-moment oriented BRIEF descriptors. Arbitrary patch
/// angles use bilinear samples, retaining native linear-light/alpha semantics.
/// This recipe is separate from quarter-turn BRIEF; matching mixed recipes is
/// invalid. Continuous scale invariance and real-corpus thresholds remain
/// caller qualification work. Orientation-ambiguous/edge patches are omitted.
///
/// # Errors
/// Returns pixel/corner/feature budgets, invalid samples or cancellation.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)] // Admitted u32 pixel coordinates are exact in f64.
pub fn extract_oriented(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    oriented_variants(image, policy, &[1.0], FeatureRecipe::OrientedBriefV1, cancel)
}

/// Four fixed patch scales (0.75, 1, 1.25, 1.5) with independent orientation
/// normalization. Feature positions stay in original coordinates; matching tries
/// all 16 variant pairs and geometry estimates the actual continuous transform.
/// These finite scale hypotheses do not guarantee arbitrary-scale invariance.
///
/// # Errors
/// Returns pixel/corner/feature budgets, invalid samples or cancellation.
pub fn extract_multiscale_oriented(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    oriented_variants(
        image,
        policy,
        &[0.75, 1.0, 1.25, 1.5],
        FeatureRecipe::OrientedScaleBriefV1,
        cancel,
    )
}

const fn next_offset(seed: &mut u64) -> (i32, i32) {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    let x = (*seed % 17) as i32 - 8;
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    let y = (*seed % 17) as i32 - 8;
    (x, y)
}

const BRIEF_PAIRS: [(i32, i32, i32, i32); 256] = {
    let mut pairs = [(0_i32, 0_i32, 0_i32, 0_i32); 256];
    let mut seed = 0x4d59_5df4_d0f3_3173_u64;
    let mut bit = 0;
    while bit < 256 {
        let (ax, ay) = next_offset(&mut seed);
        let (bx, by) = next_offset(&mut seed);
        pairs[bit] = (ax, ay, bx, by);
        bit += 1;
    }
    pairs
};

const MOMENT_DISK: [(f64, f64); 253] = {
    let mut pts = [(0.0_f64, 0.0_f64); 253];
    let mut idx = 0;
    let mut dy = -9_i32;
    while dy <= 9 {
        let mut dx = -9_i32;
        while dx <= 9 {
            if dx * dx + dy * dy <= 81 {
                pts[idx] = (dx as f64, dy as f64);
                idx += 1;
            }
            dx += 1;
        }
        dy += 1;
    }
    pts
};

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)] // Admitted u32 coordinates and bounded patch scales.
fn oriented_variants(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    scales: &[f64],
    recipe: FeatureRecipe,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    let (gray, w, h, selected) = detect_corners_with_gray(image, policy, None, &cancel, false)?;
    oriented_from_corners(&gray, w, h, &selected, scales, recipe, &cancel)
}

const fn compute_brief_unique_count() -> usize {
    let mut seen = [false; 289];
    let mut count = 0;
    let mut i = 0;
    while i < 256 {
        let (ax, ay, bx, by) = BRIEF_PAIRS[i];
        let ia = ((ay + 8) * 17 + (ax + 8)) as usize;
        if !seen[ia] {
            seen[ia] = true;
            count += 1;
        }
        let ib = ((by + 8) * 17 + (bx + 8)) as usize;
        if !seen[ib] {
            seen[ib] = true;
            count += 1;
        }
        i += 1;
    }
    count
}

const BRIEF_UNIQUE_COUNT: usize = compute_brief_unique_count();

const BRIEF_DEDUP: ([(f64, f64); BRIEF_UNIQUE_COUNT], [(u16, u16); 256]) = {
    let mut map = [u16::MAX; 289];
    let mut pts = [(0.0_f64, 0.0_f64); BRIEF_UNIQUE_COUNT];
    let mut pairs = [(0_u16, 0_u16); 256];
    let mut next_id = 0_u16;
    let mut i = 0;
    while i < 256 {
        let (ax, ay, bx, by) = BRIEF_PAIRS[i];
        let slot_a = ((ay + 8) * 17 + (ax + 8)) as usize;
        let idx_a = if map[slot_a] == u16::MAX {
            let id = next_id;
            next_id += 1;
            map[slot_a] = id;
            pts[id as usize] = (ax as f64, ay as f64);
            id
        } else {
            map[slot_a]
        };
        let slot_b = ((by + 8) * 17 + (bx + 8)) as usize;
        let idx_b = if map[slot_b] == u16::MAX {
            let id = next_id;
            next_id += 1;
            map[slot_b] = id;
            pts[id as usize] = (bx as f64, by as f64);
            id
        } else {
            map[slot_b]
        };
        pairs[i] = (idx_a, idx_b);
        i += 1;
    }
    (pts, pairs)
};

const BRIEF_UNIQUE_PTS: [(f64, f64); BRIEF_UNIQUE_COUNT] = BRIEF_DEDUP.0;
const BRIEF_PAIR_IDX: [(u16, u16); 256] = BRIEF_DEDUP.1;

enum MomentScalePlan {
    Unit([(isize, f64, f64); 253]),
    Bilinear([(isize, f64, f64, f64, f64, f64, f64); 253]),
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn oriented_from_corners(
    gray: &[f64],
    w: usize,
    h: usize,
    corners: &[(usize, usize)],
    scales: &[f64],
    recipe: FeatureRecipe,
    cancel: &impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    let margin = (scales.iter().copied().fold(1.0_f64, f64::max) * 12.0).ceil() as usize + 1;
    let w_isize = isize::try_from(w).map_err(|_| LocalError::Budget)?;
    let moment_plans: Vec<MomentScalePlan> = scales
        .iter()
        .map(|&scale| {
            if scale.to_bits() == 1.0_f64.to_bits() {
                let mut entries = [(0_isize, 0.0_f64, 0.0_f64); 253];
                for (slot, &(fdx, fdy)) in entries.iter_mut().zip(&MOMENT_DISK) {
                    let off = (fdy as isize) * w_isize + (fdx as isize);
                    *slot = (off, fdx, fdy);
                }
                MomentScalePlan::Unit(entries)
            } else {
                let mut entries = [(0_isize, 0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64); 253];
                for (slot, &(fdx, fdy)) in entries.iter_mut().zip(&MOMENT_DISK) {
                    let sx = fdx * scale;
                    let sy = fdy * scale;
                    let ix = sx.floor() as isize;
                    let iy = sy.floor() as isize;
                    let tx = sx - ix as f64;
                    let ty = sy - iy as f64;
                    let off = iy * w_isize + ix;
                    *slot = (off, 1.0 - tx, tx, 1.0 - ty, ty, fdx, fdy);
                }
                MomentScalePlan::Bilinear(entries)
            }
        })
        .collect();
    let sample = |px: f64, py: f64| {
        let (ix, iy) = (px.floor() as usize, py.floor() as usize);
        let (tx, ty) = (px - ix as f64, py - iy as f64);
        let row0 = iy * w + ix;
        let row1 = row0 + w;
        let v0 = gray[row0] * (1.0 - tx) + gray[row0 + 1] * tx;
        let v1 = gray[row1] * (1.0 - tx) + gray[row1 + 1] * tx;
        v0 * (1.0 - ty) + v1 * ty
    };
    let mut brief_samples = [0.0_f64; BRIEF_UNIQUE_COUNT];
    let mut output = Vec::new();
    output
        .try_reserve_exact(corners.len())
        .map_err(|_| LocalError::Budget)?;
    for &(x, y) in corners {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        if x < margin || y < margin || x + margin >= w || y + margin >= h {
            continue;
        }
        let fx = x as f64;
        let fy = y as f64;
        let center = (y * w + x) as isize;
        let mut variants = [[0_u64; 4]; 4];
        let mut valid = true;
        for (index, (&scale, plan)) in scales.iter().zip(&moment_plans).enumerate() {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let mut moment = [0.0_f64; 2];
            match plan {
                MomentScalePlan::Unit(entries) => {
                    for &(off, fdx, fdy) in entries {
                        let intensity = gray[(center + off) as usize];
                        moment[0] += fdx * intensity;
                        moment[1] += fdy * intensity;
                    }
                }
                MomentScalePlan::Bilinear(entries) => {
                    for &(off, omtx, tx, omty, ty, fdx, fdy) in entries {
                        let row0 = (center + off) as usize;
                        let row1 = row0 + w;
                        let v0 = gray[row0] * omtx + gray[row0 + 1] * tx;
                        let v1 = gray[row1] * omtx + gray[row1 + 1] * tx;
                        let intensity = v0 * omty + v1 * ty;
                        moment[0] += fdx * intensity;
                        moment[1] += fdy * intensity;
                    }
                }
            }
            let norm = moment[0].hypot(moment[1]);
            if !norm.is_finite() || norm <= f64::EPSILON {
                valid = false;
                break;
            }
            let (cos, sin) = (moment[0] / norm, moment[1] / norm);
            let s_cos = scale * cos;
            let s_sin = scale * sin;
            for (slot, &(fdx, fdy)) in brief_samples.iter_mut().zip(&BRIEF_UNIQUE_PTS) {
                if cancel() {
                    return Err(LocalError::Cancelled);
                }
                *slot = sample(fx + fdx * s_cos - fdy * s_sin, fy + fdx * s_sin + fdy * s_cos);
            }
            for (word_idx, pairs) in BRIEF_PAIR_IDX.chunks_exact(64).enumerate() {
                let mut word = 0_u64;
                for (bit, &(ia, ib)) in pairs.iter().enumerate() {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                    if brief_samples[ia as usize] < brief_samples[ib as usize] {
                        word |= 1_u64 << bit;
                    }
                }
                variants[index][word_idx] = word;
            }
        }
        if !valid {
            continue;
        }
        if scales.len() == 1 {
            variants = [variants[0]; 4];
        }
        output.push(Feature {
            recipe,
            position: [
                f64::from(u32::try_from(x).map_err(|_| LocalError::Invalid)?),
                f64::from(u32::try_from(y).map_err(|_| LocalError::Invalid)?),
            ],
            descriptor: variants[0],
            quarter_turns: [variants[1], variants[2], variants[3]],
        });
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(output)
}

/// Extract oriented BRIEF on a horizontal reflection, returning positions in
/// the original image coordinates. Samples are read in reverse without an RGBA
/// copy; descriptors retain the ordinary oriented recipe for cross-image matching.
/// Match these to ordinary features and require reflected geometry/pixel evidence.
///
/// # Errors
/// Invalid policy, pixel/corner/feature/allocation budget or cancellation;
/// no partial feature list is returned.
pub fn extract_reflected_oriented(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    extract_reflected_variants(
        image,
        policy,
        &[1.0],
        FeatureRecipe::OrientedBriefV1,
        None,
        cancel,
    )
}

/// Reflected four-scale oriented BRIEF, with original source coordinates.
/// Uses the same finite patch scales and recipe as ordinary multiscale extraction.
///
/// # Errors
/// Invalid policy, exceeded resource/allocation budgets or cancellation.
pub fn extract_reflected_multiscale_oriented(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    extract_reflected_variants(
        image,
        policy,
        &[0.75, 1.0, 1.25, 1.5],
        FeatureRecipe::OrientedScaleBriefV1,
        None,
        cancel,
    )
}

fn extract_reflected_variants(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    scales: &[f64],
    recipe: FeatureRecipe,
    grid: Option<(usize, usize, usize)>,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    let (gray, w, h, selected) = detect_corners_with_gray(image, policy, grid, &cancel, true)?;
    let mut features = oriented_from_corners(&gray, w, h, &selected, scales, recipe, &cancel)?;
    let last_x = f64::from(image.dimensions().0 - 1);
    for feature in &mut features {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        feature.position[0] = last_x - feature.position[0];
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(features)
}

/// Spatially capped reflected multiscale features in original coordinates.
/// Quotas apply to cells in the mirrored extraction grid; original positions
/// are returned for reflected geometry and pixel verification.
///
/// # Errors
/// Invalid grid/policy, exhausted resources or cancellation without partial features.
pub fn extract_reflected_spatial_oriented(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    columns: usize,
    rows: usize,
    max_per_cell: usize,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    validate_grid(Some((columns, rows, max_per_cell)), policy.max_features)?;
    extract_reflected_variants(
        image,
        policy,
        &[0.75, 1.0, 1.25, 1.5],
        FeatureRecipe::OrientedScaleBriefV1,
        Some((columns, rows, max_per_cell)),
        cancel,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brute_force_match(left: &[Feature], right: &[Feature], policy: MatchPolicy) -> Vec<Correspondence> {
        let eval = |a: &Feature, b: &Feature| {
            let avs: [&[u64; 4]; 4] = if left[0].recipe.has_scale_variants() {
                [
                    &a.descriptor,
                    &a.quarter_turns[0],
                    &a.quarter_turns[1],
                    &a.quarter_turns[2],
                ]
            } else {
                [&a.descriptor; 4]
            };
            let bvs = [
                &b.descriptor,
                &b.quarter_turns[0],
                &b.quarter_turns[1],
                &b.quarter_turns[2],
            ];
            let mut best = u32::MAX;
            for av in avs {
                for bv in bvs {
                    let d = (av[0] ^ bv[0]).count_ones()
                        + (av[1] ^ bv[1]).count_ones()
                        + (av[2] ^ bv[2]).count_ones()
                        + (av[3] ^ bv[3]).count_ones();
                    best = best.min(d);
                }
            }
            best
        };
        let mut l = vec![(u32::MAX, u32::MAX, 0); left.len()];
        let mut r = vec![(u32::MAX, u32::MAX, 0); right.len()];
        for (i, a) in left.iter().enumerate() {
            for (j, b) in right.iter().enumerate() {
                let d = eval(a, b);
                update(&mut l[i], d, j);
                update(&mut r[j], d, i);
            }
        }
        let mut out = Vec::new();
        for (i, &(d, s, j)) in l.iter().enumerate() {
            if d <= policy.max_distance && u64::from(d) * 4 < u64::from(s) * 3 {
                let (rd, rs, ri) = r[j];
                if ri == i && u64::from(rd) * 4 < u64::from(rs) * 3 {
                    out.push(Correspondence {
                        source: left[i].position,
                        target: right[j].position,
                    });
                }
            }
        }
        out
    }

    #[test]
    fn match_features_cutoff_matches_brute_force() {
        let mut state = 0x1234_5678_9abc_def0_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let make_set =
            |recipe: FeatureRecipe, n: usize, seed_offset: usize, next: &mut dyn FnMut() -> u64| {
                (0..n)
                    .map(|i| Feature {
                        recipe,
                        position: [i as f64 + seed_offset as f64, (i * 2) as f64],
                        descriptor: [next(), next(), next(), next()],
                        quarter_turns: [
                            [next(), next(), next(), next()],
                            [next(), next(), next(), next()],
                            [next(), next(), next(), next()],
                        ],
                    })
                    .collect::<Vec<_>>()
            };

        for recipe in [
            FeatureRecipe::OrientedBriefV1,
            FeatureRecipe::OrientedScaleBriefV1,
        ] {
            let left = make_set(recipe, 24, 0, &mut next);
            let mut right = left[..10].to_vec();
            right[3].quarter_turns[1][0] ^= 0x3FF; // 10-bit distance
            right[4].descriptor[2] ^= 0xFFFF_FFFF; // 32-bit distance
            right.push(left[5]); // exact tie
            right.extend(make_set(recipe, 12, 100, &mut next));

            for max_distance in [0_u32, 68, 256, u32::MAX] {
                let policy = MatchPolicy {
                    max_comparisons: 100_000,
                    max_distance,
                };
                let got: Vec<_> = match_features(&left, &right, policy, || false)
                    .unwrap()
                    .into_iter()
                    .map(|c| (c.source, c.target))
                    .collect();
                let expected: Vec<_> = brute_force_match(&left, &right, policy)
                    .into_iter()
                    .map(|c| (c.source, c.target))
                    .collect();
                assert_eq!(
                    got, expected,
                    "mismatch for {recipe:?} max_distance={max_distance}"
                );
            }
        }
    }
}
