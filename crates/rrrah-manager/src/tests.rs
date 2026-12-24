#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::type_complexity
)]
use std::path::PathBuf;

use std::{collections::HashSet, path::Path};

use rrrah_catalog::{Catalog, SimilarSearchOptions};
use winit::keyboard::KeyCode;

use crate::duplicates::{DirectoryTrash, DuplicatePairView};
use crate::{
    Cli,
    app::{ManagerApp, Mode, apply_editor, editor_for_selected},
    default_catalog_path,
    duplicates::{DuplicateReview, SimilarityPreset},
    edit::Editor,
    jobs::{DuplicateTarget, JobResult, SimilarTarget},
    layout::{DuplicateAction, Metrics, SettingsLayout, duplicate_layout_in, header_settings_button},
    parse_filter,
    screenshot::{screenshot, screenshot_with_settings},
    settings::{AppSettings, SettingsModal},
    state::{self, LibraryState},
};
use rrrah_catalog::{
    RootKind,
    date::CaptureTime,
    ingest::{AssetDraft, MediaFlags, PlaceTags},
};

fn write_photo(path: &Path, width: u32, height: u32) {
    let image: image::ImageBuffer<image::Rgba<u8>, Vec<u8>> =
        image::ImageBuffer::from_fn(width, height, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 160, 255])
        });
    image.save(path).unwrap();
}

fn draft(uuid: &str, filename: &str) -> AssetDraft {
    AssetDraft {
        uuid: uuid.to_owned(),
        rel_path: PathBuf::from(format!("2021/{uuid}_{filename}")),
        original_filename: filename.to_owned(),
        content_hash: None,
        bytes: Some(10),
        format: Some("png".into()),
        width: Some(64),
        height: Some(48),
        capture: CaptureTime::parse("2021-04-05T10:00:00+04:00", None),
        gps: Some((41.69, 44.80)),
        place: PlaceTags {
            name: Some("Tbilisi".into()),
            city: Some("Tbilisi".into()),
            state: None,
            country: Some("Georgia".into()),
            country_code: Some("GE".into()),
        },
        favorite: true,
        hidden: false,
        rating: Some(4),
        media: MediaFlags::default(),
        uti: Some("public.png".into()),
        date_added: None,
        date_modified: None,
        albums: Vec::new(),
        keywords: Vec::new(),
        persons: Vec::new(),
        sidecar_path: None,
    }
}

fn prepared_library(directory: &Path) -> (Catalog, LibraryState) {
    let library = directory.join("library");
    let photo_path = library.join("2021/A_IMG_0001.png");
    std::fs::create_dir_all(photo_path.parent().unwrap()).unwrap();
    write_photo(&photo_path, 64, 48);
    let mut catalog = Catalog::open(directory.join("catalog.sqlite")).unwrap();
    let root = catalog.root(&library, RootKind::AppleExport).unwrap();
    catalog.apply(root, &[draft("A", "IMG_0001.png")]).unwrap();
    let state = LibraryState::new(&catalog).unwrap();
    (catalog, state)
}

fn cli_for(directory: &Path, screenshot: PathBuf, width: u32, height: u32) -> Cli {
    Cli {
        catalog: Some(directory.join("catalog.sqlite")),
        folders: Vec::new(),
        positional_folders: Vec::new(),
        screenshot: Some(screenshot),
        width,
        height,
        edge: 64,
        scroll: 0.0,
        frames: 1,
        filter: "all".to_owned(),
        edit: false,
        duplicates: false,
    }
}

