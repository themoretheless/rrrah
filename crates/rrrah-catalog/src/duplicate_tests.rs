//! Duplicate-review catalog API: asset dimensions, exact duplicate groups and
//! asset removal, exercised on both in-memory and cold/disk-backed catalogs.
#![allow(clippy::too_many_lines)]

use std::{
    fs,
    path::{Path, PathBuf},
};

use lin::Cell;

use crate::{
    catalog::{Catalog, RootKind},
    date::CaptureTime,
    ingest::{AlbumDraft, AssetDraft, MediaFlags, PersonDraft, PlaceTags},
    query::{AssetFilter, AssetRecord, DuplicateGroup, SortOrder},
};

fn draft(uuid: &str, rel_path: &str) -> AssetDraft {
    AssetDraft {
        uuid: uuid.to_owned(),
        rel_path: PathBuf::from(rel_path),
        original_filename: format!("{uuid}.jpg"),
        content_hash: None,
        bytes: Some(10),
        format: Some("jpeg".into()),
        width: Some(600),
        height: Some(400),
        capture: CaptureTime::parse("2020-05-17T09:30:00-04:00", None),
        gps: None,
        place: PlaceTags::default(),
        favorite: false,
        hidden: false,
        rating: None,
        media: MediaFlags::default(),
        uti: None,
        date_added: None,
        date_modified: None,
        albums: Vec::new(),
        keywords: Vec::new(),
        persons: Vec::new(),
        sidecar_path: None,
    }
}

fn hashed(uuid: &str, rel_path: &str, hash: &str) -> AssetDraft {
    let mut asset = draft(uuid, rel_path);
    asset.content_hash = Some(hash.to_owned());
    asset
}

/// Gives an asset one album link, one keyword link, one person link and a
/// sidecar row, all keyed off its UUID so tests can tell them apart.
fn linked(mut asset: AssetDraft) -> AssetDraft {
    let uuid = asset.uuid.clone();
    asset.albums = vec![AlbumDraft {
        uuid: Some(format!("album-{uuid}")),
        title: format!("Album {uuid}"),
        folder_path: "Folder".into(),
    }];
    asset.keywords = vec![format!("keyword-{uuid}")];
    asset.persons = vec![PersonDraft {
        uuid: Some(format!("person-{uuid}")),
        name: format!("Person {uuid}"),
    }];
    asset.sidecar_path = Some((
        format!("{}.xmp", asset.rel_path.display()),
        format!("sidecar-{uuid}"),
    ));
    asset
}

fn seeded(root: &Path, drafts: &[AssetDraft]) -> Catalog {
    let mut catalog = Catalog::open_in_memory().unwrap();
    let root_id = catalog.root(root, RootKind::Folder).unwrap();
    catalog.apply(root_id, drafts).unwrap();
    catalog
}

fn open_durable(path: &Path, root: &Path, drafts: &[AssetDraft]) -> Catalog {
    let mut catalog = Catalog::open(path).unwrap();
    let root_id = catalog.root(root, RootKind::Folder).unwrap();
    catalog.apply(root_id, drafts).unwrap();
    catalog
}

fn col_count(catalog: &Catalog, table: &str) -> usize {
    catalog.lock_db().store.get_col_count(table)
}

fn disk_backed(catalog: &Catalog, table: &str) -> bool {
    catalog.lock_db().store.is_disk_backed(table)
}

fn uuid_list(assets: &[AssetRecord]) -> Vec<&str> {
    assets.iter().map(|asset| asset.uuid.as_str()).collect()
}

fn group_signature(groups: &[DuplicateGroup]) -> Vec<(String, Vec<(String, String)>)> {
    groups
        .iter()
        .map(|group| {
            (
                group.content_hash.clone(),
                group
                    .assets
                    .iter()
                    .map(|asset| (asset.rel_path.clone(), asset.uuid.clone()))
                    .collect(),
            )
        })
        .collect()
}

fn set_dimensions(catalog: &mut Catalog, id: i64, width: &str, height: &str) {
    let stmt = format!(
        "update assets[id == {}] cas each {{ width: {width}, height: {height} }}",
        crate::catalog::lin_str(&id.to_string())
    );
    let mut db = catalog.lock_db();
    db.execute(&stmt).unwrap();
}

#[test]
fn asset_dimensions_in_memory_from_drafts() {
    let mut drafts = vec![
        draft("A", "a.jpg"),
        draft("B", "b.jpg"),
        draft("C", "c.jpg"),
        draft("D", "d.jpg"),
    ];
    drafts[0].width = Some(6000);
    drafts[0].height = Some(4000);
    drafts[1].width = Some(0);
    drafts[1].height = Some(0);
    drafts[2].width = None;
    drafts[2].height = None;
    let mut catalog = seeded(Path::new("/library"), &drafts);
    let id_d = catalog.asset_id_by_uuid("D").unwrap().unwrap();
    set_dimensions(&mut catalog, id_d, "-10", "-20");

    let rows = catalog
        .query(&AssetFilter {
            sort: SortOrder::PathAscending,
            ..AssetFilter::default()
        })
        .unwrap();
    assert_eq!(uuid_list(&rows), vec!["A", "B", "C", "D"]);
    assert_eq!((rows[0].width, rows[0].height), (Some(6000), Some(4000)));
    assert_eq!((rows[1].width, rows[1].height), (None, None));
    assert_eq!((rows[2].width, rows[2].height), (None, None));
    assert_eq!((rows[3].width, rows[3].height), (None, None));

    let page = catalog
        .query(&AssetFilter {
            sort: SortOrder::PathAscending,
            limit: Some(1),
            ..AssetFilter::default()
        })
        .unwrap();
    assert_eq!((page[0].width, page[0].height), (Some(6000), Some(4000)));
}

