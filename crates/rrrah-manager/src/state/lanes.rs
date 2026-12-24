//! Duplicate and similarity lane projection into flattened browser grids.
#![allow(clippy::cast_precision_loss, clippy::too_many_lines)]

use std::collections::HashMap;

use rrrah_catalog::{AssetRecord, DuplicateGroup, MatchEvidence, SimilarGroup};

use super::{GridLane, PAGE_LIMIT};

fn format_bytes_short(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} GB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MB", value / MIB)
    } else if value >= KIB {
        format!("{:.0} KB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn asset_format_label(asset: &AssetRecord) -> Option<String> {
    let source = asset
        .original_filename
        .as_deref()
        .filter(|name| name.contains('.'))
        .unwrap_or(&asset.rel_path);
    let (_, ext) = source.rsplit_once('.')?;
    let trimmed = ext.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_uppercase())
}

pub(crate) fn format_quality_rank(format: Option<&str>) -> u8 {
    match format.unwrap_or("").to_ascii_uppercase().as_str() {
        "CR3" | "CR2" | "DNG" | "NEF" | "ARW" | "RAF" | "ORF" | "RW2" | "PEF" | "SRW" | "RAW" => 4,
        "TIFF" | "TIF" | "PNG" | "BMP" => 3,
        "HEIC" | "HEIF" | "AVIF" | "WEBP" | "JXL" => 2,
        "JPEG" | "JPG" => 1,
        _ => 0,
    }
}

pub(crate) fn asset_quality_key(asset: &AssetRecord) -> (u64, u64, u8) {
    let pixels = u64::from(asset.width.unwrap_or(0)) * u64::from(asset.height.unwrap_or(0));
    let bytes = asset.bytes.unwrap_or(0);
    let format = asset_format_label(asset);
    (pixels, bytes, format_quality_rank(format.as_deref()))
}

pub(super) fn populate_duplicate_grid_into(
    groups: &[DuplicateGroup],
    matching: &mut u64,
    badges: &mut HashMap<i64, String>,
    group_index: &mut HashMap<i64, usize>,
    assets: &mut Vec<AssetRecord>,
    lanes: &mut Vec<GridLane>,
) {
    *matching = groups.iter().map(|g| g.assets.len() as u64).sum();
    let mut flat = Vec::new();
    let mut emitted_section = false;
    for (gidx, group) in groups.iter().enumerate() {
        let badge = format!("G{} DUP", gidx + 1);
        let lane_start = flat.len();
        let bytes = group.assets.first().and_then(|a| a.bytes);
        for asset in &group.assets {
            if flat.len() >= PAGE_LIMIT as usize {
                break;
            }
            badges.insert(asset.id, badge.clone());
            group_index.insert(asset.id, gidx);
            flat.push(asset.clone());
        }
        let lane_len = flat.len().saturating_sub(lane_start);
        if lane_len > 0 {
            let section = if emitted_section {
                None
            } else {
                emitted_section = true;
                Some("LANE 1 - EXACT BYTES (IDENTICAL FILES)".to_owned())
            };
            let copies = group.assets.len();
            let subtitle = bytes.map_or_else(
                || "IDENTICAL BYTES".to_owned(),
                |b| {
                    format!(
                        "SAVE {}",
                        format_bytes_short(b * (copies.saturating_sub(1) as u64))
                    )
                },
            );
            lanes.push(GridLane {
                group_index: gidx,
                section,
                title: format!("GROUP {} - EXACT DUP - {copies} COPIES", gidx + 1),
                subtitle,
                accent_warm: false,
                start: lane_start,
                len: lane_len,
            });
        }
        if flat.len() >= PAGE_LIMIT as usize {
            break;
        }
    }
    *assets = flat;
}

