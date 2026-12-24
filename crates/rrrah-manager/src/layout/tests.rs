#![allow(clippy::cast_precision_loss, clippy::float_cmp)]
use super::*;

fn metrics() -> Metrics {
    Metrics::compute([1600.0, 1000.0])
}

#[test]
fn splits_header_sidebar_and_grid() {
    let metrics = metrics();
    assert_eq!(metrics.header.height, HEADER_HEIGHT);
    assert_eq!(metrics.sidebar.x, 0.0);
    assert_eq!(metrics.sidebar.y, HEADER_HEIGHT);
    assert_eq!(metrics.grid.x, SIDEBAR_WIDTH);
    assert_eq!(metrics.grid.right(), 1600.0);
    assert_eq!(metrics.grid.bottom(), 1000.0);
}

#[test]
fn columns_fit_the_grid_without_overflow() {
    for width in [800.0, 1200.0, 1600.0, 2560.0, 3840.0] {
        let metrics = Metrics::compute([width, 900.0]);
        let used = GRID_PADDING * 2.0
            + metrics.columns as f32 * metrics.tile_width
            + (metrics.columns as f32 - 1.0) * TILE_GAP;
        assert!(
            used <= metrics.grid.width + 0.5,
            "width {width}: used {used} > grid {}",
            metrics.grid.width
        );
        assert!(metrics.tile_width >= TILE_MIN_WIDTH - 0.5 || metrics.columns == 1);
    }
}

#[test]
fn tile_rects_tile_the_grid() {
    let metrics = metrics();
    let first = metrics.tile_rect(0, 0.0);
    let second = metrics.tile_rect(1, 0.0);
    assert_eq!(first.x, metrics.grid.x + GRID_PADDING);
    assert_eq!(first.y, metrics.grid.y + GRID_PADDING);
    assert!((second.x - (first.x + metrics.tile_width + TILE_GAP)).abs() < 0.01);
    let next_row = metrics.tile_rect(metrics.columns, 0.0);
    assert!((next_row.y - (first.y + metrics.tile_height + TILE_GAP)).abs() < 0.01);
    assert_eq!(next_row.x, first.x);
}

#[test]
fn hit_test_matches_layout() {
    let metrics = metrics();
    for index in [0, 1, metrics.columns, metrics.columns * 3 + 2] {
        let rect = metrics.tile_rect(index, 0.0);
        let centre = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
        assert_eq!(metrics.tile_at(centre, 0.0, 10_000), Some(index));
    }
    let gap_x = metrics.grid.x + GRID_PADDING + metrics.tile_width + TILE_GAP * 0.5;
    assert_eq!(
        metrics.tile_at([gap_x, metrics.grid.y + GRID_PADDING + 10.0], 0.0, 100),
        None
    );
    assert_eq!(
        metrics.tile_at([10.0, 100.0], 0.0, 100),
        None,
        "sidebar is not the grid"
    );
    assert_eq!(
        metrics.tile_at(
            [
                metrics.grid.x + GRID_PADDING + 5.0,
                metrics.grid.y + GRID_PADDING + 5.0
            ],
            0.0,
            0
        ),
        None,
        "empty library hits nothing"
    );
}

#[test]
fn scroll_is_clamped_to_content() {
    let metrics = metrics();
    assert_eq!(metrics.max_scroll(0), 0.0);
    assert_eq!(metrics.clamp_scroll(50.0, 4), 0.0);
    let many = 1000;
    let max = metrics.max_scroll(many);
    assert!(max > 0.0);
    assert_eq!(metrics.clamp_scroll(max + 100.0, many), max);
    assert_eq!(metrics.clamp_scroll(-5.0, many), 0.0);
}

#[test]
fn scrolling_moves_hit_test_with_the_tiles() {
    let metrics = metrics();
    let scrolled = metrics.tile_rect(metrics.columns, 100.0);
    let centre = [scrolled.x + 10.0, scrolled.y + 10.0];
    assert_eq!(metrics.tile_at(centre, 100.0, 100), Some(metrics.columns));
    // The same screen point belongs to the row above with no scroll.
    assert_eq!(metrics.tile_at(centre, 0.0, 100), Some(0));
}

#[test]
fn visible_indices_cover_only_the_viewport() {
    let metrics = metrics();
    let visible = metrics.visible_indices(0.0, 10_000);
    assert!(visible.len() >= metrics.columns);
    assert!(!visible.contains(&10_000));
    for index in &visible {
        let rect = metrics.tile_rect(*index, 0.0);
        assert!(rect.bottom() >= metrics.grid.y);
        assert!(rect.y <= metrics.grid.bottom());
    }
}

