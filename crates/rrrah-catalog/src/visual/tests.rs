#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::items_after_statements,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines
)]
use std::path::{Path, PathBuf};

use rrrah_dedup::{
    local::FeatureRecipe,
    pixels::{Fingerprint, PIXEL_RECIPE_VERSION, Rgba8View},
};

use super::{geometry::mih_brief_candidate_pairs, *};
use crate::{
    RootKind,
    ingest::{AssetDraft, MediaFlags, PlaceTags},
};

fn make_draft(uuid: &str, bytes: u64, hash: Option<&str>) -> AssetDraft {
    AssetDraft {
        uuid: uuid.to_owned(),
        rel_path: PathBuf::from(format!("{uuid}.png")),
        original_filename: format!("{uuid}.png"),
        content_hash: hash.map(str::to_owned),
        bytes: Some(bytes),
        format: Some("png".into()),
        width: None,
        height: None,
        capture: None,
        gps: None,
        place: PlaceTags::default(),
        favorite: false,
        hidden: false,
        rating: None,
        media: MediaFlags::default(),
        uti: None,
        date_added: None,
        date_modified: None,
        albums: vec![],
        keywords: vec![],
        persons: vec![],
        sidecar_path: None,
    }
}

fn gradient_fingerprint(w: u32, h: u32, rotated: bool, noise: bool) -> Fingerprint {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (ux, uy) = if rotated {
                (y * 255 / h.max(1), (w - 1 - x) * 255 / w.max(1))
            } else {
                (x * 255 / w.max(1), y * 255 / h.max(1))
            };
            let delta = if noise && ((x + y) % 13 == 0) { 8 } else { 0 };
            let r = u32::midpoint(ux, uy).min(255) as u8;
            let g = ux.saturating_add(delta).min(255) as u8;
            let b = uy.min(255) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    let view = Rgba8View::new(w, h, &rgba, u64::from(w) * u64::from(h)).unwrap();
    view.fingerprint(|| false).unwrap()
}

fn solid_fingerprint(w: u32, h: u32) -> Fingerprint {
    let rgba = vec![128u8; (w * h * 4) as usize];
    let view = Rgba8View::new(w, h, &rgba, u64::from(w) * u64::from(h)).unwrap();
    view.fingerprint(|| false).unwrap()
}

#[test]
fn hex_codecs_roundtrip_and_reject_invalid_input() {
    let feat = Feature {
        recipe: rrrah_dedup::local::FeatureRecipe::OrientedScaleBriefV1,
        position: [123.5, 45.25],
        descriptor: [
            0x0123_4567_89ab_cdef,
            0xfedc_ba98_7654_3210,
            0xaaaa_bbbb_cccc_dddd,
            0x1111_2222_3333_4444,
        ],
        quarter_turns: [[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]],
    };
    let enc_local = encode_local_features(&[feat]);
    assert_eq!(enc_local.len(), 272);
    let dec_local = decode_local_features(&enc_local).expect("valid local hex");
    assert_eq!(dec_local.len(), 1);
    assert_eq!(dec_local[0].position, feat.position);
    assert_eq!(dec_local[0].descriptor, feat.descriptor);
    assert_eq!(dec_local[0].quarter_turns, feat.quarter_turns);
    assert!(decode_local_features(&enc_local[..271]).is_none());
    let mut bad_local = enc_local.into_bytes();
    bad_local[10] = b'z';
    assert!(decode_local_features(std::str::from_utf8(&bad_local).unwrap()).is_none());

    let vars = [[0x0102_0304_0506_0708_u64, 9, 10, 11]; 8];
    let enc_vars = encode_variants(&vars);
    assert_eq!(decode_variants(&enc_vars), Some(vars));
    assert!(decode_variants("short").is_none());

    let mut bins = [0.0_f64; 128];
    bins[0] = 0.6;
    bins[1] = 0.8;
    let gf = GradientFeature {
        position: [12.5, 99.0],
        descriptor: rrrah_dedup::gradient::GradientDescriptor(bins),
    };
    let enc_grad = encode_gradient_features(&[gf]);
    assert_eq!(enc_grad.len(), 272);
    let dec_grad = decode_gradient_features(&enc_grad).expect("valid gradient hex");
    assert_eq!(dec_grad.len(), 1);
    assert!((dec_grad[0].descriptor.0[0] - 0.6).abs() < 0.01);
    assert!((dec_grad[0].descriptor.0[1] - 0.8).abs() < 0.01);
    assert!(decode_gradient_features("zz").is_none());
}

