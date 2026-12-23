//! Lin catalog schema. Bump [`SCHEMA_VERSION`] and append a migration step in
//! `Catalog::migrate` when a collection or index changes.

pub const SCHEMA_VERSION: u32 = 7;

pub const DDL_V2_VISUAL_HASHES: &str = "\
col visual_hashes {
    id: id,
    asset_id: i64,
    recipe: i64,
    h0: i64,
    h1: i64,
    h2: i64,
    h3: i64,
    variants: uri,
    mean_r: f64,
    mean_g: f64,
    mean_b: f64,
    stddev: f64,
    width: i64,
    height: i64
}
index visual_hashes unique [asset_id]
";

pub const DDL_V3_LOCAL_DEDUP: &str = "\
col local_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    width: i64,
    height: i64,
    pixel_digest: uri,
    features: uri
}
index local_features unique [asset_id]
";

pub const DDL_V4_GRADIENT_DEDUP: &str = "\
col gradient_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    width: i64,
    height: i64,
    features: uri
}
index gradient_features unique [asset_id]
";

pub const DDL_V5_PHASH_DEDUP: &str = "\
col phash_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    phash: i64,
    variants: uri,
    color_sig: uri
}
index phash_features unique [asset_id]
";

pub const DDL_V6_RANK_DEDUP: &str = "\
col rank_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    width: i64,
    height: i64,
    container_digest: uri,
    features: uri
}
index rank_features unique [asset_id]
";

/// Version 1. Every asset belongs to one root (an imported tree on disk);
/// tags carry an explicit `source` column so a re-import can replace Apple's
/// relations without dropping user edits.
pub const DDL: &str = "\
col meta { id: id, val: uri }
col roots { id: id, row_id: i64, path: uri, kind: uri, added_at: uri }
index roots unique [path]

col assets {
    id: id,
    row_id: i64,
    uuid: uri,
    root_id: i64,
    rel_path: uri,
    original_filename: uri,
    content_hash: uri,
    format: uri,
    bytes: i64,
    width: i64,
    height: i64,
    captured_at: uri,
    captured_local: uri,
    tz_offset: i64,
    local_date: uri,
    year: i64,
    month: i64,
    day: i64,
    latitude: f64,
    longitude: f64,
    place_name: uri,
    city: uri,
    state: uri,
    country: uri,
    country_code: uri,
    favorite: bool,
    hidden: bool,
    rating: i64,
    is_video: bool,
    is_live: bool,
    is_edited: bool,
    has_raw: bool,
    uti: uri,
    date_added: uri,
    date_modified: uri,
    imported_at: uri,
    updated_at: uri
}
index assets unique [uuid]
index assets [year]
index assets [city]
index assets [country]
index assets [favorite]

col albums { id: id, row_id: i64, uuid: uri, title: uri, folder_path: uri, first_date: uri, last_date: uri }
index albums [title]

col album_assets { id: id, album_id: i64, asset_id: i64, source: uri }
index album_assets [album_id]
index album_assets [asset_id]

col keywords { id: id, row_id: i64, path: uri }
index keywords unique [path]

col asset_keywords { id: id, asset_id: i64, keyword_id: i64, source: uri }
index asset_keywords [asset_id]
index asset_keywords [keyword_id]

col persons { id: id, row_id: i64, uuid: uri, name: uri }
index persons unique [name]

col asset_persons { id: id, asset_id: i64, person_id: i64, source: uri }
index asset_persons [asset_id]
index asset_persons [person_id]

col sidecars { id: id, asset_id: i64, path: uri, written_at: uri, content_hash: uri }
index sidecars unique [asset_id]

col imports { id: id, started_at: uri, finished_at: uri, source: uri, files_written: i64, files_skipped: i64, stats: uri, status: uri }

col visual_hashes {
    id: id,
    asset_id: i64,
    recipe: i64,
    h0: i64,
    h1: i64,
    h2: i64,
    h3: i64,
    variants: uri,
    mean_r: f64,
    mean_g: f64,
    mean_b: f64,
    stddev: f64,
    width: i64,
    height: i64
}
index visual_hashes unique [asset_id]

col local_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    width: i64,
    height: i64,
    pixel_digest: uri,
    features: uri
}
index local_features unique [asset_id]

col gradient_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    width: i64,
    height: i64,
    features: uri
}
index gradient_features unique [asset_id]

col phash_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    phash: i64,
    variants: uri,
    color_sig: uri
}
index phash_features unique [asset_id]

col rank_features {
    id: id,
    asset_id: i64,
    recipe: i64,
    width: i64,
    height: i64,
    container_digest: uri,
    features: uri
}
index rank_features unique [asset_id]
";