#[test]
fn sidebar_rows_are_addressable() {
    let metrics = metrics();
    let rect = sidebar_row_rect(metrics.sidebar, 3, 0.0);
    let point = [rect.x + 20.0, rect.y + rect.height * 0.5];
    assert_eq!(sidebar_row_at(metrics.sidebar, point, 0.0, 10), Some(3));
    assert_eq!(sidebar_row_at(metrics.sidebar, point, 0.0, 2), None);
    assert_eq!(sidebar_row_at(metrics.grid, point, 0.0, 10), None);
    let scrolled = sidebar_row_rect(metrics.sidebar, 3, 22.0);
    assert!((rect.y - scrolled.y - 22.0).abs() < 0.01);
}

#[test]
fn fit_rect_letterboxes_by_aspect() {
    let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);
    let landscape = fit_rect(bounds, 2.0);
    assert_eq!(landscape.width, 400.0);
    assert_eq!(landscape.height, 200.0);
    assert_eq!(landscape.y, 50.0);
    let portrait = fit_rect(bounds, 0.5);
    assert_eq!(portrait.height, 300.0);
    assert_eq!(portrait.width, 150.0);
    assert_eq!(portrait.x, 125.0);
    let square = fit_rect(bounds, 1.0);
    assert_eq!((square.width, square.height), (300.0, 300.0));
    assert_eq!(fit_rect(bounds, f32::NAN).width, 0.0);
}

#[test]
fn overlay_is_centred_and_fits_small_viewports() {
    let large = overlay_rect([1600.0, 1000.0]);
    assert_eq!(large.width, OVERLAY_WIDTH);
    assert_eq!(large.height, OVERLAY_HEIGHT);
    assert!((large.x - (1600.0 - OVERLAY_WIDTH) * 0.5).abs() < 0.01);
    let small = overlay_rect([400.0, 300.0]);
    assert!(small.width <= 400.0 && small.height <= 300.0);
    assert!(small.x >= 0.0 && small.y >= 0.0);
}

#[test]
fn editor_fields_are_stacked_and_addressable() {
    let overlay = overlay_rect([1600.0, 1000.0]);
    let first = editor_field_rect(overlay, 0);
    let second = editor_field_rect(overlay, 1);
    assert!((second.y - first.y - EDIT_FIELD_STRIDE).abs() < 0.01);
    assert_eq!(first.x, overlay.x + 24.0);
    let centre = [first.x + 10.0, first.y + 10.0];
    assert_eq!(editor_field_at(overlay, centre, 4), Some(0));
    assert_eq!(
        editor_field_at(overlay, [overlay.x + 2.0, overlay.y + 2.0], 4),
        None
    );
    assert_eq!(
        editor_field_at(overlay, [first.x + 5.0, first.y + EDIT_FIELD_STRIDE * 6.0], 4),
        None
    );
}

#[test]
fn duplicate_layout_splits_the_content_into_two_panels_and_actions() {
    for viewport in [[1600.0, 1000.0], [900.0, 600.0], [2560.0, 1440.0]] {
        let metrics = Metrics::compute(viewport);
        let layout = metrics.duplicate_layout();
        assert_eq!(layout.content, metrics.grid);
        for rect in [layout.left_panel, layout.right_panel, layout.footer] {
            assert!(
                rect.x >= layout.content.x - 0.01
                    && rect.right() <= layout.content.right() + 0.01
                    && rect.y >= layout.content.y - 0.01
                    && rect.bottom() <= layout.content.bottom() + 0.01,
                "{viewport:?}: {rect:?} escapes {:?}",
                layout.content
            );
        }
        assert!(layout.left_panel.right() <= layout.right_panel.x + 0.01);
        assert!(
            layout.left_image.x >= layout.left_panel.x
                && layout.left_image.right() <= layout.left_panel.right() + 0.01
                && layout.left_image.y >= layout.left_panel.y
                && layout.left_image.bottom() <= layout.left_meta.y
        );
        assert!(
            layout.left_meta.bottom() <= layout.left_panel.bottom() + 0.01,
            "{viewport:?}: metadata escapes its panel"
        );
        assert!(layout.right_meta.right() <= layout.right_panel.right() + 0.01);
        assert!(layout.right_image.width > 0.0 && layout.right_image.height > 0.0);
        assert!(layout.delete_left.right() <= layout.keep_both.x + 0.01);
        assert!(layout.keep_both.right() <= layout.delete_right.x + 0.01);
        assert!(layout.delete_right.right() <= layout.footer.right() + 0.01);
        assert!(layout.note.y >= layout.delete_left.bottom());
    }
}