#[test]
fn migrates_v1_catalog_and_persists_visual_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    assert_eq!(catalog.schema_version(), crate::schema::SCHEMA_VERSION);

    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();
    catalog
        .apply(
            root,
            &[
                make_draft("hi", 5000, Some("h1")),
                make_draft("lo", 1200, Some("h2")),
                make_draft("blank1", 100, None),
                make_draft("blank2", 101, None),
            ],
        )
        .unwrap();

    let id_hi = catalog.asset_id_by_uuid("hi").unwrap().unwrap();
    let id_lo = catalog.asset_id_by_uuid("lo").unwrap().unwrap();
    let id_b1 = catalog.asset_id_by_uuid("blank1").unwrap().unwrap();
    let id_b2 = catalog.asset_id_by_uuid("blank2").unwrap().unwrap();

    assert_eq!(catalog.assets_missing_visual_hash().unwrap().len(), 4);

    let fp_hi = gradient_fingerprint(160, 120, false, false);
    let fp_lo = gradient_fingerprint(80, 60, false, true);
    let fp_b = solid_fingerprint(32, 32);

    let inserted = catalog
        .upsert_visual_hashes(&[
            StoredVisualHash {
                asset_id: id_hi,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp_hi.variants,
                mean_linear_rgb: fp_hi.mean_linear_rgb,
                luminance_stddev: fp_hi.luminance_stddev,
                width: 1600,
                height: 1200,
            },
            StoredVisualHash {
                asset_id: id_lo,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp_lo.variants,
                mean_linear_rgb: fp_lo.mean_linear_rgb,
                luminance_stddev: fp_lo.luminance_stddev,
                width: 800,
                height: 600,
            },
            StoredVisualHash {
                asset_id: id_b1,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp_b.variants,
                mean_linear_rgb: fp_b.mean_linear_rgb,
                luminance_stddev: fp_b.luminance_stddev,
                width: 32,
                height: 32,
            },
            StoredVisualHash {
                asset_id: id_b2,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp_b.variants,
                mean_linear_rgb: fp_b.mean_linear_rgb,
                luminance_stddev: fp_b.luminance_stddev,
                width: 32,
                height: 32,
            },
        ])
        .unwrap();
    assert_eq!(inserted, 4);
    assert_eq!(
        catalog.assets_missing_visual_hash().unwrap().len(),
        4,
        "local_features not yet populated"
    );

    drop(catalog);
    let reopened = Catalog::open(&db_path).unwrap();
    assert_eq!(reopened.visual_hash_count().unwrap(), 4);
    let groups = reopened
        .visual_duplicate_groups(DEFAULT_SIMILAR_RADIUS, true)
        .unwrap();
    assert_eq!(groups.len(), 1, "low-info solid images must be ignored");
    assert_eq!(groups[0].assets[0].uuid, "hi", "higher-res image must be first");
    assert_eq!(groups[0].assets[1].uuid, "lo");
    assert_eq!(groups[0].assets[0].width, Some(1600));
}

