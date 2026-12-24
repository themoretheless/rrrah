#![allow(
    clippy::cast_precision_loss,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
use crate::{
    edit::Editor,
    gpu::GridRenderer,
    layout::{
        EDIT_FIELD_STRIDE, EDIT_FIELD_TOP, Metrics, Rect, SettingsHit, SettingsLayout, editor_field_rect,
        overlay_rect,
    },
    settings::{AppSettings, SettingField, SettingsModal},
    state::{LibraryState, ascii_label},
};

use super::{
    ACCENT, BODY_SCALE, CAPTION, DANGER_BG_HOVER, DANGER_BORDER, ERROR, FIELD_BACKGROUND, FIELD_BORDER,
    HOVER, KEEP_BG, KEEP_BG_HOVER, MUTED, OVERLAY_DIM, OVERLAY_PANEL, PANEL, PANEL_ALT, QUALITY_GOOD_BG,
    QUALITY_GOOD_BORDER, QUALITY_GOOD_TEXT, ROW_SELECTED, SMALL_SCALE, TEXT, TINY_SCALE, TITLE_SCALE,
    centered_text,
};

pub(super) fn draw_editor(renderer: &mut GridRenderer, editor: &Editor, metrics: &Metrics) {
    renderer.quad(
        Rect::new(0.0, 0.0, metrics.viewport[0], metrics.viewport[1]),
        OVERLAY_DIM,
    );
    let overlay = overlay_rect(metrics.viewport);
    renderer.quad(overlay, OVERLAY_PANEL);
    renderer.outline(overlay, 1.0, ACCENT);
    renderer.text("EDIT TAGS", overlay.x + 24.0, overlay.y + 18.0, TITLE_SCALE, TEXT);
    renderer.text_clipped(
        &ascii_label(&editor.filename),
        overlay.x + 24.0,
        overlay.y + 42.0,
        overlay.width - 48.0,
        SMALL_SCALE,
        MUTED,
    );
    for (index, field) in crate::edit::EditField::ALL.iter().enumerate() {
        let rect = editor_field_rect(overlay, index);
        let focused = editor.focus == index;
        renderer.quad(rect, FIELD_BACKGROUND);
        renderer.outline(
            rect,
            if focused { 2.0 } else { 1.0 },
            if focused { ACCENT } else { FIELD_BORDER },
        );
        renderer.text(field.label(), rect.x + 8.0, rect.y + 12.0, SMALL_SCALE, MUTED);
        let value = editor.fields[index].as_str();
        let value_x = rect.x + 128.0;
        if value.is_empty() {
            renderer.text(field.placeholder(), value_x, rect.y + 10.0, BODY_SCALE, MUTED);
        } else {
            renderer.text_clipped(
                &ascii_label(value),
                value_x,
                rect.y + 10.0,
                rect.right() - value_x - 20.0,
                BODY_SCALE,
                TEXT,
            );
        }
        if focused {
            let caret_x = value_x + value.chars().count().min(60) as f32 * 6.0 * BODY_SCALE;
            renderer.text("_", caret_x, rect.y + 9.0, BODY_SCALE, ACCENT);
        }
    }
    let status_y = overlay.y + EDIT_FIELD_TOP + 4.0 * EDIT_FIELD_STRIDE;
    let stars: String = (1..=5)
        .map(|value| {
            if editor.rating.is_some_and(|rating| rating >= value) {
                '+'
            } else {
                '-'
            }
        })
        .collect();
    renderer.text(
        &format!(
            "RATING {stars}  FAVORITE {}",
            if editor.favorite { "YES" } else { "NO" }
        ),
        overlay.x + 24.0,
        status_y,
        BODY_SCALE,
        CAPTION,
    );
    renderer.text_clipped(
        "CTRL+R RATING   CTRL+F FAVORITE",
        overlay.x + 24.0,
        status_y + 20.0,
        overlay.width - 48.0,
        SMALL_SCALE,
        MUTED,
    );
    if let Some(error) = &editor.error {
        renderer.text_clipped(
            &ascii_label(error),
            overlay.x + 24.0,
            status_y + 42.0,
            overlay.width - 48.0,
            SMALL_SCALE,
            ERROR,
        );
    }
    renderer.text_clipped(
        "TAB NEXT   ENTER SAVE   ESC CANCEL",
        overlay.x + 24.0,
        overlay.bottom() - 26.0,
        overlay.width - 48.0,
        SMALL_SCALE,
        MUTED,
    );
}

