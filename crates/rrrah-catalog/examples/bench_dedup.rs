//! Deterministic release benchmark for the 12-lane dedup engine & feature
//! persistence/codecs in `rrrah-catalog`.
//!
//! Run with:
//! `cargo run --manifest-path main/Cargo.toml --release -p rrrah-catalog --example bench_dedup`
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::type_complexity
)]

use std::{
    hint::black_box,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rrrah_catalog::{
    Catalog, GRADIENT_FEATURE_RECIPE_VERSION, LOCAL_FEATURE_RECIPE_VERSION, PHASH_FEATURE_RECIPE_VERSION,
    RANK_FEATURE_RECIPE_VERSION, RootKind, SimilarGroup, SimilarSearchOptions, StoredGradientFeatures,
    StoredLocalFeatures, StoredPhashFeatures, StoredRankFeatures, StoredVisualHash,
    date::CaptureTime,
    ingest::{AssetDraft, MediaFlags, PlaceTags},
    visual::{
        decode_gradient_features, decode_local_features, decode_rank_features, decode_variants,
        encode_gradient_features, encode_local_features, encode_variants,
    },
};
use rrrah_dedup::{
    gradient::{GradientDescriptor, GradientFeature},
    local::{Feature, FeatureRecipe},
    pixels::PIXEL_RECIPE_VERSION,
};

const ASSET_COUNT: usize = 1_200;
const WARMUP_ITERS: usize = 2;
const BENCH_ITERS: usize = 7;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

fn make_feature(rng: &mut Rng, recipe: FeatureRecipe, idx: usize, stopword: bool) -> Feature {
    let mut descriptor = [rng.next_u64(), rng.next_u64(), rng.next_u64(), rng.next_u64()];
    if stopword {
        // Common lower 16-bit word across ~25% of docs triggers MIH stopword buckets.
        descriptor[0] = (descriptor[0] & !0xFFFF) | 0xA55A;
    }
    let quarter_turns = [
        [rng.next_u64(), rng.next_u64(), rng.next_u64(), rng.next_u64()],
        [rng.next_u64(), rng.next_u64(), rng.next_u64(), rng.next_u64()],
        [rng.next_u64(), rng.next_u64(), rng.next_u64(), rng.next_u64()],
    ];
    Feature {
        recipe,
        position: [12.0 + (idx * 7 % 220) as f64, 14.0 + (idx * 13 % 180) as f64],
        descriptor,
        quarter_turns,
    }
}

fn make_gradient_feature(rng: &mut Rng, idx: usize) -> GradientFeature {
    let mut bins = [0.0_f64; 128];
    let mut norm_sq = 0.0_f64;
    for bin in &mut bins {
        let v = ((rng.next_u64() & 0xff) as f64 + 1.0) / 256.0;
        *bin = v;
        norm_sq += v * v;
    }
    let inv = 1.0 / norm_sq.sqrt();
    for bin in &mut bins {
        *bin *= inv;
    }
    GradientFeature {
        position: [16.0 + (idx * 9 % 210) as f64, 18.0 + (idx * 11 % 190) as f64],
        descriptor: GradientDescriptor(bins),
    }
}

fn groups_digest(groups: &[SimilarGroup]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(&(groups.len() as u64).to_le_bytes());
    for g in groups {
        h.update(&(g.key.len() as u64).to_le_bytes());
        h.update(g.key.as_bytes());
        h.update(&g.max_distance.to_le_bytes());
        h.update(&[g.similarity_pct, u8::from(g.transformed)]);
        let ev = format!("{:?}", g.evidence);
        h.update(&(ev.len() as u64).to_le_bytes());
        h.update(ev.as_bytes());
    }
    h.finalize().to_hex()[..16].to_owned()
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
    println!("{name:<28} median={median:8.3} ms   p95={p95:8.3} ms");
    (last.expect("at least one iteration"), median, p95)
}

fn build_dataset() -> (
    Catalog,
    Vec<StoredVisualHash>,
    Vec<StoredPhashFeatures>,
    Vec<StoredLocalFeatures>,
    Vec<StoredRankFeatures>,
    Vec<StoredGradientFeatures>,
) {
    let mut rng = Rng(0x2026_1216_dead_beef);
    let mut drafts = Vec::with_capacity(ASSET_COUNT);
    for i in 0..ASSET_COUNT {
        let uuid = format!("bench-{i:05}");
        let ts_sec = 1_700_000_000_i64 + (i as i64) * 30;
        let hour = (ts_sec / 3600) % 24;
        let min = (ts_sec / 60) % 60;
        let sec = ts_sec % 60;
        let capture = if i % 40 < 2 {
            // Two closely timed photos for burst testing
            CaptureTime::parse("2025-06-15T12:00:01+00:00", None)
        } else {
            CaptureTime::parse(&format!("2025-06-15T{hour:02}:{min:02}:{sec:02}+00:00"), None)
        };
        let filename = if i < 20 {
            format!(
                "IMG_{:04}.{}",
                1000 + (i / 2),
                if i % 2 == 0 { "CR3" } else { "JPG" }
            )
        } else {
            format!("DSC_{i:05}.jpg")
        };
        drafts.push(AssetDraft {
            uuid,
            rel_path: PathBuf::from(format!("folder_{}/{}", i % 12, filename)),
            original_filename: filename,
            content_hash: Some(format!("hash-{i:05}")),
            bytes: Some(2_000_000 + (i as u64) * 1024),
            format: Some(if i < 20 && i % 2 == 0 { "cr3" } else { "jpg" }.into()),
            width: Some(4000),
            height: Some(3000),
            capture,
            gps: None,
            place: PlaceTags::default(),
            favorite: i % 10 == 0,
            hidden: false,
            rating: Some(((i % 5) + 1) as u8),
            media: MediaFlags::default(),
            uti: None,
            date_added: None,
            date_modified: None,
            albums: Vec::new(),
            keywords: Vec::new(),
            persons: Vec::new(),
            sidecar_path: None,
        });
    }

    let mut catalog = Catalog::open_in_memory().expect("open in-memory catalog");
    let root = catalog
        .root(Path::new("/bench-library"), RootKind::Folder)
        .expect("register root");
    catalog.apply(root, &drafts).expect("apply drafts");

    let mut visuals = Vec::with_capacity(ASSET_COUNT);
    let mut phashes = Vec::with_capacity(ASSET_COUNT);
    let mut locals = Vec::with_capacity(ASSET_COUNT);
    let mut ranks = Vec::with_capacity(ASSET_COUNT);
    let mut gradients = Vec::with_capacity(ASSET_COUNT);

    for i in 0..ASSET_COUNT {
        let asset_id = (i + 1) as i64;
        // Pair structure on first 80 assets (40 pairs across lanes)
        let pair_base = (i / 2) * 2;
        let is_paired = i < 80;

        let mut v_variants = [[0_u64; 4]; 8];
        for (vi, row) in v_variants.iter_mut().enumerate() {
            let mut var_rng = if is_paired && i < 20 && vi == 0 {
                Rng(0x5555_0000 + pair_base as u64)
            } else {
                Rng(rng.next_u64())
            };
            *row = [
                var_rng.next_u64(),
                var_rng.next_u64(),
                var_rng.next_u64(),
                var_rng.next_u64(),
            ];
        }
        // Flip 2 bits on odd member of visual pair
        if is_paired && i < 20 && i % 2 == 1 {
            v_variants[0][0] ^= 0b101;
        }
        let c_seed = if is_paired && i < 20 { pair_base } else { i };
        let mean = ((c_seed * 37 % 100) as f64) / 100.0;
        visuals.push(StoredVisualHash {
            asset_id,
            recipe: PIXEL_RECIPE_VERSION,
            variants: v_variants,
            mean_linear_rgb: [mean, (mean * 0.7) % 1.0, (mean * 0.4) % 1.0],
            luminance_stddev: 0.15 + ((c_seed % 10) as f64) * 0.02,
            width: 256,
            height: 192,
        });

        let p_hash = if is_paired && (20..36).contains(&i) {
            let mut pr = Rng(0x7777_0000 + pair_base as u64);
            let h = pr.next_u64() | 0x0F0F_0F0F;
            if i % 2 == 1 { h ^ 0b11 } else { h }
        } else {
            let mut h = rng.next_u64();
            if h.count_ones() < 16 {
                h |= 0x00FF_00FF;
            }
            h
        };
        let mut p_vars = [p_hash; 8];
        for v in &mut p_vars[1..] {
            *v = rng.next_u64();
        }
        let mut color_sig = [8_u8; 24];
        for (bi, slot) in color_sig.iter_mut().enumerate() {
            *slot = ((c_seed * 13 + bi * 7) % 40) as u8;
        }
        phashes.push(StoredPhashFeatures {
            asset_id,
            recipe: PHASH_FEATURE_RECIPE_VERSION,
            variants: p_vars,
            color_sig,
        });

        let stopword = i % 4 == 0;
        let pixel_digest = if (36..44).contains(&i) {
            format!("px-pair-{pair_base}")
        } else {
            format!("px-uniq-{i:05}")
        };
        let l_seed = if (44..60).contains(&i) {
            Some(0x8888_0000 + pair_base as u64)
        } else {
            None
        };
        let mut l_rng = Rng(l_seed.unwrap_or_else(|| rng.next_u64()));
        let l_feats: Vec<Feature> = (0..48)
            .map(|fi| {
                make_feature(
                    &mut l_rng,
                    FeatureRecipe::OrientedScaleBriefV1,
                    fi,
                    stopword && fi < 8,
                )
            })
            .collect();
        locals.push(StoredLocalFeatures {
            asset_id,
            recipe: LOCAL_FEATURE_RECIPE_VERSION,
            width: 256,
            height: 192,
            pixel_digest,
            features: l_feats,
        });

        let container_digest = if (60..66).contains(&i) {
            format!("anim:pair-{pair_base}")
        } else {
            String::new()
        };
        let r_seed = if (66..74).contains(&i) {
            Some(0x9999_0000 + pair_base as u64)
        } else {
            None
        };
        let mut r_rng = Rng(r_seed.unwrap_or_else(|| rng.next_u64()));
        let r_feats: Vec<Feature> = (0..48)
            .map(|fi| {
                make_feature(
                    &mut r_rng,
                    FeatureRecipe::RankOrientedScaleBriefV1,
                    fi,
                    stopword && fi < 6,
                )
            })
            .collect();
        ranks.push(StoredRankFeatures {
            asset_id,
            recipe: RANK_FEATURE_RECIPE_VERSION,
            width: 256,
            height: 192,
            container_digest,
            features: r_feats,
        });

        let g_seed = if (74..80).contains(&i) {
            Some(0xAAAA_0000 + pair_base as u64)
        } else {
            None
        };
        let mut g_rng = Rng(g_seed.unwrap_or_else(|| rng.next_u64()));
        let g_feats: Vec<GradientFeature> = (0..24).map(|fi| make_gradient_feature(&mut g_rng, fi)).collect();
        gradients.push(StoredGradientFeatures {
            asset_id,
            recipe: GRADIENT_FEATURE_RECIPE_VERSION,
            width: 256,
            height: 192,
            features: g_feats,
        });
    }

    catalog.upsert_visual_hashes(&visuals).unwrap();
    catalog.upsert_phash_features(&phashes).unwrap();
    catalog.upsert_local_features(&locals).unwrap();
    catalog.upsert_rank_features(&ranks).unwrap();
    catalog.upsert_gradient_features(&gradients).unwrap();

    (catalog, visuals, phashes, locals, ranks, gradients)
}

fn main() {
    let (catalog, visuals, _phashes, locals, _ranks, gradients) = build_dataset();

    let (missing, _, _) = bench("assets_missing_visual_hash", || {
        catalog.assets_missing_visual_hash().unwrap()
    });

    let ((enc_vis, enc_loc, enc_grad), _, _) = bench("codec_encode_all", || {
        let mut ev = Vec::with_capacity(visuals.len());
        let mut el = Vec::with_capacity(locals.len());
        let mut eg = Vec::with_capacity(gradients.len());
        for v in &visuals {
            ev.push(encode_variants(&v.variants));
        }
        for l in &locals {
            el.push(encode_local_features(&l.features));
        }
        for g in &gradients {
            eg.push(encode_gradient_features(&g.features));
        }
        (ev, el, eg)
    });

    let (dec_count, _, _) = bench("codec_decode_all", || {
        let mut total = 0usize;
        for s in &enc_vis {
            total += usize::from(decode_variants(s).is_some());
        }
        for s in &enc_loc {
            total += decode_local_features(s).map_or(0, |v| v.len());
            total += decode_rank_features(s).map_or(0, |v| v.len());
        }
        for s in &enc_grad {
            total += decode_gradient_features(s).map_or(0, |v| v.len());
        }
        total
    });

    let (load_counts, _, _) = bench("load_all_features", || {
        let v = catalog.load_visual_hashes().unwrap().len();
        let p = catalog.load_phash_features().unwrap().len();
        let l = catalog.load_local_features().unwrap().len();
        let r = catalog.load_rank_features().unwrap().len();
        let g = catalog.load_gradient_features().unwrap().len();
        (v, p, l, r, g)
    });

    let (bal_groups, _, _) = bench("similar_balanced", || {
        catalog
            .similar_groups_with_options(SimilarSearchOptions::balanced())
            .unwrap()
    });

    let (loose_groups, _, _) = bench("similar_loose", || {
        catalog
            .similar_groups_with_options(SimilarSearchOptions::loose())
            .unwrap()
    });

    println!(
        "DIGEST missing={} dec={} loads={:?} balanced=({},{}) loose=({},{})",
        missing.len(),
        dec_count,
        load_counts,
        bal_groups.len(),
        groups_digest(&bal_groups),
        loose_groups.len(),
        groups_digest(&loose_groups),
    );
}