#[test]
fn exact_pixels_and_local_crop_geometry_cluster_across_cold_reopen() {
    use rrrah_dedup::{
        linear::LinearRgbaView,
        local::{LocalPolicy, extract_spatial_oriented},
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();

    let mut d_full = make_draft("full", 9000, Some("hash-full"));
    d_full.width = Some(256);
    d_full.height = Some(256);
    let mut d_crop = make_draft("crop", 4000, Some("hash-crop"));
    d_crop.width = Some(160);
    d_crop.height = Some(160);
    let mut d_px1 = make_draft("px1", 3000, Some("hash-png"));
    d_px1.width = Some(64);
    d_px1.height = Some(64);
    let mut d_px2 = make_draft("px2", 2500, Some("hash-webp"));
    d_px2.width = Some(64);
    d_px2.height = Some(64);
    catalog.apply(root, &[d_full, d_crop, d_px1, d_px2]).unwrap();

    let id_full = catalog.asset_id_by_uuid("full").unwrap().unwrap();
    let id_crop = catalog.asset_id_by_uuid("crop").unwrap().unwrap();
    let id_px1 = catalog.asset_id_by_uuid("px1").unwrap().unwrap();
    let id_px2 = catalog.asset_id_by_uuid("px2").unwrap().unwrap();

    let pixel_at = |x: u32, y: u32| -> [f32; 4] {
        let cx = ((x / 11) ^ (y / 13)).is_multiple_of(5);
        let checker = ((x / 5) + (y / 7)).is_multiple_of(2);
        let ring = (((x as i32 - 128).pow(2) + (y as i32 - 128).pow(2)) / 97) % 3 == 0;
        let r = if cx {
            0.9
        } else if checker {
            0.45
        } else {
            0.08
        };
        let g = if ring {
            0.85
        } else if cx {
            0.35
        } else {
            0.12
        };
        let b = (((x * 37 + y * 53) % 251) as f32) / 255.0;
        [r, g, b, 1.0]
    };

    let mut full_lin = Vec::with_capacity(256 * 256 * 4);
    for y in 0..256 {
        for x in 0..256 {
            full_lin.extend_from_slice(&pixel_at(x, y));
        }
    }
    let mut crop_lin = Vec::with_capacity(160 * 160 * 4);
    for y in 30..190 {
        for x in 40..200 {
            crop_lin.extend_from_slice(&pixel_at(x, y));
        }
    }

    let policy = LocalPolicy {
        max_pixels: 256 * 256,
        max_candidates: 65_536,
        max_features: 192,
        minimum_corner_score: 1e-4,
    };
    let full_view = LinearRgbaView::new(256, 256, &full_lin, 256 * 256, || false).unwrap();
    let crop_view = LinearRgbaView::new(160, 160, &crop_lin, 256 * 256, || false).unwrap();
    let full_feats = extract_spatial_oriented(&full_view, policy, 4, 4, 3, || false).unwrap();
    let crop_feats = extract_spatial_oriented(&crop_view, policy, 4, 4, 3, || false).unwrap();
    assert!(full_feats.len() >= 12 && crop_feats.len() >= 12);

    catalog
        .upsert_local_features(&[
            StoredLocalFeatures {
                asset_id: id_full,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 256,
                height: 256,
                pixel_digest: "digest-full".into(),
                features: full_feats,
            },
            StoredLocalFeatures {
                asset_id: id_crop,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 160,
                height: 160,
                pixel_digest: "digest-crop".into(),
                features: crop_feats,
            },
            StoredLocalFeatures {
                asset_id: id_px1,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 64,
                pixel_digest: "identical-pixels".into(),
                features: Vec::new(),
            },
            StoredLocalFeatures {
                asset_id: id_px2,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 64,
                pixel_digest: "identical-pixels".into(),
                features: Vec::new(),
            },
        ])
        .unwrap();

    drop(catalog);
    let reopened = Catalog::open(&db_path).unwrap();
    let groups = reopened
        .similar_groups_with_options(SimilarSearchOptions::balanced())
        .unwrap();
    assert_eq!(
        groups.len(),
        2,
        "expected both exact-pixels and local-crop groups: {groups:?}"
    );
    assert_eq!(groups[0].evidence, MatchEvidence::ExactPixels);
    assert!(matches!(
        groups[1].evidence,
        MatchEvidence::LocalGeometry { inliers, .. } if inliers >= 6
    ));
    assert_eq!(groups[1].assets[0].uuid, "full");
    assert_eq!(groups[1].assets[1].uuid, "crop");
}

#[test]
fn gradient_lane_recovers_exposure_shifted_and_cropped_pair_across_reopen() {
    use rrrah_dedup::{
        gradient::{GradientCellRecipe, extract_spatial_gradients_with_recipe},
        linear::LinearRgbaView,
        local::LocalPolicy,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();

    let mut d_orig = make_draft("orig", 8000, Some("h-orig"));
    d_orig.width = Some(256);
    d_orig.height = Some(256);
    let mut d_toned = make_draft("toned", 5000, Some("h-toned"));
    d_toned.width = Some(200);
    d_toned.height = Some(200);
    catalog.apply(root, &[d_orig, d_toned]).unwrap();

    let id_orig = catalog.asset_id_by_uuid("orig").unwrap().unwrap();
    let id_toned = catalog.asset_id_by_uuid("toned").unwrap().unwrap();

    let pixel_at = |x: u32, y: u32| -> [f32; 4] {
        let cx = ((x / 11) ^ (y / 13)).is_multiple_of(5);
        let checker = ((x / 5) + (y / 7)).is_multiple_of(2);
        let ring = (((x as i32 - 128).pow(2) + (y as i32 - 128).pow(2)) / 97) % 3 == 0;
        let r = if cx {
            0.85
        } else if checker {
            0.42
        } else {
            0.09
        };
        let g = if ring {
            0.80
        } else if cx {
            0.36
        } else {
            0.14
        };
        let b = (((x * 37 + y * 53) % 251) as f32) / 255.0;
        [r, g, b, 1.0]
    };

    let mut orig_lin = Vec::with_capacity(256 * 256 * 4);
    for y in 0..256 {
        for x in 0..256 {
            orig_lin.extend_from_slice(&pixel_at(x, y));
        }
    }
    let mut toned_lin = Vec::with_capacity(200 * 200 * 4);
    for y in 20..220 {
        for x in 24..224 {
            let p = pixel_at(x, y);
            let map = |v: f32| (v.powf(2.2) * 0.6 + 0.15).clamp(0.0, 1.0);
            toned_lin.extend_from_slice(&[map(p[0]), map(p[1]), map(p[2]), 1.0]);
        }
    }

    let policy = LocalPolicy {
        max_pixels: 256 * 256,
        max_candidates: 65_536,
        max_features: 32,
        minimum_corner_score: 1e-4,
    };
    let orig_view = LinearRgbaView::new(256, 256, &orig_lin, 256 * 256, || false).unwrap();
    let toned_view = LinearRgbaView::new(200, 200, &toned_lin, 256 * 256, || false).unwrap();

    let g_orig = extract_spatial_gradients_with_recipe(
        &orig_view,
        policy,
        32 * 512,
        GradientCellRecipe::Interpolated,
        (4, 4, 2),
        || false,
    )
    .unwrap();
    let g_toned = extract_spatial_gradients_with_recipe(
        &toned_view,
        policy,
        32 * 512,
        GradientCellRecipe::Interpolated,
        (4, 4, 2),
        || false,
    )
    .unwrap();
    assert!(g_orig.len() >= 12 && g_toned.len() >= 12);

    catalog
        .upsert_gradient_features(&[
            StoredGradientFeatures {
                asset_id: id_orig,
                recipe: GRADIENT_FEATURE_RECIPE_VERSION,
                width: 256,
                height: 256,
                features: g_orig,
            },
            StoredGradientFeatures {
                asset_id: id_toned,
                recipe: GRADIENT_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                features: g_toned,
            },
        ])
        .unwrap();

    drop(catalog);
    let reopened = Catalog::open(&db_path).unwrap();
    let groups = reopened
        .similar_groups_with_options(SimilarSearchOptions::balanced())
        .unwrap();
    assert_eq!(groups.len(), 1, "expected gradient geometry group: {groups:?}");
    assert!(matches!(
        groups[0].evidence,
        MatchEvidence::GradientGeometry { inliers, .. } if inliers >= 6
    ));
    assert_eq!(groups[0].assets[0].uuid, "orig");
    assert_eq!(groups[0].assets[1].uuid, "toned");
}

#[test]
fn mih_candidate_retriever_recovers_rotated_pair_and_skips_stopwords() {
    let f_orig = Feature {
        recipe: FeatureRecipe::OrientedScaleBriefV1,
        position: [10.0, 20.0],
        descriptor: [
            0x1111_2222_3333_4444,
            0x5555_6666_7777_8888,
            0x9999_aaaa_bbbb_cccc,
            0xdddd_eeee_ffff_0001,
        ],
        quarter_turns: [[1; 4], [2; 4], [3; 4]],
    };
    let f_rot_match = Feature {
        recipe: FeatureRecipe::OrientedScaleBriefV1,
        position: [30.0, 40.0],
        descriptor: [0x9999_0000_0000_0001; 4],
        quarter_turns: [[0; 4], f_orig.descriptor, [0; 4]],
    };
    let f_common = Feature {
        recipe: FeatureRecipe::OrientedScaleBriefV1,
        position: [5.0, 5.0],
        descriptor: [0xdead_beef_cafe_babe; 4],
        quarter_turns: [[0xdead_beef_cafe_babe; 4]; 3],
    };

    let mut docs_storage: Vec<(u64, Vec<Feature>)> =
        vec![(1, vec![f_orig, f_common]), (2, vec![f_rot_match, f_common])];
    for id in 3..=75u64 {
        docs_storage.push((id, vec![f_common]));
    }
    let docs: Vec<(u64, &[Feature])> = docs_storage
        .iter()
        .map(|(id, feats)| (*id, feats.as_slice()))
        .collect();

    let pairs = mih_brief_candidate_pairs(&docs, true, 3, 64, &|| false);
    assert!(
        pairs.contains(&(1, 2)),
        "rotated quarter-turn pair (1, 2) must be recovered: {pairs:?}"
    );
    assert!(
        !pairs.iter().any(|&(a, b)| a > 2 || b > 2),
        "stopword buckets > 64 docs must not generate pairs: {pairs:?}"
    );
}

#[test]
fn fast_stage_without_local_features_still_detects_exact_pixel_groups() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();
    let mut a = make_draft("a", 1000, Some("h1"));
    a.width = Some(64);
    a.height = Some(64);
    let mut b = make_draft("b", 1200, Some("h2"));
    b.width = Some(64);
    b.height = Some(64);
    catalog.apply(root, &[a, b]).unwrap();
    let id_a = catalog.asset_id_by_uuid("a").unwrap().unwrap();
    let id_b = catalog.asset_id_by_uuid("b").unwrap().unwrap();
    catalog
        .upsert_local_features(&[
            StoredLocalFeatures {
                asset_id: id_a,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 64,
                pixel_digest: "identical".into(),
                features: vec![],
            },
            StoredLocalFeatures {
                asset_id: id_b,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 64,
                pixel_digest: "identical".into(),
                features: vec![],
            },
        ])
        .unwrap();

    let groups = catalog
        .similar_groups_with_options(SimilarSearchOptions {
            include_local: false,
            ..SimilarSearchOptions::balanced()
        })
        .unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].evidence, MatchEvidence::ExactPixels);
}