#[test]
fn asset_dimensions_cold_query_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.lin");
    let root = directory.path().join("library");
    let mut drafts: Vec<AssetDraft> = (0..40)
        .map(|i| {
            hashed(
                &format!("u{i:02}"),
                &format!("{i:02}.jpg"),
                &format!("hash-{i:02}"),
            )
        })
        .collect();
    drafts[0].width = Some(6000);
    drafts[0].height = Some(4000);
    drafts[1].width = Some(1920);
    drafts[1].height = Some(1080);
    drafts[2].width = None;
    drafts[2].height = None;
    drafts[3].width = Some(0);
    drafts[3].height = Some(7);
    drafts[4].width = Some(5);
    drafts[4].height = Some(0);
    let mut catalog = open_durable(&path, &root, &drafts);
    let id_negative = catalog.asset_id_by_uuid("u05").unwrap().unwrap();
    set_dimensions(&mut catalog, id_negative, "-10", "-20");
    drop(catalog);

    let catalog = Catalog::open(&path).unwrap();
    assert!(
        disk_backed(&catalog, "assets"),
        "reopened catalog must exercise the cold asset projection"
    );

    let all = catalog
        .query(&AssetFilter {
            include_hidden: true,
            sort: SortOrder::PathAscending,
            ..AssetFilter::default()
        })
        .unwrap();
    assert_eq!(all.len(), 40);
    assert_eq!(uuid_list(&all)[0], "u00");
    assert_eq!(uuid_list(&all)[39], "u39");
    let by_uuid = |uuid: &str| {
        all.iter()
            .find(|asset| asset.uuid == uuid)
            .unwrap_or_else(|| panic!("missing asset {uuid}"))
    };
    assert_eq!(
        (by_uuid("u00").width, by_uuid("u00").height),
        (Some(6000), Some(4000))
    );
    assert_eq!(
        (by_uuid("u01").width, by_uuid("u01").height),
        (Some(1920), Some(1080))
    );
    assert_eq!((by_uuid("u02").width, by_uuid("u02").height), (None, None));
    assert_eq!((by_uuid("u03").width, by_uuid("u03").height), (None, Some(7)));
    assert_eq!((by_uuid("u04").width, by_uuid("u04").height), (Some(5), None));
    assert_eq!((by_uuid("u05").width, by_uuid("u05").height), (None, None));
    assert_eq!(
        (by_uuid("u06").width, by_uuid("u06").height),
        (Some(600), Some(400))
    );

    // Small pages take the other cold branch (key page then full projection).
    let page = catalog
        .query(&AssetFilter {
            include_hidden: true,
            sort: SortOrder::PathAscending,
            limit: Some(4),
            ..AssetFilter::default()
        })
        .unwrap();
    assert_eq!(uuid_list(&page), vec!["u00", "u01", "u02", "u03"]);
    assert_eq!((page[0].width, page[0].height), (Some(6000), Some(4000)));
    assert_eq!((page[1].width, page[1].height), (Some(1920), Some(1080)));
    assert_eq!((page[2].width, page[2].height), (None, None));
    assert_eq!((page[3].width, page[3].height), (None, Some(7)));

    // Unique hashes mean no duplicate groups; this also runs the cold
    // full-projection scan behind duplicate_groups.
    assert!(catalog.duplicate_groups().unwrap().is_empty());
}