fn save_pair_photo(library: &Path, rel_path: &str, width: u32, height: u32) -> u64 {
    let path = library.join(rel_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    write_photo(&path, width, height);
    std::fs::metadata(&path).unwrap().len()
}

#[allow(clippy::too_many_arguments)]
fn duplicate_draft(
    uuid: &str,
    rel_path: &str,
    filename: &str,
    bytes: u64,
    width: u32,
    height: u32,
    favorite: bool,
    year: i32,
    city: Option<&str>,
) -> AssetDraft {
    let mut draft = draft(uuid, filename);
    draft.rel_path = PathBuf::from(rel_path);
    draft.bytes = Some(bytes);
    draft.width = Some(width);
    draft.height = Some(height);
    draft.favorite = favorite;
    draft.rating = favorite.then_some(5);
    draft.capture = CaptureTime::parse(&format!("{year}-04-05T10:00:00+04:00"), None);
    draft.gps = city.map(|_| (41.69, 44.80));
    draft.place = PlaceTags {
        name: city.map(str::to_owned),
        city: city.map(str::to_owned),
        state: None,
        country: city.map(|_| "Georgia".to_owned()),
        country_code: city.map(|_| "GE".to_owned()),
    };
    draft
}

/// Five files: two byte-identical pairs (A1/A2 and B1/B2) plus a unique
/// photo. Hashes are computed from the files themselves, so the review
/// sees the same exact groups as an imported library.
fn prepared_duplicate_library(directory: &Path) -> (Catalog, LibraryState) {
    let library = directory.join("library");
    let specs: [(&str, &str, &str, u32, u32, bool, i32, Option<&str>); 5] = [
        (
            "2020/2020-02-11/A1_IMG_0001.PNG",
            "A1",
            "IMG_0001.PNG",
            64,
            48,
            true,
            2020,
            Some("Tbilisi"),
        ),
        (
            "2021/2021-03-12/A2_IMG_0002.PNG",
            "A2",
            "IMG_0002.PNG",
            64,
            48,
            false,
            2021,
            Some("Batumi"),
        ),
        (
            "2022/2022-04-13/B1_IMG_0003.PNG",
            "B1",
            "IMG_0003.PNG",
            48,
            40,
            false,
            2022,
            Some("Yerevan"),
        ),
        (
            "2023/2023-05-14/B2_IMG_0004.PNG",
            "B2",
            "IMG_0004.PNG",
            48,
            40,
            true,
            2023,
            Some("Istanbul"),
        ),
        (
            "2024/2024-06-15/U_IMG_0005.PNG",
            "U",
            "IMG_0005.PNG",
            40,
            32,
            false,
            2024,
            None,
        ),
    ];
    let mut drafts = Vec::new();
    for (rel_path, uuid, filename, width, height, favorite, year, city) in specs {
        let bytes = save_pair_photo(&library, rel_path, width, height);
        drafts.push(duplicate_draft(
            uuid, rel_path, filename, bytes, width, height, favorite, year, city,
        ));
    }
    let mut catalog = Catalog::open(directory.join("catalog.sqlite")).unwrap();
    let root = catalog.root(&library, RootKind::AppleExport).unwrap();
    catalog.apply(root, &drafts).unwrap();
    for draft in &drafts {
        let id = catalog.asset_id_by_uuid(&draft.uuid).unwrap().unwrap();
        catalog.refresh_content_hash(id).unwrap();
    }
    let state = LibraryState::new(&catalog).unwrap();
    (catalog, state)
}

fn duplicate_app(directory: &Path) -> (ManagerApp, PathBuf) {
    let (catalog, state) = prepared_duplicate_library(directory);
    let mut cli = cli_for(directory, directory.join("unused.png"), 1600, 1000);
    cli.duplicates = true;
    let mut app = ManagerApp::new(cli, catalog, state);
    let trash = directory.join("trash");
    app.trash = Box::new(DirectoryTrash::new(&trash));
    app.metrics = Metrics::compute([1600.0, 1000.0]);
    (app, trash)
}

fn duplicate_pair(app: &ManagerApp) -> DuplicatePairView {
    match &app.mode {
        Mode::Duplicates(review) => review.current_pair().expect("current duplicate pair"),
        _ => panic!("expected the duplicate review mode"),
    }
}

fn click_duplicate_action(app: &mut ManagerApp, action: DuplicateAction) {
    let rect = app.metrics.duplicate_layout().button_rect(action);
    let point = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
    app.cursor = point;
    app.handle_click(point);
}

fn duplicate_review(app: &ManagerApp) -> &DuplicateReview {
    match &app.mode {
        Mode::Duplicates(review) => review,
        _ => panic!("expected the duplicate review mode"),
    }
}

fn trash_names(directory: &Path) -> Vec<String> {
    std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn duplicate_review_click_delete_left_keeps_right_and_advances() {
    let directory = tempfile::tempdir().unwrap();
    let (mut app, trash) = duplicate_app(directory.path());
    let pair = duplicate_pair(&app);
    assert_eq!(pair.group_index, 0);
    assert_eq!(pair.group_total, 2);
    assert_eq!(pair.copies, 2);
    assert_eq!(pair.pair_total, 1);
    let left_uuid = pair.left.uuid.clone();
    let right_uuid = pair.right.uuid.clone();
    let left_path = pair.left_path.clone().unwrap();
    let right_path = pair.right_path.clone().unwrap();
    assert!(left_path.is_file() && right_path.is_file());

    click_duplicate_action(&mut app, DuplicateAction::DeleteLeft);

    assert!(!left_path.exists(), "the left copy must leave the library");
    assert!(right_path.is_file(), "the right copy must stay in place");
    assert!(
        trash_names(&trash).iter().any(|name| name.contains("IMG_0001")),
        "the left file must be recoverable in the trash: {:?}",
        trash_names(&trash)
    );
    let remaining: HashSet<String> = app
        .catalog
        .query(&rrrah_catalog::AssetFilter {
            include_hidden: true,
            limit: None,
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .map(|asset| asset.uuid)
        .collect();
    assert_eq!(remaining.len(), 4);
    assert!(!remaining.contains(&left_uuid));
    assert!(remaining.contains(&right_uuid));
    assert_eq!(app.state.duplicate_groups, 1);
    assert_eq!(app.state.assets.len(), 4, "the library grid reloads");

    let review = duplicate_review(&app);
    assert_eq!(review.removed(), 1);
    assert_eq!(review.trashed(), 1);
    assert!(review.error().is_none());
    assert!(
        review.message().contains("MOVED TO TRASH"),
        "status: {}",
        review.message()
    );
    let next = duplicate_pair(&app);
    assert_eq!(next.group_total, 1);
    assert_eq!((next.left.uuid.as_str(), next.right.uuid.as_str()), ("B1", "B2"));
    assert!(matches!(app.mode, Mode::Duplicates(_)));
}

#[test]
fn duplicate_review_keyboard_deletes_right_and_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let (mut app, trash) = duplicate_app(directory.path());
    let pair = duplicate_pair(&app);
    let left_path = pair.left_path.clone().unwrap();
    let right_path = pair.right_path.clone().unwrap();
    app.handle_key(KeyCode::Digit2, None);
    assert!(left_path.is_file(), "deleting right keeps left");
    assert!(!right_path.exists(), "deleting right trashes right");
    assert!(
        trash_names(&trash).iter().any(|name| name.contains("IMG_0002")),
        "{:?}",
        trash_names(&trash)
    );
    assert_eq!(app.state.duplicate_groups, 1);
    assert!(matches!(app.mode, Mode::Duplicates(_)));

    let second = duplicate_pair(&app);
    let second_left = second.left_path.clone().unwrap();
    let second_right = second.right_path.clone().unwrap();
    assert_eq!(
        (second.left.uuid.as_str(), second.right.uuid.as_str()),
        ("B1", "B2")
    );
    app.handle_key(KeyCode::KeyR, None);
    assert!(second_left.is_file());
    assert!(!second_right.exists());
    assert_eq!(app.state.duplicate_groups, 0);
    let review = duplicate_review(&app);
    assert_eq!(review.removed(), 2);
    assert_eq!(review.trashed(), 2);
    assert!(review.is_finished());
    assert!(review.error().is_none());
    assert!(matches!(app.mode, Mode::Duplicates(_)));
    // Delete/keep keys on the finished screen must not produce a
    // "NO PAIR TO DELETE" error; only Esc/D (restart) act.
    for code in [
        KeyCode::Digit1,
        KeyCode::KeyL,
        KeyCode::Digit2,
        KeyCode::KeyR,
        KeyCode::Space,
    ] {
        app.handle_key(code, None);
        let review = duplicate_review(&app);
        assert!(review.error().is_none(), "{code:?}: {:?}", review.error());
        assert!(review.is_finished());
    }
}

#[test]
fn duplicate_review_keep_both_advances_and_d_restarts_after_finish() {
    let directory = tempfile::tempdir().unwrap();
    let (mut app, trash) = duplicate_app(directory.path());
    let first = duplicate_pair(&app);
    let first_left = first.left_path.clone().unwrap();
    let first_right = first.right_path.clone().unwrap();
    click_duplicate_action(&mut app, DuplicateAction::KeepBoth);
    assert!(
        first_left.is_file() && first_right.is_file(),
        "keep both trashes nothing"
    );
    let second = duplicate_pair(&app);
    assert_eq!(second.group_index, 1);
    assert_eq!(second.group_total, 2);
    assert_eq!(second.left.uuid, "B1");
    let review = duplicate_review(&app);
    assert_eq!(review.removed(), 0);
    assert!(review.message().contains("KEPT BOTH"), "{}", review.message());
    assert!(trash_names(&trash).is_empty());

    click_duplicate_action(&mut app, DuplicateAction::KeepBoth);
    let review = duplicate_review(&app);
    assert!(review.is_finished());
    assert_eq!(review.removed(), 0);
    assert_eq!(review.group_count(), 2, "skipped groups remain duplicates");
    assert!(review.error().is_none());
    assert!(trash_names(&trash).is_empty());
    for code in [KeyCode::Digit1, KeyCode::KeyL, KeyCode::Space, KeyCode::KeyS] {
        app.handle_key(code, None);
        assert!(
            duplicate_review(&app).error().is_none(),
            "{code:?} on the finished screen must be a no-op"
        );
        assert!(duplicate_review(&app).is_finished());
    }

    app.handle_key(KeyCode::KeyD, None);
    let restarted = duplicate_pair(&app);
    assert_eq!(restarted.group_index, 0);
    assert_eq!(restarted.group_total, 2);
    app.handle_key(KeyCode::Escape, None);
    assert!(matches!(app.mode, Mode::Browse));
}

#[test]
fn duplicate_shortcut_sidebar_and_escape_switch_modes() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, state) = prepared_duplicate_library(directory.path());
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);
    assert!(matches!(app.mode, Mode::Browse));

    app.handle_key(KeyCode::KeyD, None);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::Duplicates);
    assert!(app.state.is_lane_view());
    assert_eq!(app.state.lanes.len(), 2);
    assert_eq!(app.state.assets.len(), 4);

    app.handle_key(KeyCode::KeyD, None);
    let pair = duplicate_pair(&app);
    assert_eq!(pair.left.uuid, "A1");
    assert_eq!(pair.right.uuid, "A2");

    app.handle_key(KeyCode::Escape, None);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::Duplicates);
    app.handle_key(KeyCode::Escape, None);
    assert_eq!(app.state.filter, state::Filter::All);
    assert!(!app.state.is_lane_view());

    let duplicates_row = app
        .state
        .rows
        .iter()
        .position(super::state::SidebarRow::is_duplicates)
        .expect("duplicates sidebar row");
    let row_rect =
        crate::layout::sidebar_row_rect(app.metrics.sidebar, duplicates_row, app.state.sidebar_scroll);
    let point = [row_rect.x + 40.0, row_rect.y + row_rect.height * 0.5];
    app.cursor = point;
    app.handle_click(point);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::Duplicates);
    assert_eq!(app.state.lanes.len(), 2);

    let lanes_layout = app.metrics.lanes_layout(&app.state.lane_specs());
    let compare_btn = lanes_layout.lanes[1].screen_compare_button(app.lanes_rect(), app.state.scroll);
    app.handle_click([
        compare_btn.x + compare_btn.width * 0.5,
        compare_btn.y + compare_btn.height * 0.5,
    ]);
    assert!(matches!(app.mode, Mode::Duplicates(_)));
    assert_eq!(duplicate_pair(&app).left.uuid, "B1");

    app.handle_key(KeyCode::Escape, None);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::Duplicates);
    app.handle_key(KeyCode::KeyV, None);
    assert!(matches!(app.mode, Mode::Duplicates(_)));

    let all_row = app
        .state
        .rows
        .iter()
        .position(|row| row.filter == Some(state::Filter::All))
        .expect("all photos row");
    let row_rect = crate::layout::sidebar_row_rect(app.metrics.sidebar, all_row, app.state.sidebar_scroll);
    let point = [row_rect.x + 40.0, row_rect.y + row_rect.height * 0.5];
    app.cursor = point;
    app.handle_click(point);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::All);
    assert!(!app.state.is_lane_view());
    assert!(app.preview_textures.is_empty());
}

