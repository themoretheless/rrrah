#![allow(clippy::float_cmp)]

use std::path::{Path, PathBuf};

use super::*;
use rrrah_catalog::{
    date::CaptureTime,
    ingest::{AlbumDraft, AssetDraft, MediaFlags, PersonDraft, PlaceTags},
};

fn draft(uuid: &str, year: i32, city: Option<&str>, favorite: bool) -> AssetDraft {
    AssetDraft {
        uuid: uuid.to_owned(),
        rel_path: PathBuf::from(format!("{year}/{uuid}.jpg")),
        original_filename: format!("{uuid}.jpg"),
        content_hash: None,
        bytes: Some(1),
        format: Some("jpeg".into()),
        width: Some(1),
        height: Some(1),
        capture: CaptureTime::parse(&format!("{year}-06-01T10:00:00Z"), None),
        gps: city.map(|_| (41.0, 44.0)),
        place: PlaceTags {
            name: city.map(str::to_owned),
            city: city.map(str::to_owned),
            state: None,
            country: city.map(|_| "Georgia".to_owned()),
            country_code: Some("GE".into()),
        },
        favorite,
        hidden: false,
        rating: None,
        media: MediaFlags::default(),
        uti: None,
        date_added: None,
        date_modified: None,
        albums: vec![AlbumDraft {
            uuid: None,
            title: "Trip".into(),
            folder_path: "Travel".into(),
        }],
        keywords: vec!["family".into()],
        persons: vec![PersonDraft {
            uuid: None,
            name: "Ana".into(),
        }],
        sidecar_path: None,
    }
}

fn catalog() -> Catalog {
    let mut catalog = Catalog::open_in_memory().unwrap();
    let root = catalog
        .root(Path::new("/library"), rrrah_catalog::RootKind::AppleExport)
        .unwrap();
    catalog
        .apply(
            root,
            &[
                draft("A", 2020, Some("Tbilisi"), true),
                draft("B", 2021, Some("Batumi"), false),
                draft("C", 2021, None, false),
            ],
        )
        .unwrap();
    catalog
}

#[test]
fn sidebar_rows_start_with_all_and_favorites() {
    let catalog = catalog();
    let state = LibraryState::new(&catalog).unwrap();
    assert_eq!(state.rows[0].label, "LIBRARY");
    assert!(state.rows[0].is_header());
    assert_eq!(state.rows[1].label, "All photos");
    assert_eq!(state.rows[1].count, 3);
    assert_eq!(state.rows[2].label, "Favorites");
    assert_eq!(state.rows[2].count, 1);
    assert!(state.rows.iter().any(|row| row.label == "YEARS"));
    assert!(state.rows.iter().any(|row| row.label == "ALBUMS"));
    assert!(state.rows.iter().any(|row| row.label == "Ana"));
}

#[test]
fn filtering_narrows_the_page_and_resets_selection() {
    let catalog = catalog();
    let mut state = LibraryState::new(&catalog).unwrap();
    assert_eq!(state.assets.len(), 3);
    state.set_filter(Filter::Year(2021), &catalog).unwrap();
    assert_eq!(state.assets.len(), 2);
    assert_eq!(state.matching, 2);
    assert_eq!(state.selected, 0);
    assert_eq!(state.filter_label(), "YEAR 2021");
    state.set_filter(Filter::City("Batumi".into()), &catalog).unwrap();
    assert_eq!(state.assets.len(), 1);
    assert_eq!(state.assets[0].uuid, "B");
    state.set_filter(Filter::Favorites, &catalog).unwrap();
    assert_eq!(state.assets.len(), 1);
    assert_eq!(state.assets[0].uuid, "A");
    state.set_filter(Filter::Person("Ana".into()), &catalog).unwrap();
    assert_eq!(state.assets.len(), 3);
    state.set_filter(Filter::All, &catalog).unwrap();
    assert_eq!(state.assets.len(), 3);
}