#[test]
fn duplicate_action_buttons_are_hit_testable() {
    let metrics = Metrics::compute([1600.0, 1000.0]);
    let layout = metrics.duplicate_layout();
    for action in [
        DuplicateAction::DeleteLeft,
        DuplicateAction::KeepBoth,
        DuplicateAction::DeleteRight,
    ] {
        let rect = layout.button_rect(action);
        let centre = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
        assert_eq!(layout.action_at(centre), Some(action));
        assert_eq!(layout.action_at([rect.x + 2.0, rect.y + 2.0]), Some(action));
    }
    let left = layout.button_rect(DuplicateAction::DeleteLeft);
    let keep = layout.button_rect(DuplicateAction::KeepBoth);
    assert_eq!(
        layout.action_at([left.right() + (keep.x - left.right()) * 0.5, left.y + 10.0]),
        None,
        "gap between buttons hits nothing"
    );
    let image_centre = [
        layout.left_image.x + layout.left_image.width * 0.5,
        layout.left_image.y + layout.left_image.height * 0.5,
    ];
    assert_eq!(layout.action_at(image_centre), None);
    assert_eq!(
        layout.action_at([layout.note.x + 10.0, layout.note.y + 4.0]),
        None
    );
}

#[test]
fn lanes_layout_stacks_non_overlapping_panels_and_hit_tests() {
    let metrics = metrics();
    let specs = [
        LaneSpec {
            has_section: true,
            len: 2,
        },
        LaneSpec {
            has_section: false,
            len: 3,
        },
        LaneSpec {
            has_section: true,
            len: 8,
        },
    ];
    let layout = metrics.lanes_layout(&specs);
    let lanes_rect = metrics.lanes_split().lanes_rect;
    assert_eq!(layout.lanes.len(), 3);
    assert!(layout.lanes[0].section.is_some());
    assert!(layout.lanes[1].section.is_none());
    assert!(layout.lanes[2].section.is_some());
    assert!(layout.lanes[0].columns >= 2);
    assert_eq!(
        (
            layout.lanes[0].start,
            layout.lanes[1].start,
            layout.lanes[2].start
        ),
        (0, 2, 5)
    );
    for pair in layout.lanes.windows(2) {
        let bottom0 = pair[0].panel.bottom();
        let top1 = pair[1].section.map_or(pair[1].panel.y, |s| s.y);
        assert!(bottom0 < top1, "lanes must not overlap");
    }

    let tile3 = layout.tile_rect(3, lanes_rect, 0.0).unwrap();
    let center3 = [tile3.x + tile3.width * 0.5, tile3.y + tile3.height * 0.5];
    assert_eq!(layout.tile_at(center3, lanes_rect, 0.0), Some(3));

    let compare1 = layout.lanes[1].screen_compare_button(lanes_rect, 0.0);
    assert_eq!(
        layout.compare_button_at(
            [
                compare1.x + compare1.width * 0.5,
                compare1.y + compare1.height * 0.5
            ],
            lanes_rect,
            0.0
        ),
        Some(1)
    );
    assert_eq!(
        layout.lane_header_at(
            [
                layout.lanes[1].header.x + 16.0,
                lanes_rect.y + layout.lanes[1].header.y + 10.0
            ],
            lanes_rect,
            0.0
        ),
        Some(1)
    );
    let lane0_panel = layout.lanes[0].screen_panel(lanes_rect, 0.0);
    let empty_body_pt = [lane0_panel.right() - 12.0, lane0_panel.bottom() - 12.0];
    assert_eq!(layout.tile_at(empty_body_pt, lanes_rect, 0.0), None);
    assert_eq!(layout.lane_header_at(empty_body_pt, lanes_rect, 0.0), None);
    assert_eq!(layout.lane_at(empty_body_pt, lanes_rect, 0.0), Some(0));
    let lane0_sec = layout.lanes[0]
        .screen_section(lanes_rect, 0.0)
        .expect("lane 0 section");
    assert_eq!(
        layout.lane_at(
            [lane0_sec.x + 12.0, lane0_sec.y + lane0_sec.height * 0.5],
            lanes_rect,
            0.0
        ),
        Some(0)
    );
    assert_eq!(
        layout.lane_at([lanes_rect.x + 4.0, lane0_panel.y + 10.0], lanes_rect, 0.0),
        Some(0)
    );
    assert_eq!(
        layout.lane_at([lanes_rect.x - 10.0, lane0_panel.y], lanes_rect, 0.0),
        None
    );

    let max_scroll = layout.max_scroll(lanes_rect);
    assert_eq!(layout.clamp_scroll(-10.0, lanes_rect), 0.0);
    assert_eq!(layout.clamp_scroll(max_scroll + 50.0, lanes_rect), max_scroll);
    assert!(layout.visible_indices(lanes_rect, 0.0).contains(&0));
}