#[test]
fn duplicate_groups_orders_and_filters_exact_hashes() {
    const ALPHA_HASH: &str = "hash-zzz";
    const DELTA_HASH: &str = "hash-aaa";

    let empty = Catalog::open_in_memory().unwrap();
    assert!(empty.duplicate_groups().unwrap().is_empty());

    let mut alpha_1 = hashed("alpha-1", "alpha/1.jpg", ALPHA_HASH);
    alpha_1.width = Some(1234);
    alpha_1.height = Some(567);
    let alpha_2 = hashed("alpha-2", "alpha/2.jpg", ALPHA_HASH);
    let mut alpha_3 = hashed("alpha-3", "alpha/3-hidden.jpg", ALPHA_HASH);
    alpha_3.hidden = true;
    let mut alpha_4 = hashed("alpha-4", "alpha/4-video.jpg", ALPHA_HASH);
    alpha_4.media.is_video = true;
    let tie_a = hashed("tie-a", "alpha/tie.jpg", ALPHA_HASH);
    let tie_b = hashed("tie-b", "alpha/tie.jpg", ALPHA_HASH);
    let delta_1 = hashed("delta-1", "delta/1.jpg", DELTA_HASH);
    let delta_2 = hashed("delta-2", "delta/2.jpg", DELTA_HASH);
    let delta_3 = hashed("delta-3", "delta/3.jpg", DELTA_HASH);
    let mut hidden_dup = hashed("hidden-dup", "hidden/dup2.jpg", DELTA_HASH);
    hidden_dup.hidden = true;
    let unique = hashed("unique", "unique/x.jpg", "only-once");
    let mut hidden_only = hashed("hidden-only", "hidden/only.jpg", "hidden-unique");
    hidden_only.hidden = true;
    let none_a = draft("none-1", "none/1.jpg");
    let none_b = draft("none-2", "none/2.jpg");
    let empty_a = hashed("empty-1", "empty/1.jpg", "");
    let empty_b = hashed("empty-2", "empty/2.jpg", "");
    let space_a = hashed("space-1", "space/1.jpg", "   ");
    let space_b = hashed("space-2", "space/2.jpg", "   ");

    // Deliberately scrambled insertion order so ordering must come from the API.
    let drafts = vec![
        delta_2,
        alpha_3,
        none_b,
        alpha_4,
        empty_b,
        delta_1,
        hidden_dup,
        tie_b,
        space_a,
        alpha_1,
        unique,
        none_a,
        alpha_2,
        hidden_only,
        empty_a,
        delta_3,
        tie_a,
        space_b,
    ];
    let catalog = seeded(Path::new("/library"), &drafts);

    let visible = catalog.query(&AssetFilter::default()).unwrap();
    assert_eq!(visible.len(), 15, "three hidden drafts are filtered by query");
    assert!(visible.iter().all(|asset| !asset.hidden));

    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(
        groups,
        catalog.duplicate_groups().unwrap(),
        "repeated calls must return identical groups"
    );
    assert_eq!(groups.len(), 2);

    // Groups are ordered by first member path (alpha/1.jpg before delta/1.jpg),
    // not by hash (hash-zzz would otherwise come after hash-aaa).
    assert_eq!(groups[0].content_hash, ALPHA_HASH);
    assert_eq!(
        uuid_list(&groups[0].assets),
        vec!["alpha-1", "alpha-2", "alpha-3", "alpha-4", "tie-a", "tie-b"]
    );
    assert_eq!(groups[1].content_hash, DELTA_HASH);
    assert_eq!(
        uuid_list(&groups[1].assets),
        vec!["delta-1", "delta-2", "delta-3", "hidden-dup"]
    );

    for group in &groups {
        assert!(group.assets.len() >= 2);
        assert!(
            group
                .assets
                .iter()
                .all(|asset| asset.content_hash.as_deref() == Some(group.content_hash.as_str()))
        );
    }
    assert_eq!(
        (groups[0].assets[0].width, groups[0].assets[0].height),
        (Some(1234), Some(567))
    );
    assert!(groups[0].assets[2].hidden, "hidden duplicates are included");
    assert!(
        groups[0].assets[3].is_video,
        "videos are not excluded from duplicate groups"
    );
    assert!(groups[1].assets[3].hidden);

    // Insertion order must not influence group or member ordering.
    let mut reversed = drafts.clone();
    reversed.reverse();
    let other = seeded(Path::new("/library"), &reversed);
    assert_eq!(
        group_signature(&other.duplicate_groups().unwrap()),
        group_signature(&groups)
    );
}

#[test]
fn duplicate_groups_shrink_and_disappear_after_remove_asset() {
    let drafts = vec![
        hashed("trio-c", "trio/c.jpg", "trio"),
        hashed("trio-a", "trio/a.jpg", "trio"),
        hashed("pair-b", "pair/b.jpg", "pair"),
        hashed("solo", "solo/x.jpg", "solo"),
        hashed("trio-b", "trio/b.jpg", "trio"),
        hashed("pair-a", "pair/a.jpg", "pair"),
    ];
    let mut catalog = seeded(Path::new("/library"), &drafts);

    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].content_hash, "pair");
    assert_eq!(uuid_list(&groups[0].assets), vec!["pair-a", "pair-b"]);
    assert_eq!(groups[1].content_hash, "trio");
    assert_eq!(uuid_list(&groups[1].assets), vec!["trio-a", "trio-b", "trio-c"]);

    let trio_b = catalog.asset_id_by_uuid("trio-b").unwrap().unwrap();
    assert!(catalog.remove_asset(trio_b).unwrap());
    assert_eq!(catalog.counts().unwrap().assets, 5);
    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(uuid_list(&groups[1].assets), vec!["trio-a", "trio-c"]);

    let trio_a = catalog.asset_id_by_uuid("trio-a").unwrap().unwrap();
    assert!(catalog.remove_asset(trio_a).unwrap());
    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].content_hash, "pair");

    let pair_b = catalog.asset_id_by_uuid("pair-b").unwrap().unwrap();
    assert!(catalog.remove_asset(pair_b).unwrap());
    assert!(
        catalog.duplicate_groups().unwrap().is_empty(),
        "a lone remaining copy is not a duplicate group"
    );

    let solo = catalog.asset_id_by_uuid("solo").unwrap().unwrap();
    assert!(catalog.remove_asset(solo).unwrap());
    assert!(catalog.duplicate_groups().unwrap().is_empty());
    assert_eq!(catalog.counts().unwrap().assets, 2);
}