#[test]
fn duplicate_screenshot_renders_split_screen_actions_and_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, _state) = prepared_duplicate_library(directory.path());
    let review = DuplicateReview::load(&catalog).unwrap();
    assert_eq!(review.group_count(), 2);
    for (width, height) in [(1600u32, 1000u32), (900, 620)] {
        let target = directory.path().join(format!("duplicates-{width}.png"));
        let cli = cli_for(directory.path(), target.clone(), width, height);
        let state = LibraryState::new(&catalog).unwrap();
        if let Err(error) = screenshot(&cli, state, None, Some(&review), &target) {
            eprintln!("skipping GPU screenshot test: {error:#}");
            return;
        }
        let image = image::open(&target).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), (width, height));
        let layout = Metrics::compute([width as f32, height as f32]).duplicate_layout();

        for rect in [layout.left_image, layout.right_image] {
            let pixel = image
                .get_pixel(
                    (rect.x + rect.width * 0.5) as u32,
                    (rect.y + rect.height * 0.5) as u32,
                )
                .0;
            assert!(
                pixel[2] > 100 && pixel[0] > 20,
                "{width}x{height}: preview missing at {rect:?}: {pixel:?}"
            );
        }
        let red = image
            .get_pixel(
                (layout.delete_left.x + 8.0) as u32,
                (layout.delete_left.y + layout.delete_left.height - 8.0) as u32,
            )
            .0;
        assert!(
            red[0] > red[1] + 20,
            "{width}x{height}: delete-left button is not red: {red:?}"
        );
        let red_right = image
            .get_pixel(
                (layout.delete_right.x + 8.0) as u32,
                (layout.delete_right.y + layout.delete_right.height - 8.0) as u32,
            )
            .0;
        assert!(
            red_right[0] > red_right[1] + 20,
            "{width}x{height}: delete-right button is not red: {red_right:?}"
        );
        let keep = image
            .get_pixel(
                (layout.keep_both.x + 8.0) as u32,
                (layout.keep_both.y + layout.keep_both.height - 8.0) as u32,
            )
            .0;
        assert!(
            keep[2] > keep[0] + 15,
            "{width}x{height}: keep-both button is not blue: {keep:?}"
        );
        let meta_bright = image
            .enumerate_pixels()
            .filter(|(x, y, pixel)| {
                *x as f32 >= layout.left_meta.x
                    && *x as f32 <= layout.left_meta.right()
                    && *y as f32 >= layout.left_meta.y
                    && *y as f32 <= layout.left_meta.bottom()
                    && (pixel.0[0] > 130 || pixel.0[1] > 130 || pixel.0[2] > 130)
            })
            .count();
        assert!(meta_bright > 10, "{width}x{height}: metadata text is missing");
        let note_bright = image
            .enumerate_pixels()
            .filter(|(x, y, pixel)| {
                *x as f32 >= layout.note.x
                    && *x as f32 <= layout.note.right()
                    && *y as f32 >= layout.note.y
                    && *y as f32 <= layout.note.bottom()
                    && (pixel.0[0] > 80 || pixel.0[1] > 80 || pixel.0[2] > 80)
            })
            .count();
        assert!(note_bright > 5, "{width}x{height}: status/help line is missing");
        let title_bright = (0..160).filter(|x| image.get_pixel(*x, 16).0[0] > 170).count();
        assert!(title_bright > 3, "{width}x{height}: header title is missing");
    }
}

#[test]
fn duplicate_screenshot_without_duplicates_renders_empty_state() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, state) = prepared_library(directory.path());
    let review = DuplicateReview::load(&catalog).unwrap();
    assert_eq!(review.initial_groups(), 0);
    assert!(review.current_pair().is_none());
    let target = directory.path().join("no-duplicates.png");
    let cli = cli_for(directory.path(), target.clone(), 900, 620);
    if let Err(error) = screenshot(&cli, state, None, Some(&review), &target) {
        eprintln!("skipping GPU screenshot test: {error:#}");
        return;
    }
    let image = image::open(&target).unwrap().to_rgba8();
    let layout = Metrics::compute([900.0, 620.0]).duplicate_layout();
    let button = image
        .get_pixel(
            (layout.delete_left.x + 8.0) as u32,
            (layout.delete_left.y + 8.0) as u32,
        )
        .0;
    assert!(
        button[0] <= button[1] + 20,
        "empty state must not draw action buttons: {button:?}"
    );
    let content = Metrics::compute([900.0, 620.0]).grid;
    let bright = image
        .enumerate_pixels()
        .filter(|(_x, y, pixel)| {
            *y as f32 >= content.y + content.height * 0.25
                && *y as f32 <= content.y + content.height * 0.65
                && pixel.0[0] > 110
                && pixel.0[1] > 110
                && pixel.0[2] > 110
        })
        .count();
    assert!(bright > 20, "empty-state message is missing");
}

#[test]
fn renders_library_screenshot_with_header_sidebar_and_tiles() {
    let directory = tempfile::tempdir().unwrap();
    let (_catalog, state) = prepared_library(directory.path());
    let target = directory.path().join("library.png");
    let cli = cli_for(directory.path(), target.clone(), 900, 620);
    if let Err(error) = screenshot(&cli, state, None, None, &target) {
        eprintln!("skipping GPU screenshot test: {error:#}");
        return;
    }
    let image = image::open(&target).unwrap().to_rgba8();
    assert_eq!(image.dimensions(), (900, 620));
    let header = image.get_pixel(4, 4).0;
    let sidebar = image.get_pixel(4, 300).0;
    let grid = image.get_pixel(880, 600).0;
    assert_ne!(header, grid, "header panel must stand out from the grid");
    assert_ne!(sidebar, grid, "sidebar panel must stand out from the grid");
    assert_ne!(header, sidebar, "header and sidebar use different panels");
    let title_pixels = (0..160).filter(|x| image.get_pixel(*x, 16).0[0] > 170).count();
    assert!(title_pixels > 3, "title text is missing from the header");
    let thumbnail = image.get_pixel(320, 120).0;
    assert!(
        thumbnail[0] > 20 || thumbnail[1] > 20 || thumbnail[2] > 60,
        "thumbnail area is empty: {thumbnail:?}"
    );
}