pub(super) fn populate_similar_grid_into(
    groups: &[SimilarGroup],
    matching: &mut u64,
    badges: &mut HashMap<i64, String>,
    group_index: &mut HashMap<i64, usize>,
    assets: &mut Vec<AssetRecord>,
    lanes: &mut Vec<GridLane>,
) {
    *matching = groups.iter().map(|g| g.assets.len() as u64).sum();
    let mut flat = Vec::new();
    let mut prev_lane_kind: Option<u8> = None;
    for (gidx, group) in groups.iter().enumerate() {
        let (lane_kind, section_label, short, title_desc, accent_warm) = match group.evidence {
            MatchEvidence::ExactPixels => (
                2u8,
                "LANE 2 - SAME PIXELS (IDENTICAL DECODED IMAGE)",
                "SAME PX".to_owned(),
                "SAME PIXELS".to_owned(),
                false,
            ),
            MatchEvidence::ContainerSequence { animated } => (
                3u8,
                "LANE 3 - ANIMATED / MULTIPAGE SEQUENCE",
                if animated {
                    "ANIM".to_owned()
                } else {
                    "PAGES".to_owned()
                },
                if animated {
                    "ANIMATION TIMELINE MATCH".to_owned()
                } else {
                    "MULTIPAGE SEQUENCE MATCH".to_owned()
                },
                false,
            ),
            MatchEvidence::Visual {
                similarity_pct,
                transformed,
            } => (
                4u8,
                "LANE 4 - VISUAL PERCEPTUAL (256-BIT DHASH)",
                format!("VIS {similarity_pct}%"),
                if transformed {
                    format!("VISUAL {similarity_pct}% ROT/FLIP")
                } else {
                    format!("VISUAL {similarity_pct}%")
                },
                false,
            ),
            MatchEvidence::FrequencyHash {
                similarity_pct,
                transformed,
            } => (
                5u8,
                "LANE 5 - FREQUENCY HASH (2D DCT PHASH)",
                format!("DCT {similarity_pct}%"),
                if transformed {
                    format!("DCT PHASH {similarity_pct}% ROT/FLIP")
                } else {
                    format!("DCT PHASH {similarity_pct}%")
                },
                false,
            ),
            MatchEvidence::LocalGeometry {
                inliers,
                reflected,
                projective,
            } => {
                let kind_note = if projective {
                    "PROJ"
                } else if reflected {
                    "FLIP"
                } else {
                    "CROP"
                };
                (
                    6u8,
                    "LANE 6 - PYRAMID LOCAL GEOMETRY (CROPS / ZOOMS / BRIEF)",
                    format!("CROP {inliers}P"),
                    format!("{kind_note} {inliers} INLIERS"),
                    true,
                )
            }
            MatchEvidence::OrdinalGeometry {
                inliers,
                reflected,
                projective,
            } => {
                let kind_note = if projective {
                    "ORD PROJ"
                } else if reflected {
                    "ORD FLIP"
                } else {
                    "ORDINAL"
                };
                (
                    7u8,
                    "LANE 7 - ORDINAL EXPOSURE-CALIBRATED RANK",
                    format!("RANK {inliers}P"),
                    format!("{kind_note} {inliers} INLIERS"),
                    true,
                )
            }
            MatchEvidence::GradientGeometry {
                inliers,
                reflected,
                projective,
            } => {
                let kind_note = if projective {
                    "GRAD PROJ"
                } else if reflected {
                    "GRAD FLIP"
                } else {
                    "GRAD"
                };
                (
                    8u8,
                    "LANE 8 - MULTISCALE GRADIENT GEOMETRY (TONE / PERSPECTIVE)",
                    format!("GRAD {inliers}P"),
                    format!("{kind_note} {inliers} INLIERS"),
                    true,
                )
            }
            MatchEvidence::JointGeometry { inliers, piecewise } => (
                9u8,
                "LANE 9 - JOINT / NON-RIGID PIECEWISE MESH",
                if piecewise {
                    format!("MESH {inliers}P")
                } else {
                    format!("JOINT {inliers}P")
                },
                if piecewise {
                    format!("NON-RIGID MESH {inliers}P")
                } else {
                    format!("JOINT PROJECTIVE {inliers}P")
                },
                true,
            ),
            MatchEvidence::ColorScene { similarity_pct } => (
                10u8,
                "LANE 10 - COLOR & SCENE SIMILARITY",
                format!("COLOR {similarity_pct}%"),
                format!("COLOR & SCENE {similarity_pct}%"),
                true,
            ),
            MatchEvidence::BurstSeries { delta_secs } => (
                11u8,
                "LANE 11 - BURST SERIES (TIME PROXIMITY)",
                format!("BURST {delta_secs}S"),
                format!("BURST SERIES ({delta_secs}S APART)"),
                true,
            ),
            MatchEvidence::FilenamePair { raw_jpeg } => (
                12u8,
                "LANE 12 - RAW+JPEG / FILENAME PAIRS",
                if raw_jpeg {
                    "RAW+JPG".to_owned()
                } else {
                    "NAME".to_owned()
                },
                if raw_jpeg {
                    "RAW + JPEG PAIR".to_owned()
                } else {
                    "FILENAME / COPY PAIR".to_owned()
                },
                false,
            ),
        };
        let best_key = group
            .assets
            .iter()
            .map(asset_quality_key)
            .max()
            .unwrap_or((0, 0, 0));
        let worst_key = group
            .assets
            .iter()
            .map(asset_quality_key)
            .min()
            .unwrap_or((0, 0, 0));
        let has_quality_diff = best_key > worst_key;
        let lane_start = flat.len();
        for asset in &group.assets {
            if flat.len() >= PAGE_LIMIT as usize {
                break;
            }
            let badge = if has_quality_diff {
                let key = asset_quality_key(asset);
                if key == best_key {
                    format!("G{} {short} BEST", gidx + 1)
                } else {
                    format!("G{} {short} LOW", gidx + 1)
                }
            } else {
                format!("G{} {short}", gidx + 1)
            };
            badges.insert(asset.id, badge);
            group_index.insert(asset.id, gidx);
            flat.push(asset.clone());
        }
        let lane_len = flat.len().saturating_sub(lane_start);
        if lane_len > 0 {
            let section = if prev_lane_kind == Some(lane_kind) {
                None
            } else {
                prev_lane_kind = Some(lane_kind);
                Some(section_label.to_owned())
            };
            let copies = group.assets.len();
            let subtitle = match (group.assets[0].width, group.assets[0].height) {
                (Some(w), Some(h)) if w > 0 && h > 0 => format!("BEST {w}X{h}"),
                _ => "PRESS V TO COMPARE".to_owned(),
            };
            lanes.push(GridLane {
                group_index: gidx,
                section,
                title: format!("GROUP {} - {title_desc} - {copies} COPIES", gidx + 1),
                subtitle,
                accent_warm,
                start: lane_start,
                len: lane_len,
            });
        }
        if flat.len() >= PAGE_LIMIT as usize {
            break;
        }
    }
    *assets = flat;
}