#[test]
fn activating_a_header_does_nothing() {
    let catalog = catalog();
    let mut state = LibraryState::new(&catalog).unwrap();
    assert!(!state.activate_row(0, &catalog).unwrap());
    assert_eq!(state.filter, Filter::All);
    let year_row = state
        .rows
        .iter()
        .position(|row| row.filter == Some(Filter::Year(2020)))
        .unwrap();
    assert!(state.activate_row(year_row, &catalog).unwrap());
    assert_eq!(state.filter, Filter::Year(2020));
    assert_eq!(state.assets.len(), 1);
}

#[test]
fn duplicates_row_is_a_tool_row_with_the_group_count() {
    let mut catalog = Catalog::open_in_memory().unwrap();
    let root = catalog
        .root(Path::new("/library"), rrrah_catalog::RootKind::AppleExport)
        .unwrap();
    let mut a = draft("A", 2020, Some("Tbilisi"), true);
    a.content_hash = Some("same-bytes".into());
    let mut duplicate = draft("D", 2020, None, false);
    duplicate.rel_path = PathBuf::from("2020/D.jpg");
    duplicate.content_hash = Some("same-bytes".into());
    let mut b = draft("B", 2021, None, false);
    b.content_hash = Some("unique".into());
    catalog.apply(root, &[a, duplicate, b]).unwrap();

    let mut state = LibraryState::new(&catalog).unwrap();
    let row = state
        .rows
        .iter()
        .find(|row| row.is_duplicates())
        .expect("duplicates row");
    assert_eq!(row.label, "Duplicates");
    assert_eq!(row.count, 1, "one exact-duplicate group");
    assert!(!row.is_header());
    assert_eq!(state.rows[3].label, "Duplicates");
    let row_index = state
        .rows
        .iter()
        .position(super::SidebarRow::is_duplicates)
        .unwrap();
    assert!(
        state.activate_row(row_index, &catalog).unwrap(),
        "activating Duplicates filters the grid to duplicate photos only"
    );
    assert_eq!(state.filter, Filter::Duplicates);
    assert_eq!(state.assets.len(), 2, "only the 2 duplicate assets are shown");
    assert!(state.assets.iter().all(|a| a.uuid != "B"));
    assert!(state.asset_badges.contains_key(&state.assets[0].id));
    state.set_duplicate_groups(7);
    assert_eq!(state.duplicate_groups, 7);
    assert_eq!(
        state.rows.iter().find(|row| row.is_duplicates()).unwrap().count,
        7
    );
}

#[test]
fn similar_row_filters_grid_to_similar_assets() {
    use rrrah_catalog::{LOCAL_FEATURE_RECIPE_VERSION, StoredLocalFeatures};

    let mut catalog = Catalog::open_in_memory().unwrap();
    let root = catalog
        .root(Path::new("/library"), rrrah_catalog::RootKind::Folder)
        .unwrap();
    let mut s1 = draft("S1", 2020, None, false);
    s1.content_hash = Some("h1".into());
    s1.width = Some(100);
    s1.height = Some(100);
    let mut s2 = draft("S2", 2020, None, false);
    s2.rel_path = PathBuf::from("2020/S2.png");
    s2.content_hash = Some("h2".into());
    s2.width = Some(100);
    s2.height = Some(100);
    let mut u = draft("U", 2021, None, false);
    u.rel_path = PathBuf::from("2021/U.png");
    u.content_hash = Some("h3".into());
    u.width = Some(100);
    u.height = Some(100);
    catalog.apply(root, &[s1, s2, u]).unwrap();

    let id1 = catalog.asset_id_by_uuid("S1").unwrap().unwrap();
    let id2 = catalog.asset_id_by_uuid("S2").unwrap().unwrap();
    let id3 = catalog.asset_id_by_uuid("U").unwrap().unwrap();
    catalog
        .upsert_local_features(&[
            StoredLocalFeatures {
                asset_id: id1,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 100,
                height: 100,
                pixel_digest: "same-pixels".into(),
                features: vec![],
            },
            StoredLocalFeatures {
                asset_id: id2,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 100,
                height: 100,
                pixel_digest: "same-pixels".into(),
                features: vec![],
            },
            StoredLocalFeatures {
                asset_id: id3,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 100,
                height: 100,
                pixel_digest: "different".into(),
                features: vec![],
            },
        ])
        .unwrap();

    let mut state = LibraryState::new(&catalog).unwrap();
    let row_index = state.rows.iter().position(super::SidebarRow::is_similar).unwrap();
    assert!(state.activate_row(row_index, &catalog).unwrap());
    assert_eq!(state.filter, Filter::Similar);
    assert_eq!(state.assets.len(), 2);
    assert!(state.assets.iter().all(|a| a.uuid != "U"));
    assert!(
        state
            .asset_badges
            .get(&id1)
            .is_some_and(|b| b.contains("SAME PX"))
    );
}