#[test]
fn empty_catalog_renders_the_empty_state() {
    let directory = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(directory.path().join("catalog.sqlite")).unwrap();
    let state = LibraryState::new(&catalog).unwrap();
    let target = directory.path().join("empty.png");
    let cli = cli_for(directory.path(), target.clone(), 640, 400);
    if let Err(error) = screenshot(&cli, state, None, None, &target) {
        eprintln!("skipping GPU screenshot test: {error:#}");
        return;
    }
    let image = image::open(&target).unwrap().to_rgba8();
    assert_eq!(image.dimensions(), (640, 400));
    let bright = image
        .pixels()
        .filter(|pixel| pixel.0[0] > 90 && pixel.0[1] > 90)
        .count();
    assert!(bright > 3, "empty-state message is missing");
}

#[test]
fn parses_filter_spellings() {
    assert_eq!(parse_filter("all").unwrap(), state::Filter::All);
    assert_eq!(parse_filter("Favorites").unwrap(), state::Filter::Favorites);
    assert_eq!(parse_filter("year:2021").unwrap(), state::Filter::Year(2021));
    assert_eq!(
        parse_filter("album:Summer").unwrap(),
        state::Filter::Album("Summer".into())
    );
    assert_eq!(
        parse_filter("city:Тбилиси").unwrap(),
        state::Filter::City("Тбилиси".into())
    );
    assert!(parse_filter("year:soon").is_err());
    assert!(parse_filter("photos").is_err());
    assert!(parse_filter("album:").is_err());
}

fn editor_from(state: &LibraryState) -> Editor {
    editor_for_selected(state).expect("selected asset")
}

fn type_into(editor: &mut Editor, field: crate::edit::EditField, text: &str) {
    editor.focus_field_at(field);
    let current = editor.fields[field.index()].chars().count();
    for _ in 0..current {
        editor.backspace();
    }
    for character in text.chars() {
        editor.push_char(character);
    }
}

#[test]
fn editor_saves_tags_and_rewrites_embedded_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, state) = prepared_library(directory.path());
    let asset_id = state.assets[0].id;
    let mut editor = editor_from(&state);
    assert_eq!(editor.year_value().unwrap(), Some(2021));
    assert_eq!(editor.city_value(), Some("Tbilisi"));
    let hash_before = state.assets[0].content_hash.clone();
    type_into(&mut editor, crate::edit::EditField::Year, "2019");
    type_into(&mut editor, crate::edit::EditField::City, "Batumi");
    type_into(&mut editor, crate::edit::EditField::Album, "Summer");
    type_into(&mut editor, crate::edit::EditField::Keyword, "sea");
    editor.cycle_rating();
    editor.toggle_favorite();
    apply_editor(&mut catalog, &editor).unwrap();

    let hash_after = catalog.content_hash_of(asset_id).unwrap();
    assert!(hash_after.is_some());
    assert_ne!(hash_before, hash_after, "embedded edit changes the file hash");
    let tags = catalog.tag_snapshot(asset_id).unwrap();
    let capture = tags.capture.expect("capture preserved");
    assert_eq!(capture.local.year, 2019);
    assert_eq!(capture.local.iso(), "2019-04-05");
    assert_eq!(tags.place.city.as_deref(), Some("Batumi"));
    assert!(tags.albums.iter().any(|album| album.title == "Summer"));
    assert!(tags.keywords.iter().any(|keyword| keyword == "sea"));
    assert_eq!(tags.rating, Some(5));
    assert!(!tags.favorite, "favorite toggled off");

    let (root, rel_path) = catalog.asset_location(asset_id).unwrap();
    let bytes = std::fs::read(root.join(rel_path)).unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(text.contains("Year|2019"), "{text}");
    assert!(text.contains("Batumi"));
    assert!(text.contains("Albums|Summer"));
    assert!(text.contains("Keywords|sea"));
    assert!(text.contains("<xmp:Rating>5</xmp:Rating>"));
    assert!(text.contains("2019-04-05T10:00:00+04:00"));
}

#[test]
fn clearing_the_year_removes_the_date_from_catalog_and_embedded_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, state) = prepared_library(directory.path());
    let asset_id = state.assets[0].id;
    let mut editor = editor_from(&state);
    type_into(&mut editor, crate::edit::EditField::Year, "");
    apply_editor(&mut catalog, &editor).unwrap();
    assert!(catalog.tag_snapshot(asset_id).unwrap().capture.is_none());
    let (root, rel_path) = catalog.asset_location(asset_id).unwrap();
    let bytes = std::fs::read(root.join(rel_path)).unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(!text.contains("2021-04-05T10:00:00+04:00"), "{text}");
    assert!(!text.contains("Year|2021"));
}

#[test]
fn invalid_year_keeps_the_editor_open_with_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, state) = prepared_library(directory.path());
    let mut editor = editor_from(&state);
    type_into(&mut editor, crate::edit::EditField::Year, "0000");
    let error = apply_editor(&mut catalog, &editor).unwrap_err().to_string();
    assert!(error.contains("YEAR"), "{error}");
    assert_eq!(
        catalog
            .tag_snapshot(state.assets[0].id)
            .unwrap()
            .capture
            .unwrap()
            .local
            .year,
        2021
    );
}

#[test]
fn editor_overlay_dims_the_library_and_keeps_panels_on_top() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, state) = prepared_library(directory.path());
    let plain_path = directory.path().join("plain.png");
    let edit_path = directory.path().join("edit.png");
    let cli = cli_for(directory.path(), plain_path.clone(), 900, 620);
    if let Err(error) = screenshot(&cli, state, None, None, &plain_path) {
        eprintln!("skipping GPU screenshot test: {error:#}");
        return;
    }
    let state = LibraryState::new(&catalog).unwrap();
    let editor = editor_for_selected(&state).expect("selected asset");
    let cli = cli_for(directory.path(), edit_path.clone(), 900, 620);
    screenshot(&cli, state, Some(editor), None, &edit_path).unwrap();
    let plain = image::open(&plain_path).unwrap().to_rgba8();
    let edited = image::open(&edit_path).unwrap().to_rgba8();
    // The overlay is centred, so the bottom-right corner shows dimmed
    // library content rather than the panel.
    let corner = (870u32, 600u32);
    let plain_luma = f32::from(plain.get_pixel(corner.0, corner.1).0[0]);
    let edited_luma = f32::from(edited.get_pixel(corner.0, corner.1).0[0]);
    assert!(
        edited_luma < plain_luma * 0.8,
        "overlay must dim the library: plain {plain_luma} edited {edited_luma}"
    );
    // Right edge of the panel between the field boxes and the hint line.
    let panel = edited.get_pixel(745, 470).0;
    assert!(
        panel[0] > 80 && panel[1] > 80,
        "panel must be drawn above the dim layer: {panel:?}"
    );
}

#[test]
fn catalog_path_defaults_to_the_app_data_directory() {
    let path = default_catalog_path().expect("platform data directory");
    assert!(path.ends_with("catalog.lin"));
    assert!(path.to_string_lossy().contains("rrrah"));
}

