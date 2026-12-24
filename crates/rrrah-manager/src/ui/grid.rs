#![allow(
    clippy::cast_precision_loss,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
use std::collections::{HashMap, HashSet};

use rrrah_catalog::AssetRecord;

use crate::{
    gpu::{GridRenderer, TextureId},
    layout::{Metrics, Rect, fit_rect},
    settings::ThumbFit,
    state::{LibraryState, ascii_label},
};

use super::{
    ACCENT, ACCENT_WARM, BACKGROUND, BODY_SCALE, CAPTION, FIELD_BORDER, HOVER, KEEP_BG, KEEP_BG_HOVER, MUTED,
    OVERLAY_PANEL, PANEL, PANEL_ALT, QUALITY_BAD_BG, QUALITY_BAD_BORDER, QUALITY_BAD_TEXT, QUALITY_GOOD_BG,
    QUALITY_GOOD_BORDER, QUALITY_GOOD_TEXT, ROW_SELECTED, SMALL_SCALE, TEXT, TILE_BACKGROUND, TILE_EMPTY,
    TINY_SCALE, TITLE_SCALE, centered_text, format_bytes, right_text, scrollbar,
};

pub(super) fn draw_tile(
    renderer: &mut GridRenderer,
    state: &LibraryState,
    asset: &AssetRecord,
    tile: Rect,
    thumb: Rect,
    caption: Rect,
    textures: &HashMap<String, TextureId>,
    selected: bool,
    hovered: bool,
    thumb_fit: ThumbFit,
) {
    renderer.quad(tile, TILE_BACKGROUND);
    if let Some(texture) = textures.get(&asset.uuid) {
        match thumb_fit {
            ThumbFit::Cover => renderer.image_cover(*texture, thumb),
            ThumbFit::Contain => {
                renderer.quad(thumb, TILE_EMPTY);
                renderer.image_contain(*texture, thumb);
            }
        }
    } else {
        renderer.quad(thumb, TILE_EMPTY);
        centered_text(renderer, "LOADING", thumb, SMALL_SCALE, MUTED);
    }
    if let Some(badge) = state.asset_badges.get(&asset.id)
        && thumb.y + 4.0 >= crate::layout::HEADER_HEIGHT
    {
        let max_w = (thumb.width - 8.0).max(20.0);
        let full = ascii_label(badge);
        let fits = |text: &str, scale: f32| text.chars().count() as f32 * 6.0 * scale + 10.0 <= max_w;
        let (chip_label, chip_scale, chip_h) = if fits(&full, SMALL_SCALE) {
            (full.as_str(), SMALL_SCALE, 16.0)
        } else if fits(&full, TINY_SCALE) {
            (full.as_str(), TINY_SCALE, 14.0)
        } else if badge.ends_with("BEST") {
            ("BEST", TINY_SCALE, 14.0)
        } else if badge.ends_with("LOW") {
            ("LOW", TINY_SCALE, 14.0)
        } else {
            (full.as_str(), TINY_SCALE, 14.0)
        };
        let bw = (chip_label.chars().count() as f32 * 6.0 * chip_scale + 10.0).min(max_w);
        let chip = Rect::new(thumb.x + 4.0, thumb.y + 4.0, bw, chip_h);
        let (fill, border, text_color) = if badge.ends_with("BEST") {
            (QUALITY_GOOD_BG, Some(QUALITY_GOOD_BORDER), QUALITY_GOOD_TEXT)
        } else if badge.ends_with("LOW") {
            (QUALITY_BAD_BG, Some(QUALITY_BAD_BORDER), QUALITY_BAD_TEXT)
        } else {
            (OVERLAY_PANEL, Some(ACCENT), TEXT)
        };
        let text_y = chip.y + (chip.height - 7.0 * chip_scale).max(0.0) * 0.5;
        renderer.with_overlay(|renderer| {
            renderer.quad(chip, fill);
            if let Some(border) = border {
                renderer.outline(chip, 1.0, border);
            }
            renderer.text_clipped(
                chip_label,
                chip.x + 5.0,
                text_y,
                (chip.width - 10.0).max(4.0),
                chip_scale,
                text_color,
            );
        });
    }
    draw_caption(renderer, asset, caption);
    if selected || hovered {
        renderer.with_overlay(|renderer| {
            if selected {
                renderer.outline(tile, 2.0, ACCENT);
            } else if hovered {
                renderer.outline(tile, 1.0, HOVER);
            }
        });
    }
}