#[test]
fn selection_moves_by_grid_rows() {
    let catalog = catalog();
    let mut state = LibraryState::new(&catalog).unwrap();
    state.move_selection(1, 0, 2);
    assert_eq!(state.selected, 1);
    state.move_selection(0, 1, 2);
    assert_eq!(state.selected, 2);
    state.move_selection(0, 1, 2);
    assert_eq!(state.selected, 2, "clamped at the last asset");
    state.move_selection(-5, -5, 2);
    assert_eq!(state.selected, 0, "clamped at the first asset");
}

#[test]
fn asset_path_uses_the_registered_root() {
    let catalog = catalog();
    let state = LibraryState::new(&catalog).unwrap();
    let path = state.asset_path(0).unwrap();
    assert!(path.starts_with("/library"));
    assert!(path.to_string_lossy().ends_with(".jpg"));
}

#[test]
fn scrolling_is_clamped() {
    let catalog = catalog();
    let mut state = LibraryState::new(&catalog).unwrap();
    state.scroll_by(-100.0, 50.0);
    assert_eq!(state.scroll, 50.0);
    state.scroll_by(1000.0, 50.0);
    assert_eq!(state.scroll, 0.0);
    state.sidebar_scroll_by(-20.0, 10.0);
    assert_eq!(state.sidebar_scroll, 10.0);
}

#[test]
fn labels_transliterate_for_the_bitmap_font() {
    assert_eq!(ascii_label("Грузия 2023"), "Gruziya 2023");
    assert_eq!(ascii_label("Щука"), "Shchuka");
    assert_eq!(ascii_label("Ёлка"), "Elka");
    assert_eq!(ascii_label("naïve"), "na?ve");
    assert_eq!(ascii_label("Tokyo"), "Tokyo");
}

#[test]
fn folders_and_rating_rows_filter_assets() {
    let mut catalog = catalog();
    let folder = Path::new("/photos/vacation");
    let second_root = catalog.root(folder, rrrah_catalog::RootKind::Folder).unwrap();
    let mut item = draft("D", 2022, None, false);
    item.rating = Some(5);
    catalog.apply(second_root, &[item]).unwrap();

    let mut state = LibraryState::new(&catalog).unwrap();
    assert!(state.rows.iter().any(|row| row.label == "FOLDERS"));
    assert!(state.rows.iter().any(super::SidebarRow::is_add_folder));
    assert!(
        state
            .rows
            .iter()
            .any(|row| row.label == "vacation" && row.count == 1)
    );
    assert!(
        state
            .rows
            .iter()
            .any(|row| row.filter == Some(Filter::MinRating(1)) && row.count == 1)
    );

    state.set_filter(Filter::Root(second_root), &catalog).unwrap();
    assert_eq!(state.assets.len(), 1);
    assert_eq!(state.assets[0].uuid, "D");
    assert_eq!(state.filter_label(), "FOLDER vacation");

    state.set_filter(Filter::MinRating(1), &catalog).unwrap();
    assert_eq!(state.assets.len(), 1);
    assert_eq!(state.assets[0].uuid, "D");
}