impl ManagerApp {
    fn wait_for_background_jobs(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let _ = self.drain_visual_hashes();
            let _ = self.drain_background_jobs();
            if !self.jobs.is_busy()
                && !self.visual_dedup.is_busy()
                && self.pending_visual_hashes.is_empty()
                && self.pending_local_features.is_empty()
                && self.pending_gradient_features.is_empty()
            {
                let _ = self.drain_background_jobs();
                if !self.jobs.is_busy() {
                    break;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for background jobs"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[test]
fn quick_rating_favorite_and_folder_scan_update_state_and_persist() {
    let directory = tempfile::tempdir().unwrap();
    let photos_dir = directory.path().join("my_shots");
    std::fs::create_dir_all(&photos_dir).unwrap();
    write_photo(&photos_dir.join("shot.png"), 64, 48);

    let catalog_path = directory.path().join("catalog.lin");
    let catalog = Catalog::open(&catalog_path).unwrap();
    let state = LibraryState::new(&catalog).unwrap();
    assert_eq!(state.library_total, 0);

    let cli = cli_for(directory.path(), directory.path().join("out.png"), 900, 620);
    let mut app = ManagerApp::new(cli, catalog, state);
    app.add_folder_from_path(photos_dir.clone());
    app.wait_for_background_jobs();
    assert_eq!(app.state.assets.len(), 1);
    assert!(matches!(app.state.filter, state::Filter::Root(_)));

    app.handle_browse_key(KeyCode::Digit4);
    assert_eq!(app.state.assets[0].rating, Some(4));
    app.handle_browse_key(KeyCode::KeyF);
    assert!(app.state.assets[0].favorite);

    app.handle_browse_key(KeyCode::Enter);
    assert!(matches!(app.mode, Mode::Lightbox));
    app.handle_lightbox_key(KeyCode::Escape);
    assert!(matches!(app.mode, Mode::Browse));

    drop(app);
    let reopened = Catalog::open(&catalog_path).unwrap();
    let persisted = reopened.query(&rrrah_catalog::AssetFilter::default()).unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].rating, Some(4));
    assert!(persisted[0].favorite);
}

#[test]
fn adding_folder_with_identical_files_updates_duplicate_groups() {
    let directory = tempfile::tempdir().unwrap();
    let photos_dir = directory.path().join("dups");
    std::fs::create_dir_all(&photos_dir).unwrap();
    write_photo(&photos_dir.join("one.png"), 32, 32);
    std::fs::copy(photos_dir.join("one.png"), photos_dir.join("two.png")).unwrap();

    let catalog_path = directory.path().join("catalog.lin");
    let catalog = Catalog::open(&catalog_path).unwrap();
    let state = LibraryState::new(&catalog).unwrap();
    let cli = cli_for(directory.path(), directory.path().join("out.png"), 900, 620);
    let mut app = ManagerApp::new(cli, catalog, state);

    app.add_folder_from_path(photos_dir);
    app.wait_for_background_jobs();
    assert_eq!(app.state.duplicate_groups, 1);
    assert_eq!(
        app.state
            .rows
            .iter()
            .find(|row| row.is_duplicates())
            .unwrap()
            .count,
        1
    );
    let review = DuplicateReview::load(&app.catalog).unwrap();
    assert_eq!(review.group_count(), 1);
}

#[test]
fn nonblocking_similar_filter_and_options_update_asynchronously() {
    use rrrah_catalog::{LOCAL_FEATURE_RECIPE_VERSION, StoredLocalFeatures};

    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, _) = prepared_library(directory.path());
    let root_id = catalog.roots().unwrap()[0].id;
    let photo2 = directory.path().join("library/2021/B_IMG_0002.png");
    write_photo(&photo2, 64, 48);
    let mut d2 = draft("B", "IMG_0002.png");
    d2.rel_path = PathBuf::from("2021/B_IMG_0002.png");
    catalog.apply(root_id, &[d2]).unwrap();
    let id1 = catalog.asset_id_by_uuid("A").unwrap().unwrap();
    let id2 = catalog.asset_id_by_uuid("B").unwrap().unwrap();
    catalog
        .upsert_local_features(&[
            StoredLocalFeatures {
                asset_id: id1,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 48,
                pixel_digest: "same-pixels".into(),
                features: vec![],
            },
            StoredLocalFeatures {
                asset_id: id2,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 48,
                pixel_digest: "same-pixels".into(),
                features: vec![],
            },
        ])
        .unwrap();

    let state = LibraryState::new_fast(&catalog).unwrap();
    assert!(state.cached_similar.is_none());
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);

    let similar_row = app
        .state
        .rows
        .iter()
        .position(super::state::SidebarRow::is_similar)
        .expect("similar sidebar row");
    let row_rect =
        crate::layout::sidebar_row_rect(app.metrics.sidebar, similar_row, app.state.sidebar_scroll);
    let point = [row_rect.x + 40.0, row_rect.y + row_rect.height * 0.5];
    app.handle_click(point);

    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::Similar);
    assert!(app.state.busy_status.is_some());

    app.wait_for_background_jobs();
    assert!(app.state.busy_status.is_none());
    assert_eq!(app.state.similar_groups, 1);
    assert_eq!(app.state.assets.len(), 2);

    app.handle_browse_key(KeyCode::KeyT);
    assert!(app.state.busy_status.is_some());
    app.wait_for_background_jobs();
    assert!(app.state.busy_status.is_none());
    assert_eq!(
        app.state.similar_options.radius,
        SimilarSearchOptions::loose().radius
    );
    assert_eq!(app.state.assets.len(), 2);

    app.handle_browse_key(KeyCode::KeyT);
    app.wait_for_background_jobs();
    assert_eq!(
        app.state.similar_options.radius,
        SimilarSearchOptions::ultra().radius
    );

    app.handle_browse_key(KeyCode::KeyP);
    assert!(app.similar_options().include_color_scene);
    app.handle_browse_key(KeyCode::KeyB);
    assert!(app.similar_options().include_bursts);
    app.handle_browse_key(KeyCode::KeyX);
    assert!(!app.similar_options().include_filename_pairs);
    app.wait_for_background_jobs();
}

#[test]
fn nonblocking_editor_save_persists_tags_asynchronously() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, state) = prepared_library(directory.path());
    let asset_id = state.assets[0].id;
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 900, 620);
    let mut app = ManagerApp::new(cli, catalog, state);

    app.open_editor();
    assert!(matches!(app.mode, Mode::Edit(_)));
    if let Mode::Edit(editor) = &mut app.mode {
        type_into(editor, crate::edit::EditField::Year, "2018");
        type_into(editor, crate::edit::EditField::City, "Kazbegi");
    }
    app.handle_key(KeyCode::Enter, None);
    assert!(app.editor_saving);
    assert!(app.state.busy_status.is_some());

    app.wait_for_background_jobs();
    assert!(!app.editor_saving);
    assert!(app.state.busy_status.is_none());
    assert!(matches!(app.mode, Mode::Browse));
    let tags = app.catalog.tag_snapshot(asset_id).unwrap();
    assert_eq!(tags.capture.unwrap().local.year, 2018);
    assert_eq!(tags.place.city.as_deref(), Some("Kazbegi"));
}

#[test]
fn cancelled_similar_request_does_not_hijack_mode_after_navigation() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, _) = prepared_library(directory.path());
    let state = LibraryState::new_fast(&catalog).unwrap();
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);

    app.enter_similar();
    assert!(matches!(app.mode, Mode::Browse));
    assert!(app.pending_review_sim_seq.is_some());

    let all_row = app
        .state
        .rows
        .iter()
        .position(|row| row.filter == Some(state::Filter::All))
        .expect("all photos row");
    let row_rect = crate::layout::sidebar_row_rect(app.metrics.sidebar, all_row, app.state.sidebar_scroll);
    app.handle_click([row_rect.x + 40.0, row_rect.y + row_rect.height * 0.5]);
    assert!(app.pending_review_sim_seq.is_none());

    app.wait_for_background_jobs();
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::All);
    assert!(app.state.cached_similar.is_some());
}