pub(super) fn draw_grid(
    renderer: &mut GridRenderer,
    state: &LibraryState,
    metrics: &Metrics,
    textures: &HashMap<String, TextureId>,
    hover: Option<usize>,
    hover_lane: Option<usize>,
    show_browse_preview: bool,
    thumb_fit: ThumbFit,
) {
    if state.is_lane_view() {
        draw_lanes_grid(renderer, state, metrics, textures, hover, hover_lane, thumb_fit);
        return;
    }
    if state.assets.is_empty() {
        renderer.quad(metrics.grid, BACKGROUND);
        return;
    }
    let grid_metrics = metrics.browse_split_with_preview(show_browse_preview).grid;
    renderer.quad(grid_metrics.grid, BACKGROUND);
    let visible = grid_metrics.visible_indices(state.scroll, state.assets.len());
    for index in visible {
        let Some(asset) = state.assets.get(index) else {
            continue;
        };
        let tile = grid_metrics.tile_rect(index, state.scroll);
        if tile.bottom() < grid_metrics.grid.y || tile.y > grid_metrics.grid.bottom() {
            continue;
        }
        let thumb = grid_metrics.thumb_rect(index, state.scroll);
        let caption = grid_metrics.caption_rect(index, state.scroll);
        draw_tile(
            renderer,
            state,
            asset,
            tile,
            thumb,
            caption,
            textures,
            index == state.selected || state.is_selected_asset(asset.id),
            hover == Some(index),
            thumb_fit,
        );
    }
    let max_scroll = grid_metrics.max_scroll(state.assets.len());
    if max_scroll > 0.0 {
        scrollbar(
            renderer,
            grid_metrics.grid,
            state.scroll / max_scroll,
            grid_metrics.content_height(state.assets.len()),
        );
    }
}

pub(super) fn draw_lanes_grid(
    renderer: &mut GridRenderer,
    state: &LibraryState,
    metrics: &Metrics,
    textures: &HashMap<String, TextureId>,
    hover: Option<usize>,
    hover_lane: Option<usize>,
    thumb_fit: ThumbFit,
) {
    let lanes_rect = metrics.lanes_split().lanes_rect;
    renderer.quad(lanes_rect, BACKGROUND);
    let layout = metrics.lanes_layout(&state.lane_specs());
    for (lane_index, (lane, rects)) in state.lanes.iter().zip(&layout.lanes).enumerate() {
        let panel = rects.screen_panel(lanes_rect, state.scroll);
        let section = rects.screen_section(lanes_rect, state.scroll);
        let top_y = section.map_or(panel.y, |s| s.y);
        if panel.bottom() < lanes_rect.y || top_y > lanes_rect.bottom() {
            continue;
        }
        let lane_accent = if lane.accent_warm { ACCENT_WARM } else { ACCENT };
        if let (Some(sec), Some(sec_text)) = (section, lane.section.as_deref())
            && sec.bottom() >= lanes_rect.y
            && sec.y <= lanes_rect.bottom()
        {
            renderer.text_clipped(
                &ascii_label(sec_text),
                sec.x,
                sec.y + 3.0,
                sec.width,
                SMALL_SCALE,
                lane_accent,
            );
            renderer.quad(Rect::new(sec.x, sec.bottom() - 3.0, sec.width, 1.0), FIELD_BORDER);
        }
        if panel.bottom() < lanes_rect.y || panel.y > lanes_rect.bottom() {
            continue;
        }
        let lane_selected = state.selected >= lane.start && state.selected < lane.start + lane.len;
        let lane_hovered = hover_lane == Some(lane_index);
        renderer.quad(panel, PANEL_ALT);
        renderer.outline(
            panel,
            if lane_selected {
                2.0
            } else if lane_hovered {
                1.5
            } else {
                1.0
            },
            if lane_selected {
                lane_accent
            } else if lane_hovered {
                HOVER
            } else {
                FIELD_BORDER
            },
        );
        renderer.quad(
            Rect::new(
                panel.x,
                panel.y,
                if lane_selected { 4.0 } else { 3.0 },
                panel.height,
            ),
            if lane_selected {
                lane_accent
            } else if lane_hovered {
                HOVER
            } else {
                FIELD_BORDER
            },
        );

        let header = rects.screen_header(lanes_rect, state.scroll);
        renderer.quad(header, if lane_selected { ROW_SELECTED } else { PANEL });
        let compare = rects.screen_compare_button(lanes_rect, state.scroll);
        renderer.quad(compare, if lane_selected { KEEP_BG_HOVER } else { KEEP_BG });
        renderer.outline(compare, 1.0, ACCENT);
        centered_text(renderer, "COMPARE", compare, SMALL_SCALE, TEXT);

        let subtitle_w = (ascii_label(&lane.subtitle).chars().count() as f32 * 6.0 * SMALL_SCALE).min(180.0);
        let title_max_w = (compare.x - header.x - 24.0 - subtitle_w).max(60.0);
        renderer.text_clipped(
            &ascii_label(&lane.title),
            header.x + 8.0,
            header.y + 7.0,
            title_max_w,
            SMALL_SCALE,
            TEXT,
        );
        right_text(
            renderer,
            &lane.subtitle,
            compare.x - 8.0,
            header.y + 7.0,
            SMALL_SCALE,
            MUTED,
        );

        for local_index in 0..lane.len {
            let asset_index = lane.start + local_index;
            let Some(asset) = state.assets.get(asset_index) else {
                continue;
            };
            let tile = rects.tile_rect(local_index, lanes_rect, state.scroll);
            if tile.bottom() < lanes_rect.y || tile.y > lanes_rect.bottom() {
                continue;
            }
            let thumb = rects.thumb_rect(local_index, lanes_rect, state.scroll);
            let caption = rects.caption_rect(local_index, lanes_rect, state.scroll);
            draw_tile(
                renderer,
                state,
                asset,
                tile,
                thumb,
                caption,
                textures,
                asset_index == state.selected || state.is_selected_asset(asset.id),
                hover == Some(asset_index),
                thumb_fit,
            );
        }
    }
    let max_scroll = layout.max_scroll(lanes_rect);
    if max_scroll > 0.0 {
        scrollbar(
            renderer,
            lanes_rect,
            state.scroll / max_scroll,
            layout.content_height,
        );
    }
}

