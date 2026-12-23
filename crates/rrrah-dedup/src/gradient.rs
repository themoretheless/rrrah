//! Explicit opaque linear-light gradient histogram recipe. This is a descriptor
//! primitive, not a SIFT detector or independently qualified copy decision.
use std::sync::OnceLock;

use crate::{linear::LinearRgbaView, local::LocalError};

fn orient_gauss_weights() -> &'static [[f64; 16]; 16] {
    static WEIGHTS: OnceLock<[[f64; 16]; 16]> = OnceLock::new();
    WEIGHTS.get_or_init(|| {
        let mut table = [[0.0_f64; 16]; 16];
        for (row, slot_row) in table.iter_mut().enumerate() {
            let v = f64::from(row as u32) - 8.0;
            for (col, slot) in slot_row.iter_mut().enumerate() {
                let u = f64::from(col as u32) - 8.0;
                *slot = (-(u * u + v * v) / 32.0).exp();
            }
        }
        table
    })
}

struct InterpCells {
    count: u8,
    entries: [(usize, f64, f64); 4],
}

fn interp_cell_table() -> &'static [[InterpCells; 16]; 16] {
    static TABLE: OnceLock<[[InterpCells; 16]; 16]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|row| {
            std::array::from_fn(|col| {
                let cx = (f64::from(col as u32) + 0.5) / 4.0 - 0.5;
                let cy = (f64::from(row as u32) + 0.5) / 4.0 - 0.5;
                let ix = cx.floor() as i32;
                let iy = cy.floor() as i32;
                let fx = cx - f64::from(ix);
                let fy = cy - f64::from(iy);
                let mut count = 0_u8;
                let mut entries = [(0_usize, 0.0_f64, 0.0_f64); 4];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let xcell = ix + dx;
                        let ycell = iy + dy;
                        if !(0..4).contains(&xcell) || !(0..4).contains(&ycell) {
                            continue;
                        }
                        let wx = if dx == 0 { 1.0 - fx } else { fx };
                        let wy = if dy == 0 { 1.0 - fy } else { fy };
                        let cell = (ycell * 4 + xcell) as usize * 8;
                        entries[count as usize] = (cell, wx, wy);
                        count += 1;
                    }
                }
                InterpCells { count, entries }
            })
        })
    })
}