#[test]
fn lanes_split_leaves_non_overlapping_right_pane_for_review() {
    let metrics = Metrics::compute([1600.0, 1000.0]);
    let split = metrics.lanes_split();
    let review_rect = split.review_rect.expect("right split-screen rect");
    assert!(split.lanes_rect.right() < review_rect.x);
    assert!(review_rect.right() <= metrics.grid.right() + 0.01);

    let dup = duplicate_layout_in(review_rect);
    assert_eq!(dup.content, review_rect);
    assert!(dup.left_panel.x >= review_rect.x);
    assert!(dup.right_panel.right() <= review_rect.right() + 0.01);
    assert!(dup.delete_right.right() <= review_rect.right() + 0.01);

    let narrow = Metrics::compute([800.0, 600.0]);
    assert!(narrow.lanes_split().review_rect.is_none());
}

#[test]
fn browse_split_reserves_non_overlapping_right_preview_pane() {
    let metrics = Metrics::compute([1600.0, 1000.0]);
    let browse = metrics.browse_split();
    let preview = browse.preview_rect.expect("right browse preview pane");
    assert!((browse.grid.grid.right() + 1.0 - preview.x).abs() <= 0.01);
    assert!((preview.right() - metrics.grid.right()).abs() <= 0.01);
    assert!(browse.grid.columns >= 3);
    let tile0 = browse.grid.tile_rect(0, 0.0);
    assert!(tile0.x >= browse.grid.grid.x);
    assert!(tile0.right() <= browse.grid.grid.right());

    let narrow = Metrics::compute([760.0, 600.0]);
    let narrow_browse = narrow.browse_split();
    assert!(narrow_browse.preview_rect.is_none());
    assert_eq!(narrow_browse.grid, narrow);

    let no_preview = metrics.browse_split_with_preview(false);
    assert!(no_preview.preview_rect.is_none());
    assert_eq!(no_preview.grid, metrics);
}

#[test]
fn settings_layout_is_non_overlapping_and_hit_testable() {
    for viewport in [[1600.0, 1000.0], [900.0, 600.0]] {
        let layout = SettingsLayout::compute(viewport);
        assert!(layout.panel.x >= 0.0);
        assert!(layout.panel.y >= 0.0);
        assert!(layout.panel.right() <= viewport[0]);
        assert!(layout.panel.bottom() <= viewport[1]);
        assert_eq!(layout.rows.len(), crate::settings::SettingField::ALL.len());
        assert!(layout.rows[9].row.bottom() <= layout.reset_btn.y);
        assert!(layout.info_card.bottom() <= layout.reset_btn.y);
        assert!(layout.add_folder_btn.bottom() <= layout.info_card.bottom());

        assert_eq!(
            layout.hit_test([layout.close_btn.x + 4.0, layout.close_btn.y + 4.0]),
            Some(SettingsHit::Close)
        );
        assert_eq!(
            layout.hit_test([layout.done_btn.x + 8.0, layout.done_btn.y + 8.0]),
            Some(SettingsHit::Done)
        );
        assert_eq!(
            layout.hit_test([layout.reset_btn.x + 8.0, layout.reset_btn.y + 8.0]),
            Some(SettingsHit::Reset)
        );
        assert_eq!(
            layout.hit_test([layout.add_folder_btn.x + 8.0, layout.add_folder_btn.y + 8.0]),
            Some(SettingsHit::AddFolder)
        );
        for (preset, rect) in layout.preset_btns {
            assert_eq!(
                layout.hit_test([rect.x + 6.0, rect.y + 6.0]),
                Some(SettingsHit::Preset(preset))
            );
        }
        let r0 = &layout.rows[0];
        let dec = r0.dec.unwrap();
        let inc = r0.inc.unwrap();
        assert_eq!(
            layout.hit_test([dec.x + 4.0, dec.y + 4.0]),
            Some(SettingsHit::RowDec(0))
        );
        assert_eq!(
            layout.hit_test([inc.x + 4.0, inc.y + 4.0]),
            Some(SettingsHit::RowInc(0))
        );
        assert_eq!(
            layout.hit_test([r0.row.x + 8.0, r0.row.y + 6.0]),
            Some(SettingsHit::Row(0))
        );
        let t5 = layout.rows[5].toggle.unwrap();
        assert_eq!(
            layout.hit_test([t5.x + 8.0, t5.y + 6.0]),
            Some(SettingsHit::RowToggle(5))
        );
    }

    let metrics = Metrics::compute([900.0, 600.0]);
    let btn = header_settings_button(metrics.header);
    assert!(btn.x >= metrics.header.x + 160.0);
    assert!(btn.bottom() <= metrics.header.bottom());
}