pub(super) fn draw_caption(renderer: &mut GridRenderer, asset: &AssetRecord, rect: Rect) {
    let date = asset
        .local_date
        .clone()
        .or_else(|| asset.year.map(|year| year.to_string()))
        .unwrap_or_else(|| "UNDATED".to_owned());
    let has_rating = asset.rating.is_some_and(|r| r > 0);
    let badge_reserve = match (has_rating, asset.favorite) {
        (true, true) => 42.0,
        (true, false) => 30.0,
        (false, true) => 14.0,
        (false, false) => 0.0,
    };
    renderer.text_clipped(
        &ascii_label(&date),
        rect.x + 5.0,
        rect.y + 3.0,
        (rect.width - 10.0 - badge_reserve).max(16.0),
        SMALL_SCALE,
        TEXT,
    );
    let mut place: Vec<String> = Vec::new();
    if let Some(city) = &asset.city {
        place.push(ascii_label(city));
    }
    if let Some(country) = &asset.country
        && asset.city.as_deref() != Some(country.as_str())
    {
        place.push(ascii_label(country));
    }
    let secondary = if place.is_empty() {
        asset
            .place_name
            .as_ref()
            .map(|name| ascii_label(name))
            .or_else(|| asset.original_filename.clone())
            .unwrap_or_default()
    } else {
        place.join(", ")
    };
    renderer.text_clipped(
        &secondary,
        rect.x + 5.0,
        rect.y + 14.0,
        (rect.width - 10.0).max(16.0),
        TINY_SCALE,
        CAPTION,
    );
    if let Some(rating) = asset.rating.filter(|&r| r > 0) {
        let stars = "+".repeat(usize::from(rating.min(5)));
        let right = if asset.favorite {
            rect.right() - 15.0
        } else {
            rect.right() - 5.0
        };
        right_text(renderer, &stars, right, rect.y + 3.0, TINY_SCALE, ACCENT_WARM);
    }
    if asset.favorite {
        right_text(
            renderer,
            "*",
            rect.right() - 5.0,
            rect.y + 3.0,
            SMALL_SCALE,
            ACCENT,
        );
    }
}