#[test]
fn phash_lane_recovers_recompressed_or_rotated_pair_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();
    let a = make_draft("pa", 5000, Some("hp1"));
    let b = make_draft("pb", 3000, Some("hp2"));
    catalog.apply(root, &[a, b]).unwrap();
    let id_a = catalog.asset_id_by_uuid("pa").unwrap().unwrap();
    let id_b = catalog.asset_id_by_uuid("pb").unwrap().unwrap();

    let make_rgba = |w: u32, h: u32, rot90: bool| -> Vec<u8> {
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = if rot90 { (y, w - 1 - x) } else { (x, y) };
                let wave = f64::midpoint((f64::from(sx) * 0.09).sin(), (f64::from(sy) * 0.13).cos());
                let checker = if ((sx / 17) + (sy / 19)) % 2 == 0 {
                    40.0
                } else {
                    0.0
                };
                let r = (120.0 + wave * 70.0 + checker).clamp(0.0, 255.0) as u8;
                let g = (100.0 + wave * 60.0).clamp(0.0, 255.0) as u8;
                let b = (140.0 - wave * 50.0 + checker * 0.5).clamp(0.0, 255.0) as u8;
                buf.extend_from_slice(&[r, g, b, 255]);
            }
        }
        buf
    };
    let rgba_a = make_rgba(128, 128, false);
    let rgba_b = make_rgba(128, 128, true);
    let (var_a, col_a) = compute_phash_and_color_sig(128, 128, &rgba_a);
    let (var_b, col_b) = compute_phash_and_color_sig(128, 128, &rgba_b);

    catalog
        .upsert_phash_features(&[
            StoredPhashFeatures {
                asset_id: id_a,
                recipe: PHASH_FEATURE_RECIPE_VERSION,
                variants: var_a,
                color_sig: col_a,
            },
            StoredPhashFeatures {
                asset_id: id_b,
                recipe: PHASH_FEATURE_RECIPE_VERSION,
                variants: var_b,
                color_sig: col_b,
            },
        ])
        .unwrap();

    drop(catalog);
    let reopened = Catalog::open(&db_path).unwrap();
    let groups = reopened
        .similar_groups_with_options(SimilarSearchOptions::balanced())
        .unwrap();
    assert_eq!(groups.len(), 1, "expected rotated DCT pHash group: {groups:?}");
    assert!(matches!(
        groups[0].evidence,
        MatchEvidence::FrequencyHash {
            transformed: true,
            ..
        }
    ));
}

