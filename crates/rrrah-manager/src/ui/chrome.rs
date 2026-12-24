#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
use crate::{
    duplicates::{DuplicateReview, ReviewKind},
    gpu::GridRenderer,
    layout::{
        Metrics, Rect, SIDEBAR_TEXT_PADDING, SIDEBAR_TOP_PADDING, header_settings_button, sidebar_max_scroll,
        sidebar_row_rect,
    },
    state::{LibraryState, SidebarRow, ascii_label},
};

use super::review::evidence_label;
use super::{
    ACCENT, ACCENT_WARM, BODY_SCALE, CAPTION, FIELD_BORDER, KEEP_BG, KEEP_BG_HOVER, MUTED, PANEL, PANEL_ALT,
    ROW_SELECTED, SMALL_SCALE, TEXT, TITLE_SCALE, centered_text, right_text, scrollbar,
};

pub(super) fn draw_header(
    renderer: &mut GridRenderer,
    state: &LibraryState,
    metrics: &Metrics,
    duplicates: Option<&DuplicateReview>,
    header_settings_hover: bool,
    settings_open: bool,
) {
    renderer.quad(metrics.header, PANEL);
    renderer.quad(
        Rect::new(
            metrics.header.x,
            metrics.header.bottom() - 2.0,
            metrics.header.width,
            2.0,
        ),
        ACCENT,
    );
    renderer.text(
        "RRAH LIBRARY",
        metrics.header.x + 16.0,
        metrics.header.y + 7.0,
        TITLE_SCALE,
        TEXT,
    );
    let settings_btn = header_settings_button(metrics.header);
    renderer.quad(
        settings_btn,
        if settings_open || header_settings_hover {
            KEEP_BG_HOVER
        } else {
            KEEP_BG
        },
    );
    renderer.outline(
        settings_btn,
        1.0,
        if settings_open || header_settings_hover {
            ACCENT
        } else {
            FIELD_BORDER
        },
    );
    centered_text(renderer, "SETTINGS", settings_btn, SMALL_SCALE, TEXT);
    if let Some(review) = duplicates {
        draw_duplicate_header(renderer, review, metrics, state.busy_status.as_deref());
        return;
    }
    let filter_label = state.filter_label();
    renderer.text_clipped(
        &filter_label,
        metrics.header.x + 16.0,
        metrics.header.y + 26.0,
        metrics.header.width * 0.4,
        SMALL_SCALE,
        ACCENT,
    );
    let browse_hint = match state.filter {
        crate::state::Filter::Duplicates => {
            "UP/DN LANES   1/2 DEL   K LARGER   SPACE KEEP   V FULL   , SET   ESC ALL"
        }
        crate::state::Filter::Similar => {
            "T SENS   C CROPS   P COLOR   B BURST   X NAME   M ROT   , SET   V FULL"
        }
        _ => "A ADD   1-5 RATE   F FAV   E TAGS   D DUPS   S SIMILAR   , SET",
    };
    let hint_x = metrics.header.x + 16.0 + filter_label.chars().count() as f32 * 6.0 * SMALL_SCALE + 18.0;
    let hint_w = (metrics.header.right() - hint_x - 280.0).max(0.0);
    if hint_w > 40.0 {
        renderer.text_clipped(
            browse_hint,
            hint_x,
            metrics.header.y + 26.0,
            hint_w,
            SMALL_SCALE,
            MUTED,
        );
    }
    let shown = state.assets.len();
    let sel_suffix = if state.selected_ids.len() > 1 {
        format!("  ({} SEL)", state.selected_ids.len())
    } else {
        String::new()
    };
    let summary = format!(
        "SHOWN {shown} / {}   TOTAL {}{sel_suffix}",
        state.matching, state.library_total
    );
    right_text(
        renderer,
        &summary,
        metrics.header.right() - 16.0,
        metrics.header.y + 8.0,
        BODY_SCALE,
        MUTED,
    );
    let (hint, hint_color) = if let Some(busy) = &state.busy_status {
        (ascii_label(busy), ACCENT_WARM)
    } else {
        let text = match state.selected_asset() {
            Some(asset) => {
                let place = asset
                    .city
                    .as_ref()
                    .or(asset.country.as_ref())
                    .map(|value| ascii_label(value))
                    .unwrap_or_default();
                let name = asset.original_filename.clone().unwrap_or_default();
                if place.is_empty() {
                    ascii_label(&name)
                } else {
                    format!("{}  {}", ascii_label(&name), place)
                }
            }
            None => "WHEEL SCROLL   CLICK SELECT   ESC ALL   D DUPLICATES".to_owned(),
        };
        (text, MUTED)
    };
    right_text(
        renderer,
        &hint,
        metrics.header.right() - 16.0,
        metrics.header.y + 26.0,
        SMALL_SCALE,
        hint_color,
    );
}