#[test]
fn similar_shortcut_opens_grouped_lanes_and_s_or_v_opens_review() {
    use rrrah_catalog::{LOCAL_FEATURE_RECIPE_VERSION, StoredLocalFeatures};

    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, _) = prepared_library(directory.path());
    let root_id = catalog.roots().unwrap()[0].id;
    for (uuid, name, digest) in [
        ("B", "IMG_0002.png", "same-px-1"),
        ("C", "IMG_0003.png", "same-px-2"),
        ("D", "IMG_0004.png", "same-px-2"),
    ] {
        let photo = directory.path().join(format!("library/2021/{uuid}_{name}"));
        write_photo(&photo, 64, 48);
        let mut d = draft(uuid, name);
        d.rel_path = PathBuf::from(format!("2021/{uuid}_{name}"));
        d.content_hash = Some(uuid.to_owned());
        catalog.apply(root_id, &[d]).unwrap();
        let id = catalog.asset_id_by_uuid(uuid).unwrap().unwrap();
        catalog
            .upsert_local_features(&[StoredLocalFeatures {
                asset_id: id,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 48,
                pixel_digest: digest.into(),
                features: vec![],
            }])
            .unwrap();
    }
    let id_a = catalog.asset_id_by_uuid("A").unwrap().unwrap();
    catalog
        .upsert_local_features(&[StoredLocalFeatures {
            asset_id: id_a,
            recipe: LOCAL_FEATURE_RECIPE_VERSION,
            width: 64,
            height: 48,
            pixel_digest: "same-px-1".into(),
            features: vec![],
        }])
        .unwrap();

    let state = LibraryState::new(&catalog).unwrap();
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);

    app.handle_key(KeyCode::KeyS, None);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.filter, state::Filter::Similar);
    assert!(app.state.is_lane_view());
    assert_eq!(app.state.lanes.len(), 2);
    assert!(
        app.state.lanes[0]
            .section
            .as_deref()
            .is_some_and(|s| s.contains("LANE 2 - SAME PIXELS"))
    );

    assert_eq!(app.state.selected, 0);
    app.handle_key(KeyCode::ArrowDown, None);
    assert_eq!(app.state.selected, 2, "ArrowDown jumps to second similar lane");

    app.handle_key(KeyCode::KeyS, None);
    assert!(matches!(app.mode, Mode::Duplicates(_)));
    let pair = duplicate_pair(&app);
    assert_eq!(pair.group_index, 1);
}

#[test]
fn duplicates_completion_does_not_clear_similar_busy_status_and_stages_update_lanes() {
    use rrrah_catalog::{LOCAL_FEATURE_RECIPE_VERSION, StoredLocalFeatures};

    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, _) = prepared_library(directory.path());
    let root_id = catalog.roots().unwrap()[0].id;
    let photo2 = directory.path().join("library/2021/B_IMG_0002.png");
    write_photo(&photo2, 64, 48);
    let mut d2 = draft("B", "IMG_0002.png");
    d2.rel_path = PathBuf::from("2021/B_IMG_0002.png");
    catalog.apply(root_id, &[d2]).unwrap();
    let id1 = catalog.asset_id_by_uuid("A").unwrap().unwrap();
    let id2 = catalog.asset_id_by_uuid("B").unwrap().unwrap();
    catalog
        .upsert_local_features(&[
            StoredLocalFeatures {
                asset_id: id1,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 48,
                pixel_digest: "same-pixels".into(),
                features: vec![],
            },
            StoredLocalFeatures {
                asset_id: id2,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 48,
                pixel_digest: "same-pixels".into(),
                features: vec![],
            },
        ])
        .unwrap();

    let state = LibraryState::new_fast(&catalog).unwrap();
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);

    let opts = app.similar_options();
    app.busy_duplicates = true;
    app.busy_similar = Some("COMPUTING SIMILAR...".to_owned());
    app.busy_similar_options = Some(opts);
    app.open_similar_lanes();
    assert_eq!(app.state.filter, state::Filter::Similar);
    assert_eq!(app.state.busy_status.as_deref(), Some("COMPUTING SIMILAR..."));

    app.apply_job_result(JobResult::DuplicatesReady {
        seq: 1,
        target: DuplicateTarget::CacheOnly,
        groups: Ok(Vec::new()),
        roots: app.state.roots.clone(),
    });
    assert!(!app.busy_duplicates);
    assert_eq!(
        app.state.busy_status.as_deref(),
        Some("COMPUTING SIMILAR..."),
        "DuplicatesReady must never clear Similar busy indicator"
    );

    let _ = app.jobs.submit_similar(opts, SimilarTarget::CacheOnly);
    app.wait_for_background_jobs();
    assert!(app.state.busy_status.is_none());
    assert_eq!(app.state.similar_groups, 1);
    assert!(app.state.is_lane_view());
    assert_eq!(app.state.assets.len(), 2);
}

#[test]
fn selecting_lane_syncs_right_split_screen_and_actions_work_inline() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, state) = prepared_duplicate_library(directory.path());
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let trash = directory.path().join("trash");
    let mut app = ManagerApp::new(cli, catalog, state);
    app.trash = Box::new(DirectoryTrash::new(&trash));
    app.metrics = Metrics::compute([1600.0, 1000.0]);

    app.handle_key(KeyCode::KeyD, None);
    assert!(matches!(app.mode, Mode::Browse));
    assert!(app.state.is_lane_view());
    let review_rect = app
        .active_inline_review_rect()
        .expect("inline right split-screen pane should be active in lane view");
    assert!(review_rect.x >= app.lanes_rect().right());
    let initial_pair = app
        .lane_review
        .as_ref()
        .and_then(DuplicateReview::current_pair)
        .expect("initial inline pair");
    assert_eq!(initial_pair.left.uuid, "A1");
    assert_eq!(initial_pair.right.uuid, "A2");

    // Selecting anywhere on lane 1 (including its empty panel body) updates
    // `state.selected` and switches the right split-screen to group B.
    assert_eq!(app.state.selected, 0);
    let lanes_layout = app.metrics.lanes_layout(&app.state.lane_specs());
    let lane1_panel = lanes_layout.lanes[1].screen_panel(app.lanes_rect(), app.state.scroll);
    let empty_panel_pt = [lane1_panel.right() - 12.0, lane1_panel.bottom() - 12.0];
    assert_eq!(
        lanes_layout.tile_at(empty_panel_pt, app.lanes_rect(), app.state.scroll),
        None
    );
    assert_eq!(
        lanes_layout.lane_header_at(empty_panel_pt, app.lanes_rect(), app.state.scroll),
        None
    );
    app.handle_click(empty_panel_pt);
    assert_eq!(
        app.state.selected, 2,
        "clicking lane 1 must select lane 1's photo"
    );
    let pair_b = app
        .lane_review
        .as_ref()
        .and_then(DuplicateReview::current_pair)
        .expect("lane B inline pair");
    assert_eq!(pair_b.left.uuid, "B1");
    assert_eq!(pair_b.right.uuid, "B2");

    // Clicking left margin of lane 0 selects lane 0; clicking split-screen sides
    // syncs the left tile selection between Left and Right copies.
    let lane0_panel = lanes_layout.lanes[0].screen_panel(app.lanes_rect(), app.state.scroll);
    app.handle_click([app.lanes_rect().x + 4.0, lane0_panel.y + 10.0]);
    assert_eq!(app.state.selected, 0);
    app.handle_click(empty_panel_pt);
    assert_eq!(app.state.selected, 2);
    let inline_layout = duplicate_layout_in(review_rect);
    app.handle_click([
        inline_layout.right_panel.x + 20.0,
        inline_layout.right_panel.y + 20.0,
    ]);
    assert_eq!(app.state.selected, 3);
    app.handle_click([
        inline_layout.left_panel.x + 20.0,
        inline_layout.left_panel.y + 20.0,
    ]);
    assert_eq!(app.state.selected, 2);

    // Clicking Delete Right in the inline right split-screen removes B2 in place.
    let delete_right = inline_layout.button_rect(DuplicateAction::DeleteRight);
    app.handle_click([
        delete_right.x + delete_right.width * 0.5,
        delete_right.y + delete_right.height * 0.5,
    ]);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.duplicate_groups, 1);
    assert_eq!(app.state.lanes.len(), 1);
    assert_eq!(app.state.assets.len(), 2);

    // Delete Left via keyboard also operates directly in inline mode.
    let pair_a = app
        .lane_review
        .as_ref()
        .and_then(DuplicateReview::current_pair)
        .expect("remaining group A pair");
    assert_eq!(pair_a.left.uuid, "A1");
    app.handle_key(KeyCode::Digit1, None);
    assert!(matches!(app.mode, Mode::Browse));
    assert_eq!(app.state.duplicate_groups, 0);
    assert_eq!(app.state.lanes.len(), 0);
    assert_eq!(app.state.assets.len(), 0);
    assert!(app.lane_review.as_ref().is_some_and(DuplicateReview::is_finished));
}