#[test]
fn duplicate_and_similar_filters_populate_lanes_and_navigate_between_them() {
    use rrrah_catalog::{LOCAL_FEATURE_RECIPE_VERSION, StoredLocalFeatures};

    let mut catalog = Catalog::open_in_memory().unwrap();
    let root = catalog
        .root(Path::new("/library"), rrrah_catalog::RootKind::Folder)
        .unwrap();
    let mut a1 = draft("A1", 2020, None, false);
    a1.content_hash = Some("dup-a".into());
    a1.bytes = Some(2048);
    let mut a2 = draft("A2", 2020, None, false);
    a2.rel_path = PathBuf::from("2020/A2.jpg");
    a2.content_hash = Some("dup-a".into());
    a2.bytes = Some(2048);

    let mut b1 = draft("B1", 2021, None, false);
    b1.content_hash = Some("dup-b".into());
    b1.bytes = Some(1024);
    let mut b2 = draft("B2", 2021, None, false);
    b2.rel_path = PathBuf::from("2021/B2.jpg");
    b2.content_hash = Some("dup-b".into());
    b2.bytes = Some(1024);

    let mut s1 = draft("S1", 2022, None, false);
    s1.content_hash = Some("h1".into());
    let mut s2 = draft("S2", 2022, None, false);
    s2.rel_path = PathBuf::from("2022/S2.jpg");
    s2.content_hash = Some("h2".into());

    catalog.apply(root, &[a1, a2, b1, b2, s1, s2]).unwrap();
    let sid1 = catalog.asset_id_by_uuid("S1").unwrap().unwrap();
    let sid2 = catalog.asset_id_by_uuid("S2").unwrap().unwrap();
    catalog
        .upsert_local_features(&[
            StoredLocalFeatures {
                asset_id: sid1,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 48,
                pixel_digest: "px".into(),
                features: vec![],
            },
            StoredLocalFeatures {
                asset_id: sid2,
                recipe: LOCAL_FEATURE_RECIPE_VERSION,
                width: 64,
                height: 48,
                pixel_digest: "px".into(),
                features: vec![],
            },
        ])
        .unwrap();

    let mut state = LibraryState::new(&catalog).unwrap();
    assert!(!state.is_lane_view());
    assert!(state.lanes.is_empty());

    assert!(state.switch_to_cached_duplicates());
    assert!(state.is_lane_view());
    assert_eq!(state.lanes.len(), 2);
    assert!(
        state.lanes[0]
            .section
            .as_deref()
            .is_some_and(|s| s.contains("LANE 1"))
    );
    assert!(state.lanes[1].section.is_none());
    assert_eq!(state.lanes[0].start, 0);
    assert_eq!(state.lanes[0].len, 2);
    assert_eq!(state.lanes[1].start, 2);
    assert_eq!(state.lanes[1].len, 2);

    assert_eq!(state.selected, 0);
    state.move_selection_in_lanes(0, 1, 4);
    assert_eq!(state.selected, 2, "ArrowDown steps into the second lane");
    state.move_selection_in_lanes(0, -1, 4);
    assert_eq!(state.selected, 0, "ArrowUp steps back to the first lane");

    assert!(state.switch_to_cached_similar(SimilarSearchOptions::balanced()));
    assert_eq!(state.lanes.len(), 1);
    assert!(
        state.lanes[0]
            .section
            .as_deref()
            .is_some_and(|s| s.contains("LANE 2 - SAME PIXELS"))
    );

    state.set_filter(Filter::All, &catalog).unwrap();
    assert!(!state.is_lane_view());
    assert!(state.lanes.is_empty());
}