pub(super) fn draw_overlays(
    renderer: &mut GridRenderer,
    state: &LibraryState,
    metrics: &Metrics,
    has_lane_review: bool,
    show_browse_preview: bool,
) {
    if state.assets.is_empty() {
        let dynamic_title;
        let (title, hint) = if let Some(busy) = &state.busy_status {
            dynamic_title = ascii_label(busy);
            (
                dynamic_title.as_str(),
                "WORKING IN BACKGROUND - UI STAYS RESPONSIVE",
            )
        } else if state.library_total == 0 {
            (
                "NO FOLDERS IN CATALOG",
                "CLICK + ADD FOLDER, PRESS A, OR DRAG A FOLDER HERE",
            )
        } else if state.filter == crate::state::Filter::Similar
            && let Some((done, total)) = state.visual_progress
            && total > 0
            && done < total
        {
            dynamic_title = format!("INDEXING SIMILAR HASHES ({done}/{total})");
            (
                dynamic_title.as_str(),
                "GROUPS APPEAR AUTOMATICALLY AS INDEXING COMPLETES",
            )
        } else if state.filter == crate::state::Filter::Similar {
            (
                "NO SIMILAR PHOTOS FOUND",
                "TRY T (SENSITIVITY), C (CROPS), M (ROTATION) OR ESC (ALL)",
            )
        } else if state.filter == crate::state::Filter::Duplicates {
            ("NO EXACT DUPLICATES FOUND", "PRESS ESC TO SHOW ALL PHOTOS")
        } else {
            ("NO PHOTOS MATCH THIS FILTER", "PRESS ESC TO SHOW EVERYTHING")
        };
        centered_text(
            renderer,
            title,
            Rect::new(
                metrics.grid.x,
                metrics.grid.y + metrics.grid.height * 0.4,
                metrics.grid.width,
                20.0,
            ),
            TITLE_SCALE,
            MUTED,
        );
        centered_text(
            renderer,
            hint,
            Rect::new(
                metrics.grid.x,
                metrics.grid.y + metrics.grid.height * 0.4 + 26.0,
                metrics.grid.width,
                14.0,
            ),
            SMALL_SCALE,
            MUTED,
        );
    }
    if !state.message.is_empty() {
        let message_area = if !state.is_lane_view() && !state.assets.is_empty() {
            metrics.browse_split_with_preview(show_browse_preview).grid.grid
        } else if state.is_lane_view() && has_lane_review {
            metrics.lanes_split().lanes_rect
        } else {
            metrics.grid
        };
        renderer.text_clipped(
            &ascii_label(&state.message),
            message_area.x + 16.0,
            message_area.bottom() - 24.0,
            (message_area.width - 32.0).max(20.0),
            SMALL_SCALE,
            ACCENT,
        );
    }
}