#[test]
fn remove_asset_deletes_asset_and_links_but_keeps_other_rows() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::write(root.join("a.jpg"), b"a").unwrap();
    fs::write(root.join("b.jpg"), b"b").unwrap();

    let mut drafts = vec![
        linked(hashed("A", "a.jpg", "hash-a")),
        linked(hashed("B", "b.jpg", "hash-b")),
        draft("C", "c.jpg"),
    ];
    // A has two albums and two people so removal must drop every link row.
    drafts[0].albums.push(AlbumDraft {
        uuid: Some("album-A2".into()),
        title: "Second Album A".into(),
        folder_path: "Folder".into(),
    });
    drafts[0].persons.push(PersonDraft {
        uuid: Some("person-A2".into()),
        name: "Second Person A".into(),
    });
    let mut catalog = seeded(root, &drafts);
    let id_a = catalog.asset_id_by_uuid("A").unwrap().unwrap();
    let id_b = catalog.asset_id_by_uuid("B").unwrap().unwrap();
    let id_c = catalog.asset_id_by_uuid("C").unwrap().unwrap();
    // A has both an Apple-source keyword and a user-source keyword.
    catalog.add_keyword(id_a, "user-tag").unwrap();
    assert_eq!(
        catalog.keywords_of(id_a).unwrap(),
        vec!["keyword-A".to_owned(), "user-tag".to_owned()]
    );

    assert_eq!(col_count(&catalog, "assets"), 3);
    assert_eq!(col_count(&catalog, "albums"), 3);
    assert_eq!(col_count(&catalog, "keywords"), 3);
    assert_eq!(col_count(&catalog, "persons"), 3);
    assert_eq!(col_count(&catalog, "album_assets"), 3);
    assert_eq!(col_count(&catalog, "asset_keywords"), 3);
    assert_eq!(col_count(&catalog, "asset_persons"), 3);
    assert_eq!(col_count(&catalog, "sidecars"), 2);

    assert!(catalog.remove_asset(id_a).unwrap());

    assert_eq!(col_count(&catalog, "assets"), 2);
    assert_eq!(col_count(&catalog, "album_assets"), 1);
    assert_eq!(col_count(&catalog, "asset_keywords"), 1);
    assert_eq!(col_count(&catalog, "asset_persons"), 1);
    assert_eq!(col_count(&catalog, "sidecars"), 1);
    // Albums, keywords and persons rows stay behind as orphans.
    assert_eq!(col_count(&catalog, "albums"), 3);
    assert_eq!(col_count(&catalog, "keywords"), 3);
    assert_eq!(col_count(&catalog, "persons"), 3);

    assert!(catalog.albums_of(id_a).unwrap().is_empty());
    assert!(catalog.keywords_of(id_a).unwrap().is_empty());
    assert!(catalog.persons_of(id_a).unwrap().is_empty());
    assert!(catalog.tag_snapshot(id_a).is_err());

    assert_eq!(
        catalog
            .albums_of(id_b)
            .unwrap()
            .into_iter()
            .map(|album| album.title)
            .collect::<Vec<_>>(),
        vec!["Album B".to_owned()]
    );
    assert_eq!(catalog.keywords_of(id_b).unwrap(), vec!["keyword-B".to_owned()]);
    assert_eq!(catalog.persons_of(id_b).unwrap()[0].name, "Person B");
    {
        let db = catalog.lock_db();
        assert!(
            db.store
                .collection("sidecars")
                .iter()
                .all(|row| row.get("asset_id").and_then(Cell::as_int) == Some(id_b))
        );
    }

    // Removal never touches the files on disk.
    assert!(root.join("a.jpg").is_file());
    assert!(root.join("b.jpg").is_file());

    assert_eq!(catalog.asset_id_by_uuid("A").unwrap(), None);
    let remaining = catalog
        .query(&AssetFilter {
            sort: SortOrder::PathAscending,
            ..AssetFilter::default()
        })
        .unwrap();
    assert_eq!(uuid_list(&remaining), vec!["B", "C"]);

    // Re-removing or removing an unknown ID is a no-op returning false.
    assert!(!catalog.remove_asset(id_a).unwrap());
    assert!(!catalog.remove_asset(9_999_999).unwrap());
    assert_eq!(col_count(&catalog, "assets"), 2);

    // An asset without any relation rows removes cleanly.
    assert!(catalog.remove_asset(id_c).unwrap());
    assert_eq!(col_count(&catalog, "assets"), 1);
    assert_eq!(col_count(&catalog, "album_assets"), 1);
    assert_eq!(col_count(&catalog, "asset_keywords"), 1);
    assert_eq!(col_count(&catalog, "asset_persons"), 1);
    assert_eq!(col_count(&catalog, "sidecars"), 1);
}

