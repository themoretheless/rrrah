#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
use std::collections::{HashMap, HashSet};

use rrrah_catalog::{AssetRecord, MatchEvidence};

use crate::{
    duplicates::{DuplicatePairView, DuplicateReview, ReviewKind},
    gpu::{GridRenderer, TextureId},
    layout::{DuplicateAction, DuplicateLayout, Rect, fit_rect},
    state::{ascii_label, asset_format_label, asset_quality_key, format_quality_rank},
};

use super::{
    ACCENT, ACCENT_WARM, BACKGROUND, BODY_SCALE, CAPTION, CHIP_TEXT, DANGER_BG, DANGER_BG_HOVER,
    DANGER_BORDER, ERROR, FIELD_BORDER, KEEP_BG, KEEP_BG_HOVER, MUTED, PANEL, QUALITY_BAD_BG,
    QUALITY_BAD_BORDER, QUALITY_BAD_TEXT, QUALITY_GOOD_BG, QUALITY_GOOD_BORDER, QUALITY_GOOD_TEXT,
    SMALL_SCALE, TEXT, TILE_BACKGROUND, TILE_EMPTY, TINY_SCALE, TITLE_SCALE, centered_text,
    centered_text_fit, format_bytes,
};

pub(super) fn draw_duplicates_in(
    renderer: &mut GridRenderer,
    content: Rect,
    textures: &HashMap<String, TextureId>,
    fallback_textures: Option<&HashMap<String, TextureId>>,
    review: &DuplicateReview,
    failed_previews: &HashSet<String>,
    hover_action: Option<DuplicateAction>,
    visual_progress: Option<(usize, usize)>,
) {
    renderer.quad(content, BACKGROUND);
    let layout = crate::layout::duplicate_layout_in(content);
    let Some(pair) = review.current_pair() else {
        draw_duplicate_finished(renderer, review, content, visual_progress);
        return;
    };
    draw_duplicate_panel(
        renderer,
        &layout,
        DuplicateSide::Left,
        &pair,
        textures,
        fallback_textures,
        failed_previews,
    );
    draw_duplicate_panel(
        renderer,
        &layout,
        DuplicateSide::Right,
        &pair,
        textures,
        fallback_textures,
        failed_previews,
    );
    let left_verdict = compare_pair_quality(&pair.left, &pair.right);
    let right_verdict = compare_pair_quality(&pair.right, &pair.left);
    draw_duplicate_button(
        renderer,
        layout.delete_left,
        if left_verdict == QualityTone::Worse {
            "DELETE LEFT  (1) - WORSE"
        } else {
            "DELETE LEFT  (1)"
        },
        true,
        hover_action == Some(DuplicateAction::DeleteLeft),
    );
    draw_duplicate_button(
        renderer,
        layout.keep_both,
        "KEEP BOTH  (SPACE)",
        false,
        hover_action == Some(DuplicateAction::KeepBoth),
    );
    draw_duplicate_button(
        renderer,
        layout.delete_right,
        if right_verdict == QualityTone::Worse {
            "DELETE RIGHT  (2) - WORSE"
        } else {
            "DELETE RIGHT  (2)"
        },
        true,
        hover_action == Some(DuplicateAction::DeleteRight),
    );
    draw_duplicate_note(renderer, review, layout.note);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DuplicateSide {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QualityTone {
    Better,
    Worse,
    Neutral,
}

impl QualityTone {
    fn text_color(self) -> [f32; 4] {
        match self {
            Self::Better => QUALITY_GOOD_TEXT,
            Self::Worse => QUALITY_BAD_TEXT,
            Self::Neutral => CAPTION,
        }
    }
}

pub(super) fn compare_pair_quality(this: &AssetRecord, other: &AssetRecord) -> QualityTone {
    match asset_quality_key(this).cmp(&asset_quality_key(other)) {
        std::cmp::Ordering::Greater => QualityTone::Better,
        std::cmp::Ordering::Less => QualityTone::Worse,
        std::cmp::Ordering::Equal => QualityTone::Neutral,
    }
}

pub(super) fn format_pct_delta(this_val: u64, other_val: u64) -> String {
    if this_val > other_val {
        if this_val >= other_val.saturating_mul(2) {
            format!("+{:.1}x", this_val as f64 / other_val as f64)
        } else {
            let pct = ((this_val - other_val) as f64 / other_val as f64 * 100.0).round() as u64;
            format!("+{pct}%")
        }
    } else {
        let pct = ((other_val - this_val) as f64 / other_val as f64 * 100.0).round() as u64;
        format!("-{pct}%")
    }
}

pub(super) fn build_quality_comparison_tokens(
    this: &AssetRecord,
    other: &AssetRecord,
) -> Vec<(String, QualityTone)> {
    let mut tokens = Vec::new();
    if let (Some(w), Some(h)) = (this.width, this.height) {
        let this_px = u64::from(w) * u64::from(h);
        let other_px = u64::from(other.width.unwrap_or(0)) * u64::from(other.height.unwrap_or(0));
        if this_px > 0 && other_px > 0 && this_px != other_px {
            let tone = if this_px > other_px {
                QualityTone::Better
            } else {
                QualityTone::Worse
            };
            tokens.push((format!("{w}x{h} ({})", format_pct_delta(this_px, other_px)), tone));
        } else {
            tokens.push((format!("{w}x{h}"), QualityTone::Neutral));
        }
    }
    if let Some(bytes) = this.bytes {
        let base = format_bytes(bytes);
        if let Some(other_bytes) = other.bytes
            && bytes > 0
            && other_bytes > 0
            && bytes != other_bytes
        {
            let tone = if bytes > other_bytes {
                QualityTone::Better
            } else {
                QualityTone::Worse
            };
            tokens.push((format!("{base} ({})", format_pct_delta(bytes, other_bytes)), tone));
        } else {
            tokens.push((base, QualityTone::Neutral));
        }
    }
    if let Some(fmt) = asset_format_label(this) {
        let this_rank = format_quality_rank(Some(&fmt));
        let other_fmt = asset_format_label(other);
        let other_rank = format_quality_rank(other_fmt.as_deref());
        let tone = match this_rank.cmp(&other_rank) {
            std::cmp::Ordering::Greater => QualityTone::Better,
            std::cmp::Ordering::Less => QualityTone::Worse,
            std::cmp::Ordering::Equal => QualityTone::Neutral,
        };
        tokens.push((fmt, tone));
    }
    if this.rating.is_some() || other.rating.is_some() {
        let r = this.rating.unwrap_or(0);
        let other_r = other.rating.unwrap_or(0);
        let tone = match r.cmp(&other_r) {
            std::cmp::Ordering::Greater => QualityTone::Better,
            std::cmp::Ordering::Less => QualityTone::Worse,
            std::cmp::Ordering::Equal => QualityTone::Neutral,
        };
        tokens.push((format!("RATING {r}"), tone));
    }
    if this.favorite {
        let tone = if other.favorite {
            QualityTone::Neutral
        } else {
            QualityTone::Better
        };
        tokens.push(("FAV".to_owned(), tone));
    }
    if this.is_video {
        tokens.push(("VIDEO".to_owned(), QualityTone::Neutral));
    }
    let date = this
        .local_date
        .clone()
        .or_else(|| this.year.map(|year| year.to_string()))
        .unwrap_or_else(|| "UNDATED".to_owned());
    tokens.push((date, QualityTone::Neutral));
    tokens
}

pub(super) fn quality_summary_line(this: &AssetRecord, other: &AssetRecord) -> (String, QualityTone) {
    let tone = compare_pair_quality(this, other);
    let this_px = u64::from(this.width.unwrap_or(0)) * u64::from(this.height.unwrap_or(0));
    let other_px = u64::from(other.width.unwrap_or(0)) * u64::from(other.height.unwrap_or(0));
    let this_b = this.bytes.unwrap_or(0);
    let other_b = other.bytes.unwrap_or(0);
    let this_fmt = format_quality_rank(asset_format_label(this).as_deref());
    let other_fmt = format_quality_rank(asset_format_label(other).as_deref());
    let this_r = this.rating.unwrap_or(0);
    let other_r = other.rating.unwrap_or(0);

    match tone {
        QualityTone::Better => {
            let mut reasons = Vec::new();
            if this_px > other_px {
                reasons.push("HIGHER RES");
            }
            if this_b > other_b {
                reasons.push("LARGER FILE");
            }
            if this_fmt > other_fmt {
                reasons.push("BETTER FMT");
            }
            if this_r > other_r {
                reasons.push("HIGHER RATING");
            }
            if reasons.is_empty() {
                ("BETTER QUALITY".to_owned(), QualityTone::Better)
            } else {
                (format!("BETTER: {}", reasons.join(", ")), QualityTone::Better)
            }
        }
        QualityTone::Worse => {
            let mut reasons = Vec::new();
            if this_px < other_px {
                reasons.push("LOWER RES");
            }
            if this_b < other_b {
                reasons.push("SMALLER FILE");
            }
            if this_fmt < other_fmt {
                reasons.push("LOSSIER FMT");
            }
            if this_r < other_r {
                reasons.push("LOWER RATING");
            }
            if reasons.is_empty() {
                ("LOWER QUALITY".to_owned(), QualityTone::Worse)
            } else {
                (format!("WORSE: {}", reasons.join(", ")), QualityTone::Worse)
            }
        }
        QualityTone::Neutral => {
            let text = if this_r != other_r || this.favorite != other.favorite {
                if this_r > other_r || (this.favorite && !other.favorite) {
                    "SAME RES & SIZE (PREFERRED META)"
                } else {
                    "SAME RES & SIZE (LOWER META)"
                }
            } else {
                "EQUAL QUALITY (SAME RES & SIZE)"
            };
            (text.to_owned(), QualityTone::Neutral)
        }
    }
}

pub(super) fn draw_colored_tokens(
    renderer: &mut GridRenderer,
    x: f32,
    y: f32,
    max_width: f32,
    tokens: &[(String, QualityTone)],
) {
    let sep = "  ";
    let total_chars: usize = tokens
        .iter()
        .map(|(t, _)| ascii_label(t).chars().count())
        .sum::<usize>()
        + tokens.len().saturating_sub(1) * sep.len();
    let scale = if total_chars as f32 * 6.0 * SMALL_SCALE <= max_width {
        SMALL_SCALE
    } else {
        TINY_SCALE
    };
    let mut cursor_x = x;
    let right = x + max_width;
    let sep_w = sep.len() as f32 * 6.0 * scale;
    for (idx, (raw, tone)) in tokens.iter().enumerate() {
        let remaining = right - cursor_x;
        if remaining <= 12.0 {
            break;
        }
        let label = ascii_label(raw);
        let text_w = label.chars().count() as f32 * 6.0 * scale;
        renderer.text_clipped(&label, cursor_x, y, remaining, scale, tone.text_color());
        cursor_x += text_w;
        if idx + 1 < tokens.len() {
            cursor_x += sep_w;
        }
    }
}

pub(super) fn draw_duplicate_panel(
    renderer: &mut GridRenderer,
    layout: &DuplicateLayout,
    side: DuplicateSide,
    pair: &DuplicatePairView,
    textures: &HashMap<String, TextureId>,
    fallback_textures: Option<&HashMap<String, TextureId>>,
    failed_previews: &HashSet<String>,
) {
    let (panel, image, meta, label, accent, asset, other_asset, path) = match side {
        DuplicateSide::Left => (
            layout.left_panel,
            layout.left_image,
            layout.left_meta,
            "LEFT",
            ACCENT,
            &pair.left,
            &pair.right,
            pair.left_path.as_deref(),
        ),
        DuplicateSide::Right => (
            layout.right_panel,
            layout.right_image,
            layout.right_meta,
            "RIGHT",
            ACCENT_WARM,
            &pair.right,
            &pair.left,
            pair.right_path.as_deref(),
        ),
    };
    let verdict = compare_pair_quality(asset, other_asset);
    let (panel_border, panel_thickness, image_border, image_thickness) = match verdict {
        QualityTone::Better => (QUALITY_GOOD_BORDER, 2.0, QUALITY_GOOD_BORDER, 1.5),
        QualityTone::Worse => (QUALITY_BAD_BORDER, 2.0, QUALITY_BAD_BORDER, 1.5),
        QualityTone::Neutral => (FIELD_BORDER, 1.0, FIELD_BORDER, 1.0),
    };
    renderer.quad(panel, TILE_BACKGROUND);
    renderer.outline(panel, panel_thickness, panel_border);
    renderer.quad(image, TILE_EMPTY);
    let texture = textures
        .get(&asset.uuid)
        .or_else(|| fallback_textures.and_then(|fallback| fallback.get(&asset.uuid)));
    if let Some((texture_id, (width, height))) = texture
        .copied()
        .and_then(|texture_id| renderer.texture_size(texture_id).map(|size| (texture_id, size)))
    {
        let fitted = fit_rect(image, width as f32 / height.max(1) as f32);
        renderer.image(texture_id, fitted);
    } else {
        let missing = path.is_none_or(|candidate| !candidate.exists());
        let failed = failed_previews.contains(&asset.uuid);
        let (title, detail) = if missing {
            ("FILE NOT FOUND", Some("PREVIEW UNAVAILABLE"))
        } else if failed {
            ("PREVIEW UNAVAILABLE", Some("UNSUPPORTED OR UNREADABLE"))
        } else {
            ("LOADING PREVIEW", None)
        };
        centered_text(
            renderer,
            title,
            Rect::new(image.x, image.y + image.height * 0.5 - 14.0, image.width, 16.0),
            SMALL_SCALE,
            MUTED,
        );
        if let Some(detail) = detail {
            centered_text(
                renderer,
                detail,
                Rect::new(image.x, image.y + image.height * 0.5 + 6.0, image.width, 16.0),
                SMALL_SCALE,
                MUTED,
            );
        }
    }
    renderer.outline(image, image_thickness, image_border);
    let chip_width = label.chars().count() as f32 * 6.0 * SMALL_SCALE + 14.0;
    let chip = Rect::new(image.x + 6.0, image.y + 6.0, chip_width, 18.0);
    let (verdict_label, v_bg, v_border, v_text) = match verdict {
        QualityTone::Better => (
            "BETTER QUALITY",
            QUALITY_GOOD_BG,
            QUALITY_GOOD_BORDER,
            QUALITY_GOOD_TEXT,
        ),
        QualityTone::Worse => (
            "LOWER QUALITY",
            QUALITY_BAD_BG,
            QUALITY_BAD_BORDER,
            QUALITY_BAD_TEXT,
        ),
        QualityTone::Neutral => ("EQUAL QUALITY", PANEL, FIELD_BORDER, CAPTION),
    };
    renderer.with_overlay(|renderer| {
        renderer.quad(chip, accent);
        centered_text(renderer, label, chip, SMALL_SCALE, CHIP_TEXT);

        let mut left_occupied = chip.right();
        if side == DuplicateSide::Left
            && let Some(ev) = pair.evidence
        {
            let ev_badge = evidence_label(ev);
            let ew = ev_badge.chars().count() as f32 * 6.0 * SMALL_SCALE + 12.0;
            let echip = Rect::new(chip.right() + 6.0, image.y + 6.0, ew, 18.0);
            if echip.right() < image.right() - 6.0 {
                renderer.quad(echip, PANEL);
                renderer.outline(echip, 1.0, ACCENT);
                centered_text(renderer, &ev_badge, echip, SMALL_SCALE, TEXT);
                left_occupied = echip.right();
            }
        }

        let vw = verdict_label.chars().count() as f32 * 6.0 * SMALL_SCALE + 12.0;
        let vchip = Rect::new(image.right() - vw - 6.0, image.y + 6.0, vw, 18.0);
        if vchip.x > left_occupied + 6.0 {
            renderer.quad(vchip, v_bg);
            renderer.outline(vchip, 1.0, v_border);
            centered_text(renderer, verdict_label, vchip, SMALL_SCALE, v_text);
        }
    });

    let name = asset
        .original_filename
        .clone()
        .or_else(|| asset.rel_path.rsplit('/').next().map(str::to_owned))
        .unwrap_or_else(|| asset.uuid.clone());
    renderer.text_clipped(&ascii_label(&name), meta.x, meta.y, meta.width, BODY_SCALE, TEXT);
    let tokens = build_quality_comparison_tokens(asset, other_asset);
    draw_colored_tokens(renderer, meta.x, meta.y + 17.0, meta.width, &tokens);
    let (summary, summary_tone) = quality_summary_line(asset, other_asset);
    let summary_scale = if summary.chars().count() as f32 * 6.0 * SMALL_SCALE <= meta.width {
        SMALL_SCALE
    } else {
        TINY_SCALE
    };
    renderer.text_clipped(
        &ascii_label(&summary),
        meta.x,
        meta.y + 33.0,
        meta.width,
        summary_scale,
        match summary_tone {
            QualityTone::Better => QUALITY_GOOD_TEXT,
            QualityTone::Worse => QUALITY_BAD_TEXT,
            QualityTone::Neutral => MUTED,
        },
    );
    let path_scale = if asset.rel_path.chars().count() as f32 * 6.0 * SMALL_SCALE <= meta.width {
        SMALL_SCALE
    } else {
        TINY_SCALE
    };
    renderer.text_clipped(
        &ascii_label(&asset.rel_path),
        meta.x,
        meta.y + 49.0,
        meta.width,
        path_scale,
        MUTED,
    );
}

pub(super) fn draw_duplicate_button(
    renderer: &mut GridRenderer,
    rect: Rect,
    label: &str,
    danger: bool,
    hovered: bool,
) {
    let (fill, border) = if danger {
        (if hovered { DANGER_BG_HOVER } else { DANGER_BG }, DANGER_BORDER)
    } else {
        (if hovered { KEEP_BG_HOVER } else { KEEP_BG }, ACCENT)
    };
    renderer.quad(rect, fill);
    renderer.outline(rect, if hovered { 2.0 } else { 1.5 }, border);
    centered_text_fit(renderer, label, rect, TEXT);
}

pub(super) fn draw_duplicate_note(renderer: &mut GridRenderer, review: &DuplicateReview, note: Rect) {
    if let Some(error) = review.error() {
        centered_text_fit(renderer, &format!("ERROR: {error}"), note, ERROR);
    } else if !review.message().is_empty() {
        centered_text_fit(renderer, review.message(), note, ACCENT);
    } else {
        centered_text_fit(
            renderer,
            "DELETE MOVES THE FILE TO TRASH  -  KEEP BOTH SKIPS THIS PAIR  -  ESC BACK",
            note,
            MUTED,
        );
    }
}

pub(super) fn evidence_label(ev: MatchEvidence) -> String {
    match ev {
        MatchEvidence::ExactPixels => "SAME PIXELS".to_owned(),
        MatchEvidence::ContainerSequence { animated } => {
            if animated {
                "ANIMATION".to_owned()
            } else {
                "MULTIPAGE".to_owned()
            }
        }
        MatchEvidence::Visual {
            similarity_pct,
            transformed,
        } => {
            if transformed {
                format!("VISUAL {similarity_pct}% ROT")
            } else {
                format!("VISUAL {similarity_pct}%")
            }
        }
        MatchEvidence::FrequencyHash {
            similarity_pct,
            transformed,
        } => {
            if transformed {
                format!("DCT {similarity_pct}% ROT")
            } else {
                format!("DCT {similarity_pct}%")
            }
        }
        MatchEvidence::LocalGeometry {
            inliers,
            reflected,
            projective,
        } => {
            if projective {
                format!("PERSP {inliers}P")
            } else if reflected {
                format!("CROP {inliers}P FLIP")
            } else {
                format!("CROP {inliers}P")
            }
        }
        MatchEvidence::OrdinalGeometry {
            inliers,
            reflected,
            projective,
        } => {
            if projective {
                format!("ORD PROJ {inliers}P")
            } else if reflected {
                format!("ORD FLIP {inliers}P")
            } else {
                format!("ORDINAL {inliers}P")
            }
        }
        MatchEvidence::GradientGeometry {
            inliers,
            reflected,
            projective,
        } => {
            if projective {
                format!("GRAD PERSP {inliers}P")
            } else if reflected {
                format!("GRAD FLIP {inliers}P")
            } else {
                format!("GRAD {inliers}P")
            }
        }
        MatchEvidence::JointGeometry { inliers, piecewise } => {
            if piecewise {
                format!("MESH {inliers}P")
            } else {
                format!("JOINT {inliers}P")
            }
        }
        MatchEvidence::ColorScene { similarity_pct } => format!("COLOR {similarity_pct}%"),
        MatchEvidence::BurstSeries { delta_secs } => format!("BURST {delta_secs}S"),
        MatchEvidence::FilenamePair { raw_jpeg } => {
            if raw_jpeg {
                "RAW+JPG".to_owned()
            } else {
                "NAME COPY".to_owned()
            }
        }
    }
}

pub(super) fn draw_duplicate_finished(
    renderer: &mut GridRenderer,
    review: &DuplicateReview,
    content: Rect,
    visual_progress: Option<(usize, usize)>,
) {
    let center_y = content.y + content.height * 0.32;
    let initial = review.initial_groups();
    let kind = review.kind();
    let mut lines: Vec<String> = Vec::new();
    let title = if initial == 0 {
        match kind {
            ReviewKind::Exact => {
                lines.push("EVERY PHOTO IN THE LIBRARY IS UNIQUE".to_owned());
                "NO DUPLICATES FOUND"
            }
            ReviewKind::Similar(_) => {
                if let Some((done, total)) = visual_progress
                    && total > 0
                    && done < total
                {
                    lines.push(format!("INDEXING MULTI-LANE HASHES: {done} / {total}"));
                    "SIMILAR SCAN IN PROGRESS"
                } else {
                    lines.push("TRY T (SENSITIVITY), C (CROPS) OR M (ROTATION)".to_owned());
                    "NO SIMILAR PHOTOS FOUND"
                }
            }
        }
    } else {
        if review.removed() == 0 {
            lines.push("KEPT BOTH ON EVERY PAIR - NOTHING WAS DELETED".to_owned());
        } else if review.removed() == review.trashed() {
            lines.push(format!(
                "{} {} MOVED TO TRASH",
                review.removed(),
                if review.removed() == 1 { "FILE" } else { "FILES" }
            ));
        } else {
            lines.push(format!(
                "{} DUPLICATE RECORDS REMOVED  -  {} MOVED TO TRASH",
                review.removed(),
                review.trashed()
            ));
        }
        if review.group_count() > 0 {
            lines.push(format!(
                "{} DUPLICATE GROUPS REMAIN (SKIPPED)",
                review.group_count()
            ));
        }
        "REVIEW COMPLETE"
    };
    centered_text(
        renderer,
        title,
        Rect::new(content.x, center_y, content.width, 24.0),
        TITLE_SCALE,
        TEXT,
    );
    for (index, line) in lines.iter().enumerate() {
        centered_text(
            renderer,
            line,
            Rect::new(
                content.x,
                center_y + 34.0 + index as f32 * 20.0,
                content.width,
                16.0,
            ),
            SMALL_SCALE,
            CAPTION,
        );
    }
    let mut next_y = center_y + 34.0 + lines.len() as f32 * 20.0;
    if let Some(error) = review.error() {
        centered_text(
            renderer,
            &format!("ERROR: {error}"),
            Rect::new(content.x, next_y + 8.0, content.width, 16.0),
            SMALL_SCALE,
            ERROR,
        );
        next_y += 22.0;
    } else if !review.message().is_empty() {
        centered_text(
            renderer,
            review.message(),
            Rect::new(content.x, next_y + 8.0, content.width, 16.0),
            SMALL_SCALE,
            ACCENT,
        );
        next_y += 22.0;
    }
    let hint = if initial == 0 {
        match kind {
            ReviewKind::Exact => "ESC - BACK TO LIBRARY",
            ReviewKind::Similar(_) => "S - REFRESH   T - SENSITIVITY   C - CROPS   M - ROTATION   ESC - BACK",
        }
    } else {
        match kind {
            ReviewKind::Exact => "ESC - BACK TO LIBRARY   -   D - REVIEW AGAIN",
            ReviewKind::Similar(_) => "ESC - BACK TO LIBRARY   -   S - REVIEW AGAIN",
        }
    };
    centered_text(
        renderer,
        hint,
        Rect::new(content.x, next_y + 24.0, content.width, 16.0),
        SMALL_SCALE,
        MUTED,
    );
}