pub(super) fn draw_settings_modal(
    renderer: &mut GridRenderer,
    modal: &SettingsModal,
    settings: &AppSettings,
    metrics: &Metrics,
    hover: Option<SettingsHit>,
    root_count: usize,
    catalog_label: &str,
    settings_path_label: &str,
) {
    renderer.quad(
        Rect::new(0.0, 0.0, metrics.viewport[0], metrics.viewport[1]),
        OVERLAY_DIM,
    );
    let layout = SettingsLayout::compute(metrics.viewport);
    renderer.quad(layout.panel, OVERLAY_PANEL);
    renderer.outline(layout.panel, 1.5, ACCENT);

    renderer.text(
        "SETTINGS",
        layout.panel.x + 20.0,
        layout.panel.y + 15.0,
        TITLE_SCALE,
        TEXT,
    );
    let preset_badge = Rect::new(layout.panel.x + 132.0, layout.panel.y + 13.0, 96.0, 20.0);
    renderer.quad(preset_badge, FIELD_BACKGROUND);
    renderer.outline(preset_badge, 1.0, ACCENT);
    centered_text(
        renderer,
        settings.preset_label(),
        preset_badge,
        SMALL_SCALE,
        ACCENT,
    );

    let close_hovered = hover == Some(SettingsHit::Close);
    renderer.quad(
        layout.close_btn,
        if close_hovered {
            DANGER_BG_HOVER
        } else {
            FIELD_BACKGROUND
        },
    );
    renderer.outline(
        layout.close_btn,
        1.0,
        if close_hovered {
            DANGER_BORDER
        } else {
            FIELD_BORDER
        },
    );
    centered_text(renderer, "X", layout.close_btn, SMALL_SCALE, TEXT);

    renderer.quad(
        Rect::new(
            layout.panel.x + 20.0,
            layout.panel.y + 42.0,
            (layout.panel.width - 40.0).max(1.0),
            1.0,
        ),
        FIELD_BORDER,
    );

    renderer.text(
        "DEDUP PRESET",
        layout.presets_label.x,
        layout.presets_label.y + 8.0,
        SMALL_SCALE,
        MUTED,
    );
    for (preset, rect) in layout.preset_btns {
        let active = settings.preset == Some(preset);
        let hovered = hover == Some(SettingsHit::Preset(preset));
        renderer.quad(
            rect,
            if active {
                ROW_SELECTED
            } else if hovered {
                KEEP_BG_HOVER
            } else {
                FIELD_BACKGROUND
            },
        );
        renderer.outline(
            rect,
            if active { 1.5 } else { 1.0 },
            if active || hovered { ACCENT } else { FIELD_BORDER },
        );
        centered_text(
            renderer,
            preset.label(),
            rect,
            SMALL_SCALE,
            if active { TEXT } else { CAPTION },
        );
    }

    draw_settings_section(renderer, "DEDUP THRESHOLDS", layout.left_thresh_section);
    draw_settings_section(renderer, "DETECTION LANES", layout.left_lanes_section);
    draw_settings_section(renderer, "VIEWER & LAYOUT", layout.right_viewer_section);
    draw_settings_section(renderer, "LIBRARY & SHORTCUTS", layout.right_info_section);

    for row_rect in &layout.rows {
        let field = SettingField::ALL[row_rect.index];
        let focused = modal.focus == row_rect.index;
        let row_hovered = matches!(
            hover,
            Some(SettingsHit::Row(idx) | SettingsHit::RowDec(idx) | SettingsHit::RowInc(idx) | SettingsHit::RowToggle(idx))
                if idx == row_rect.index
        );
        renderer.quad(
            row_rect.row,
            if focused {
                ROW_SELECTED
            } else if row_hovered {
                PANEL
            } else {
                PANEL_ALT
            },
        );
        if focused {
            renderer.quad(
                Rect::new(row_rect.row.x, row_rect.row.y, 3.0, row_rect.row.height),
                ACCENT,
            );
        }
        renderer.text_clipped(
            field.label(),
            row_rect.row.x + 8.0,
            row_rect.row.y + (row_rect.row.height - 7.0 * SMALL_SCALE).max(0.0) * 0.5,
            (row_rect.dec.unwrap_or(row_rect.value).x - row_rect.row.x - 14.0).max(20.0),
            SMALL_SCALE,
            if focused { TEXT } else { CAPTION },
        );

        if let Some(toggle_rect) = row_rect.toggle {
            let is_on = field.is_on(settings).unwrap_or(false);
            let t_hovered = hover == Some(SettingsHit::RowToggle(row_rect.index));
            renderer.quad(
                toggle_rect,
                if is_on {
                    QUALITY_GOOD_BG
                } else if t_hovered {
                    PANEL
                } else {
                    FIELD_BACKGROUND
                },
            );
            renderer.outline(
                toggle_rect,
                1.0,
                if is_on {
                    QUALITY_GOOD_BORDER
                } else if t_hovered {
                    HOVER
                } else {
                    FIELD_BORDER
                },
            );
            centered_text(
                renderer,
                if is_on { "ON" } else { "OFF" },
                toggle_rect,
                SMALL_SCALE,
                if is_on { QUALITY_GOOD_TEXT } else { MUTED },
            );
        } else {
            let dec_label = if field.is_similar_setting() { "-" } else { "<" };
            let inc_label = if field.is_similar_setting() { "+" } else { ">" };
            if let Some(dec) = row_rect.dec {
                let dec_hovered = hover == Some(SettingsHit::RowDec(row_rect.index));
                renderer.quad(
                    dec,
                    if dec_hovered {
                        KEEP_BG_HOVER
                    } else {
                        FIELD_BACKGROUND
                    },
                );
                renderer.outline(dec, 1.0, if dec_hovered { ACCENT } else { FIELD_BORDER });
                centered_text(renderer, dec_label, dec, SMALL_SCALE, TEXT);
            }
            renderer.quad(row_rect.value, FIELD_BACKGROUND);
            renderer.outline(row_rect.value, 1.0, FIELD_BORDER);
            centered_text(
                renderer,
                &field.value_label(settings),
                row_rect.value,
                SMALL_SCALE,
                TEXT,
            );
            if let Some(inc) = row_rect.inc {
                let inc_hovered = hover == Some(SettingsHit::RowInc(row_rect.index));
                renderer.quad(
                    inc,
                    if inc_hovered {
                        KEEP_BG_HOVER
                    } else {
                        FIELD_BACKGROUND
                    },
                );
                renderer.outline(inc, 1.0, if inc_hovered { ACCENT } else { FIELD_BORDER });
                centered_text(renderer, inc_label, inc, SMALL_SCALE, TEXT);
            }
        }
    }

    renderer.quad(layout.info_card, PANEL_ALT);
    renderer.outline(layout.info_card, 1.0, FIELD_BORDER);
    let card_x = layout.info_card.x + 12.0;
    let card_w = (layout.info_card.width - 24.0).max(40.0);
    let cat_text = format!("CATALOG: {}", ascii_label(catalog_label));
    renderer.text_clipped(
        &cat_text,
        card_x,
        layout.info_card.y + 10.0,
        card_w,
        TINY_SCALE,
        CAPTION,
    );
    let cfg_text = format!("CONFIG: {}", ascii_label(settings_path_label));
    renderer.text_clipped(
        &cfg_text,
        card_x,
        layout.info_card.y + 26.0,
        card_w,
        TINY_SCALE,
        CAPTION,
    );
    let folders_text = format!("INDEXED FOLDERS: {root_count}");
    renderer.text_clipped(
        &folders_text,
        card_x,
        layout.info_card.y + 42.0,
        card_w,
        TINY_SCALE,
        TEXT,
    );
    renderer.text_clipped(
        "KEYS: ,/G SETTINGS   UP/DN FOCUS   -/+ STEP",
        card_x,
        layout.info_card.y + 62.0,
        card_w,
        TINY_SCALE,
        MUTED,
    );
    renderer.text_clipped(
        "SPACE TOGGLE   1-4 PRESETS   ESC CLOSE",
        card_x,
        layout.info_card.y + 76.0,
        card_w,
        TINY_SCALE,
        MUTED,
    );

    let add_hovered = hover == Some(SettingsHit::AddFolder);
    renderer.quad(
        layout.add_folder_btn,
        if add_hovered { KEEP_BG_HOVER } else { KEEP_BG },
    );
    renderer.outline(layout.add_folder_btn, 1.0, ACCENT);
    centered_text(renderer, "+ ADD FOLDER", layout.add_folder_btn, SMALL_SCALE, TEXT);

    let reset_hovered = hover == Some(SettingsHit::Reset);
    renderer.quad(
        layout.reset_btn,
        if reset_hovered {
            DANGER_BG_HOVER
        } else {
            FIELD_BACKGROUND
        },
    );
    renderer.outline(
        layout.reset_btn,
        1.0,
        if reset_hovered {
            DANGER_BORDER
        } else {
            FIELD_BORDER
        },
    );
    centered_text(renderer, "RESET DEFAULTS", layout.reset_btn, SMALL_SCALE, TEXT);

    let note_area = Rect::new(
        layout.reset_btn.right() + 10.0,
        layout.reset_btn.y,
        (layout.done_btn.x - layout.reset_btn.right() - 20.0).max(20.0),
        layout.reset_btn.height,
    );
    if note_area.width > 90.0 {
        centered_text(
            renderer,
            "AUTO-SAVED TO SETTINGS.JSON",
            note_area,
            TINY_SCALE,
            MUTED,
        );
    }

    let done_hovered = hover == Some(SettingsHit::Done);
    renderer.quad(
        layout.done_btn,
        if done_hovered { KEEP_BG_HOVER } else { KEEP_BG },
    );
    renderer.outline(layout.done_btn, 1.0, ACCENT);
    centered_text(renderer, "DONE", layout.done_btn, SMALL_SCALE, TEXT);
}

pub(super) fn draw_settings_section(renderer: &mut GridRenderer, title: &str, rect: Rect) {
    renderer.text_clipped(title, rect.x, rect.y + 2.0, rect.width, TINY_SCALE, ACCENT);
    renderer.quad(
        Rect::new(rect.x, rect.bottom() - 2.0, rect.width, 1.0),
        FIELD_BORDER,
    );
}