#[test]
fn remove_asset_works_on_reopened_cold_catalog_and_persists() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.lin");
    let root = directory.path().join("library");
    let mut drafts: Vec<AssetDraft> = (0..40)
        .map(|i| {
            let uuid = format!("u{i:02}");
            let rel_path = format!("{i:02}.jpg");
            let hash = match i {
                0..=2 => "dup-trio".to_owned(),
                3..=4 => "dup-pair".to_owned(),
                _ => format!("unique-{i:02}"),
            };
            linked(hashed(&uuid, &rel_path, &hash))
        })
        .collect();
    drafts[1].hidden = true;
    drafts[4].media.is_video = true;
    let catalog = open_durable(&path, &root, &drafts);
    drop(catalog);

    let mut catalog = Catalog::open(&path).unwrap();
    for table in [
        "assets",
        "album_assets",
        "asset_keywords",
        "asset_persons",
        "sidecars",
    ] {
        assert!(
            disk_backed(&catalog, table),
            "expected cold table {table} after reopen"
        );
    }
    assert_eq!(col_count(&catalog, "assets"), 40);
    assert_eq!(col_count(&catalog, "album_assets"), 40);
    assert_eq!(col_count(&catalog, "asset_keywords"), 40);
    assert_eq!(col_count(&catalog, "asset_persons"), 40);
    assert_eq!(col_count(&catalog, "sidecars"), 40);

    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].content_hash, "dup-trio");
    assert_eq!(uuid_list(&groups[0].assets), vec!["u00", "u01", "u02"]);
    assert!(groups[0].assets[1].hidden);
    assert_eq!(groups[1].content_hash, "dup-pair");
    assert_eq!(uuid_list(&groups[1].assets), vec!["u03", "u04"]);
    assert!(groups[1].assets[1].is_video);

    let target = groups[0].assets[0].id;
    assert_eq!(catalog.asset_id_by_uuid("u00").unwrap(), Some(target));
    assert!(catalog.remove_asset(target).unwrap());
    assert_eq!(col_count(&catalog, "assets"), 39);
    assert_eq!(col_count(&catalog, "album_assets"), 39);
    assert_eq!(col_count(&catalog, "asset_keywords"), 39);
    assert_eq!(col_count(&catalog, "asset_persons"), 39);
    assert_eq!(col_count(&catalog, "sidecars"), 39);
    assert_eq!(col_count(&catalog, "albums"), 40);
    assert_eq!(col_count(&catalog, "keywords"), 40);
    assert_eq!(col_count(&catalog, "persons"), 40);
    assert!(!catalog.remove_asset(target).unwrap());

    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(uuid_list(&groups[0].assets), vec!["u01", "u02"]);
    assert_eq!(uuid_list(&groups[1].assets), vec!["u03", "u04"]);
    assert!(catalog.albums_of(target).unwrap().is_empty());
    assert!(catalog.keywords_of(target).unwrap().is_empty());
    assert!(catalog.persons_of(target).unwrap().is_empty());
    let remaining = catalog.asset_id_by_uuid("u01").unwrap().unwrap();
    assert_eq!(catalog.albums_of(remaining).unwrap()[0].title, "Album u01");
    assert_eq!(
        catalog.keywords_of(remaining).unwrap(),
        vec!["keyword-u01".to_owned()]
    );
    assert_eq!(catalog.persons_of(remaining).unwrap()[0].name, "Person u01");

    // Reopen again: the deletion survived the checkpoint and the catalog is
    // cold/disk-backed once more.
    drop(catalog);
    let mut catalog = Catalog::open(&path).unwrap();
    for table in [
        "assets",
        "album_assets",
        "asset_keywords",
        "asset_persons",
        "sidecars",
    ] {
        assert!(
            disk_backed(&catalog, table),
            "expected cold table {table} after second reopen"
        );
    }
    assert_eq!(col_count(&catalog, "assets"), 39);
    assert_eq!(col_count(&catalog, "album_assets"), 39);
    assert_eq!(col_count(&catalog, "asset_keywords"), 39);
    assert_eq!(col_count(&catalog, "asset_persons"), 39);
    assert_eq!(col_count(&catalog, "sidecars"), 39);
    assert_eq!(catalog.asset_id_by_uuid("u00").unwrap(), None);
    let all = catalog
        .query(&AssetFilter {
            include_hidden: true,
            limit: None,
            ..AssetFilter::default()
        })
        .unwrap();
    assert_eq!(all.len(), 39);
    assert!(all.iter().all(|asset| asset.uuid != "u00"));
    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(uuid_list(&groups[0].assets), vec!["u01", "u02"]);
    assert_eq!(uuid_list(&groups[1].assets), vec!["u03", "u04"]);
    assert_eq!(catalog.albums_of(remaining).unwrap()[0].title, "Album u01");
    assert_eq!(
        catalog.keywords_of(remaining).unwrap(),
        vec!["keyword-u01".to_owned()]
    );
    assert_eq!(catalog.persons_of(remaining).unwrap()[0].name, "Person u01");
    assert!(catalog.albums_of(target).unwrap().is_empty());

    // Remove a second duplicate on the cold catalog: the trio collapses to a
    // lone copy and disappears from the groups.
    assert!(catalog.remove_asset(remaining).unwrap());
    assert_eq!(col_count(&catalog, "assets"), 38);
    assert_eq!(col_count(&catalog, "album_assets"), 38);
    assert_eq!(col_count(&catalog, "asset_keywords"), 38);
    assert_eq!(col_count(&catalog, "asset_persons"), 38);
    assert_eq!(col_count(&catalog, "sidecars"), 38);
    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].content_hash, "dup-pair");
    assert_eq!(uuid_list(&groups[0].assets), vec!["u03", "u04"]);
    assert!(catalog.albums_of(remaining).unwrap().is_empty());
    let survivor = catalog.asset_id_by_uuid("u02").unwrap().unwrap();
    assert_eq!(catalog.albums_of(survivor).unwrap()[0].title, "Album u02");
    assert_eq!(
        catalog.keywords_of(survivor).unwrap(),
        vec!["keyword-u02".to_owned()]
    );
    assert_eq!(catalog.persons_of(survivor).unwrap()[0].name, "Person u02");

    // A third open proves the second removal persisted too.
    drop(catalog);
    let catalog = Catalog::open(&path).unwrap();
    assert!(disk_backed(&catalog, "assets"));
    assert_eq!(col_count(&catalog, "assets"), 38);
    assert_eq!(col_count(&catalog, "album_assets"), 38);
    assert_eq!(col_count(&catalog, "asset_keywords"), 38);
    assert_eq!(col_count(&catalog, "asset_persons"), 38);
    assert_eq!(col_count(&catalog, "sidecars"), 38);
    assert_eq!(catalog.asset_id_by_uuid("u01").unwrap(), None);
    let groups = catalog.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].content_hash, "dup-pair");
    assert_eq!(uuid_list(&groups[0].assets), vec!["u03", "u04"]);
    assert_eq!(catalog.albums_of(survivor).unwrap()[0].title, "Album u02");
}