#[test]
fn color_burst_and_filename_lanes_detect_and_respect_toggles() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();

    let mut b1 = make_draft("burst1", 4000, Some("hb1"));
    b1.rel_path = PathBuf::from("day1/IMG_1001.JPG");
    b1.original_filename = "IMG_1001.JPG".into();
    b1.capture = crate::date::CaptureTime::parse("2025-07-01T12:00:00Z", None);
    let mut b2 = make_draft("burst2", 3800, Some("hb2"));
    b2.rel_path = PathBuf::from("day1/IMG_1002.JPG");
    b2.original_filename = "IMG_1002.JPG".into();
    b2.capture = crate::date::CaptureTime::parse("2025-07-01T12:00:03Z", None);

    let mut r1 = make_draft("raw1", 25000, Some("hr1"));
    r1.rel_path = PathBuf::from("day2/DSC_4400.CR3");
    r1.original_filename = "DSC_4400.CR3".into();
    r1.capture = crate::date::CaptureTime::parse("2025-07-02T14:00:00Z", None);
    let mut j1 = make_draft("jpg1", 5000, Some("hr2"));
    j1.rel_path = PathBuf::from("day2/DSC_4400 (1).jpg");
    j1.original_filename = "DSC_4400 (1).jpg".into();
    j1.capture = crate::date::CaptureTime::parse("2025-07-02T14:05:00Z", None);

    let mut u1 = make_draft("uniq1", 4200, Some("hu1"));
    u1.rel_path = PathBuf::from("day3/OTHER_9999.JPG");
    u1.original_filename = "OTHER_9999.JPG".into();
    u1.capture = crate::date::CaptureTime::parse("2025-07-03T18:00:00Z", None);

    catalog.apply(root, &[b1, b2, r1, j1, u1]).unwrap();

    let all = catalog
        .similar_groups_with_options(SimilarSearchOptions {
            include_bursts: true,
            ..SimilarSearchOptions::balanced()
        })
        .unwrap();
    assert_eq!(all.len(), 2, "expected burst + filename groups: {all:?}");
    assert!(
        all.iter()
            .any(|g| matches!(g.evidence, MatchEvidence::BurstSeries { delta_secs: 3 }))
    );
    assert!(
        all.iter()
            .any(|g| matches!(g.evidence, MatchEvidence::FilenamePair { raw_jpeg: true }))
    );

    let only_bursts = catalog
        .similar_groups_with_options(SimilarSearchOptions {
            include_bursts: true,
            include_filename_pairs: false,
            ..SimilarSearchOptions::balanced()
        })
        .unwrap();
    assert_eq!(only_bursts.len(), 1);
    assert!(matches!(
        only_bursts[0].evidence,
        MatchEvidence::BurstSeries { .. }
    ));

    let id_u = catalog.asset_id_by_uuid("uniq1").unwrap().unwrap();
    let mut b3 = make_draft("color_clone", 4100, Some("hcol"));
    b3.rel_path = PathBuf::from("day4/DIFFNAME_7777.JPG");
    b3.original_filename = "DIFFNAME_7777.JPG".into();
    b3.capture = crate::date::CaptureTime::parse("2025-07-04T19:00:00Z", None);
    catalog.apply(root, &[b3]).unwrap();
    let id_c = catalog.asset_id_by_uuid("color_clone").unwrap().unwrap();

    let mut fp = gradient_fingerprint(64, 64, false, false);
    let mut fp_shifted = fp.clone();
    let flip_mask: u64 = 0x0FFF_FFFF;
    for variant in &mut fp_shifted.variants {
        variant[0] ^= flip_mask;
    }
    fp.mean_linear_rgb = [0.40, 0.35, 0.30];
    fp.luminance_stddev = 0.18;
    fp_shifted.mean_linear_rgb = [0.41, 0.35, 0.30];
    fp_shifted.luminance_stddev = 0.18;
    catalog
        .upsert_visual_hashes(&[
            StoredVisualHash {
                asset_id: id_u,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp.variants,
                mean_linear_rgb: fp.mean_linear_rgb,
                luminance_stddev: fp.luminance_stddev,
                width: 1200,
                height: 900,
            },
            StoredVisualHash {
                asset_id: id_c,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp_shifted.variants,
                mean_linear_rgb: fp_shifted.mean_linear_rgb,
                luminance_stddev: fp_shifted.luminance_stddev,
                width: 1200,
                height: 900,
            },
        ])
        .unwrap();

    let with_color = catalog
        .similar_groups_with_options(SimilarSearchOptions {
            include_bursts: false,
            include_filename_pairs: false,
            include_color_scene: true,
            ..SimilarSearchOptions::balanced()
        })
        .unwrap();
    assert_eq!(with_color.len(), 1);
    assert!(matches!(with_color[0].evidence, MatchEvidence::ColorScene { .. }));
}

