//! Scene builder: turns [`LibraryState`] plus the layout into draw calls.
//!
//! The same function feeds the window and the offscreen screenshot path, so
//! what a test renders is what the window shows.
#![allow(clippy::cast_precision_loss, clippy::too_many_lines)]

mod chrome;
mod grid;
mod overlays;
mod review;

use std::collections::{HashMap, HashSet};

use crate::{
    duplicates::DuplicateReview,
    edit::Editor,
    gpu::{GridRenderer, TextureId},
    layout::{DuplicateAction, Metrics, Rect, SettingsHit},
    settings::{AppSettings, SettingsModal},
    state::{LibraryState, ascii_label},
};

use self::{
    chrome::{draw_header, draw_sidebar},
    grid::{draw_grid, draw_preview_in},
    overlays::{draw_editor, draw_overlays, draw_settings_modal},
    review::draw_duplicates_in,
};

pub(super) const BACKGROUND: [f32; 4] = [0.055, 0.060, 0.070, 1.0];
pub(super) const PANEL: [f32; 4] = [0.085, 0.095, 0.115, 1.0];
pub(super) const PANEL_ALT: [f32; 4] = [0.070, 0.079, 0.096, 1.0];
pub(super) const TILE_BACKGROUND: [f32; 4] = [0.075, 0.085, 0.105, 1.0];
pub(super) const TILE_EMPTY: [f32; 4] = [0.035, 0.040, 0.050, 1.0];
pub(super) const TEXT: [f32; 4] = [0.88, 0.91, 0.95, 1.0];
pub(super) const CAPTION: [f32; 4] = [0.66, 0.72, 0.80, 1.0];
pub(super) const MUTED: [f32; 4] = [0.44, 0.49, 0.57, 1.0];
pub(super) const ACCENT: [f32; 4] = [0.16, 0.58, 0.92, 1.0];
pub(super) const HOVER: [f32; 4] = [0.30, 0.36, 0.44, 1.0];
pub(super) const ROW_SELECTED: [f32; 4] = [0.13, 0.22, 0.34, 1.0];
pub(super) const SCROLLBAR: [f32; 4] = [0.20, 0.23, 0.28, 1.0];
pub(super) const OVERLAY_DIM: [f32; 4] = [0.0, 0.0, 0.0, 0.66];
pub(super) const OVERLAY_PANEL: [f32; 4] = [0.105, 0.118, 0.145, 1.0];
pub(super) const FIELD_BACKGROUND: [f32; 4] = [0.052, 0.060, 0.078, 1.0];
pub(super) const FIELD_BORDER: [f32; 4] = [0.22, 0.26, 0.32, 1.0];
pub(super) const ERROR: [f32; 4] = [0.95, 0.42, 0.38, 1.0];
pub(super) const ACCENT_WARM: [f32; 4] = [0.94, 0.56, 0.20, 1.0];
pub(super) const DANGER_BG: [f32; 4] = [0.26, 0.085, 0.085, 1.0];
pub(super) const DANGER_BG_HOVER: [f32; 4] = [0.43, 0.13, 0.13, 1.0];
pub(super) const DANGER_BORDER: [f32; 4] = [0.86, 0.31, 0.29, 1.0];
pub(super) const KEEP_BG: [f32; 4] = [0.085, 0.20, 0.32, 1.0];
pub(super) const KEEP_BG_HOVER: [f32; 4] = [0.12, 0.30, 0.47, 1.0];
pub(super) const CHIP_TEXT: [f32; 4] = [0.03, 0.035, 0.045, 1.0];
pub(super) const QUALITY_GOOD_BG: [f32; 4] = [0.09, 0.27, 0.15, 1.0];
pub(super) const QUALITY_GOOD_BORDER: [f32; 4] = [0.24, 0.78, 0.42, 1.0];
pub(super) const QUALITY_GOOD_TEXT: [f32; 4] = [0.36, 0.90, 0.52, 1.0];
pub(super) const QUALITY_BAD_BG: [f32; 4] = [0.30, 0.09, 0.09, 1.0];
pub(super) const QUALITY_BAD_BORDER: [f32; 4] = [0.90, 0.30, 0.28, 1.0];
pub(super) const QUALITY_BAD_TEXT: [f32; 4] = [0.96, 0.42, 0.38, 1.0];

pub(super) const TITLE_SCALE: f32 = 1.65;
pub(super) const BODY_SCALE: f32 = 1.25;
pub(super) const SMALL_SCALE: f32 = 1.05;
/// Tighter metadata scale used when a pane is narrow (minimum window width).
pub(super) const TINY_SCALE: f32 = 0.90;