fn desc_gauss_weights() -> &'static [[f64; 16]; 16] {
    static WEIGHTS: OnceLock<[[f64; 16]; 16]> = OnceLock::new();
    WEIGHTS.get_or_init(|| {
        let mut table = [[0.0_f64; 16]; 16];
        for (row, slot_row) in table.iter_mut().enumerate() {
            let v = f64::from(row as u32) - 7.5;
            for (col, slot) in slot_row.iter_mut().enumerate() {
                let u = f64::from(col as u32) - 7.5;
                *slot = (-(u * u + v * v) / 128.0).exp();
            }
        }
        table
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientDescriptor(pub [f64; 128]);

/// Dominant orientation of an opaque integer-centered 16x16 gradient patch.
/// A weighted 36-bin circular histogram is smoothed six times and its strongest
/// peak is interpolated. Tied peaks within floating precision refuse; uniform
/// patches return None. This recipe assigns one orientation, not multiple peaks.
/// `max_samples` admits256 grid sites, each reading four neighboring pixels.
///
/// # Errors
/// Boundary/alpha refusal, insufficient work admission or cancellation.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn gradient_orientation(
    image: &LinearRgbaView<'_>,
    position: [u32; 2],
    max_samples: u64,
    cancel: impl Fn() -> bool,
) -> Result<Option<f64>, LocalError> {
    if max_samples < 256 {
        return Err(LocalError::Budget);
    }
    let (width, height) = image.dimensions();
    let [x, y] = position;
    if x < 9
        || y < 9
        || x.checked_add(9).is_none_or(|v| v >= width)
        || y.checked_add(9).is_none_or(|v| v >= height)
    {
        return Err(LocalError::Invalid);
    }
    let sample = |px: u32, py: u32| {
        let p = image
            .pixel(px, py)
            .ok_or(LocalError::Invalid)?
            .map(|v| f64::from(f32::from_bits(v)));
        if p[3] != 1. {
            return Err(LocalError::UnsupportedPixels);
        }
        Ok(p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722)
    };
    let weights = orient_gauss_weights();
    let mut histogram = [0.; 36];
    for row in 0..16_u32 {
        for col in 0..16_u32 {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let (px, py) = (x - 8 + col, y - 8 + row);
            let gx = sample(px + 1, py)? - sample(px - 1, py)?;
            let gy = sample(px, py + 1)? - sample(px, py - 1)?;
            let magnitude = fast_hypot(gx, gy) * weights[row as usize][col as usize];
            let direction = gy.atan2(gx).rem_euclid(std::f64::consts::TAU) * 36. / std::f64::consts::TAU;
            let bin = direction.floor() as usize;
            let fraction = direction - bin as f64;
            histogram[bin % 36] += magnitude * (1. - fraction);
            histogram[(bin + 1) % 36] += magnitude * fraction;
        }
    }
    for _ in 0..6 {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        histogram =
            std::array::from_fn(|i| (histogram[(i + 35) % 36] + histogram[i] + histogram[(i + 1) % 36]) / 3.);
    }
    let best = (0..36)
        .max_by(|&a, &b| histogram[a].total_cmp(&histogram[b]))
        .unwrap();
    let peak = histogram[best];
    if !peak.is_finite() {
        return Err(LocalError::Invalid);
    }
    let tied = histogram.iter().enumerate().any(|(i, &v)| {
        i != best
            && i != (best + 1) % 36
            && i != (best + 35) % 36
            && (peak - v).abs() <= peak * f64::EPSILON * 8.
    });
    let result = if peak == 0. || tied {
        None
    } else {
        let (previous, next) = (histogram[(best + 35) % 36], histogram[(best + 1) % 36]);
        let denominator = previous - 2. * peak + next;
        let offset = if denominator == 0. {
            0.
        } else {
            0.5 * (previous - next) / denominator
        };
        Some(
            ((best as f64 + offset.clamp(-0.5, 0.5)) * std::f64::consts::TAU / 36.)
                .rem_euclid(std::f64::consts::TAU),
        )
    };
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientFeature {
    pub position: [f64; 2],
    pub descriptor: GradientDescriptor,
}

/// Reflect a canonical descriptor across its dominant-orientation axis.
/// Original landmark coordinates are unchanged: this is only a proposal recipe.
/// Both fixed and interpolated cells reverse rows and negate angular bins.
/// Fixed-size stack storage; no heap allocation or image resampling is needed.
/// Refuses nonfinite, negative or nonunit inputs, with cancellation priority.
pub fn reflect_gradient_descriptor(
    descriptor: &GradientDescriptor,
    cancel: impl Fn() -> bool,
) -> Result<GradientDescriptor, LocalError> {
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    let mut norm = 0.;
    for &value in &descriptor.0 {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        if !value.is_finite() || value < 0. {
            return Err(LocalError::Invalid);
        }
        norm += value * value;
    }
    if !norm.is_finite() || (norm - 1.).abs() > 1e-6 {
        return Err(LocalError::Invalid);
    }
    let mut reflected = [0.; 128];
    for row in 0..4 {
        for column in 0..4 {
            for bin in 0..8 {
                if cancel() {
                    return Err(LocalError::Cancelled);
                }
                reflected[((3 - row) * 4 + column) * 8 + (8 - bin) % 8] =
                    descriptor.0[(row * 4 + column) * 8 + bin];
            }
        }
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(GradientDescriptor(reflected))
}

/// Managed reflected proposal features with unchanged original coordinates.
/// The explicit work cap counts transformed descriptor bins; input validation
/// and cancellation use fixed-size loops. Ownership retains allocation credit.
#[cfg(feature = "raster")]
pub fn reflect_gradient_features_managed(
    features: &[GradientFeature],
    maximum_bins: u64,
    budget: &rrrah_core::MemoryBudget,
    cancel: impl Fn() -> bool,
) -> Result<rrrah_core::SharedBuffer<GradientFeature>, LocalError> {
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    let n = u64::try_from(features.len()).map_err(|_| LocalError::Budget)?;
    if n.checked_mul(128).ok_or(LocalError::Budget)? > maximum_bins {
        return Err(LocalError::Budget);
    }
    let bytes = n
        .checked_mul(std::mem::size_of::<GradientFeature>() as u64)
        .ok_or(LocalError::Budget)?;
    let credit = budget.try_reserve(bytes).map_err(|_| LocalError::Budget)?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(features.len())
        .map_err(|_| LocalError::Budget)?;
    for feature in features {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        if feature.position.iter().any(|v| !v.is_finite()) {
            return Err(LocalError::Invalid);
        }
        output.push(GradientFeature {
            position: feature.position,
            descriptor: reflect_gradient_descriptor(&feature.descriptor, &cancel)?,
        });
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    credit.try_adopt(output).map_err(|_| LocalError::Budget)
}

/// Extract strongest native corners, one dominant orientation and a unit-scale
/// gradient descriptor per interior point. A13-pixel margin admits every rotated
/// descriptor window. Uniform/ambiguous orientations produce no feature;
/// boundary points are excluded by the declared detector recipe. Alpha refusals
/// and resource errors remain errors, never silently discarded.
/// `max_total_samples` admits512 grid sites per maximum detector feature before
/// extraction, including orientations that later prove uninformative. Native
/// corner work remains bounded separately by `local` pixel/candidate limits.
/// This fallible-allocation primitive has no managed memory reservation.
///
/// # Errors
/// Detector policy/work/allocation excess, alpha refusal or cancellation.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn extract_gradients(
    image: &LinearRgbaView<'_>,
    local: crate::local::LocalPolicy,
    max_total_samples: u64,
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    extract_gradients_with_recipe(image, local, max_total_samples, GradientCellRecipe::Fixed, cancel)
}

/// Spatial histogram recipe. Both sides of a match must use the same recipe;
/// cached descriptors must include this selection in their algorithm identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientCellRecipe {
    Fixed,
    Interpolated,
}

/// Explicit recipe selection with unchanged corner/orientation/sample admission.
/// Interpolation adds histogram operations, not sampled grid sites or heap arrays.
///
/// # Errors
/// Same detector, opacity, work, allocation and cancellation errors as `extract_gradients`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn extract_gradients_with_recipe(
    image: &LinearRgbaView<'_>,
    local: crate::local::LocalPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    extract_gradients_selected(image, local, max_total_samples, recipe, None, cancel)
}

/// Gradient extraction with spatial quotas on the native detector corners.
/// Descriptor/orientation recipes and downstream matching thresholds retain
/// their definitions. Quotas alter feature selection and require calibration.
/// This primitive uses fallible allocation, without managed reservations.
///
/// # Errors
/// Invalid grid/policy, detector/descriptor work or allocation limits, cancellation.
pub fn extract_spatial_gradients_with_recipe(
    image: &LinearRgbaView<'_>,
    local: crate::local::LocalPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    grid: (usize, usize, usize),
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    extract_gradients_selected(image, local, max_total_samples, recipe, Some(grid), cancel)
}

fn extract_gradients_selected(
    image: &LinearRgbaView<'_>,
    local: crate::local::LocalPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    grid: Option<(usize, usize, usize)>,
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    let required = u64::try_from(local.max_features)
        .ok()
        .and_then(|n| n.checked_mul(512))
        .ok_or(LocalError::Budget)?;
    if required > max_total_samples {
        return Err(LocalError::Budget);
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    let (gray, width_u, _height_u, corners, all_opaque) =
        crate::local::detect_corners_with_gray_and_opacity(image, local, grid, &cancel)?;
    let (width, height) = image.dimensions();
    let mut output = Vec::new();
    output
        .try_reserve_exact(corners.len())
        .map_err(|_| LocalError::Budget)?;
    let interpolate = recipe == GradientCellRecipe::Interpolated;
    if all_opaque {
        debug_assert_eq!(width_u, width as usize);
        for (x_usize, y_usize) in corners {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let x = u32::try_from(x_usize).map_err(|_| LocalError::Invalid)?;
            let y = u32::try_from(y_usize).map_err(|_| LocalError::Invalid)?;
            if x < 13
                || y < 13
                || x.checked_add(13).is_none_or(|v| v >= width)
                || y.checked_add(13).is_none_or(|v| v >= height)
            {
                continue;
            }
            let corner_pos = [f64::from(x), f64::from(y)];
            let Some(angle) = gradient_orientation_from_gray(&gray, width, height, [x, y], &cancel)? else {
                continue;
            };
            if let Some(descriptor) = describe_gradient_cells_from_gray(
                &gray,
                width,
                height,
                corner_pos,
                1.,
                angle,
                interpolate,
                &cancel,
            )? {
                output.push(GradientFeature {
                    position: corner_pos,
                    descriptor,
                });
            }
        }
    } else {
        for (x_usize, y_usize) in corners {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let x = u32::try_from(x_usize).map_err(|_| LocalError::Invalid)?;
            let y = u32::try_from(y_usize).map_err(|_| LocalError::Invalid)?;
            if x < 13
                || y < 13
                || x.checked_add(13).is_none_or(|v| v >= width)
                || y.checked_add(13).is_none_or(|v| v >= height)
            {
                continue;
            }
            let corner_pos = [f64::from(x), f64::from(y)];
            let Some(angle) = gradient_orientation(image, [x, y], 256, &cancel)? else {
                continue;
            };
            if let Some(descriptor) =
                describe_gradient_cells(image, corner_pos, 1., angle, 256, interpolate, &cancel)?
            {
                output.push(GradientFeature {
                    position: corner_pos,
                    descriptor,
                });
            }
        }
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(output)
}

#[derive(Debug, Clone, Copy)]
pub struct GradientMatchPolicy {
    /// Full descriptor pairs; each evaluates 128 squared differences.
    pub max_comparisons: u64,
    pub max_squared_distance: f64,
    /// Squared-distance ratio, applied in both directions. Strict inequality.
    pub squared_ratio: f64,
}

/// Native area-reduced gradient pyramid with original pixel-center coordinates.
/// Work admits512 grid sites per maximum local feature per declared level;
/// detector/total-pixel/output-feature limits retain their independent meaning.
///
/// # Errors
/// Invalid levels, checked work/pixel/feature/allocation excess or cancellation.
pub fn extract_gradient_pyramid(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    extract_gradient_pyramid_with_recipe(
        image,
        policy,
        max_total_samples,
        GradientCellRecipe::Fixed,
        cancel,
    )
}

/// Original-coordinate gradient pyramid with explicit spatial histogram recipe.
///
/// # Errors
/// Same level, cumulative pixel/feature/sample, allocation and cancellation errors
/// as `extract_gradient_pyramid`.
pub fn extract_gradient_pyramid_with_recipe(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    extract_gradient_pyramid_selected(image, policy, max_total_samples, recipe, None, cancel)
}

/// Spatial gradient quotas are applied independently at every pyramid level.
/// Positions retain the original pixel-center mapping and descriptor recipe.
/// This primitive uses fallible allocation without managed reservations.
///
/// # Errors
/// Invalid grid/policy, cumulative pixel/feature/sample limits or cancellation.
pub fn extract_spatial_gradient_pyramid_with_recipe(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    grid: (usize, usize, usize),
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    extract_gradient_pyramid_selected(image, policy, max_total_samples, recipe, Some(grid), cancel)
}

fn extract_gradient_pyramid_selected(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    grid: Option<(usize, usize, usize)>,
    cancel: impl Fn() -> bool,
) -> Result<Vec<GradientFeature>, LocalError> {
    if let Some((columns, rows, quota)) = grid {
        if columns == 0 || rows == 0 || quota == 0 {
            return Err(LocalError::Invalid);
        }
        if columns.checked_mul(rows).ok_or(LocalError::Budget)? > policy.local.max_features {
            return Err(LocalError::Budget);
        }
    }
    if policy.max_levels == 0 {
        return Err(LocalError::Invalid);
    }
    let per_level = u64::try_from(policy.local.max_features)
        .ok()
        .and_then(|n| n.checked_mul(512))
        .ok_or(LocalError::Budget)?;
    let required = u64::try_from(policy.max_levels)
        .ok()
        .and_then(|n| n.checked_mul(per_level))
        .ok_or(LocalError::Budget)?;
    if required > max_total_samples {
        return Err(LocalError::Budget);
    }
    crate::pyramid::extract_custom_levels(
        image,
        policy,
        &cancel,
        |view| extract_gradients_selected(view, policy.local, per_level, recipe, grid, &cancel),
        |feature, scale| feature.position = feature.position.map(|v| (v + 0.5) * f64::from(scale) - 0.5),
    )
}

/// Managed admission for gradient pyramid scratch and retained descriptors.
/// Conservative heap reservations precede extraction; returned ownership keeps
/// feature memory charged until its last clone drops. Not a process RSS bound.
///
/// # Errors
/// Invalid policy, checked work/memory/pixel/feature limits or cancellation.
#[cfg(feature = "raster")]
pub fn extract_gradient_pyramid_managed(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    budget: &rrrah_core::MemoryBudget,
    cancel: impl Fn() -> bool,
) -> Result<rrrah_core::SharedBuffer<GradientFeature>, LocalError> {
    extract_gradient_pyramid_with_recipe_managed(
        image,
        policy,
        max_total_samples,
        GradientCellRecipe::Fixed,
        budget,
        cancel,
    )
}

/// Managed explicit-recipe pyramid; retains the same conservative scratch and
/// last-owner output reservations. This does not bound whole-process RSS.
///
/// # Errors
/// Same checked work, memory, pixel, feature and cancellation errors as the fixed recipe.
#[cfg(feature = "raster")]
pub fn extract_gradient_pyramid_with_recipe_managed(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    budget: &rrrah_core::MemoryBudget,
    cancel: impl Fn() -> bool,
) -> Result<rrrah_core::SharedBuffer<GradientFeature>, LocalError> {
    extract_gradient_pyramid_selected_managed(image, policy, max_total_samples, recipe, None, budget, cancel)
}

/// Managed spatial-gradient pyramid. Spatial occupancy scratch is admitted
/// alongside detector/descriptor scratch, and retained output stays credited
/// until its final owner drops. No whole-process RSS guarantee is implied.
///
/// # Errors
/// Invalid grid/policy, work/memory/pixel/feature limits or cancellation.
#[cfg(feature = "raster")]
pub fn extract_spatial_gradient_pyramid_with_recipe_managed(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    grid: (usize, usize, usize),
    budget: &rrrah_core::MemoryBudget,
    cancel: impl Fn() -> bool,
) -> Result<rrrah_core::SharedBuffer<GradientFeature>, LocalError> {
    extract_gradient_pyramid_selected_managed(
        image,
        policy,
        max_total_samples,
        recipe,
        Some(grid),
        budget,
        cancel,
    )
}

#[cfg(feature = "raster")]
fn extract_gradient_pyramid_selected_managed(
    image: &LinearRgbaView<'_>,
    policy: crate::pyramid::PyramidPolicy,
    max_total_samples: u64,
    recipe: GradientCellRecipe,
    grid: Option<(usize, usize, usize)>,
    budget: &rrrah_core::MemoryBudget,
    cancel: impl Fn() -> bool,
) -> Result<rrrah_core::SharedBuffer<GradientFeature>, LocalError> {
    let grid_cells = if let Some((columns, rows, quota)) = grid {
        if columns == 0 || rows == 0 || quota == 0 {
            return Err(LocalError::Invalid);
        }
        let cells = columns.checked_mul(rows).ok_or(LocalError::Budget)?;
        if cells > policy.local.max_features {
            return Err(LocalError::Budget);
        }
        cells
    } else {
        0
    };
    if policy.max_levels == 0
        || !policy.local.minimum_corner_score.is_finite()
        || policy.local.minimum_corner_score < 0.
    {
        return Err(LocalError::Invalid);
    }
    let required = u64::try_from(policy.local.max_features)
        .ok()
        .and_then(|n| n.checked_mul(512))
        .and_then(|n| {
            u64::try_from(policy.max_levels)
                .ok()
                .and_then(|levels| n.checked_mul(levels))
        })
        .ok_or(LocalError::Budget)?;
    if required > max_total_samples {
        return Err(LocalError::Budget);
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    let (width, height) = image.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels > policy.local.max_pixels || pixels > policy.max_total_pixels {
        return Err(LocalError::Budget);
    }
    let bytes = |count: usize, size: usize| {
        count
            .checked_mul(size)
            .and_then(|n| u64::try_from(n).ok())
            .ok_or(LocalError::Budget)
    };
    let retained_bytes = bytes(policy.max_total_features, std::mem::size_of::<GradientFeature>())?;
    let corners = bytes(
        policy.local.max_candidates,
        std::mem::size_of::<(f64, usize, usize)>(),
    )?;
    let local = bytes(policy.local.max_features, std::mem::size_of::<GradientFeature>())?;
    let detector = bytes(
        policy.local.max_features,
        std::mem::size_of::<crate::local::Feature>(),
    )?;
    let occupancy = bytes(grid_cells, std::mem::size_of::<usize>())?;
    let work = pixels
        .checked_mul(24)
        .and_then(|n| n.checked_add(corners))
        .and_then(|n| n.checked_add(occupancy))
        .and_then(|n| n.checked_add(local))
        .and_then(|n| n.checked_add(detector.checked_mul(2)?))
        .and_then(|n| n.checked_add(retained_bytes))
        .ok_or(LocalError::Budget)?;
    let _scratch = budget.try_reserve(work).map_err(|_| LocalError::Budget)?;
    let retained = budget
        .try_reserve(retained_bytes)
        .map_err(|_| LocalError::Budget)?;
    let features =
        extract_gradient_pyramid_selected(image, policy, max_total_samples, recipe, grid, &cancel)?;
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    retained.try_adopt(features).map_err(|_| LocalError::Budget)
}

/// Mutual unique nearest descriptors with explicit squared-distance evidence.
/// Equal-distance ties reject. Distances use independent ordered accumulators
/// in first-pass blocks of at most sixteen on Apple Silicon and four on other
/// targets; every pair retains its cancellation checkpoint
/// before the block arithmetic. Returned positions need independent geometry and
/// pixel confirmation. All allocations are fallible; no managed reservation.
///
/// # Errors
/// Invalid/nonunit/nonfinite descriptors, invalid policy, work/allocation limits
/// or cancellation; no partial correspondences are returned.
pub fn match_gradients(
    left: &[GradientFeature],
    right: &[GradientFeature],
    policy: GradientMatchPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<crate::geometry::Correspondence>, LocalError> {
    match_gradients_selected(left, right, policy, None, cancel)
}

/// Pre-validated slice of unit-norm gradient descriptors with finite coordinates.
#[derive(Clone, Copy, Debug)]
pub struct ValidatedGradientFeatures<'a>(&'a [GradientFeature]);

impl<'a> ValidatedGradientFeatures<'a> {
    /// Validates finite positions, non-negative descriptor bins, and unit L2 norms once per feature slice.
    ///
    /// # Errors
    /// Returns [`LocalError::Invalid`] if any feature fails validation, or [`LocalError::Cancelled`] on cancellation.
    pub fn new(features: &'a [GradientFeature], cancel: impl Fn() -> bool) -> Result<Self, LocalError> {
        for feature in features {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            if !gradient_feature_is_valid(feature) {
                return Err(LocalError::Invalid);
            }
        }
        Ok(Self(features))
    }

    /// Returns the underlying validated slice.
    #[must_use]
    pub const fn as_slice(&self) -> &'a [GradientFeature] {
        self.0
    }
}

/// Mutual unique nearest descriptors for pre-validated feature slices without redundant per-pair norm validation.
///
/// # Errors
/// Invalid policy, work/allocation limits, or cancellation; no partial correspondences are returned.
pub fn match_validated_gradients(
    left: ValidatedGradientFeatures<'_>,
    right: ValidatedGradientFeatures<'_>,
    policy: GradientMatchPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<crate::geometry::Correspondence>, LocalError> {
    match_gradients_selected_with_scratch(
        left.0,
        right.0,
        policy,
        None,
        |_| None::<Vec<f64>>,
        |_| None::<Vec<(usize, bool)>>,
        true,
        cancel,
    )
}

/// Explicit ratio alternative for multiscale features: the competing descriptor
/// must lie outside the supplied radius around the best feature in each image.
/// Mutual nearest indices still enforce one-to-one correspondence. Both directions
/// require a finite distinct-location competitor; spatial proximity does not prove
/// landmark identity. Two full descriptor passes are admitted before allocation.
/// # Errors
/// Invalid radius/features/policy, insufficient comparisons, or cancellation.
pub fn match_gradients_distinct_locations(
    left: &[GradientFeature],
    right: &[GradientFeature],
    policy: GradientMatchPolicy,
    competitor_radius: f64,
    cancel: impl Fn() -> bool,
) -> Result<Vec<crate::geometry::Correspondence>, LocalError> {
    if !competitor_radius.is_finite() || competitor_radius < 0. || !competitor_radius.powi(2).is_finite() {
        return Err(LocalError::Invalid);
    }
    match_gradients_selected(left, right, policy, Some(competitor_radius.powi(2)), cancel)
}

/// The caller holds normal matcher/output credit. This helper adds only optional
/// cache storage, charged to the same budget and dropped before returning points.
#[cfg(feature = "raster")]
pub(crate) fn match_gradients_distinct_locations_prepaid(
    left: &[GradientFeature],
    right: &[GradientFeature],
    policy: GradientMatchPolicy,
    competitor_radius: f64,
    budget: &rrrah_core::MemoryBudget,
    cancel: impl Fn() -> bool,
) -> Result<Vec<crate::geometry::Correspondence>, LocalError> {
    if !competitor_radius.is_finite() || competitor_radius < 0. || !competitor_radius.powi(2).is_finite() {
        return Err(LocalError::Invalid);
    }
    match_gradients_selected_with_scratch(
        left,
        right,
        policy,
        Some(competitor_radius.powi(2)),
        |pairs| {
            let bytes = u64::try_from(pairs).ok()?.checked_mul(8)?;
            if budget.available_bytes() < bytes {
                return None;
            }
            // Limit capacity credit as well as requested length. The child is
            // created only after the complete feature suffix is validated.
            budget
                .child(MAX_DISTANCE_CACHE_BYTES)
                .try_buffer(pairs, 0.)
                .ok()
                .filter(|buffer| buffer.capacity_bytes() <= MAX_DISTANCE_CACHE_BYTES)
        },
        |entries| {
            let bytes = u64::try_from(entries)
                .ok()?
                .checked_mul(std::mem::size_of::<(usize, bool)>() as u64)?;
            if budget.available_bytes() < bytes {
                return None;
            }
            budget
                .child(MAX_DISTANCE_CACHE_BYTES)
                .try_buffer(entries, (usize::MAX, false))
                .ok()
                .filter(|buffer| buffer.capacity_bytes() <= MAX_DISTANCE_CACHE_BYTES)
        },
        false,
        cancel,
    )
}

/// Managed variant of distinct-location matching. Input features are caller-owned.
/// Scratch tables and worst-case retained correspondences are admitted before
/// allocation; retained credit follows the result's last shared owner. This is
/// managed allocation admission, not a process RSS bound. An optional exact
/// distance cache uses up to16MiB additional admitted scratch for the second
/// pass. Refused cache admission falls back to recomputation; full work limits
/// and all cancellation checkpoints remain enforced. Matrices above the cache
/// cap may use up to16MiB of optional linear runner-up indices instead. A global
/// runner-up outside the exclusion radius proves the exact distinct competitor;
/// unresolved directions still recompute. Dense banks retain the original path.
/// # Errors
/// Same validation/work/cancellation errors plus memory-budget refusal.
#[cfg(feature = "raster")]
pub fn match_gradients_distinct_locations_managed(
    left: &[GradientFeature],
    right: &[GradientFeature],
    policy: GradientMatchPolicy,
    competitor_radius: f64,
    budget: &rrrah_core::MemoryBudget,
    cancel: impl Fn() -> bool,
) -> Result<rrrah_core::SharedBuffer<crate::geometry::Correspondence>, LocalError> {
    if !competitor_radius.is_finite()
        || competitor_radius < 0.
        || !competitor_radius.powi(2).is_finite()
        || !policy.max_squared_distance.is_finite()
        || !(0. ..=4.).contains(&policy.max_squared_distance)
        || !policy.squared_ratio.is_finite()
        || policy.squared_ratio <= 0.
        || policy.squared_ratio >= 1.
    {
        return Err(LocalError::Invalid);
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    let comparisons = left
        .len()
        .checked_mul(right.len())
        .and_then(|v| v.checked_mul(2))
        .and_then(|v| u64::try_from(v).ok())
        .ok_or(LocalError::Budget)?;
    if comparisons > policy.max_comparisons {
        return Err(LocalError::Budget);
    }
    let scratch = left
        .len()
        .checked_add(right.len())
        .and_then(|v| v.checked_mul(std::mem::size_of::<(f64, f64, usize)>()))
        .and_then(|v| u64::try_from(v).ok())
        .ok_or(LocalError::Budget)?;
    let retained = left
        .len()
        .min(right.len())
        .checked_mul(std::mem::size_of::<crate::geometry::Correspondence>())
        .and_then(|v| u64::try_from(v).ok())
        .ok_or(LocalError::Budget)?;
    let _scratch = budget.try_reserve(scratch).map_err(|_| LocalError::Budget)?;
    let retained = budget.try_reserve(retained).map_err(|_| LocalError::Budget)?;
    let output =
        match_gradients_distinct_locations_prepaid(left, right, policy, competitor_radius, budget, &cancel)?;
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    retained.try_adopt(output).map_err(|_| LocalError::Budget)
}

#[cfg(test)]
#[path = "gradient_batch_tests.rs"]
mod batch_tests;
#[cfg(all(test, feature = "raster"))]
#[path = "gradient_cache_tests.rs"]
mod cache_tests;
#[cfg(test)]
#[path = "gradient_matching_tests.rs"]
mod matching_tests;

// Four independent accumulators preserve each scalar summation order.
// Incomplete blocks evaluate only actual pairs. No heap scratch or unsafe SIMD.
#[inline]
fn distances_four(a: &GradientDescriptor, b: &[GradientFeature]) -> [f64; 4] {
    // No repeated/phantom comparisons in partial blocks.
    if b.len() < 4 {
        let mut output = [0.; 4];
        for (lane, b) in b.iter().enumerate() {
            output[lane] =
                a.0.iter()
                    .zip(&b.descriptor.0)
                    .map(|(x, y)| (x - y) * (x - y))
                    .sum();
        }
        return output;
    }
    let last = 3;
    let b0 = &b[0].descriptor.0;
    let b1 = &b[1.min(last)].descriptor.0;
    let b2 = &b[2.min(last)].descriptor.0;
    let b3 = &b[3.min(last)].descriptor.0;
    let (mut s0, mut s1, mut s2, mut s3) = (0., 0., 0., 0.);
    for base in (0..128).step_by(4) {
        {
            let k = base + 0;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
        }
        {
            let k = base + 1;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
        }
        {
            let k = base + 2;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
        }
        {
            let k = base + 3;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
        }
    }
    [s0, s1, s2, s3]
}

// Eight independent accumulators preserve each scalar summation order for 8-feature blocks.
#[cfg(any(test, all(target_arch = "aarch64", target_os = "macos")))]
fn distances_eight(a: &GradientDescriptor, b: &[GradientFeature]) -> [f64; 8] {
    if b.len() < 8 {
        let mut out = [0.; 8];
        for (block, chunk) in b.chunks(4).enumerate() {
            let v = distances_four(a, chunk);
            out[block * 4..block * 4 + chunk.len()].copy_from_slice(&v[..chunk.len()]);
        }
        return out;
    }
    let b0 = &b[0].descriptor.0;
    let b1 = &b[1].descriptor.0;
    let b2 = &b[2].descriptor.0;
    let b3 = &b[3].descriptor.0;
    let b4 = &b[4].descriptor.0;
    let b5 = &b[5].descriptor.0;
    let b6 = &b[6].descriptor.0;
    let b7 = &b[7].descriptor.0;
    let (mut s0, mut s1, mut s2, mut s3, mut s4, mut s5, mut s6, mut s7) = (0., 0., 0., 0., 0., 0., 0., 0.);
    for k in 0..128 {
        let x = a.0[k];
        let d0 = x - b0[k];
        s0 += d0 * d0;
        let d1 = x - b1[k];
        s1 += d1 * d1;
        let d2 = x - b2[k];
        s2 += d2 * d2;
        let d3 = x - b3[k];
        s3 += d3 * d3;
        let d4 = x - b4[k];
        s4 += d4 * d4;
        let d5 = x - b5[k];
        s5 += d5 * d5;
        let d6 = x - b6[k];
        s6 += d6 * d6;
        let d7 = x - b7[k];
        s7 += d7 * d7;
    }
    [s0, s1, s2, s3, s4, s5, s6, s7]
}

// Sixteen independent lanes preserve every per-pair addition order.
// Partial blocks reuse the exact four-lane/scalar paths without padding work.
#[cfg(any(test, all(target_arch = "aarch64", target_os = "macos")))]
#[allow(clippy::too_many_lines)] // Explicit independent lanes preserve ordered f64 sums.
fn distances_sixteen(a: &GradientDescriptor, b: &[GradientFeature]) -> [f64; 16] {
    if b.len() < 16 {
        let mut out = [0.; 16];
        for (block, chunk) in b.chunks(4).enumerate() {
            let v = distances_four(a, chunk);
            out[block * 4..block * 4 + chunk.len()].copy_from_slice(&v[..chunk.len()]);
        }
        return out;
    }
    let b0 = &b[0].descriptor.0;
    let b1 = &b[1].descriptor.0;
    let b2 = &b[2].descriptor.0;
    let b3 = &b[3].descriptor.0;
    let b4 = &b[4].descriptor.0;
    let b5 = &b[5].descriptor.0;
    let b6 = &b[6].descriptor.0;
    let b7 = &b[7].descriptor.0;
    let b8 = &b[8].descriptor.0;
    let b9 = &b[9].descriptor.0;
    let b10 = &b[10].descriptor.0;
    let b11 = &b[11].descriptor.0;
    let b12 = &b[12].descriptor.0;
    let b13 = &b[13].descriptor.0;
    let b14 = &b[14].descriptor.0;
    let b15 = &b[15].descriptor.0;
    let (
        mut s0,
        mut s1,
        mut s2,
        mut s3,
        mut s4,
        mut s5,
        mut s6,
        mut s7,
        mut s8,
        mut s9,
        mut s10,
        mut s11,
        mut s12,
        mut s13,
        mut s14,
        mut s15,
    ) = (0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0.);
    for base in (0..128).step_by(4) {
        {
            let k = base;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
            let d4 = x - b4[k];
            s4 += d4 * d4;
            let d5 = x - b5[k];
            s5 += d5 * d5;
            let d6 = x - b6[k];
            s6 += d6 * d6;
            let d7 = x - b7[k];
            s7 += d7 * d7;
            let d8 = x - b8[k];
            s8 += d8 * d8;
            let d9 = x - b9[k];
            s9 += d9 * d9;
            let d10 = x - b10[k];
            s10 += d10 * d10;
            let d11 = x - b11[k];
            s11 += d11 * d11;
            let d12 = x - b12[k];
            s12 += d12 * d12;
            let d13 = x - b13[k];
            s13 += d13 * d13;
            let d14 = x - b14[k];
            s14 += d14 * d14;
            let d15 = x - b15[k];
            s15 += d15 * d15;
        }
        {
            let k = base + 1;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
            let d4 = x - b4[k];
            s4 += d4 * d4;
            let d5 = x - b5[k];
            s5 += d5 * d5;
            let d6 = x - b6[k];
            s6 += d6 * d6;
            let d7 = x - b7[k];
            s7 += d7 * d7;
            let d8 = x - b8[k];
            s8 += d8 * d8;
            let d9 = x - b9[k];
            s9 += d9 * d9;
            let d10 = x - b10[k];
            s10 += d10 * d10;
            let d11 = x - b11[k];
            s11 += d11 * d11;
            let d12 = x - b12[k];
            s12 += d12 * d12;
            let d13 = x - b13[k];
            s13 += d13 * d13;
            let d14 = x - b14[k];
            s14 += d14 * d14;
            let d15 = x - b15[k];
            s15 += d15 * d15;
        }
        {
            let k = base + 2;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
            let d4 = x - b4[k];
            s4 += d4 * d4;
            let d5 = x - b5[k];
            s5 += d5 * d5;
            let d6 = x - b6[k];
            s6 += d6 * d6;
            let d7 = x - b7[k];
            s7 += d7 * d7;
            let d8 = x - b8[k];
            s8 += d8 * d8;
            let d9 = x - b9[k];
            s9 += d9 * d9;
            let d10 = x - b10[k];
            s10 += d10 * d10;
            let d11 = x - b11[k];
            s11 += d11 * d11;
            let d12 = x - b12[k];
            s12 += d12 * d12;
            let d13 = x - b13[k];
            s13 += d13 * d13;
            let d14 = x - b14[k];
            s14 += d14 * d14;
            let d15 = x - b15[k];
            s15 += d15 * d15;
        }
        {
            let k = base + 3;
            let x = a.0[k];
            let d0 = x - b0[k];
            s0 += d0 * d0;
            let d1 = x - b1[k];
            s1 += d1 * d1;
            let d2 = x - b2[k];
            s2 += d2 * d2;
            let d3 = x - b3[k];
            s3 += d3 * d3;
            let d4 = x - b4[k];
            s4 += d4 * d4;
            let d5 = x - b5[k];
            s5 += d5 * d5;
            let d6 = x - b6[k];
            s6 += d6 * d6;
            let d7 = x - b7[k];
            s7 += d7 * d7;
            let d8 = x - b8[k];
            s8 += d8 * d8;
            let d9 = x - b9[k];
            s9 += d9 * d9;
            let d10 = x - b10[k];
            s10 += d10 * d10;
            let d11 = x - b11[k];
            s11 += d11 * d11;
            let d12 = x - b12[k];
            s12 += d12 * d12;
            let d13 = x - b13[k];
            s13 += d13 * d13;
            let d14 = x - b14[k];
            s14 += d14 * d14;
            let d15 = x - b15[k];
            s15 += d15 * d15;
        }
    }
    [
        s0, s1, s2, s3, s4, s5, s6, s7, s8, s9, s10, s11, s12, s13, s14, s15,
    ]
}

fn match_gradients_selected(
    left: &[GradientFeature],
    right: &[GradientFeature],
    policy: GradientMatchPolicy,
    distinct_radius_squared: Option<f64>,
    cancel: impl Fn() -> bool,
) -> Result<Vec<crate::geometry::Correspondence>, LocalError> {
    match_gradients_selected_with_cache(
        left,
        right,
        policy,
        distinct_radius_squared,
        |_| None::<Vec<f64>>,
        cancel,
    )
}

// Cache only immutable pair distances within one matcher call. Refused optional
// scratch never changes admission of the original exhaustive recipe.
const MAX_DISTANCE_CACHE_BYTES: u64 = 16 * 1024 * 1024;
fn distance_cache_pairs(left: usize, right: usize, distinct: bool) -> Option<usize> {
    if !distinct {
        return None;
    }
    left.checked_mul(right)
        .filter(|&n| n >= 4096 && n <= MAX_DISTANCE_CACHE_BYTES as usize / std::mem::size_of::<f64>())
}

#[inline]
fn gradient_feature_is_valid(feature: &GradientFeature) -> bool {
    if feature.position.iter().any(|v| !v.is_finite()) {
        return false;
    }
    let d = &feature.descriptor.0;
    let mut s0 = 0.0;
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    let mut s3 = 0.0;
    let mut has_neg = false;
    for c in d.as_chunks::<4>().0 {
        let [v0, v1, v2, v3] = *c;
        has_neg |= v0 < 0.0 || v1 < 0.0 || v2 < 0.0 || v3 < 0.0;
        s0 += v0 * v0;
        s1 += v1 * v1;
        s2 += v2 * v2;
        s3 += v3 * v3;
    }
    let norm_sq = (s0 + s1) + (s2 + s3);
    !has_neg && norm_sq.is_finite() && (norm_sq - 1.0).abs() <= 1e-6
}

fn match_gradients_selected_with_cache<C: std::ops::DerefMut<Target = [f64]>>(
    left: &[GradientFeature],
    right: &[GradientFeature],
    policy: GradientMatchPolicy,
    distinct_radius_squared: Option<f64>,
    make_cache: impl FnOnce(usize) -> Option<C>,
    cancel: impl Fn() -> bool,
) -> Result<Vec<crate::geometry::Correspondence>, LocalError> {
    match_gradients_selected_with_scratch(
        left,
        right,
        policy,
        distinct_radius_squared,
        make_cache,
        |_| None::<Vec<(usize, bool)>>,
        false,
        cancel,
    )
}

fn distance_runner_entries(left: usize, right: usize) -> Option<usize> {
    let pairs = left.checked_mul(right)?;
    if pairs <= MAX_DISTANCE_CACHE_BYTES as usize / std::mem::size_of::<f64>() {
        return None;
    }
    left.checked_add(right).filter(|&entries| {
        entries
            .checked_mul(std::mem::size_of::<(usize, bool)>())
            .is_some_and(|bytes| bytes <= MAX_DISTANCE_CACHE_BYTES as usize)
    })
}

#[allow(clippy::too_many_arguments)]
fn match_gradients_selected_with_scratch<
    C: std::ops::DerefMut<Target = [f64]>,
    U: std::ops::DerefMut<Target = [(usize, bool)]>,
>(
    left: &[GradientFeature],
    right: &[GradientFeature],
    policy: GradientMatchPolicy,
    distinct_radius_squared: Option<f64>,
    make_cache: impl FnOnce(usize) -> Option<C>,
    make_runners: impl FnOnce(usize) -> Option<U>,
    skip_validation: bool,
    cancel: impl Fn() -> bool,
) -> Result<Vec<crate::geometry::Correspondence>, LocalError> {
    if !policy.max_squared_distance.is_finite()
        || !(0. ..=4.).contains(&policy.max_squared_distance)
        || !policy.squared_ratio.is_finite()
        || policy.squared_ratio <= 0.
        || policy.squared_ratio >= 1.
    {
        return Err(LocalError::Invalid);
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    let work = u64::try_from(left.len())
        .ok()
        .and_then(|a| u64::try_from(right.len()).ok().and_then(|b| a.checked_mul(b)))
        .ok_or(LocalError::Budget)?;
    let work = work
        .checked_mul(if distinct_radius_squared.is_some() { 2 } else { 1 })
        .ok_or(LocalError::Budget)?;
    if work > policy.max_comparisons {
        return Err(LocalError::Budget);
    }
    let runner_entries =
        distinct_radius_squared.and_then(|_| distance_runner_entries(left.len(), right.len()));
    let mut bounds = [([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]); 2];
    if !skip_validation {
        for (index, feature) in left.iter().chain(right).enumerate() {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            if !gradient_feature_is_valid(feature) {
                return Err(LocalError::Invalid);
            }
            if runner_entries.is_some() {
                let (low, high) = &mut bounds[usize::from(index >= left.len())];
                for axis in 0..2 {
                    low[axis] = low[axis].min(feature.position[axis]);
                    high[axis] = high[axis].max(feature.position[axis]);
                }
            }
        }
    }
    if left.is_empty() || right.is_empty() {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        return Ok(Vec::new());
    }
    const STACK_CAP: usize = 32;
    let init = (f64::INFINITY, f64::INFINITY, usize::MAX);
    let mut forward_stack = [init; STACK_CAP];
    let mut forward_heap = Vec::new();
    let forward: &mut [(f64, f64, usize)] = if left.len() <= STACK_CAP {
        &mut forward_stack[..left.len()]
    } else {
        forward_heap
            .try_reserve_exact(left.len())
            .map_err(|_| LocalError::Budget)?;
        forward_heap.resize(left.len(), init);
        &mut forward_heap
    };
    let mut reverse_stack = [init; STACK_CAP];
    let mut reverse_heap = Vec::new();
    let reverse: &mut [(f64, f64, usize)] = if right.len() <= STACK_CAP {
        &mut reverse_stack[..right.len()]
    } else {
        reverse_heap
            .try_reserve_exact(right.len())
            .map_err(|_| LocalError::Budget)?;
        reverse_heap.resize(right.len(), init);
        &mut reverse_heap
    };
    let mut distance_cache = distance_cache_pairs(left.len(), right.len(), distinct_radius_squared.is_some())
        .and_then(|pairs| make_cache(pairs).filter(|values| values.len() == pairs));
    let contained = distinct_radius_squared.is_some_and(|radius| {
        bounds
            .iter()
            .any(|(low, high)| (high[0] - low[0]).powi(2) + (high[1] - low[1]).powi(2) <= radius)
    });
    let mut runners = runner_entries
        .filter(|_| !contained)
        .and_then(|entries| make_runners(entries).filter(|values| values.len() == entries));
    let update_runner = |best: &mut (f64, f64, usize), runner: &mut (usize, bool), distance: f64, index| {
        if distance < best.0 {
            runner.0 = best.2;
            *best = (distance, best.0, index);
        } else if distance < best.1 {
            best.1 = distance;
            runner.0 = index;
        }
    };
    let update = |best: &mut (f64, f64, usize), distance, index| {
        if distance < best.0 {
            *best = (distance, best.0, index);
        } else {
            best.1 = best.1.min(distance);
        }
    };
    let first_pass_step = |i: usize,
                           j_start: usize,
                           distances: &[f64],
                           forward: &mut [(f64, f64, usize)],
                           reverse: &mut [(f64, f64, usize)],
                           runners: &mut Option<U>,
                           distance_cache: &mut Option<C>,
                           right_len: usize,
                           left_len: usize| {
        if let Some(cache) = distance_cache.as_mut() {
            let start = i * right_len + j_start;
            cache[start..start + distances.len()].copy_from_slice(distances);
        }
        if let Some(runners) = runners.as_mut() {
            for (lane, &distance) in distances.iter().enumerate() {
                let j = j_start + lane;
                update_runner(&mut forward[i], &mut runners[i], distance, j);
                update_runner(&mut reverse[j], &mut runners[left_len + j], distance, i);
            }
        } else {
            for (lane, &distance) in distances.iter().enumerate() {
                let j = j_start + lane;
                update(&mut forward[i], distance, j);
                update(&mut reverse[j], distance, i);
            }
        }
    };
    if runners.is_none() && distance_cache.is_none() {
        let cutoff_guard = if distinct_radius_squared.is_none() {
            (policy.max_squared_distance / policy.squared_ratio).mul_add(1.0 + 1e-12, 1e-15)
        } else {
            f64::INFINITY
        };
        for (i, a) in left.iter().enumerate() {
            let mut best_i = forward[i];
            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            {
                let mut j_start = 0;
                let mut chunks16 = right.chunks_exact(16);
                for chunk in &mut chunks16 {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_sixteen(&a.descriptor, chunk);
                    for (lane, distance) in distances.into_iter().enumerate() {
                        if distance <= cutoff_guard {
                            let j = j_start + lane;
                            update(&mut best_i, distance, j);
                            update(&mut reverse[j], distance, i);
                        }
                    }
                    j_start += 16;
                }
                let mut chunks8 = chunks16.remainder().chunks_exact(8);
                for chunk in &mut chunks8 {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_eight(&a.descriptor, chunk);
                    for (lane, distance) in distances.into_iter().enumerate() {
                        if distance <= cutoff_guard {
                            let j = j_start + lane;
                            update(&mut best_i, distance, j);
                            update(&mut reverse[j], distance, i);
                        }
                    }
                    j_start += 8;
                }
                for chunk in chunks8.remainder().chunks(4) {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_four(&a.descriptor, chunk);
                    for (lane, &distance) in distances[..chunk.len()].iter().enumerate() {
                        if distance <= cutoff_guard {
                            let j = j_start + lane;
                            update(&mut best_i, distance, j);
                            update(&mut reverse[j], distance, i);
                        }
                    }
                    j_start += chunk.len();
                }
            }
            #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
            {
                for (block, chunk) in right.chunks(4).enumerate() {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_four(&a.descriptor, chunk);
                    for (lane, &distance) in distances[..chunk.len()].iter().enumerate() {
                        if distance <= cutoff_guard {
                            let j = block * 4 + lane;
                            update(&mut best_i, distance, j);
                            update(&mut reverse[j], distance, i);
                        }
                    }
                }
            }
            forward[i] = best_i;
        }
    } else {
        for (i, a) in left.iter().enumerate() {
            #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
            {
                let mut j_start = 0;
                let mut chunks16 = right.chunks_exact(16);
                for chunk in &mut chunks16 {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_sixteen(&a.descriptor, chunk);
                    first_pass_step(
                        i,
                        j_start,
                        &distances,
                        forward,
                        reverse,
                        &mut runners,
                        &mut distance_cache,
                        right.len(),
                        left.len(),
                    );
                    j_start += 16;
                }
                let mut chunks8 = chunks16.remainder().chunks_exact(8);
                for chunk in &mut chunks8 {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_eight(&a.descriptor, chunk);
                    first_pass_step(
                        i,
                        j_start,
                        &distances,
                        forward,
                        reverse,
                        &mut runners,
                        &mut distance_cache,
                        right.len(),
                        left.len(),
                    );
                    j_start += 8;
                }
                for chunk in chunks8.remainder().chunks(4) {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_four(&a.descriptor, chunk);
                    first_pass_step(
                        i,
                        j_start,
                        &distances[..chunk.len()],
                        forward,
                        reverse,
                        &mut runners,
                        &mut distance_cache,
                        right.len(),
                        left.len(),
                    );
                    j_start += chunk.len();
                }
            }
            #[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
            {
                for (block, chunk) in right.chunks(4).enumerate() {
                    for _ in chunk {
                        if cancel() {
                            return Err(LocalError::Cancelled);
                        }
                    }
                    let distances = distances_four(&a.descriptor, chunk);
                    first_pass_step(
                        i,
                        block * 4,
                        &distances[..chunk.len()],
                        forward,
                        reverse,
                        &mut runners,
                        &mut distance_cache,
                        right.len(),
                        left.len(),
                    );
                }
            }
        }
    }
    if let Some(radius) = distinct_radius_squared {
        if let Some(runners) = runners.as_mut() {
            let (forward_runners, reverse_runners) = runners.split_at_mut(left.len());
            for (best, runner) in forward.iter_mut().zip(forward_runners) {
                if runner.0 != usize::MAX {
                    let a = right[best.2].position;
                    let b = right[runner.0].position;
                    runner.1 = (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) > radius;
                }
                if !runner.1 {
                    best.1 = f64::INFINITY;
                }
            }
            for (best, runner) in reverse.iter_mut().zip(reverse_runners) {
                if runner.0 != usize::MAX {
                    let a = left[best.2].position;
                    let b = left[runner.0].position;
                    runner.1 = (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) > radius;
                }
                if !runner.1 {
                    best.1 = f64::INFINITY;
                }
            }
            // No proved competitor: remove per-pair optimized-path branches.
        } else {
            for best in forward.iter_mut().chain(reverse.iter_mut()) {
                best.1 = f64::INFINITY;
            }
        }
        if runners.as_ref().is_some_and(|r| !r.iter().any(|runner| runner.1)) {
            runners = None;
        }
        for (i, a) in left.iter().enumerate() {
            for (block, chunk) in right.chunks(4).enumerate() {
                for _ in chunk {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                }
                if runners.as_ref().is_some_and(|r| {
                    r[i].1
                        && r[left.len() + block * 4..left.len() + block * 4 + chunk.len()]
                            .iter()
                            .all(|runner| runner.1)
                }) {
                    continue;
                }
                let distances = if let Some(cache) = distance_cache.as_ref() {
                    let start = i * right.len() + block * 4;
                    let mut values = [0.; 4];
                    values[..chunk.len()].copy_from_slice(&cache[start..start + chunk.len()]);
                    values
                } else {
                    distances_four(&a.descriptor, chunk)
                };
                for (lane, b) in chunk.iter().enumerate() {
                    let j = block * 4 + lane;

                    let distance = distances[lane];
                    let nearest = right[forward[i].2].position;
                    if !runners.as_ref().is_some_and(|r| r[i].1)
                        && (b.position[0] - nearest[0]).powi(2) + (b.position[1] - nearest[1]).powi(2)
                            > radius
                    {
                        forward[i].1 = forward[i].1.min(distance);
                    }
                    let nearest = left[reverse[j].2].position;
                    if !runners.as_ref().is_some_and(|r| r[left.len() + j].1)
                        && (a.position[0] - nearest[0]).powi(2) + (a.position[1] - nearest[1]).powi(2)
                            > radius
                    {
                        reverse[j].1 = reverse[j].1.min(distance);
                    }
                }
            }
        }
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(left.len().min(right.len()))
        .map_err(|_| LocalError::Budget)?;
    for (i, &(distance, second, j)) in forward.iter().enumerate() {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        if (distinct_radius_squared.is_some() && !second.is_finite())
            || distance > policy.max_squared_distance
            || distance >= second * policy.squared_ratio
        {
            continue;
        }
        let (back, next, index) = reverse[j];
        if index == i
            && back < next * policy.squared_ratio
            && (distinct_radius_squared.is_none() || next.is_finite())
        {
            output.push(crate::geometry::Correspondence {
                source: left[i].position,
                target: right[j].position,
            });
        }
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(output)
}

/// Describe a rotated 16x16 sampling grid with 4x4 cells and eight direction
/// bins. Directions interpolate circularly; cells have fixed boundaries.
/// Gaussian weighting, unit normalization, clipping at .2 and renormalization
/// define this recipe. Position/orientation/scale are caller supplied.
/// `max_samples` counts grid sites (256); each site reads four bilinear samples.
/// Uniform patches return None. Only fully opaque sampled pixels are admitted.
/// No heap allocations or image-wide scratch are used.
///
/// # Errors
/// Invalid coordinates/scale/orientation, boundary/alpha refusal, insufficient
/// work admission, or cancellation. No partial descriptor is returned.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn describe_gradient(
    image: &LinearRgbaView<'_>,
    position: [f64; 2],
    scale: f64,
    angle: f64,
    max_samples: u64,
    cancel: impl Fn() -> bool,
) -> Result<Option<GradientDescriptor>, LocalError> {
    describe_gradient_cells(image, position, scale, angle, max_samples, false, cancel)
}

/// Explicit alternative to fixed spatial cells: each grid sample contributes to
/// its adjacent cell centers in x/y and adjacent circular direction bins.
/// Contributions beyond the 4x4 window are discarded. Sampling, Gaussian weight,
/// clipping and normalization retain the original recipe. This is not a SIFT
/// detector or scale-selection implementation. No upstream source is copied.
///
/// # Errors
/// Same coordinate, opacity, work and cancellation refusals as `describe_gradient`.
pub fn describe_gradient_interpolated(
    image: &LinearRgbaView<'_>,
    position: [f64; 2],
    scale: f64,
    angle: f64,
    max_samples: u64,
    cancel: impl Fn() -> bool,
) -> Result<Option<GradientDescriptor>, LocalError> {
    describe_gradient_cells(image, position, scale, angle, max_samples, true, cancel)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_arguments
)]
fn describe_gradient_cells(
    image: &LinearRgbaView<'_>,
    position: [f64; 2],
    scale: f64,
    angle: f64,
    max_samples: u64,
    interpolate: bool,
    cancel: impl Fn() -> bool,
) -> Result<Option<GradientDescriptor>, LocalError> {
    if !scale.is_finite() || scale <= 0. || !angle.is_finite() || position.iter().any(|v| !v.is_finite()) {
        return Err(LocalError::Invalid);
    }
    if max_samples < 256 {
        return Err(LocalError::Budget);
    }
    let (width, height) = image.dimensions();
    let sample = |x: f64, y: f64| -> Result<f64, LocalError> {
        if !x.is_finite()
            || !y.is_finite()
            || x < 0.
            || y < 0.
            || x + 1. >= f64::from(width)
            || y + 1. >= f64::from(height)
        {
            return Err(LocalError::Invalid);
        }
        let (ix, iy) = (x.floor() as u32, y.floor() as u32);
        let (tx, ty) = (x - f64::from(ix), y - f64::from(iy));
        let mut values = [0.; 4];
        for dy in 0..2 {
            for dx in 0..2 {
                let p = image
                    .pixel(ix + dx, iy + dy)
                    .ok_or(LocalError::Invalid)?
                    .map(|v| f64::from(f32::from_bits(v)));
                if p[3] != 1. {
                    return Err(LocalError::UnsupportedPixels);
                }
                values[(dy * 2 + dx) as usize] = p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722;
            }
        }
        // Difference-form interpolation preserves a constant exactly, including
        // rotated fractional sampling. Weighted sums can invent tiny gradients.
        let top = values[0] + (values[1] - values[0]) * tx;
        let bottom = values[2] + (values[3] - values[2]) * tx;
        Ok(top + (bottom - top) * ty)
    };
    let weights = desc_gauss_weights();
    let (sin, cos) = angle.sin_cos();
    let mut descriptor = [0.; 128];
    for row in 0..16 {
        for col in 0..16 {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let (u, v) = (f64::from(col) - 7.5, f64::from(row) - 7.5);
            let x = position[0] + scale * (u * cos - v * sin);
            let y = position[1] + scale * (u * sin + v * cos);
            let gx = sample(x + scale * cos, y + scale * sin)? - sample(x - scale * cos, y - scale * sin)?;
            let gy = sample(x - scale * sin, y + scale * cos)? - sample(x + scale * sin, y - scale * cos)?;
            let magnitude = fast_hypot(gx, gy) * weights[row as usize][col as usize];
            let direction = gy.atan2(gx).rem_euclid(std::f64::consts::TAU) * 8. / std::f64::consts::TAU;
            let bin = direction.floor() as usize;
            let fraction = direction - bin as f64;
            if interpolate {
                let cx = (f64::from(col) + 0.5) / 4. - 0.5;
                let cy = (f64::from(row) + 0.5) / 4. - 0.5;
                let ix = cx.floor() as i32;
                let iy = cy.floor() as i32;
                let fx = cx - f64::from(ix);
                let fy = cy - f64::from(iy);
                for dy in 0..2 {
                    for dx in 0..2 {
                        let xcell = ix + dx;
                        let ycell = iy + dy;
                        if !(0..4).contains(&xcell) || !(0..4).contains(&ycell) {
                            continue;
                        }
                        let weight = magnitude
                            * if dx == 0 { 1. - fx } else { fx }
                            * if dy == 0 { 1. - fy } else { fy };
                        let cell = (ycell * 4 + xcell) as usize * 8;
                        descriptor[cell + bin % 8] += weight * (1. - fraction);
                        descriptor[cell + (bin + 1) % 8] += weight * fraction;
                    }
                }
            } else {
                let cell = ((row / 4) * 4 + col / 4) as usize * 8;
                descriptor[cell + bin % 8] += magnitude * (1. - fraction);
                descriptor[cell + (bin + 1) % 8] += magnitude * fraction;
            }
        }
    }
    let normalize = |values: &mut [f64; 128]| {
        let norm = values.iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm == 0. || !norm.is_finite() {
            return false;
        }
        for v in values {
            *v /= norm;
        }
        true
    };
    if !normalize(&mut descriptor) {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        return Ok(None);
    }
    for v in &mut descriptor {
        *v = v.min(0.2);
    }
    if !normalize(&mut descriptor) {
        return Err(LocalError::Invalid);
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(Some(GradientDescriptor(descriptor)))
}

#[inline]
fn fast_hypot(gx: f64, gy: f64) -> f64 {
    let mag_sq = gx * gx + gy * gy;
    if mag_sq.is_finite() && mag_sq > 1e-300 {
        mag_sq.sqrt()
    } else {
        gx.hypot(gy)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn gradient_orientation_from_gray(
    gray: &[f64],
    width: u32,
    height: u32,
    position: [u32; 2],
    cancel: &impl Fn() -> bool,
) -> Result<Option<f64>, LocalError> {
    let [x, y] = position;
    if x < 9
        || y < 9
        || x.checked_add(9).is_none_or(|v| v >= width)
        || y.checked_add(9).is_none_or(|v| v >= height)
    {
        return Err(LocalError::Invalid);
    }
    let w = width as usize;
    let weights = orient_gauss_weights();
    let mut histogram = [0.; 36];
    for row in 0..16_u32 {
        let py = (y - 8 + row) as usize;
        let row_cur = py * w;
        let row_prev = (py - 1) * w;
        let row_next = (py + 1) * w;
        for col in 0..16_u32 {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let px = (x - 8 + col) as usize;
            let gx = gray[row_cur + px + 1] - gray[row_cur + px - 1];
            let gy = gray[row_next + px] - gray[row_prev + px];
            let magnitude = fast_hypot(gx, gy) * weights[row as usize][col as usize];
            let direction = gy.atan2(gx).rem_euclid(std::f64::consts::TAU) * 36. / std::f64::consts::TAU;
            let bin = direction.floor() as usize;
            let fraction = direction - bin as f64;
            histogram[bin % 36] += magnitude * (1. - fraction);
            histogram[(bin + 1) % 36] += magnitude * fraction;
        }
    }
    for _ in 0..6 {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        histogram =
            std::array::from_fn(|i| (histogram[(i + 35) % 36] + histogram[i] + histogram[(i + 1) % 36]) / 3.);
    }
    let best = (0..36)
        .max_by(|&a, &b| histogram[a].total_cmp(&histogram[b]))
        .unwrap();
    let peak = histogram[best];
    if !peak.is_finite() {
        return Err(LocalError::Invalid);
    }
    let tied = histogram.iter().enumerate().any(|(i, &v)| {
        i != best
            && i != (best + 1) % 36
            && i != (best + 35) % 36
            && (peak - v).abs() <= peak * f64::EPSILON * 8.
    });
    let result = if peak == 0. || tied {
        None
    } else {
        let (previous, next) = (histogram[(best + 35) % 36], histogram[(best + 1) % 36]);
        let denominator = previous - 2. * peak + next;
        let offset = if denominator == 0. {
            0.
        } else {
            0.5 * (previous - next) / denominator
        };
        Some(
            ((best as f64 + offset.clamp(-0.5, 0.5)) * std::f64::consts::TAU / 36.)
                .rem_euclid(std::f64::consts::TAU),
        )
    };
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(result)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_arguments
)]
fn describe_gradient_cells_from_gray(
    gray: &[f64],
    width: u32,
    height: u32,
    position: [f64; 2],
    scale: f64,
    angle: f64,
    interpolate: bool,
    cancel: &impl Fn() -> bool,
) -> Result<Option<GradientDescriptor>, LocalError> {
    if !scale.is_finite() || scale <= 0. || !angle.is_finite() || position.iter().any(|v| !v.is_finite()) {
        return Err(LocalError::Invalid);
    }
    let w = width as usize;
    let wf = f64::from(width);
    let hf = f64::from(height);
    let sample = |x: f64, y: f64| -> Result<f64, LocalError> {
        if !x.is_finite() || !y.is_finite() || x < 0. || y < 0. || x + 1. >= wf || y + 1. >= hf {
            return Err(LocalError::Invalid);
        }
        let (ix, iy) = (x.floor() as usize, y.floor() as usize);
        let (tx, ty) = (x - ix as f64, y - iy as f64);
        let row0 = iy * w + ix;
        let row1 = row0 + w;
        let r0 = &gray[row0..row0 + 2];
        let r1 = &gray[row1..row1 + 2];
        let top = r0[0] + (r0[1] - r0[0]) * tx;
        let bottom = r1[0] + (r1[1] - r1[0]) * tx;
        Ok(top + (bottom - top) * ty)
    };
    let weights = desc_gauss_weights();
    let interp_cells = if interpolate {
        Some(interp_cell_table())
    } else {
        None
    };
    let (sin, cos) = angle.sin_cos();
    let step_cos = scale * cos;
    let step_sin = scale * sin;
    let all_in_bounds = [
        (-8.5_f64, -7.5_f64),
        (8.5_f64, -7.5_f64),
        (-8.5_f64, 7.5_f64),
        (8.5_f64, 7.5_f64),
        (-7.5_f64, -8.5_f64),
        (7.5_f64, -8.5_f64),
        (-7.5_f64, 8.5_f64),
        (7.5_f64, 8.5_f64),
    ]
    .iter()
    .all(|&(u, v)| {
        let x = position[0] + scale * (u * cos - v * sin);
        let y = position[1] + scale * (u * sin + v * cos);
        x.is_finite() && y.is_finite() && x >= 1e-9 && y >= 1e-9 && x + 1.0 < wf - 1e-9 && y + 1.0 < hf - 1e-9
    });
    let sample_unchecked = |x: f64, y: f64| -> f64 {
        let (ix, iy) = (x.floor() as usize, y.floor() as usize);
        let (tx, ty) = (x - ix as f64, y - iy as f64);
        let row0 = iy * w + ix;
        let row1 = row0 + w;
        let r0 = &gray[row0..row0 + 2];
        let r1 = &gray[row1..row1 + 2];
        let top = r0[0] + (r0[1] - r0[0]) * tx;
        let bottom = r1[0] + (r1[1] - r1[0]) * tx;
        top + (bottom - top) * ty
    };
    let mut descriptor = [0.; 128];
    for row in 0..16_usize {
        for col in 0..16_usize {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let (u, v) = (f64::from(col as u32) - 7.5, f64::from(row as u32) - 7.5);
            let x = position[0] + scale * (u * cos - v * sin);
            let y = position[1] + scale * (u * sin + v * cos);
            let (gx, gy) = if all_in_bounds {
                (
                    sample_unchecked(x + step_cos, y + step_sin)
                        - sample_unchecked(x - step_cos, y - step_sin),
                    sample_unchecked(x - step_sin, y + step_cos)
                        - sample_unchecked(x + step_sin, y - step_cos),
                )
            } else {
                (
                    sample(x + step_cos, y + step_sin)? - sample(x - step_cos, y - step_sin)?,
                    sample(x - step_sin, y + step_cos)? - sample(x + step_sin, y - step_cos)?,
                )
            };
            let magnitude = fast_hypot(gx, gy) * weights[row][col];
            let direction = gy.atan2(gx).rem_euclid(std::f64::consts::TAU) * 8. / std::f64::consts::TAU;
            let bin = direction.floor() as usize;
            let fraction = direction - bin as f64;
            let b0 = bin % 8;
            let b1 = (bin + 1) % 8;
            if let Some(table) = interp_cells {
                let ic = &table[row][col];
                for &(cell, wx, wy) in &ic.entries[..ic.count as usize] {
                    let weight = magnitude * wx * wy;
                    descriptor[cell + b0] += weight * (1. - fraction);
                    descriptor[cell + b1] += weight * fraction;
                }
            } else {
                let cell = ((row / 4) * 4 + col / 4) * 8;
                descriptor[cell + b0] += magnitude * (1. - fraction);
                descriptor[cell + b1] += magnitude * fraction;
            }
        }
    }
    let normalize = |values: &mut [f64; 128]| {
        let norm = values.iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm == 0. || !norm.is_finite() {
            return false;
        }
        for v in values {
            *v /= norm;
        }
        true
    };
    if !normalize(&mut descriptor) {
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        return Ok(None);
    }
    for v in &mut descriptor {
        *v = v.min(0.2);
    }
    if !normalize(&mut descriptor) {
        return Err(LocalError::Invalid);
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(Some(GradientDescriptor(descriptor)))
}

#[cfg(test)]
mod validated_tests {
    use super::*;

    fn unit_feature(x: f64, y: f64, seed: usize) -> GradientFeature {
        let mut bins = [0.0_f64; 128];
        for (i, slot) in bins.iter_mut().enumerate() {
            *slot = ((i + seed * 7) % 13 + 1) as f64;
        }
        let norm = bins.iter().map(|v| v * v).sum::<f64>().sqrt();
        for slot in &mut bins {
            *slot /= norm;
        }
        GradientFeature {
            position: [x, y],
            descriptor: GradientDescriptor(bins),
        }
    }

    #[test]
    fn distances_eight_matches_distances_four_bit_identically() {
        let query = unit_feature(10.0, 20.0, 1);
        let right: Vec<_> = (0..8)
            .map(|i| unit_feature(i as f64 * 5.0, i as f64 * 3.0, i + 2))
            .collect();
        let d8 = distances_eight(&query.descriptor, &right);
        let d4_lo = distances_four(&query.descriptor, &right[..4]);
        let d4_hi = distances_four(&query.descriptor, &right[4..]);
        for i in 0..4 {
            assert_eq!(d8[i].to_bits(), d4_lo[i].to_bits());
            assert_eq!(d8[4 + i].to_bits(), d4_hi[i].to_bits());
        }
    }

    #[test]
    fn validated_gradient_matching_is_identical_and_rejects_bad_features() {
        let left: Vec<_> = (0..12)
            .map(|i| unit_feature(i as f64 * 10.0, i as f64 * 11.0, i))
            .collect();
        let right: Vec<_> = (0..12)
            .map(|i| unit_feature(i as f64 * 10.0 + 1.0, i as f64 * 11.0 - 1.0, i))
            .collect();
        let policy = GradientMatchPolicy {
            max_comparisons: 1024,
            max_squared_distance: 0.5,
            squared_ratio: 0.7,
        };
        let expected = match_gradients(&left, &right, policy, || false).unwrap();
        let v_left = ValidatedGradientFeatures::new(&left, || false).unwrap();
        let v_right = ValidatedGradientFeatures::new(&right, || false).unwrap();
        let actual = match_validated_gradients(v_left, v_right, policy, || false).unwrap();
        let coords = |v: &[crate::geometry::Correspondence]| -> Vec<([f64; 2], [f64; 2])> {
            v.iter().map(|c| (c.source, c.target)).collect()
        };
        assert_eq!(coords(&actual), coords(&expected));
        assert!(!actual.is_empty());

        let mut bad_pos = left[0];
        bad_pos.position[0] = f64::NAN;
        assert_eq!(
            ValidatedGradientFeatures::new(&[bad_pos], || false).unwrap_err(),
            LocalError::Invalid
        );

        let mut bad_neg = left[0];
        bad_neg.descriptor.0[0] = -0.1;
        assert_eq!(
            ValidatedGradientFeatures::new(&[bad_neg], || false).unwrap_err(),
            LocalError::Invalid
        );

        let mut bad_norm = left[0];
        bad_norm.descriptor.0[0] = 2.0;
        assert_eq!(
            ValidatedGradientFeatures::new(&[bad_norm], || false).unwrap_err(),
            LocalError::Invalid
        );
    }
}