#[test]
fn ordinal_rank_and_container_sequence_lanes_persist_and_group() {
    use rrrah_dedup::{
        exposure::calibrate_rank_exposure_into, linear::LinearRgbaView, local::LocalPolicy,
        ordinal::extract_rank_oriented,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();

    let mut d_a = make_draft("ra", 8000, Some("hr1"));
    d_a.width = Some(200);
    d_a.height = Some(200);
    let mut d_b = make_draft("rb", 4000, Some("hr2"));
    d_b.width = Some(200);
    d_b.height = Some(200);
    let mut d_g1 = make_draft("ga", 6000, Some("hg1"));
    d_g1.width = Some(120);
    d_g1.height = Some(120);
    let mut d_g2 = make_draft("gb", 5000, Some("hg2"));
    d_g2.width = Some(120);
    d_g2.height = Some(120);
    catalog.apply(root, &[d_a, d_b, d_g1, d_g2]).unwrap();

    let id_a = catalog.asset_id_by_uuid("ra").unwrap().unwrap();
    let id_b = catalog.asset_id_by_uuid("rb").unwrap().unwrap();
    let id_g1 = catalog.asset_id_by_uuid("ga").unwrap().unwrap();
    let id_g2 = catalog.asset_id_by_uuid("gb").unwrap().unwrap();

    let pixel_at = |x: u32, y: u32| -> [f32; 4] {
        let cx = ((x / 9) ^ (y / 11)).is_multiple_of(4);
        let checker = ((x / 6) + (y / 8)).is_multiple_of(2);
        let r = if cx {
            0.88
        } else if checker {
            0.45
        } else {
            0.12
        };
        let g = if !cx && checker { 0.72 } else { 0.28 };
        let b = (((x * 31 + y * 47) % 241) as f32) / 255.0;
        [r, g, b, 1.0]
    };

    let mut lin_a = Vec::with_capacity(200 * 200 * 4);
    let mut lin_b = Vec::with_capacity(200 * 200 * 4);
    for y in 0..200 {
        for x in 0..200 {
            let p = pixel_at(x, y);
            lin_a.extend_from_slice(&p);
            let map = |v: f32| (v.powf(2.4) * 0.4 + 0.05).clamp(0.0, 1.0);
            lin_b.extend_from_slice(&[map(p[0]), map(p[1]), map(p[2]), 1.0]);
        }
    }

    let policy = LocalPolicy {
        max_pixels: 200 * 200,
        max_candidates: 40_000,
        max_features: 64,
        minimum_corner_score: 1e-4,
    };
    let view_a = LinearRgbaView::new(200, 200, &lin_a, 200 * 200, || false).unwrap();
    let view_b = LinearRgbaView::new(200, 200, &lin_b, 200 * 200, || false).unwrap();
    let mut scratch_a = vec![0.0_f32; lin_a.len()];
    let mut scratch_b = vec![0.0_f32; lin_b.len()];
    let (cal_a, _) = calibrate_rank_exposure_into(&view_a, &mut scratch_a, 200 * 200 * 3, || false).unwrap();
    let (cal_b, _) = calibrate_rank_exposure_into(&view_b, &mut scratch_b, 200 * 200 * 3, || false).unwrap();
    let rf_a = extract_rank_oriented(&cal_a, policy, || false).unwrap();
    let rf_b = extract_rank_oriented(&cal_b, policy, || false).unwrap();
    assert!(rf_a.len() >= 10 && rf_b.len() >= 10);

    catalog
        .upsert_rank_features(&[
            StoredRankFeatures {
                asset_id: id_a,
                recipe: RANK_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                container_digest: String::new(),
                features: rf_a,
            },
            StoredRankFeatures {
                asset_id: id_b,
                recipe: RANK_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                container_digest: String::new(),
                features: rf_b,
            },
            StoredRankFeatures {
                asset_id: id_g1,
                recipe: RANK_FEATURE_RECIPE_VERSION,
                width: 120,
                height: 120,
                container_digest: "anim:gif:timeline-1234".to_owned(),
                features: vec![],
            },
            StoredRankFeatures {
                asset_id: id_g2,
                recipe: RANK_FEATURE_RECIPE_VERSION,
                width: 120,
                height: 120,
                container_digest: "anim:gif:timeline-1234".to_owned(),
                features: vec![],
            },
        ])
        .unwrap();

    drop(catalog);
    let reopened = Catalog::open(&db_path).unwrap();
    assert_eq!(reopened.assets_missing_visual_hash().unwrap().len(), 4);
    let groups = reopened
        .similar_groups_with_options(SimilarSearchOptions::balanced())
        .unwrap();
    assert_eq!(groups.len(), 2, "expected container + ordinal groups: {groups:?}");
    assert_eq!(
        groups[0].evidence,
        MatchEvidence::ContainerSequence { animated: true }
    );
    assert!(matches!(
        groups[1].evidence,
        MatchEvidence::OrdinalGeometry { inliers, .. } if inliers >= 6
    ));
}

#[test]
fn reflected_gradient_and_joint_piecewise_lanes_recover_hard_pairs() {
    use rrrah_dedup::{
        gradient::{GradientCellRecipe, extract_spatial_gradients_with_recipe},
        linear::LinearRgbaView,
        local::{Feature, FeatureRecipe, LocalPolicy},
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();

    let mut f_orig = make_draft("f_orig", 8000, Some("hf1"));
    f_orig.width = Some(200);
    f_orig.height = Some(200);
    let mut f_flip = make_draft("f_flip", 7000, Some("hf2"));
    f_flip.width = Some(200);
    f_flip.height = Some(200);

    let mut j_src = make_draft("j_src", 8000, Some("hj1"));
    j_src.width = Some(200);
    j_src.height = Some(200);
    let mut j_dst = make_draft("j_dst", 7500, Some("hj2"));
    j_dst.width = Some(200);
    j_dst.height = Some(200);

    catalog.apply(root, &[f_orig, f_flip, j_src, j_dst]).unwrap();
    let id_fo = catalog.asset_id_by_uuid("f_orig").unwrap().unwrap();
    let id_ff = catalog.asset_id_by_uuid("f_flip").unwrap().unwrap();
    let id_js = catalog.asset_id_by_uuid("j_src").unwrap().unwrap();
    let id_jd = catalog.asset_id_by_uuid("j_dst").unwrap().unwrap();

    let pixel_at = |x: u32, y: u32| -> [f32; 4] {
        let cx = ((x / 10) ^ (y / 14)).is_multiple_of(5);
        let checker = ((x / 6) + (y / 9)).is_multiple_of(2);
        let r = if cx {
            0.88
        } else if checker {
            0.42
        } else {
            0.08
        };
        let g = if checker { 0.72 } else { 0.21 };
        let b = (((x * 41 + y * 59) % 251) as f32) / 255.0;
        [r, g, b, 1.0]
    };
    let mut orig_lin = Vec::with_capacity(200 * 200 * 4);
    let mut flip_lin = Vec::with_capacity(200 * 200 * 4);
    for y in 0..200 {
        for x in 0..200 {
            orig_lin.extend_from_slice(&pixel_at(x, y));
            flip_lin.extend_from_slice(&pixel_at(199 - x, y));
        }
    }
    let policy = LocalPolicy {
        max_pixels: 200 * 200,
        max_candidates: 40_000,
        max_features: 32,
        minimum_corner_score: 1e-4,
    };
    let v_orig = LinearRgbaView::new(200, 200, &orig_lin, 200 * 200, || false).unwrap();
    let v_flip = LinearRgbaView::new(200, 200, &flip_lin, 200 * 200, || false).unwrap();
    let g_orig = extract_spatial_gradients_with_recipe(
        &v_orig,
        policy,
        32 * 512,
        GradientCellRecipe::Interpolated,
        (4, 4, 2),
        || false,
    )
    .unwrap();
    let g_flip = extract_spatial_gradients_with_recipe(
        &v_flip,
        policy,
        32 * 512,
        GradientCellRecipe::Interpolated,
        (4, 4, 2),
        || false,
    )
    .unwrap();

    let pts: [[f64; 2]; 10] = [
        [20.0, 20.0],
        [170.0, 22.0],
        [175.0, 172.0],
        [24.0, 168.0],
        [95.0, 88.0],
        [140.0, 60.0],
        [60.0, 140.0],
        [120.0, 120.0],
        [45.0, 75.0],
        [155.0, 110.0],
    ];
    let mk_feat = |idx: u64, pos: [f64; 2]| {
        let mix = |salt: u64| {
            let mut z = (idx + 1).wrapping_mul(salt).wrapping_add(0x9e37_79b9_7f4a_7c15);
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        let desc = [
            mix(0x1111_2222_3333_4445),
            mix(0x5555_6666_7777_8889),
            mix(0x9999_aaaa_bbbb_cccd),
            mix(0xdddd_eeee_ffff_0003),
        ];
        Feature {
            recipe: FeatureRecipe::OrientedScaleBriefV1,
            position: pos,
            descriptor: desc,
            quarter_turns: [desc; 3],
        }
    };
    let l_js: Vec<_> = (0..5).map(|i| mk_feat(i as u64, pts[i])).collect();
    let l_jd: Vec<_> = (0..5)
        .map(|i| mk_feat(i as u64, [pts[i][0] + 4.0, pts[i][1] + 2.0]))
        .collect();
    let r_js: Vec<_> = (5..10).map(|i| mk_feat((i + 100) as u64, pts[i])).collect();
    let r_jd: Vec<_> = (5..10)
        .map(|i| mk_feat((i + 100) as u64, [pts[i][0] + 4.0, pts[i][1] + 2.0]))
        .collect();

    catalog
        .upsert_gradient_features(&[
            StoredGradientFeatures {
                asset_id: id_fo,
                recipe: GRADIENT_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                features: g_orig,
            },
            StoredGradientFeatures {
                asset_id: id_ff,
                recipe: GRADIENT_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                features: g_flip,
            },
        ])
        .unwrap();
    catalog
        .upsert_local_features(&[
            StoredLocalFeatures {
                asset_id: id_js,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                pixel_digest: "js".into(),
                features: l_js,
            },
            StoredLocalFeatures {
                asset_id: id_jd,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                pixel_digest: "jd".into(),
                features: l_jd,
            },
        ])
        .unwrap();
    catalog
        .upsert_rank_features(&[
            StoredRankFeatures {
                asset_id: id_js,
                recipe: RANK_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                container_digest: String::new(),
                features: r_js,
            },
            StoredRankFeatures {
                asset_id: id_jd,
                recipe: RANK_FEATURE_RECIPE_VERSION,
                width: 200,
                height: 200,
                container_digest: String::new(),
                features: r_jd,
            },
        ])
        .unwrap();

    let opts = SimilarSearchOptions {
        min_inliers: 8,
        ..SimilarSearchOptions::balanced()
    };
    let groups = catalog.similar_groups_with_options(opts).unwrap();
    assert!(
        groups.iter().any(|g| matches!(
            g.evidence,
            MatchEvidence::GradientGeometry { reflected: true, .. }
        )),
        "expected reflected gradient match in {groups:?}"
    );
    assert!(
        groups
            .iter()
            .any(|g| matches!(g.evidence, MatchEvidence::JointGeometry { inliers: 10, .. })),
        "expected JointGeometry across 5+5 split features in {groups:?}"
    );
}

#[test]
fn unrelated_photos_do_not_trigger_false_positives() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&db_path).unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();

    let mut a = make_draft("unrel_a", 4000, Some("hua"));
    a.rel_path = PathBuf::from("trip/photo (1).jpg");
    a.original_filename = "photo (1).jpg".into();
    a.capture = crate::date::CaptureTime::parse("2025-08-01T10:00:00Z", None);
    let mut b = make_draft("unrel_b", 4100, Some("hub"));
    b.rel_path = PathBuf::from("trip/photo (2).jpg");
    b.original_filename = "photo (2).jpg".into();
    b.capture = crate::date::CaptureTime::parse("2025-08-01T10:00:01Z", None);
    catalog.apply(root, &[a, b]).unwrap();
    let id_a = catalog.asset_id_by_uuid("unrel_a").unwrap().unwrap();
    let id_b = catalog.asset_id_by_uuid("unrel_b").unwrap().unwrap();

    let fp_a = gradient_fingerprint(160, 120, false, false);
    let mut fp_b = gradient_fingerprint(160, 120, false, false);
    for variant in &mut fp_b.variants {
        variant[0] = !variant[0];
        variant[1] = !variant[1];
    }
    fp_b.mean_linear_rgb = fp_a.mean_linear_rgb;
    fp_b.luminance_stddev = fp_a.luminance_stddev;

    catalog
        .upsert_visual_hashes(&[
            StoredVisualHash {
                asset_id: id_a,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp_a.variants,
                mean_linear_rgb: fp_a.mean_linear_rgb,
                luminance_stddev: fp_a.luminance_stddev,
                width: 1600,
                height: 1200,
            },
            StoredVisualHash {
                asset_id: id_b,
                recipe: PIXEL_RECIPE_VERSION,
                variants: fp_b.variants,
                mean_linear_rgb: fp_b.mean_linear_rgb,
                luminance_stddev: fp_b.luminance_stddev,
                width: 1600,
                height: 1200,
            },
        ])
        .unwrap();

    let bal = catalog
        .similar_groups_with_options(SimilarSearchOptions::balanced())
        .unwrap();
    assert!(
        bal.is_empty(),
        "unrelated photos must yield 0 balanced groups, got: {bal:?}"
    );

    let with_soft = catalog
        .similar_groups_with_options(SimilarSearchOptions {
            include_color_scene: true,
            include_bursts: true,
            ..SimilarSearchOptions::balanced()
        })
        .unwrap();
    assert!(
        with_soft.is_empty(),
        "unrelated photos must yield 0 groups even with Color/Burst enabled, got: {with_soft:?}"
    );
}

#[test]
fn phash_single_dct_matches_brute_force_eight_variants() {
    let w = 64u32;
    let h = 48u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let v = ((x * 37 + y * 53 + (x ^ y) * 19 + (x * y) % 97) % 251) as u8;
            let r = v;
            let g = v.wrapping_mul(3).wrapping_add((y * 7) as u8);
            let b = v.wrapping_mul(5).wrapping_add((x * 11) as u8);
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    let (variants, color_sig) = super::codec::compute_phash_and_color_sig(w, h, &rgba);

    // Brute-force oracle: resample 32x32 luma and run 8 explicit 2D DCT-II passes.
    const N: usize = 32;
    let mut luma = [[0.0_f64; N]; N];
    for (y, row) in luma.iter_mut().enumerate() {
        let y0 = y * h as usize / N;
        let y1 = ((y + 1) * h as usize / N).max(y0 + 1).min(h as usize);
        for (x, slot) in row.iter_mut().enumerate() {
            let x0 = x * w as usize / N;
            let x1 = ((x + 1) * w as usize / N).max(x0 + 1).min(w as usize);
            let mut sum = 0.0_f64;
            let mut cnt = 0usize;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let off = (sy * w as usize + sx) * 4;
                    sum += 0.2126 * f64::from(rgba[off])
                        + 0.7152 * f64::from(rgba[off + 1])
                        + 0.0722 * f64::from(rgba[off + 2]);
                    cnt += 1;
                }
            }
            *slot = sum / (cnt.max(1) as f64);
        }
    }

    let mut cos_table = [[0.0_f64; N]; 8];
    let pi_over_2n = std::f64::consts::PI / (2.0 * N as f64);
    for (u, row) in cos_table.iter_mut().enumerate() {
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = ((2 * x + 1) as f64 * (u as f64) * pi_over_2n).cos();
        }
    }

    let mut expected_variants = [0u64; 8];
    for (variant_idx, expected_hash) in expected_variants.iter_mut().enumerate() {
        let mut dct = [[0.0_f64; 8]; 8];
        let mut ac = Vec::with_capacity(63);
        for (v, dct_row) in dct.iter_mut().enumerate() {
            for (u, slot) in dct_row.iter_mut().enumerate() {
                let mut acc = 0.0_f64;
                for y in 0..N {
                    for x in 0..N {
                        let (sx, sy) = match variant_idx {
                            0 => (x, y),
                            1 => (N - 1 - y, x),
                            2 => (N - 1 - x, N - 1 - y),
                            3 => (y, N - 1 - x),
                            4 => (N - 1 - x, y),
                            5 => (N - 1 - y, N - 1 - x),
                            6 => (x, N - 1 - y),
                            _ => (y, x),
                        };
                        acc += luma[sy][sx] * cos_table[u][x] * cos_table[v][y];
                    }
                }
                *slot = acc;
                if u != 0 || v != 0 {
                    ac.push(acc);
                }
            }
        }
        ac.sort_unstable_by(f64::total_cmp);
        let median = ac[31];
        let mut bits = 0u64;
        for (v, dct_row) in dct.iter().enumerate() {
            for (u, &coeff) in dct_row.iter().enumerate() {
                if (u != 0 || v != 0) && coeff > median {
                    bits |= 1u64 << (v * 8 + u);
                }
            }
        }
        *expected_hash = bits;
    }

    assert_eq!(variants, expected_variants);
    assert_ne!(variants[0], 0);
    assert_ne!(color_sig, [0u8; 24]);
}