#[test]
fn deterministic_link_ids_survive_remove_reimport_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.lin");
    let mut catalog = Catalog::open(&path).unwrap();
    let root = catalog.root(dir.path(), RootKind::Folder).unwrap();
    let mut d1 = draft("u1", "u1.jpg");
    d1.keywords = vec!["apple-tag".to_owned()];
    d1.albums = vec![AlbumDraft {
        uuid: Some("alb1".to_owned()),
        title: "Trip".to_owned(),
        folder_path: "Travel".to_owned(),
    }];
    let d2 = draft("u2", "u2.jpg");
    catalog.apply(root, &[d1, d2]).unwrap();
    let id1 = catalog.asset_id_by_uuid("u1").unwrap().unwrap();
    let id2 = catalog.asset_id_by_uuid("u2").unwrap().unwrap();
    catalog.add_keyword(id1, "user-tag").unwrap();
    catalog.add_album(id1, "Extra", "").unwrap();
    assert!(catalog.remove_asset(id1).unwrap());
    let mut d3 = draft("u3", "u3.jpg");
    d3.keywords = vec!["apple-tag".to_owned()];
    catalog.apply(root, &[d3]).unwrap();
    drop(catalog);

    let mut catalog = Catalog::open(&path).unwrap();
    catalog.add_keyword(id2, "user-tag").unwrap();
    catalog.add_album(id2, "Extra", "").unwrap();
    let id3 = catalog.asset_id_by_uuid("u3").unwrap().unwrap();
    catalog.add_keyword(id3, "user-tag").unwrap();
    assert_eq!(catalog.keywords_of(id2).unwrap(), vec!["user-tag".to_owned()]);
    assert_eq!(
        catalog.keywords_of(id3).unwrap(),
        vec!["apple-tag".to_owned(), "user-tag".to_owned()]
    );
}

#[test]
fn open_recovers_when_meta_collection_has_zero_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.lin");
    let catalog = Catalog::open(&path).unwrap();
    {
        let mut db = catalog.lock_db();
        db.execute("delete meta[id == \"schema_version\"] cas each")
            .unwrap();
    }
    drop(catalog);

    let reopened = Catalog::open(&path).unwrap();
    assert_eq!(reopened.schema_version(), crate::schema::SCHEMA_VERSION);
}

#[test]
fn apply_deduplicates_duplicate_uuids_within_single_batch() {
    let mut catalog = Catalog::open_in_memory().unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();
    let mut first = draft("dup-uuid", "old.jpg");
    first.keywords = vec!["old-kw".to_owned()];
    first.sidecar_path = Some(("old.xmp".to_owned(), "h1".to_owned()));
    let mut second = draft("dup-uuid", "new.jpg");
    second.keywords = vec!["new-kw".to_owned()];
    second.sidecar_path = Some(("new.xmp".to_owned(), "h2".to_owned()));

    let stats = catalog.apply(root, &[first, second]).unwrap();
    assert_eq!(stats.assets, 1);
    assert_eq!(catalog.counts().unwrap().assets, 1);
    let id = catalog.asset_id_by_uuid("dup-uuid").unwrap().unwrap();
    assert_eq!(catalog.keywords_of(id).unwrap(), vec!["new-kw".to_owned()]);
    assert_eq!(catalog.asset_location(id).unwrap().1, PathBuf::from("new.jpg"));
}

#[test]
fn user_album_survives_apple_reimport() {
    let mut catalog = Catalog::open_in_memory().unwrap();
    let root = catalog.root(Path::new("/lib"), RootKind::AppleExport).unwrap();
    let mut d = draft("alb-u1", "a.jpg");
    d.albums = vec![AlbumDraft {
        uuid: Some("apple-alb".to_owned()),
        title: "Old Apple".to_owned(),
        folder_path: "Travel".to_owned(),
    }];
    catalog.apply(root, &[d.clone()]).unwrap();
    let id = catalog.asset_id_by_uuid("alb-u1").unwrap().unwrap();
    catalog.add_album(id, "User Pick", "").unwrap();

    // Re-import without Old Apple: Apple link goes away, user link stays.
    d.albums.clear();
    catalog.apply(root, &[d]).unwrap();
    let titles: Vec<String> = catalog
        .albums_of(id)
        .unwrap()
        .into_iter()
        .map(|a| a.title)
        .collect();
    assert_eq!(titles, vec!["User Pick".to_owned()]);
}