#[test]
fn logical_viewport_scales_retina_physical_surface_to_points() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, state) = prepared_duplicate_library(directory.path());
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);
    assert_eq!(app.logical_viewport(3200, 2000), [3200.0, 2000.0]);
    app.scale_factor = 2.0;
    assert_eq!(app.logical_viewport(3200, 2000), [1600.0, 1000.0]);
}

#[test]
fn main_browse_view_shows_right_preview_synced_to_selection() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, state) = prepared_duplicate_library(directory.path());
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);
    assert!(matches!(app.mode, Mode::Browse));
    assert!(!app.state.is_lane_view());

    let preview_rect = app
        .active_browse_preview_rect()
        .expect("main browse view must have right preview pane");
    let grid_metrics = app.browse_grid_metrics();
    assert!(grid_metrics.grid.right() < preview_rect.x);

    let initial_uuid = app.state.assets[0].uuid.clone();
    let sources = app.current_preview_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].0, initial_uuid);

    app.handle_key(KeyCode::ArrowRight, None);
    assert_eq!(app.state.selected, 1);
    let next_uuid = app.state.assets[1].uuid.clone();
    let sources = app.current_preview_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].0, next_uuid);

    let tile3 = grid_metrics.tile_rect(3, app.state.scroll);
    app.handle_click([tile3.x + tile3.width * 0.5, tile3.y + tile3.height * 0.5]);
    assert_eq!(app.state.selected, 3);
    let clicked_uuid = app.state.assets[3].uuid.clone();
    let sources = app.current_preview_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].0, clicked_uuid);

    app.handle_click([
        preview_rect.x + preview_rect.width * 0.5,
        preview_rect.y + preview_rect.height * 0.5,
    ]);
    assert_eq!(
        app.state.selected, 3,
        "clicking inside right preview pane must not alter grid selection"
    );
}

#[test]
fn settings_modal_opens_edits_persists_and_updates_display_and_similar() {
    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, _) = prepared_duplicate_library(directory.path());
    let root_id = catalog.roots().unwrap()[0].id;
    let a_path = directory.path().join("library/2021/A_dup.png");
    let b_path = directory.path().join("library/2021/B_dup.png");
    write_photo(&a_path, 96, 72);
    write_photo(&b_path, 96, 72);
    let mut a = draft("AA", "A_dup.png");
    a.content_hash = Some("hash-aa".into());
    let mut b = draft("BB", "B_dup.png");
    b.content_hash = Some("hash-bb".into());
    catalog.apply(root_id, &[a, b]).unwrap();
    let id_a = catalog.asset_id_by_uuid("AA").unwrap().unwrap();
    let id_b = catalog.asset_id_by_uuid("BB").unwrap().unwrap();
    catalog
        .upsert_visual_hashes(&[
            rrrah_catalog::StoredVisualHash {
                asset_id: id_a,
                recipe: rrrah_dedup::pixels::PIXEL_RECIPE_VERSION,
                variants: [[0; 4]; 8],
                mean_linear_rgb: [0.5, 0.5, 0.5],
                luminance_stddev: 0.2,
                width: 96,
                height: 72,
            },
            rrrah_catalog::StoredVisualHash {
                asset_id: id_b,
                recipe: rrrah_dedup::pixels::PIXEL_RECIPE_VERSION,
                variants: [[0b11_1111_1111_1111_1111_1111_1111, 0, 0, 0]; 8],
                mean_linear_rgb: [0.5, 0.5, 0.5],
                luminance_stddev: 0.2,
                width: 96,
                height: 72,
            },
        ])
        .unwrap();

    let state = LibraryState::new_fast(&catalog).unwrap();
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1600, 1000);
    let mut app = ManagerApp::new(cli, catalog, state);
    let settings_path = directory.path().join("cfg/settings.json");
    app.apply_persisted_settings(
        AppSettings::default(),
        Some(settings_path.clone()),
        &directory.path().join("catalog.lin"),
    );

    let header_btn = header_settings_button(app.metrics.header);
    app.handle_click([header_btn.x + 12.0, header_btn.y + 8.0]);
    assert!(app.settings_modal.is_some());

    app.handle_key(KeyCode::Escape, None);
    assert!(app.settings_modal.is_none());

    let settings_row = app
        .state
        .rows
        .iter()
        .position(state::SidebarRow::is_settings)
        .expect("settings sidebar row");
    let row_rect =
        crate::layout::sidebar_row_rect(app.metrics.sidebar, settings_row, app.state.sidebar_scroll);
    app.handle_click([row_rect.x + 24.0, row_rect.y + row_rect.height * 0.5]);
    assert!(app.settings_modal.is_some());

    let s_layout = SettingsLayout::compute(app.metrics.viewport);
    let loose_rect = s_layout.preset_btns[2].1;
    app.handle_click([loose_rect.x + 8.0, loose_rect.y + 8.0]);
    assert_eq!(app.settings.preset, Some(SimilarityPreset::Loose));
    assert!(app.similar_options().include_color_scene);
    assert!(settings_path.exists());

    let row10_toggle = s_layout.rows[10].toggle.unwrap();
    app.handle_click([row10_toggle.x + 8.0, row10_toggle.y + 6.0]);
    assert!(!app.settings.show_browse_preview);
    assert!(app.active_browse_preview_rect().is_none());

    let row11_inc = s_layout.rows[11].inc.unwrap();
    app.handle_click([row11_inc.x + 4.0, row11_inc.y + 4.0]);
    assert_eq!(app.settings.tile_size, crate::settings::TileSize::Large);
    assert_eq!(
        app.metrics.tile_min_width,
        crate::settings::TileSize::Large.min_width()
    );

    let reloaded = AppSettings::load(&settings_path);
    assert_eq!(reloaded, app.settings);

    let reset = s_layout.reset_btn;
    app.handle_click([reset.x + 12.0, reset.y + 8.0]);
    assert_eq!(app.settings, AppSettings::default());
    assert!(app.active_browse_preview_rect().is_some());

    let done = s_layout.done_btn;
    app.handle_click([done.x + 8.0, done.y + 8.0]);
    assert!(app.settings_modal.is_none());

    app.handle_key(KeyCode::Comma, None);
    assert!(app.settings_modal.is_some());
    app.wait_for_background_jobs();
}