pub(super) fn draw_duplicate_header(
    renderer: &mut GridRenderer,
    review: &DuplicateReview,
    metrics: &Metrics,
    busy_status: Option<&str>,
) {
    let kind = review.kind();
    let (subtitle, hint_left, mode_line) = match kind {
        ReviewKind::Exact => (
            "DUPLICATES REVIEW",
            "ESC - BACK TO LIBRARY".to_owned(),
            "EXACT DUPLICATES - IDENTICAL BYTES".to_owned(),
        ),
        ReviewKind::Similar(opts) => (
            "SIMILAR REVIEW",
            format!(
                "T SENS(R={})  C CROPS {}  P COLOR {}  B BURST {}  X NAME {}  M ROT {}  ESC BACK",
                opts.radius,
                if opts.include_local { "ON" } else { "OFF" },
                if opts.include_color_scene { "ON" } else { "OFF" },
                if opts.include_bursts { "ON" } else { "OFF" },
                if opts.include_filename_pairs { "ON" } else { "OFF" },
                if opts.allow_transforms { "ON" } else { "OFF" }
            ),
            format!(
                "12-LANE DEDUP (R={}, {})",
                opts.radius,
                if opts.include_local {
                    "CROPS ON"
                } else {
                    "FAST MODES"
                }
            ),
        ),
    };
    renderer.text_clipped(
        subtitle,
        metrics.header.x + 16.0,
        metrics.header.y + 26.0,
        metrics.header.width * 0.35,
        SMALL_SCALE,
        ACCENT,
    );
    let hint_x = metrics.header.x + 16.0 + subtitle.chars().count() as f32 * 6.0 * SMALL_SCALE + 18.0;
    let hint_w = (metrics.header.right() - hint_x - 280.0).max(0.0);
    if hint_w > 40.0 {
        renderer.text_clipped(
            &hint_left,
            hint_x,
            metrics.header.y + 26.0,
            hint_w,
            SMALL_SCALE,
            MUTED,
        );
    }
    if let Some(pair) = review.current_pair() {
        let mut summary = format!(
            "GROUP {} / {}   {} COPIES   PAIR {} / {}",
            pair.group_index + 1,
            pair.group_total,
            pair.copies,
            pair.pair_index + 1,
            pair.pair_total
        );
        if let Some(ev) = pair.evidence {
            let tag = evidence_label(ev);
            summary = format!("{tag}   {summary}");
        } else if let Some(pct) = pair.similarity_pct {
            summary = format!("SIM {pct}%   {summary}");
        }
        right_text(
            renderer,
            &summary,
            metrics.header.right() - 16.0,
            metrics.header.y + 8.0,
            BODY_SCALE,
            TEXT,
        );
        let (bottom_line, bottom_color) = match busy_status {
            Some(busy) => (ascii_label(busy), ACCENT_WARM),
            None => (mode_line, MUTED),
        };
        right_text(
            renderer,
            &bottom_line,
            metrics.header.right() - 16.0,
            metrics.header.y + 26.0,
            SMALL_SCALE,
            bottom_color,
        );
    } else if let Some(busy) = busy_status {
        right_text(
            renderer,
            &ascii_label(busy),
            metrics.header.right() - 16.0,
            metrics.header.y + 12.0,
            BODY_SCALE,
            ACCENT_WARM,
        );
        right_text(
            renderer,
            "WORKING IN BACKGROUND",
            metrics.header.right() - 16.0,
            metrics.header.y + 30.0,
            SMALL_SCALE,
            MUTED,
        );
    } else if review.initial_groups() == 0 {
        right_text(
            renderer,
            if kind == ReviewKind::Exact {
                "NO DUPLICATE GROUPS"
            } else {
                "NO SIMILAR GROUPS"
            },
            metrics.header.right() - 16.0,
            metrics.header.y + 12.0,
            BODY_SCALE,
            MUTED,
        );
        right_text(
            renderer,
            "LIBRARY IS CLEAN",
            metrics.header.right() - 16.0,
            metrics.header.y + 26.0,
            SMALL_SCALE,
            MUTED,
        );
    } else {
        right_text(
            renderer,
            "REVIEW COMPLETE",
            metrics.header.right() - 16.0,
            metrics.header.y + 8.0,
            BODY_SCALE,
            TEXT,
        );
        right_text(
            renderer,
            if kind == ReviewKind::Exact {
                "D - REVIEW AGAIN   ESC - BACK"
            } else {
                "S - REVIEW AGAIN   ESC - BACK"
            },
            metrics.header.right() - 16.0,
            metrics.header.y + 26.0,
            SMALL_SCALE,
            MUTED,
        );
    }
}