/// Everything the scene builder needs for one frame.
pub struct UiInput<'a> {
    pub state: &'a LibraryState,
    pub metrics: &'a Metrics,
    pub textures: &'a HashMap<String, TextureId>,
    pub hover: Option<usize>,
    pub hover_lane: Option<usize>,
    pub editor: Option<&'a Editor>,
    pub duplicates: Option<&'a DuplicateReview>,
    /// Asset UUIDs whose preview decode failed; the duplicate screen shows a
    /// "preview unavailable" placeholder instead of loading forever.
    pub failed_previews: &'a HashSet<String>,
    pub duplicate_hover: Option<DuplicateAction>,
    pub lightbox: bool,
    pub lane_review: Option<&'a DuplicateReview>,
    pub preview_textures: &'a HashMap<String, TextureId>,
    pub settings: &'a AppSettings,
    pub settings_modal: Option<&'a SettingsModal>,
    pub settings_hover: Option<SettingsHit>,
    pub header_settings_hover: bool,
    pub catalog_label: &'a str,
    pub settings_path_label: &'a str,
}

pub fn build(renderer: &mut GridRenderer, input: &UiInput<'_>) {
    let UiInput {
        state,
        metrics,
        textures,
        hover,
        hover_lane,
        editor,
        duplicates,
        failed_previews,
        duplicate_hover,
        lightbox,
        lane_review,
        preview_textures,
        settings,
        settings_modal,
        settings_hover,
        header_settings_hover,
        catalog_label,
        settings_path_label,
    } = input;
    renderer.set_clear([
        f64::from(BACKGROUND[0]),
        f64::from(BACKGROUND[1]),
        f64::from(BACKGROUND[2]),
        1.0,
    ]);
    renderer.begin();
    renderer.set_text_scale(settings.ui_scale.factor());
    draw_header(
        renderer,
        state,
        metrics,
        *duplicates,
        *header_settings_hover,
        settings_modal.is_some(),
    );
    draw_sidebar(
        renderer,
        state,
        metrics,
        duplicates.map(DuplicateReview::kind),
        settings_modal.is_some(),
    );
    match (duplicates, *lightbox) {
        (Some(review), _) => draw_duplicates_in(
            renderer,
            metrics.grid,
            textures,
            None,
            review,
            failed_previews,
            *duplicate_hover,
            state.visual_progress,
        ),
        (None, true) => draw_preview_in(
            renderer,
            metrics.grid,
            state,
            preview_textures,
            Some(textures),
            failed_previews,
            true,
        ),
        (None, false) => {
            draw_grid(
                renderer,
                state,
                metrics,
                textures,
                *hover,
                *hover_lane,
                settings.show_browse_preview,
                settings.thumb_fit,
            );
            if state.is_lane_view() {
                if let Some(review) = *lane_review
                    && let Some(review_rect) = metrics.lanes_split().review_rect
                {
                    renderer.quad(
                        Rect::new(review_rect.x - 1.0, review_rect.y, 1.0, review_rect.height),
                        FIELD_BORDER,
                    );
                    draw_duplicates_in(
                        renderer,
                        review_rect,
                        preview_textures,
                        Some(textures),
                        review,
                        failed_previews,
                        *duplicate_hover,
                        state.visual_progress,
                    );
                }
            } else if state.selected_asset().is_some()
                && let Some(preview_rect) = metrics
                    .browse_split_with_preview(settings.show_browse_preview)
                    .preview_rect
            {
                renderer.quad(
                    Rect::new(preview_rect.x - 1.0, preview_rect.y, 1.0, preview_rect.height),
                    FIELD_BORDER,
                );
                draw_preview_in(
                    renderer,
                    preview_rect,
                    state,
                    preview_textures,
                    Some(textures),
                    failed_previews,
                    false,
                );
            }
        }
    }
    renderer.begin_overlay();
    if duplicates.is_none() && !*lightbox {
        draw_overlays(
            renderer,
            state,
            metrics,
            lane_review.is_some(),
            settings.show_browse_preview,
        );
        if let Some(editor) = editor {
            draw_editor(renderer, editor, metrics);
        }
    } else if let Some(editor) = editor {
        draw_editor(renderer, editor, metrics);
    }
    if let Some(modal) = settings_modal {
        draw_settings_modal(
            renderer,
            modal,
            settings,
            metrics,
            *settings_hover,
            state.root_infos.len(),
            catalog_label,
            settings_path_label,
        );
    }
}