pub(super) fn draw_preview_in(
    renderer: &mut GridRenderer,
    content: Rect,
    state: &LibraryState,
    textures: &HashMap<String, TextureId>,
    fallback_textures: Option<&HashMap<String, TextureId>>,
    failed_previews: &HashSet<String>,
    is_lightbox: bool,
) {
    renderer.quad(content, BACKGROUND);
    let Some(asset) = state.selected_asset() else {
        return;
    };
    let pad = 6.0;
    let bottom_pad = if is_lightbox { 6.0 } else { 8.0 };
    let footer_h = 68.0_f32.min((content.height * 0.28).max(52.0));
    let stage = Rect::new(
        content.x + pad,
        content.y + pad,
        (content.width - pad * 2.0).max(1.0),
        (content.height - pad - bottom_pad - footer_h - 6.0).max(24.0),
    );
    renderer.quad(stage, TILE_EMPTY);
    let texture = textures
        .get(&asset.uuid)
        .or_else(|| fallback_textures.and_then(|fb| fb.get(&asset.uuid)));
    match texture {
        Some(texture) => {
            let (width, height) = renderer.texture_size(*texture).unwrap_or((1, 1));
            let image = fit_rect(stage, width as f32 / height.max(1) as f32);
            renderer.image(*texture, image);
        }
        None if failed_previews.contains(&asset.uuid) => {
            let scale = if is_lightbox { TITLE_SCALE } else { BODY_SCALE };
            centered_text(renderer, "PREVIEW UNAVAILABLE", stage, scale, MUTED);
        }
        None => {
            let scale = if is_lightbox { TITLE_SCALE } else { BODY_SCALE };
            centered_text(renderer, "LOADING PREVIEW...", stage, scale, MUTED);
        }
    }
    renderer.outline(stage, 1.0, FIELD_BORDER);

    let bar = Rect::new(stage.x, stage.bottom() + 6.0, stage.width, footer_h);
    renderer.quad(bar, TILE_BACKGROUND);
    renderer.outline(bar, 1.0, FIELD_BORDER);

    let name = asset.original_filename.as_deref().unwrap_or(&asset.rel_path);
    let stars: String = (1..=5)
        .map(|v| {
            if asset.rating.is_some_and(|r| r >= v) {
                '+'
            } else {
                '-'
            }
        })
        .collect();
    let mut right_edge = bar.right() - 8.0;
    if asset.favorite {
        right_text(renderer, "FAV *", right_edge, bar.y + 5.0, SMALL_SCALE, ACCENT);
        right_edge -= "FAV *".len() as f32 * 6.0 * SMALL_SCALE + 8.0;
    }
    let rating_label = format!("[{stars}]");
    right_text(
        renderer,
        &rating_label,
        right_edge,
        bar.y + 5.0,
        SMALL_SCALE,
        ACCENT_WARM,
    );
    right_edge -= rating_label.len() as f32 * 6.0 * SMALL_SCALE + 8.0;

    let title = format!(
        "{}/{}  {}",
        state.selected + 1,
        state.assets.len(),
        ascii_label(name),
    );
    renderer.text_clipped(
        &title,
        bar.x + 8.0,
        bar.y + 5.0,
        (right_edge - bar.x - 8.0).max(20.0),
        BODY_SCALE,
        TEXT,
    );

    let mut details = Vec::new();
    if let (Some(w), Some(h)) = (asset.width, asset.height) {
        details.push(format!("{w}X{h}"));
    }
    if let Some(bytes) = asset.bytes {
        details.push(format_bytes(bytes));
    }
    if let Some(ext) = std::path::Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
    {
        details.push(ascii_label(&ext.to_ascii_uppercase()));
    }
    if let Some(date) = asset
        .local_date
        .clone()
        .or_else(|| asset.year.map(|year| year.to_string()))
    {
        details.push(ascii_label(&date));
    }
    let mut place = Vec::new();
    if let Some(city) = &asset.city {
        place.push(ascii_label(city));
    }
    if let Some(country) = &asset.country
        && asset.city.as_deref() != Some(country.as_str())
    {
        place.push(ascii_label(country));
    }
    if !place.is_empty() {
        details.push(place.join(", "));
    }
    let detail_line = if details.is_empty() {
        "NO METADATA".to_owned()
    } else {
        details.join("  |  ")
    };
    renderer.text_clipped(
        &detail_line,
        bar.x + 8.0,
        bar.y + 21.0,
        (bar.width - 16.0).max(20.0),
        SMALL_SCALE,
        CAPTION,
    );

    let path_label = ascii_label(&asset.rel_path);
    let path_scale = if path_label.chars().count() as f32 * 6.0 * SMALL_SCALE <= bar.width - 16.0 {
        SMALL_SCALE
    } else {
        TINY_SCALE
    };
    renderer.text_clipped(
        &path_label,
        bar.x + 8.0,
        bar.y + 36.0,
        (bar.width - 16.0).max(20.0),
        path_scale,
        MUTED,
    );

    let hint = if is_lightbox {
        "LEFT/RIGHT NAV   1-5 RATE   0 CLEAR   F FAV   E TAGS   ENTER/ESC GRID"
    } else {
        "ENTER FULLSCREEN   1-5 RATE   0 CLEAR   F FAV   E TAGS"
    };
    renderer.text_clipped(
        hint,
        bar.x + 8.0,
        bar.y + 51.0,
        (bar.width - 16.0).max(20.0),
        TINY_SCALE,
        MUTED,
    );
}