pub(super) fn draw_sidebar(
    renderer: &mut GridRenderer,
    state: &LibraryState,
    metrics: &Metrics,
    active_review: Option<ReviewKind>,
    settings_open: bool,
) {
    renderer.quad(metrics.sidebar, PANEL_ALT);
    let row_height = crate::layout::SIDEBAR_ROW_HEIGHT;
    let first = (state.sidebar_scroll / row_height).floor().max(0.0) as usize;
    let capacity = (metrics.sidebar.height / row_height).ceil() as usize + 1;
    for index in first..(first + capacity).min(state.rows.len()) {
        let rect = sidebar_row_rect(metrics.sidebar, index, state.sidebar_scroll);
        if rect.bottom() < metrics.sidebar.y || rect.y > metrics.sidebar.bottom() {
            continue;
        }
        let row = &state.rows[index];
        if row.is_header() {
            renderer.text(
                &ascii_label(&row.label),
                rect.x + SIDEBAR_TEXT_PADDING,
                rect.y + 5.0,
                SMALL_SCALE,
                MUTED,
            );
            continue;
        }
        let selected = self_row_selected(state, row, active_review, settings_open);
        if selected {
            renderer.quad(rect, ROW_SELECTED);
            renderer.quad(Rect::new(rect.x, rect.y, 3.0, rect.height), ACCENT);
        }
        let action_row = row.is_add_folder() || row.is_settings();
        renderer.text_clipped(
            &ascii_label(&row.label),
            rect.x + SIDEBAR_TEXT_PADDING,
            rect.y + 5.0,
            rect.width - SIDEBAR_TEXT_PADDING * 2.0 - if action_row { 8.0 } else { 46.0 },
            BODY_SCALE,
            if selected {
                TEXT
            } else if action_row {
                ACCENT
            } else {
                CAPTION
            },
        );
        if !action_row {
            right_text(
                renderer,
                &row.count.to_string(),
                rect.right() - SIDEBAR_TEXT_PADDING,
                rect.y + 5.0,
                SMALL_SCALE,
                MUTED,
            );
        }
    }
    let max_scroll = sidebar_max_scroll(
        metrics.sidebar,
        state.rows.len(),
        crate::layout::SIDEBAR_ROW_HEIGHT,
    );
    if max_scroll > 0.0 {
        scrollbar(
            renderer,
            metrics.sidebar,
            state.sidebar_scroll / max_scroll,
            SIDEBAR_TOP_PADDING + state.rows.len() as f32 * row_height,
        );
    }
}

pub(super) fn self_row_selected(
    state: &LibraryState,
    row: &SidebarRow,
    active_review: Option<ReviewKind>,
    settings_open: bool,
) -> bool {
    if row.is_settings() {
        return settings_open;
    }
    if row.is_duplicates() {
        return active_review == Some(ReviewKind::Exact)
            || (active_review.is_none() && state.filter == crate::state::Filter::Duplicates);
    }
    if row.is_similar() {
        return matches!(active_review, Some(ReviewKind::Similar { .. }))
            || (active_review.is_none() && state.filter == crate::state::Filter::Similar);
    }
    active_review.is_none()
        && row
            .filter
            .as_ref()
            .is_some_and(|filter| filter.matches(&state.filter))
}