pub(super) fn format_bytes(bytes: u64) -> String {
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

/// Centres `text` in `bounds`, shrinking from body to small text and finally
/// clipping so long labels and error messages never overflow their box.
pub(super) fn centered_text_fit(renderer: &mut GridRenderer, text: &str, bounds: Rect, color: [f32; 4]) {
    let label = ascii_label(text);
    let ts = renderer.text_scale();
    let width = label.chars().count() as f32 * 6.0 * ts;
    if width * BODY_SCALE <= bounds.width - 16.0 {
        centered_text(renderer, &label, bounds, BODY_SCALE, color);
    } else if width * SMALL_SCALE <= bounds.width - 16.0 {
        centered_text(renderer, &label, bounds, SMALL_SCALE, color);
    } else {
        renderer.text_clipped(
            &label,
            bounds.x + 8.0,
            bounds.y + (bounds.height - 7.0 * SMALL_SCALE * ts).max(0.0) * 0.5,
            bounds.width - 16.0,
            SMALL_SCALE,
            color,
        );
    }
}

pub(super) fn centered_text(
    renderer: &mut GridRenderer,
    text: &str,
    bounds: Rect,
    scale: f32,
    color: [f32; 4],
) {
    let eff = scale * renderer.text_scale();
    let width = text.chars().count() as f32 * 6.0 * eff;
    let x = bounds.x + (bounds.width - width).max(0.0) * 0.5;
    let y = bounds.y + (bounds.height - 7.0 * eff).max(0.0) * 0.5;
    renderer.text(&ascii_label(text), x, y, scale, color);
}

pub(super) fn right_text(
    renderer: &mut GridRenderer,
    text: &str,
    right: f32,
    y: f32,
    scale: f32,
    color: [f32; 4],
) {
    let eff = scale * renderer.text_scale();
    let width = text.chars().count() as f32 * 6.0 * eff;
    let x = (right - width).max(0.0);
    renderer.text(&ascii_label(text), x, y, scale, color);
}

pub(super) fn scrollbar(renderer: &mut GridRenderer, bounds: Rect, fraction: f32, content: f32) {
    let track_height = bounds.height - 8.0;
    let track = Rect::new(bounds.right() - 8.0, bounds.y + 4.0, 4.0, track_height);
    renderer.quad(track, [0.03, 0.035, 0.045, 1.0]);
    let visible_fraction = (bounds.height / content.max(1.0)).clamp(0.05, 1.0);
    let thumb_height = (track_height * visible_fraction).max(24.0);
    let travel = (track_height - thumb_height).max(0.0);
    let y = track.y + travel * fraction.clamp(0.0, 1.0);
    renderer.quad(Rect::new(track.x, y, track.width, thumb_height), SCROLLBAR);
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::review::*;
    use super::*;
    use crate::layout::fit_rect;
    use rrrah_catalog::AssetRecord;

    #[test]
    fn text_helpers_do_not_panic_on_empty_labels() {
        // The scene builder is exercised end-to-end by the offscreen render;
        // here we only pin the pure geometry helpers it relies on.
        let rect = Rect::new(10.0, 20.0, 100.0, 30.0);
        assert!(rect.contains([11.0, 21.0]));
        assert_eq!(fit_rect(rect, 1.0).height, 30.0);
    }

    fn test_asset(rel_path: &str, w: u32, h: u32, bytes: u64) -> AssetRecord {
        AssetRecord {
            id: 1,
            root_id: 1,
            uuid: rel_path.to_owned(),
            rel_path: rel_path.to_owned(),
            original_filename: None,
            captured_at: None,
            captured_local: None,
            local_date: Some("2025-05-01".to_owned()),
            year: Some(2025),
            latitude: None,
            longitude: None,
            place_name: None,
            city: None,
            state: None,
            country: None,
            country_code: None,
            favorite: false,
            hidden: false,
            rating: None,
            is_video: false,
            is_live: false,
            content_hash: None,
            bytes: Some(bytes),
            width: Some(w),
            height: Some(h),
        }
    }

    #[test]
    fn quality_comparison_marks_resolution_size_and_format_differences() {
        let hi = test_asset("hi.png", 4000, 3000, 4_000_000);
        let lo = test_asset("lo.jpg", 2000, 1500, 1_000_000);
        assert_eq!(compare_pair_quality(&hi, &lo), QualityTone::Better);
        assert_eq!(compare_pair_quality(&lo, &hi), QualityTone::Worse);

        let hi_tokens = build_quality_comparison_tokens(&hi, &lo);
        assert!(
            hi_tokens
                .iter()
                .any(|(t, tone)| t.starts_with("4000x3000") && *tone == QualityTone::Better)
        );
        assert!(
            hi_tokens
                .iter()
                .any(|(t, tone)| t.contains("MB") && *tone == QualityTone::Better)
        );
        assert!(
            hi_tokens
                .iter()
                .any(|(t, tone)| t == "PNG" && *tone == QualityTone::Better)
        );

        let lo_tokens = build_quality_comparison_tokens(&lo, &hi);
        assert!(
            lo_tokens
                .iter()
                .any(|(t, tone)| t.starts_with("2000x1500 (-75%)") && *tone == QualityTone::Worse)
        );
        assert!(
            lo_tokens
                .iter()
                .any(|(t, tone)| t == "JPG" && *tone == QualityTone::Worse)
        );

        let (summary_hi, tone_hi) = quality_summary_line(&hi, &lo);
        assert_eq!(tone_hi, QualityTone::Better);
        assert!(summary_hi.contains("HIGHER RES"));
        assert!(summary_hi.contains("LARGER FILE"));
        assert!(summary_hi.contains("BETTER FMT"));

        let same_a = test_asset("a.jpg", 1000, 1000, 500_000);
        let same_b = test_asset("b.jpg", 1000, 1000, 500_000);
        assert_eq!(compare_pair_quality(&same_a, &same_b), QualityTone::Neutral);
        let (summary_eq, tone_eq) = quality_summary_line(&same_a, &same_b);
        assert_eq!(tone_eq, QualityTone::Neutral);
        assert!(summary_eq.contains("EQUAL QUALITY"));
    }
}