#[test]
fn migrates_v6_catalog_to_v7_album_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.lin");
    {
        let mut db = lin::Db::open_with(
            &path,
            lin::OpenOpts {
                sync: lin::SyncMode::Normal,
                cold: true,
            },
        )
        .unwrap();
        let v6_ddl = crate::schema::DDL.replace(
            "col album_assets { id: id, album_id: i64, asset_id: i64, source: uri }",
            "col album_assets { id: id, album_id: i64, asset_id: i64 }",
        );
        db.execute_batch(&v6_ddl).unwrap();
        db.execute("insert meta { id: \"schema_version\", val: \"6\" }")
            .unwrap();
        db.execute("insert album_assets { id: \"aa-1-1\", album_id: 1, asset_id: 1 }")
            .unwrap();
    }

    let catalog = Catalog::open(&path).unwrap();
    assert_eq!(catalog.schema_version(), crate::schema::SCHEMA_VERSION);
    let mut db = catalog.lock_db();
    if db.store.is_disk_backed("album_assets") {
        db.store.try_promote_disk_col("album_assets").unwrap();
    }
    let row = db.store.get_by_id("album_assets", "aa-1-1").unwrap();
    assert_eq!(row.get("source").and_then(Cell::text), Some("apple"));
}

#[test]
fn relocate_for_capture_year_moves_apple_export_asset_and_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let apple_root = dir.path().join("apple");
    let folder_root = dir.path().join("folder");
    let old_rel = PathBuf::from("2020/2020-05-17/u1_u1.jpg");
    let old_abs = apple_root.join(&old_rel);
    fs::create_dir_all(old_abs.parent().unwrap()).unwrap();
    fs::write(&old_abs, b"photo-bytes").unwrap();
    let old_sidecar = crate::xmp::sidecar_for(&old_abs);
    fs::write(&old_sidecar, b"<x:xmpmeta/>").unwrap();

    let folder_abs = folder_root.join("keep.jpg");
    fs::create_dir_all(&folder_root).unwrap();
    fs::write(&folder_abs, b"folder-bytes").unwrap();

    let mut catalog = Catalog::open_in_memory().unwrap();
    let a_root = catalog.root(&apple_root, RootKind::AppleExport).unwrap();
    let f_root = catalog.root(&folder_root, RootKind::Folder).unwrap();
    let mut d_apple = draft("u1", "2020/2020-05-17/u1_u1.jpg");
    d_apple.sidecar_path = Some((old_sidecar.display().to_string(), "h1".to_owned()));
    catalog.apply(a_root, &[d_apple]).unwrap();
    catalog.apply(f_root, &[draft("u2", "keep.jpg")]).unwrap();

    let a_id = catalog.asset_id_by_uuid("u1").unwrap().unwrap();
    let f_id = catalog.asset_id_by_uuid("u2").unwrap().unwrap();
    catalog.set_year(a_id, Some(2023)).unwrap();
    let moved = catalog.relocate_for_capture_year(a_id).unwrap();
    let expected = PathBuf::from("2023/2023-05-17/u1_u1.jpg");
    assert_eq!(moved, Some(expected.clone()));
    assert!(!old_abs.exists());
    assert!(!old_sidecar.exists());
    assert!(apple_root.join(&expected).is_file());
    assert!(crate::xmp::sidecar_for(&apple_root.join(&expected)).is_file());
    assert_eq!(catalog.asset_location(a_id).unwrap().1, expected);

    // User folder root must never be relocated.
    catalog.set_year(f_id, Some(2024)).unwrap();
    assert_eq!(catalog.relocate_for_capture_year(f_id).unwrap(), None);
    assert!(folder_abs.is_file());
}

