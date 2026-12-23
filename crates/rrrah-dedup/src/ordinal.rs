//! Ordinal luminance candidates; original linear pixels remain verification evidence.
use crate::{
    linear::LinearRgbaView,
    local::{Feature, FeatureRecipe, LocalError, LocalPolicy, extract_multiscale_oriented_from_gray},
};

#[inline]
const fn f64_total_key(v: f64) -> u64 {
    let bits = v.to_bits();
    if (bits >> 63) != 0 {
        !bits
    } else {
        bits ^ (1_u64 << 63)
    }
}

fn radix_sort_intensity(order: &mut [(u64, u32)]) -> Result<(), LocalError> {
    let len = order.len();
    if len <= 1 {
        return Ok(());
    }
    let mut scratch = Vec::new();
    scratch.try_reserve_exact(len).map_err(|_| LocalError::Budget)?;
    scratch.resize(len, (0_u64, 0_u32));

    let mut hists = [[0_u32; 2048]; 6];
    let first_key = order[0].0;
    let mut diff = 0_u64;
    for &(key, _) in order.iter() {
        diff |= key ^ first_key;
        hists[0][(key & 0x7FF) as usize] += 1;
        hists[1][((key >> 11) & 0x7FF) as usize] += 1;
        hists[2][((key >> 22) & 0x7FF) as usize] += 1;
        hists[3][((key >> 33) & 0x7FF) as usize] += 1;
        hists[4][((key >> 44) & 0x7FF) as usize] += 1;
        hists[5][((key >> 55) & 0x7FF) as usize] += 1;
    }

    let mut src_is_order = true;
    for (pass, shift) in [0_u32, 11, 22, 33, 44, 55].into_iter().enumerate() {
        if ((diff >> shift) & 0x7FF) == 0 {
            continue;
        }
        let counts = &mut hists[pass];
        let mut acc = 0_u32;
        for count in counts.iter_mut() {
            let c = *count;
            *count = acc;
            acc += c;
        }
        if src_is_order {
            for &(key, index) in order.iter() {
                let bucket = ((key >> shift) & 0x7FF) as usize;
                let dst = counts[bucket] as usize;
                counts[bucket] = dst as u32 + 1;
                scratch[dst] = (key, index);
            }
        } else {
            for &(key, index) in &scratch {
                let bucket = ((key >> shift) & 0x7FF) as usize;
                let dst = counts[bucket] as usize;
                counts[bucket] = dst as u32 + 1;
                order[dst] = (key, index);
            }
        }
        src_is_order = !src_is_order;
    }
    if !src_is_order {
        order.copy_from_slice(&scratch);
    }
    Ok(())
}

/// Extract oriented multiscale BRIEF from global luminance ranks. A strictly
/// increasing neutral opaque transfer preserves ranks; RGB channel transforms,
/// changed crops and quantization are not promised invariant. The recipe is
/// distinct so raw-intensity descriptors cannot silently be mixed with ranks.
///
/// # Errors
/// Pixel/allocation/extraction budgets, invalid layout or cancellation.
/// Sorting checks cancellation before and after; its comparator is indivisible.
pub fn extract_rank_oriented(
    image: &LinearRgbaView<'_>,
    policy: LocalPolicy,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Feature>, LocalError> {
    if !policy.minimum_corner_score.is_finite() || policy.minimum_corner_score < 0.0 {
        return Err(LocalError::Invalid);
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    let (width, height) = image.dimensions();
    let count = u64::from(width) * u64::from(height);
    if count > policy.max_pixels {
        return Err(LocalError::Budget);
    }
    let count = usize::try_from(count).map_err(|_| LocalError::Budget)?;
    let samples = image.samples_rgba();
    if samples.len() != count {
        return Err(LocalError::Invalid);
    }
    let mut gray = Vec::new();
    gray.try_reserve_exact(count).map_err(|_| LocalError::Budget)?;
    gray.resize(count, 0.0_f64);

    if let Ok(count_u32) = u32::try_from(count) {
        let _ = count_u32;
        let mut order = Vec::new();
        order.try_reserve_exact(count).map_err(|_| LocalError::Budget)?;
        let mut all_opaque = true;
        for (index, raw) in samples.iter().enumerate() {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let p = LinearRgbaView::canonical_rgba(raw);
            all_opaque &= p[3] == 1.0;
            let intensity = (f64::from(p[0]) * 0.2126 + f64::from(p[1]) * 0.7152 + f64::from(p[2]) * 0.0722)
                * f64::from(p[3]);
            order.push((f64_total_key(intensity), index as u32));
        }
        radix_sort_intensity(&mut order)?;
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        let mut begin = 0;
        while begin < count {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let key_begin = order[begin].0;
            let mut end = begin + 1;
            while end < count && order[end].0 == key_begin {
                end += 1;
            }
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let rank = f64::from((f64::midpoint(begin as f64, end as f64) / count as f64) as f32);
            let luma_base = rank * 0.2126 + rank * 0.7152 + rank * 0.0722;
            if all_opaque {
                for &(_, index_u32) in &order[begin..end] {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                    gray[index_u32 as usize] = luma_base;
                }
            } else {
                for &(_, index_u32) in &order[begin..end] {
                    if cancel() {
                        return Err(LocalError::Cancelled);
                    }
                    let index = index_u32 as usize;
                    let alpha = LinearRgbaView::canonical_rgba(&samples[index])[3];
                    gray[index] = luma_base * f64::from(alpha);
                }
            }
            begin = end;
        }
    } else {
        let mut order = Vec::new();
        order.try_reserve_exact(count).map_err(|_| LocalError::Budget)?;
        for (index, raw) in samples.iter().enumerate() {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let p = LinearRgbaView::canonical_rgba(raw);
            let intensity = (f64::from(p[0]) * 0.2126 + f64::from(p[1]) * 0.7152 + f64::from(p[2]) * 0.0722)
                * f64::from(p[3]);
            order.push((intensity, index));
        }
        order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        if cancel() {
            return Err(LocalError::Cancelled);
        }
        let mut begin = 0;
        while begin < count {
            if cancel() {
                return Err(LocalError::Cancelled);
            }
            let mut end = begin + 1;
            while end < count && order[end].0.total_cmp(&order[begin].0).is_eq() {
                end += 1;
            }
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let rank = f64::from((f64::midpoint(begin as f64, end as f64) / count as f64) as f32);
            let luma_base = rank * 0.2126 + rank * 0.7152 + rank * 0.0722;
            for &(_, index) in &order[begin..end] {
                if cancel() {
                    return Err(LocalError::Cancelled);
                }
                let alpha = LinearRgbaView::canonical_rgba(&samples[index])[3];
                gray[index] = luma_base * f64::from(alpha);
            }
            begin = end;
        }
    }

    let mut features = extract_multiscale_oriented_from_gray(
        &gray,
        width as usize,
        height as usize,
        policy,
        FeatureRecipe::RankOrientedScaleBriefV1,
        &cancel,
    )?;
    for feature in &mut features {
        feature.recipe = FeatureRecipe::RankOrientedScaleBriefV1;
    }
    if cancel() {
        return Err(LocalError::Cancelled);
    }
    Ok(features)
}