#[test]
fn settings_modal_renders_offscreen_at_min_and_default_viewports() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, _state) = prepared_duplicate_library(directory.path());
    for (width, height, name) in [(1600, 1000, "settings-1600.png"), (900, 600, "settings-900.png")] {
        let target = directory.path().join(name);
        let cli = cli_for(directory.path(), target.clone(), width, height);
        let modal = SettingsModal::default();
        if let Err(error) = screenshot_with_settings(
            &cli,
            LibraryState::new(&catalog).unwrap(),
            None,
            None,
            Some(&modal),
            &target,
        ) {
            eprintln!("skipping GPU screenshot test: {error:#}");
            return;
        }
        let image = image::open(&target).unwrap().to_rgba8();
        let layout = SettingsLayout::compute([width as f32, height as f32]);
        let border = image
            .get_pixel(layout.panel.x as u32, (layout.panel.y + 20.0) as u32)
            .0;
        assert!(
            border[2] > border[0] + 40,
            "{width}x{height}: settings panel accent outline missing: {border:?}"
        );
    }
}

#[test]
fn read_only_backup_catalog_blocks_ui_mutations() {
    let directory = tempfile::tempdir().unwrap();
    let (catalog, _state) = prepared_duplicate_library(directory.path());
    let backup_path = directory.path().join("backup.lin");
    catalog.export_backup(&backup_path).unwrap();
    let before = std::fs::read(&backup_path).unwrap();

    let readonly = Catalog::open(&backup_path).unwrap();
    assert!(readonly.is_read_only());
    let state = LibraryState::new(&readonly).unwrap();
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1280, 720);
    let mut app = ManagerApp::new(cli, readonly, state);
    assert!(
        app.state.message.contains("READ-ONLY BACKUP"),
        "{}",
        app.state.message
    );

    app.open_editor();
    assert!(matches!(app.mode, Mode::Browse));
    assert!(app.state.message.contains("READ-ONLY BACKUP"));

    app.set_selected_rating(Some(5));
    assert_eq!(app.state.selected_asset().unwrap().rating, None);
    assert!(app.state.message.contains("READ-ONLY BACKUP"));

    app.toggle_selected_favorite();
    assert!(!app.state.selected_asset().unwrap().favorite);
    assert!(app.state.message.contains("READ-ONLY BACKUP"));

    app.add_folder_from_path(directory.path().to_path_buf());
    assert!(app.busy_folder.is_none());
    assert!(app.state.message.contains("READ-ONLY BACKUP"));

    app.pick_and_add_folder();
    assert!(app.state.message.contains("READ-ONLY BACKUP"));

    let review = DuplicateReview::load(&app.catalog).unwrap();
    assert!(review.group_count() > 0);
    app.mode = Mode::Duplicates(Box::new(review));
    app.delete_duplicate_side(crate::duplicates::Side::Left);
    assert!(app.state.message.contains("READ-ONLY BACKUP"));
    app.delete_smaller_duplicate();
    assert!(app.state.message.contains("READ-ONLY BACKUP"));

    assert_eq!(std::fs::read(&backup_path).unwrap(), before);
}

#[test]
fn multi_select_toggle_range_select_all_and_batch_rating_favorite() {
    let directory = tempfile::tempdir().unwrap();
    let (mut catalog, _) = prepared_library(directory.path());
    let root_id = catalog.roots().unwrap()[0].id;
    for (uuid, name) in [
        ("B", "IMG_0002.png"),
        ("C", "IMG_0003.png"),
        ("D", "IMG_0004.png"),
    ] {
        let rel = PathBuf::from("2021").join(format!("{uuid}_{name}"));
        write_photo(&directory.path().join("library").join(&rel), 64, 48);
        let mut d = draft(uuid, name);
        d.rel_path = rel;
        catalog.apply(root_id, &[d]).unwrap();
    }
    let state = LibraryState::new_fast(&catalog).unwrap();
    assert_eq!(state.assets.len(), 4);
    let cli = cli_for(directory.path(), directory.path().join("unused.png"), 1280, 720);
    let mut app = ManagerApp::new(cli, catalog, state);

    // Start from clean rating/favorite state (draft() defaults to rating 4 / favorite true).
    let all_ids: Vec<i64> = app.state.assets.iter().map(|a| a.id).collect();
    app.catalog.set_rating_batch(&all_ids, None).unwrap();
    app.catalog.set_favorite_batch(&all_ids, false).unwrap();
    app.state.reload_cached_only(&app.catalog).unwrap();

    // Focus 0, toggle 2 -> {0, 2}
    app.state.select_single(0);
    assert_eq!(app.state.effective_selected_ids(), vec![app.state.assets[0].id]);
    app.state.toggle_select(2);
    assert_eq!(app.state.selected_ids.len(), 2);
    assert!(app.state.is_selected_asset(app.state.assets[0].id));
    assert!(app.state.is_selected_asset(app.state.assets[2].id));
    assert!(!app.state.is_selected_asset(app.state.assets[1].id));

    // Batch rating on {0, 2}
    app.set_selected_rating(Some(5));
    assert_eq!(app.state.assets[0].rating, Some(5));
    assert_eq!(app.state.assets[1].rating, None);
    assert_eq!(app.state.assets[2].rating, Some(5));
    assert_eq!(app.state.assets[3].rating, None);
    assert!(app.state.message.contains("2 PHOTOS"), "{}", app.state.message);

    // Verify persisted in catalog
    let id0 = app.state.assets[0].id;
    let id1 = app.state.assets[1].id;
    let id2 = app.state.assets[2].id;
    assert_eq!(app.catalog.tag_snapshot(id0).unwrap().rating, Some(5));
    assert_eq!(app.catalog.tag_snapshot(id1).unwrap().rating, None);
    assert_eq!(app.catalog.tag_snapshot(id2).unwrap().rating, Some(5));

    // Shift-range from anchor 2 to 0 -> {0, 1, 2}
    app.state.select_range(0);
    assert_eq!(app.state.selected_ids.len(), 3);
    app.toggle_selected_favorite();
    assert!(app.state.assets[0].favorite);
    assert!(app.state.assets[1].favorite);
    assert!(app.state.assets[2].favorite);
    assert!(!app.state.assets[3].favorite);
    assert!(app.state.message.contains("3 PHOTOS"), "{}", app.state.message);

    // Escape clears multi-select without switching filter
    app.handle_browse_key(KeyCode::Escape);
    assert!(app.state.selected_ids.is_empty());

    // Ctrl/Cmd+A selects all
    app.state.select_all();
    assert_eq!(app.state.selected_ids.len(), 4);
    app.set_selected_rating(Some(2));
    for asset in &app.state.assets {
        assert_eq!(asset.rating, Some(2));
        assert_eq!(app.catalog.tag_snapshot(asset.id).unwrap().rating, Some(2));
    }

    // Batch rating rejects out-of-range rating without mutating any asset
    let err = app.catalog.set_rating_batch(&[id0, id1], Some(6));
    assert!(err.is_err());
    assert_eq!(app.catalog.tag_snapshot(id0).unwrap().rating, Some(2));
    assert_eq!(app.catalog.tag_snapshot(id1).unwrap().rating, Some(2));

    // Batch rating rejects missing asset without mutating valid ones
    let err = app.catalog.set_rating_batch(&[id0, 999_999_999], Some(5));
    assert!(err.is_err());
    assert_eq!(app.catalog.tag_snapshot(id0).unwrap().rating, Some(2));
}