#[test]
fn relocate_for_capture_year_refuses_existing_target_and_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let apple_root = dir.path().join("apple");
    let old_rel = PathBuf::from("2020/2020-05-17/u1_u1.jpg");
    let old_abs = apple_root.join(&old_rel);
    fs::create_dir_all(old_abs.parent().unwrap()).unwrap();
    fs::write(&old_abs, b"src-photo").unwrap();
    let old_sidecar = crate::xmp::sidecar_for(&old_abs);
    fs::write(&old_sidecar, b"src-xmp").unwrap();

    let new_rel = PathBuf::from("2023/2023-05-17/u1_u1.jpg");
    let new_abs = apple_root.join(&new_rel);
    fs::create_dir_all(new_abs.parent().unwrap()).unwrap();
    fs::write(&new_abs, b"existing-target").unwrap();

    let mut catalog = Catalog::open_in_memory().unwrap();
    let root_id = catalog.root(&apple_root, RootKind::AppleExport).unwrap();
    let mut d = draft("u1", "2020/2020-05-17/u1_u1.jpg");
    d.sidecar_path = Some((old_sidecar.display().to_string(), "h1".to_owned()));
    catalog.apply(root_id, &[d]).unwrap();
    let a_id = catalog.asset_id_by_uuid("u1").unwrap().unwrap();
    catalog.set_year(a_id, Some(2023)).unwrap();

    // Existing destination photo blocks relocation cleanly.
    assert_eq!(catalog.relocate_for_capture_year(a_id).unwrap(), None);
    assert_eq!(fs::read(&old_abs).unwrap(), b"src-photo");
    assert_eq!(fs::read(&new_abs).unwrap(), b"existing-target");
    assert_eq!(catalog.asset_location(a_id).unwrap().1, old_rel);

    // Existing destination sidecar triggers rollback of asset rename.
    fs::remove_file(&new_abs).unwrap();
    let new_sidecar = crate::xmp::sidecar_for(&new_abs);
    fs::write(&new_sidecar, b"existing-xmp").unwrap();
    assert_eq!(catalog.relocate_for_capture_year(a_id).unwrap(), None);
    assert_eq!(fs::read(&old_abs).unwrap(), b"src-photo");
    assert_eq!(fs::read(&old_sidecar).unwrap(), b"src-xmp");
    assert!(!new_abs.exists());
    assert_eq!(fs::read(&new_sidecar).unwrap(), b"existing-xmp");
    assert_eq!(catalog.asset_location(a_id).unwrap().1, old_rel);
}

#[test]
fn apply_tag_edit_is_atomic_on_validation_error() {
    let mut catalog = Catalog::open_in_memory().unwrap();
    let root_id = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();
    catalog.apply(root_id, &[draft("u1", "a.jpg")]).unwrap();
    let a_id = catalog.asset_id_by_uuid("u1").unwrap().unwrap();
    catalog.set_city(a_id, Some("Tbilisi")).unwrap();
    catalog.add_album(a_id, "Keep", "").unwrap();

    let err = catalog
        .apply_tag_edit(
            a_id,
            &crate::AssetTagEdit {
                year: Some(Some(2024)),
                city: Some(Some("Batumi".to_owned())),
                add_album: Some("ShouldNotExist".to_owned()),
                favorite: Some(true),
                rating: Some(Some(9)),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("outside 1..=5"), "{err}");

    let snap = catalog.tag_snapshot(a_id).unwrap();
    assert_eq!(snap.capture.map(|c| c.local.year), Some(2020));
    assert_eq!(snap.place.city.as_deref(), Some("Tbilisi"));
    assert!(!snap.favorite);
    assert_eq!(snap.rating, None);
    assert_eq!(
        snap.albums.iter().map(|a| a.title.as_str()).collect::<Vec<_>>(),
        vec!["Keep"]
    );
}

#[test]
fn prune_orphans_removes_unreferenced_tags_and_keeps_live_ones() {
    let mut catalog = Catalog::open_in_memory().unwrap();
    let root_id = catalog.root(Path::new("/lib"), RootKind::Folder).unwrap();
    let mut d1 = draft("u1", "a.jpg");
    d1.albums = vec![
        AlbumDraft {
            uuid: None,
            title: "Shared".into(),
            folder_path: String::new(),
        },
        AlbumDraft {
            uuid: None,
            title: "OnlyFirst".into(),
            folder_path: String::new(),
        },
    ];
    d1.keywords = vec!["shared-kw".into(), "only-first-kw".into()];
    d1.persons = vec![
        crate::ingest::PersonDraft {
            uuid: None,
            name: "SharedPerson".into(),
        },
        crate::ingest::PersonDraft {
            uuid: None,
            name: "OnlyFirstPerson".into(),
        },
    ];
    let mut d2 = draft("u2", "b.jpg");
    d2.albums = vec![AlbumDraft {
        uuid: None,
        title: "Shared".into(),
        folder_path: String::new(),
    }];
    d2.keywords = vec!["shared-kw".into()];
    d2.persons = vec![crate::ingest::PersonDraft {
        uuid: None,
        name: "SharedPerson".into(),
    }];
    catalog.apply(root_id, &[d1, d2]).unwrap();
    let a1 = catalog.asset_id_by_uuid("u1").unwrap().unwrap();
    assert!(catalog.remove_asset(a1).unwrap());

    let before = catalog.counts().unwrap();
    assert_eq!((before.albums, before.keywords, before.persons), (2, 2, 2));

    let pruned = catalog.prune_orphans().unwrap();
    assert_eq!(
        pruned,
        crate::OrphanPruneStats {
            albums: 1,
            keywords: 1,
            persons: 1,
        }
    );
    let after = catalog.counts().unwrap();
    assert_eq!((after.albums, after.keywords, after.persons), (1, 1, 1));
    let facets = catalog.facets().unwrap();
    assert_eq!(
        facets.albums.iter().map(|f| f.label.as_str()).collect::<Vec<_>>(),
        vec!["Shared"]
    );
    assert_eq!(
        facets
            .keywords
            .iter()
            .map(|f| f.label.as_str())
            .collect::<Vec<_>>(),
        vec!["shared-kw"]
    );
    assert_eq!(
        facets
            .persons
            .iter()
            .map(|f| f.label.as_str())
            .collect::<Vec<_>>(),
        vec!["SharedPerson"]
    );
    assert_eq!(
        catalog.prune_orphans().unwrap(),
        crate::OrphanPruneStats::default()
    );
}
