//! Deterministic release benchmark for per-photo dedup feature extraction
//! (`fingerprint`, `local_pyramid`, `gradient_scales`, `rank_oriented`, `phash_color_sig`).
//!
//! Run with:
//! `cargo build --manifest-path main/Cargo.toml --release -p rrrah-catalog --example bench_extract`
//! `./main/target/release/examples/bench_extract`
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use rrrah_catalog::compute_phash_and_color_sig;
use rrrah_dedup::{
    exposure::calibrate_rank_exposure_into,
    gradient::{GradientCellRecipe, extract_spatial_gradients_with_recipe},
    gradient_scale::extract_spatial_gradient_scales,
    linear::LinearRgbaView,
    local::{LocalPolicy, extract_spatial_oriented},
    ordinal::extract_rank_oriented,
    pyramid::{PyramidPolicy, extract_spatial_oriented_pyramid},
};

const WIDTH: u32 = 256;
const HEIGHT: u32 = 192;
const IMAGE_COUNT: usize = 16;
const WARMUP_ITERS: usize = 1;
const BENCH_ITERS: usize = 5;

struct ImageSample {
    rgba: Vec<u8>,
    linear: Vec<f32>,
}

fn srgb_lut() -> [f32; 256] {
    std::array::from_fn(|i| {
        let s = i as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn build_images() -> Vec<ImageSample> {
    let lut = srgb_lut();
    let pixels = (WIDTH as usize) * (HEIGHT as usize);
    let mut images = Vec::with_capacity(IMAGE_COUNT);
    for idx in 0..IMAGE_COUNT {
        let mut rgba = Vec::with_capacity(pixels * 4);
        let mut linear = Vec::with_capacity(pixels * 4);
        let fx = 11.0 + (idx as f64) * 1.7;
        let fy = 9.0 + (idx as f64) * 2.1;
        let phase = (idx as f64) * 0.43;
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                // Asymmetric corners + rotated checker + smooth envelope for rich Harris/gradient/pHash signal.
                let nx = f64::from(x) / f64::from(WIDTH);
                let ny = f64::from(y) / f64::from(HEIGHT);
                let idx_u32 = idx as u32;
                let checker = if (x / 7 + y / 5 + idx_u32).is_multiple_of(2) {
                    0.35
                } else {
                    0.0
                };
                let diag = if (x + 2 * y + idx_u32 * 13) % 19 < 7 {
                    0.25
                } else {
                    0.0
                };
                let wave_r = 0.25 * (nx * fx + ny * 3.0 + phase).sin() + 0.25;
                let wave_g = 0.25 * (ny * fy - nx * 4.0 + phase * 1.3).cos() + 0.25;
                let wave_b = 0.20 * ((nx * 0.7 + ny * 1.1) * 15.0 + phase).sin() + 0.20;
                let r = ((wave_r + checker + diag * 0.6) * 235.0 + 10.0).clamp(1.0, 254.0) as u8;
                let g = ((wave_g + checker * 0.7 + diag) * 235.0 + 10.0).clamp(1.0, 254.0) as u8;
                let b = ((wave_b + (1.0 - checker) * 0.5 + ny * 0.25) * 230.0 + 10.0).clamp(1.0, 254.0) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
                linear.extend_from_slice(&[lut[r as usize], lut[g as usize], lut[b as usize], 1.0_f32]);
            }
        }
        images.push(ImageSample { rgba, linear });
    }
    images
}

fn bench<T>(name: &str, mut f: impl FnMut() -> T) -> (T, f64, f64) {
    for _ in 0..WARMUP_ITERS {
        black_box(f());
    }
    let mut times_ms = Vec::with_capacity(BENCH_ITERS);
    let mut last = None;
    for _ in 0..BENCH_ITERS {
        let t0 = Instant::now();
        let out = black_box(f());
        let dt: Duration = t0.elapsed();
        times_ms.push(dt.as_secs_f64() * 1000.0);
        last = Some(out);
    }
    times_ms.sort_by(f64::total_cmp);
    let median = times_ms[times_ms.len() / 2];
    let p95 = times_ms[(times_ms.len() * 95 / 100).min(times_ms.len() - 1)];
    println!("{name:<24} median={median:8.3} ms   p95={p95:8.3} ms");
    (last.expect("at least one iteration"), median, p95)
}

fn main() {
    let images = build_images();
    let max_pixels = u64::from(WIDTH) * u64::from(HEIGHT);

    let (fps, _, _) = bench("fingerprint", || {
        images
            .iter()
            .map(|img| {
                let view = LinearRgbaView::new(WIDTH, HEIGHT, &img.linear, max_pixels, || false)
                    .expect("valid view");
                view.fingerprint(|| false).expect("fingerprint")
            })
            .collect::<Vec<_>>()
    });

    let local_policy = LocalPolicy {
        max_pixels,
        max_candidates: usize::try_from(max_pixels).unwrap_or(65_536).max(1),
        max_features: 64,
        minimum_corner_score: 1e-4,
    };
    let local_pyramid_policy = PyramidPolicy {
        local: local_policy,
        max_levels: 3,
        max_total_pixels: max_pixels.saturating_mul(2).max(1),
        max_total_features: 96,
    };
    let (locals, _, _) = bench("local_pyramid", || {
        images
            .iter()
            .map(|img| {
                let view = LinearRgbaView::new(WIDTH, HEIGHT, &img.linear, max_pixels, || false)
                    .expect("valid view");
                extract_spatial_oriented_pyramid(&view, local_pyramid_policy, 4, 4, 2, || false)
                    .or_else(|_| extract_spatial_oriented(&view, local_policy, 4, 4, 2, || false))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
    });

    let grad_policy = LocalPolicy {
        max_pixels,
        max_candidates: usize::try_from(max_pixels).unwrap_or(65_536).max(1),
        max_features: 24,
        minimum_corner_score: 1e-4,
    };
    let grad_pyramid_policy = PyramidPolicy {
        local: grad_policy,
        max_levels: 3,
        max_total_pixels: max_pixels.saturating_mul(3).max(1),
        max_total_features: 48,
    };
    let (grads, _, _) = bench("gradient_scales", || {
        images
            .iter()
            .map(|img| {
                let view = LinearRgbaView::new(WIDTH, HEIGHT, &img.linear, max_pixels, || false)
                    .expect("valid view");
                extract_spatial_gradient_scales(
                    &view,
                    grad_pyramid_policy,
                    &[1.0, std::f64::consts::SQRT_2, 2.0],
                    max_pixels.saturating_mul(3).max(1),
                    GradientCellRecipe::Interpolated,
                    (4, 4, 2),
                    || false,
                )
                .or_else(|_| {
                    extract_spatial_gradients_with_recipe(
                        &view,
                        grad_policy,
                        32 * 512,
                        GradientCellRecipe::Interpolated,
                        (4, 4, 2),
                        || false,
                    )
                })
                .unwrap_or_default()
            })
            .collect::<Vec<_>>()
    });

    let rank_policy = LocalPolicy {
        max_pixels,
        max_candidates: usize::try_from(max_pixels).unwrap_or(65_536).max(1),
        max_features: 64,
        minimum_corner_score: 1e-4,
    };
    let (ranks, _, _) = bench("rank_oriented", || {
        let mut rank_scratch = vec![0.0_f32; images[0].linear.len()];
        images
            .iter()
            .map(|img| {
                let view = LinearRgbaView::new(WIDTH, HEIGHT, &img.linear, max_pixels, || false)
                    .expect("valid view");
                match calibrate_rank_exposure_into(
                    &view,
                    &mut rank_scratch,
                    max_pixels.saturating_mul(3).max(1),
                    || false,
                ) {
                    Ok((calibrated, _)) => extract_rank_oriented(&calibrated, rank_policy, || false),
                    Err(_) => extract_rank_oriented(&view, rank_policy, || false),
                }
                .unwrap_or_default()
            })
            .collect::<Vec<_>>()
    });

    let (phashes, _, _) = bench("phash_color_sig", || {
        images
            .iter()
            .map(|img| compute_phash_and_color_sig(WIDTH, HEIGHT, &img.rgba))
            .collect::<Vec<_>>()
    });

    let (_, total_med, total_p95) = bench("total_extract_all", || {
        let mut rank_scratch = vec![0.0_f32; images[0].linear.len()];
        let mut count = 0usize;
        for img in &images {
            let view =
                LinearRgbaView::new(WIDTH, HEIGHT, &img.linear, max_pixels, || false).expect("valid view");
            let fp = view.fingerprint(|| false).expect("fp");
            let loc = extract_spatial_oriented_pyramid(&view, local_pyramid_policy, 4, 4, 2, || false)
                .unwrap_or_default();
            let grd = extract_spatial_gradient_scales(
                &view,
                grad_pyramid_policy,
                &[1.0, std::f64::consts::SQRT_2, 2.0],
                max_pixels.saturating_mul(3).max(1),
                GradientCellRecipe::Interpolated,
                (4, 4, 2),
                || false,
            )
            .unwrap_or_default();
            let rnk = match calibrate_rank_exposure_into(
                &view,
                &mut rank_scratch,
                max_pixels.saturating_mul(3).max(1),
                || false,
            ) {
                Ok((calibrated, _)) => extract_rank_oriented(&calibrated, rank_policy, || false),
                Err(_) => extract_rank_oriented(&view, rank_policy, || false),
            }
            .unwrap_or_default();
            let (ph, _) = compute_phash_and_color_sig(WIDTH, HEIGHT, &img.rgba);
            count += usize::from(fp.variants[0][0] != 0)
                + loc.len()
                + grd.len()
                + rnk.len()
                + usize::from(ph[0] != 0);
        }
        count
    });
    println!(
        "per_image_total          median={:8.3} ms   p95={:8.3} ms",
        total_med / (IMAGE_COUNT as f64),
        total_p95 / (IMAGE_COUNT as f64)
    );

    let mut h = blake3::Hasher::new();
    let local_total: usize = locals.iter().map(Vec::len).sum();
    let grad_total: usize = grads.iter().map(Vec::len).sum();
    let rank_total: usize = ranks.iter().map(Vec::len).sum();

    for fp in &fps {
        for row in &fp.variants {
            for word in row {
                h.update(&word.to_le_bytes());
            }
        }
    }
    for list in &locals {
        h.update(&(list.len() as u64).to_le_bytes());
        for f in list {
            h.update(&f.position[0].to_bits().to_le_bytes());
            h.update(&f.position[1].to_bits().to_le_bytes());
            for w in &f.descriptor {
                h.update(&w.to_le_bytes());
            }
            for qt in &f.quarter_turns {
                for w in qt {
                    h.update(&w.to_le_bytes());
                }
            }
        }
    }
    for list in &grads {
        h.update(&(list.len() as u64).to_le_bytes());
        for g in list {
            h.update(&g.position[0].to_bits().to_le_bytes());
            h.update(&g.position[1].to_bits().to_le_bytes());
            for b in &g.descriptor.0 {
                let q = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
                h.update(&[q]);
            }
        }
    }
    for list in &ranks {
        h.update(&(list.len() as u64).to_le_bytes());
        for f in list {
            h.update(&f.position[0].to_bits().to_le_bytes());
            h.update(&f.position[1].to_bits().to_le_bytes());
            for w in &f.descriptor {
                h.update(&w.to_le_bytes());
            }
            for qt in &f.quarter_turns {
                for w in qt {
                    h.update(&w.to_le_bytes());
                }
            }
        }
    }
    for (variants, sig) in &phashes {
        for w in variants {
            h.update(&w.to_le_bytes());
        }
        h.update(sig);
    }

    println!(
        "DIGEST counts=(fp:{},local:{},grad:{},rank:{},phash:{}) blake3={}",
        fps.len(),
        local_total,
        grad_total,
        rank_total,
        phashes.len(),
        &h.finalize().to_hex()[..16],
    );
}
