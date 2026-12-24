//! Paired benchmark comparing the original SQLite catalog implementation
//! against the `lin`-backed `rrrah_catalog::Catalog` on identical 10,000-asset
//! photo library datasets.
//!
//! Run with:
//! `cargo run --manifest-path main/Cargo.toml --release -p rrrah-catalog --example bench_sqlite_vs_lin`
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rrrah_catalog::{
    AssetFilter, AssetRecord, Catalog, Facets, MediaFilter, RootKind, SortOrder,
    date::CaptureTime,
    ingest::{AlbumDraft, AssetDraft, MediaFlags, PersonDraft, PlaceTags},
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value};

const ASSET_COUNT: usize = 10_000;
const WARMUP_ITERS: usize = 3;
const BENCH_ITERS: usize = 15;

const SQLITE_DDL: &str = "\
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS roots (
    id       INTEGER PRIMARY KEY,
    path     TEXT NOT NULL UNIQUE,
    kind     TEXT NOT NULL,
    added_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS assets (
    id              INTEGER PRIMARY KEY,
    uuid            TEXT NOT NULL UNIQUE,
    root_id         INTEGER NOT NULL REFERENCES roots(id) ON DELETE CASCADE,
    rel_path        TEXT NOT NULL,
    original_filename TEXT,
    content_hash    TEXT,
    format          TEXT,
    bytes           INTEGER,
    width           INTEGER,
    height          INTEGER,
    captured_at     TEXT,
    captured_local  TEXT,
    tz_offset       INTEGER,
    local_date      TEXT,
    year            INTEGER,
    month           INTEGER,
    day             INTEGER,
    latitude        REAL,
    longitude       REAL,
    place_name      TEXT,
    city            TEXT,
    state           TEXT,
    country         TEXT,
    country_code    TEXT,
    favorite        INTEGER NOT NULL DEFAULT 0,
    hidden          INTEGER NOT NULL DEFAULT 0,
    rating          INTEGER,
    is_video        INTEGER NOT NULL DEFAULT 0,
    is_live         INTEGER NOT NULL DEFAULT 0,
    is_edited       INTEGER NOT NULL DEFAULT 0,
    has_raw         INTEGER NOT NULL DEFAULT 0,
    uti             TEXT,
    date_added      TEXT,
    date_modified   TEXT,
    imported_at     TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE(root_id, rel_path)
);
CREATE INDEX IF NOT EXISTS assets_year       ON assets(year);
CREATE INDEX IF NOT EXISTS assets_local_date ON assets(local_date);
CREATE INDEX IF NOT EXISTS assets_hash       ON assets(content_hash);
CREATE INDEX IF NOT EXISTS assets_place      ON assets(country, city);
CREATE INDEX IF NOT EXISTS assets_captured   ON assets(captured_at);
CREATE TABLE IF NOT EXISTS albums (
    id          INTEGER PRIMARY KEY,
    uuid        TEXT UNIQUE,
    title       TEXT NOT NULL,
    folder_path TEXT NOT NULL DEFAULT '',
    first_date  TEXT,
    last_date   TEXT,
    UNIQUE(title, folder_path)
);
CREATE TABLE IF NOT EXISTS album_assets (
    album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    PRIMARY KEY (album_id, asset_id)
);
CREATE INDEX IF NOT EXISTS album_assets_asset ON album_assets(asset_id);
CREATE TABLE IF NOT EXISTS keywords (
    id   INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS asset_keywords (
    asset_id   INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    keyword_id INTEGER NOT NULL REFERENCES keywords(id) ON DELETE CASCADE,
    source     TEXT NOT NULL,
    PRIMARY KEY (asset_id, keyword_id)
);
CREATE TABLE IF NOT EXISTS persons (
    id   INTEGER PRIMARY KEY,
    uuid TEXT UNIQUE,
    name TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS asset_persons (
    asset_id  INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    source    TEXT NOT NULL,
    PRIMARY KEY (asset_id, person_id)
);
CREATE TABLE IF NOT EXISTS sidecars (
    asset_id     INTEGER PRIMARY KEY REFERENCES assets(id) ON DELETE CASCADE,
    path         TEXT NOT NULL,
    written_at   TEXT NOT NULL,
    content_hash TEXT NOT NULL
);
";

struct SqliteCatalog {
    conn: Connection,
}

impl SqliteCatalog {
    fn open(path: &Path) -> Self {
        let conn = Connection::open(path).unwrap();
        Self::configure(&conn);
        Self { conn }
    }

    fn open_in_memory() -> Self {
        let conn = Connection::open_in_memory().unwrap();
        Self::configure(&conn);
        Self { conn }
    }

    fn configure(conn: &Connection) {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;",
        )
        .unwrap();
        let ver: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        if ver == 0 {
            conn.execute_batch(SQLITE_DDL).unwrap();
            conn.execute_batch("PRAGMA user_version=1;").unwrap();
        }
    }

    fn root(&self, path: &Path) -> i64 {
        let display = path.to_string_lossy().into_owned();
        self.conn
            .execute(
                "INSERT INTO roots(path, kind, added_at) VALUES (?1, 'apple_export', '2026-12-14T00:00:00Z')
                 ON CONFLICT(path) DO UPDATE SET kind=excluded.kind",
                params![display],
            )
            .unwrap();
        self.conn
            .query_row("SELECT id FROM roots WHERE path = ?1", params![display], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn apply(&mut self, root_id: i64, drafts: &[AssetDraft]) {
        let now = "2026-12-14T00:00:00Z";
        let tx = self.conn.transaction().unwrap();
        for draft in drafts {
            let rel_path = draft.rel_path.to_string_lossy().into_owned();
            let (utc, capture_local, offset, local_date, year, month, day) = match &draft.capture {
                Some(c) => (
                    Some(c.utc_iso()),
                    Some(c.local_iso()),
                    Some(i64::from(c.offset_seconds)),
                    Some(c.local_date_iso()),
                    Some(i64::from(c.local.year)),
                    Some(i64::from(c.local.month)),
                    Some(i64::from(c.local.day)),
                ),
                None => (None, None, None, None, None, None, None),
            };
            let (lat, lon) = match draft.gps {
                Some((a, b)) => (Some(a), Some(b)),
                None => (None, None),
            };
            let bytes = draft.bytes.map(|v| i64::try_from(v).unwrap_or(i64::MAX));
            tx.execute(
                "INSERT INTO assets(
                    uuid, root_id, rel_path, original_filename, content_hash, format, bytes, width, height,
                    captured_at, captured_local, tz_offset, local_date, year, month, day, latitude, longitude,
                    place_name, city, state, country, country_code, favorite, hidden, rating,
                    is_video, is_live, is_edited, has_raw, uti, date_added, date_modified,
                    imported_at, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                    ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?34
                 )
                 ON CONFLICT(uuid) DO UPDATE SET
                    root_id=excluded.root_id, rel_path=excluded.rel_path, updated_at=excluded.updated_at",
                params![
                    draft.uuid,
                    root_id,
                    rel_path,
                    draft.original_filename,
                    draft.content_hash,
                    draft.format,
                    bytes,
                    draft.width.map(i64::from),
                    draft.height.map(i64::from),
                    utc,
                    capture_local,
                    offset,
                    local_date,
                    year,
                    month,
                    day,
                    lat,
                    lon,
                    draft.place.name,
                    draft.place.city,
                    draft.place.state,
                    draft.place.country,
                    draft.place.country_code,
                    i64::from(draft.favorite),
                    i64::from(draft.hidden),
                    draft.rating.map(i64::from),
                    i64::from(draft.media.is_video),
                    i64::from(draft.media.is_live),
                    i64::from(draft.media.is_edited),
                    i64::from(draft.media.has_raw),
                    draft.uti,
                    draft.date_added,
                    draft.date_modified,
                    now,
                ],
            )
            .unwrap();
            let asset_id: i64 = tx
                .query_row(
                    "SELECT id FROM assets WHERE uuid = ?1",
                    params![draft.uuid],
                    |r| r.get(0),
                )
                .unwrap();
            for album in &draft.albums {
                let existing: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM albums WHERE title = ?1 AND folder_path = ?2",
                        params![album.title, album.folder_path],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap();
                let album_id = if let Some(id) = existing {
                    id
                } else {
                    tx.execute(
                        "INSERT INTO albums(uuid, title, folder_path) VALUES (?1, ?2, ?3)",
                        params![album.uuid, album.title, album.folder_path],
                    )
                    .unwrap();
                    tx.last_insert_rowid()
                };
                tx.execute(
                    "INSERT OR IGNORE INTO album_assets(album_id, asset_id) VALUES (?1, ?2)",
                    params![album_id, asset_id],
                )
                .unwrap();
            }
            for kw in &draft.keywords {
                tx.execute("INSERT OR IGNORE INTO keywords(path) VALUES (?1)", params![kw])
                    .unwrap();
                let kw_id: i64 = tx
                    .query_row("SELECT id FROM keywords WHERE path = ?1", params![kw], |r| {
                        r.get(0)
                    })
                    .unwrap();
                tx.execute(
                    "INSERT OR IGNORE INTO asset_keywords(asset_id, keyword_id, source) VALUES (?1, ?2, 'apple')",
                    params![asset_id, kw_id],
                )
                .unwrap();
            }
            for person in &draft.persons {
                let existing: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM persons WHERE name = ?1",
                        params![person.name],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap();
                let p_id = if let Some(id) = existing {
                    id
                } else {
                    tx.execute(
                        "INSERT INTO persons(uuid, name) VALUES (?1, ?2)",
                        params![person.uuid, person.name],
                    )
                    .unwrap();
                    tx.last_insert_rowid()
                };
                tx.execute(
                    "INSERT OR IGNORE INTO asset_persons(asset_id, person_id, source) VALUES (?1, ?2, 'apple')",
                    params![asset_id, p_id],
                )
                .unwrap();
            }
        }
        tx.commit().unwrap();
    }

    fn where_clause(filter: &AssetFilter) -> (String, Vec<Value>) {
        let mut clauses: Vec<&str> = Vec::new();
        let mut values: Vec<Value> = Vec::new();
        if !filter.include_hidden {
            clauses.push("a.hidden = 0");
        }
        if let Some(year) = filter.year {
            clauses.push("a.year = ?");
            values.push(Value::Integer(i64::from(year)));
        }
        if let Some(album) = &filter.album {
            clauses.push(
                "EXISTS (SELECT 1 FROM album_assets aa JOIN albums al ON al.id = aa.album_id
                         WHERE aa.asset_id = a.id AND al.title = ?)",
            );
            values.push(Value::Text(album.clone()));
        }
        if let Some(person) = &filter.person {
            clauses.push(
                "EXISTS (SELECT 1 FROM asset_persons ap JOIN persons p ON p.id = ap.person_id
                         WHERE ap.asset_id = a.id AND p.name = ?)",
            );
            values.push(Value::Text(person.clone()));
        }
        if let Some(keyword) = &filter.keyword {
            clauses.push(
                "EXISTS (SELECT 1 FROM asset_keywords ak JOIN keywords k ON k.id = ak.keyword_id
                         WHERE ak.asset_id = a.id AND k.path = ?)",
            );
            values.push(Value::Text(keyword.clone()));
        }
        if let Some(country) = &filter.country {
            clauses.push("a.country = ?");
            values.push(Value::Text(country.clone()));
        }
        if let Some(city) = &filter.city {
            clauses.push("a.city = ?");
            values.push(Value::Text(city.clone()));
        }
        if let Some(fav) = filter.favorite {
            clauses.push(if fav { "a.favorite = 1" } else { "a.favorite = 0" });
        }
        match filter.media {
            MediaFilter::Any => {}
            MediaFilter::Photos => clauses.push("a.is_video = 0"),
            MediaFilter::Videos => clauses.push("a.is_video = 1"),
        }
        if clauses.is_empty() {
            (String::new(), values)
        } else {
            (format!("WHERE {}", clauses.join(" AND ")), values)
        }
    }

    fn query(&self, filter: &AssetFilter) -> Vec<AssetRecord> {
        let (clause, mut values) = Self::where_clause(filter);
        let order = match filter.sort {
            SortOrder::CapturedNewestFirst => "ORDER BY a.captured_at IS NULL, a.captured_at DESC, a.id DESC",
            SortOrder::CapturedOldestFirst => "ORDER BY a.captured_at IS NULL, a.captured_at ASC, a.id ASC",
            SortOrder::AddedNewestFirst => "ORDER BY a.date_added IS NULL, a.date_added DESC, a.id DESC",
            SortOrder::PathAscending => "ORDER BY a.rel_path ASC",
        };
        let mut sql = format!(
            "SELECT a.id, a.uuid, a.rel_path, a.original_filename, a.captured_at,
                    a.captured_local, a.local_date, a.year, a.latitude, a.longitude, a.place_name,
                    a.city, a.state, a.country, a.country_code, a.favorite, a.hidden, a.rating,
                    a.is_video, a.is_live, a.content_hash, a.bytes, a.root_id, a.width, a.height
             FROM assets a {clause} {order}"
        );
        if let Some(limit) = filter.limit {
            sql.push_str(" LIMIT ? OFFSET ?");
            values.push(Value::Integer(i64::from(limit)));
            values.push(Value::Integer(i64::from(filter.offset)));
        }
        let mut stmt = self.conn.prepare(&sql).unwrap();
        let rows = stmt
            .query_map(params_from_iter(values), |row| {
                let rating: Option<i64> = row.get(17)?;
                let bytes: Option<i64> = row.get(21)?;
                let width: Option<i64> = row.get(23)?;
                let height: Option<i64> = row.get(24)?;
                Ok(AssetRecord {
                    id: row.get(0)?,
                    root_id: row.get(22)?,
                    uuid: row.get(1)?,
                    rel_path: row.get(2)?,
                    original_filename: row.get(3)?,
                    captured_at: row.get(4)?,
                    captured_local: row.get(5)?,
                    local_date: row.get(6)?,
                    year: row.get(7)?,
                    latitude: row.get(8)?,
                    longitude: row.get(9)?,
                    place_name: row.get(10)?,
                    city: row.get(11)?,
                    state: row.get(12)?,
                    country: row.get(13)?,
                    country_code: row.get(14)?,
                    favorite: row.get::<_, i64>(15)? != 0,
                    hidden: row.get::<_, i64>(16)? != 0,
                    rating: rating.and_then(|v| u8::try_from(v).ok()),
                    is_video: row.get::<_, i64>(18)? != 0,
                    is_live: row.get::<_, i64>(19)? != 0,
                    content_hash: row.get(20)?,
                    bytes: bytes.and_then(|v| u64::try_from(v).ok()),
                    width: width.and_then(|v| u32::try_from(v).ok()).filter(|&n| n > 0),
                    height: height.and_then(|v| u32::try_from(v).ok()).filter(|&n| n > 0),
                })
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn count(&self, filter: &AssetFilter) -> u64 {
        let (clause, values) = Self::where_clause(filter);
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT COUNT(*) FROM assets a {clause}"))
            .unwrap();
        let n: i64 = stmt.query_row(params_from_iter(values), |r| r.get(0)).unwrap();
        u64::try_from(n).unwrap_or(0)
    }

    fn facets(&self) -> Facets {
        let fq = |sql: &str| -> Vec<rrrah_catalog::FacetValue> {
            let mut stmt = self.conn.prepare(sql).unwrap();
            stmt.query_map([], |r| {
                let count: i64 = r.get(1)?;
                Ok(rrrah_catalog::FacetValue {
                    label: r.get(0)?,
                    count: u64::try_from(count).unwrap_or(0),
                })
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
        };
        Facets {
            years: fq("SELECT CAST(year AS TEXT), COUNT(*) FROM assets
                 WHERE hidden = 0 AND year IS NOT NULL GROUP BY year ORDER BY year DESC"),
            albums: fq("SELECT al.title, COUNT(*) FROM albums al
                 JOIN album_assets aa ON aa.album_id = al.id GROUP BY al.id ORDER BY al.title"),
            persons: fq("SELECT p.name, COUNT(*) FROM persons p
                 JOIN asset_persons ap ON ap.person_id = p.id
                 GROUP BY p.id ORDER BY COUNT(*) DESC, p.name LIMIT 1000"),
            countries: fq("SELECT country, COUNT(*) FROM assets
                 WHERE hidden = 0 AND country IS NOT NULL AND country <> ''
                 GROUP BY country ORDER BY COUNT(*) DESC, country"),
            cities: fq("SELECT city, COUNT(*) FROM assets
                 WHERE hidden = 0 AND city IS NOT NULL AND city <> ''
                 GROUP BY city ORDER BY COUNT(*) DESC, city LIMIT 1000"),
            keywords: fq("SELECT k.path, COUNT(*) FROM keywords k
                 JOIN asset_keywords ak ON ak.keyword_id = k.id
                 GROUP BY k.id ORDER BY COUNT(*) DESC, k.path LIMIT 1000"),
        }
    }

    fn set_rating(&mut self, asset_id: i64, rating: u8) {
        self.conn
            .execute(
                "UPDATE assets SET rating = ?1, updated_at = '2026-12-14T00:00:01Z' WHERE id = ?2",
                params![i64::from(rating), asset_id],
            )
            .unwrap();
    }

    fn add_keyword(&mut self, asset_id: i64, kw: &str) {
        let tx = self.conn.transaction().unwrap();
        tx.execute("INSERT OR IGNORE INTO keywords(path) VALUES (?1)", params![kw])
            .unwrap();
        let kw_id: i64 = tx
            .query_row("SELECT id FROM keywords WHERE path = ?1", params![kw], |r| {
                r.get(0)
            })
            .unwrap();
        tx.execute(
            "INSERT OR IGNORE INTO asset_keywords(asset_id, keyword_id, source) VALUES (?1, ?2, 'user')",
            params![asset_id, kw_id],
        )
        .unwrap();
        tx.commit().unwrap();
    }
}

fn generate_drafts(n: usize) -> Vec<AssetDraft> {
    let cities = [
        ("Tbilisi", "Georgia", "GE", 41.69, 44.80),
        ("Batumi", "Georgia", "GE", 41.64, 41.63),
        ("Tokyo", "Japan", "JP", 35.68, 139.76),
        ("Kyoto", "Japan", "JP", 35.01, 135.76),
        ("Paris", "France", "FR", 48.85, 2.35),
        ("Berlin", "Germany", "DE", 52.52, 13.40),
        ("Lisbon", "Portugal", "PT", 38.72, -9.13),
        ("Yerevan", "Armenia", "AM", 40.18, 44.51),
    ];
    let albums = [
        ("Summer Trip", "Travel"),
        ("Winter Alps", "Travel"),
        ("Family Weekend", "Family"),
        ("Street Night", "Photo"),
        ("Portraits", "Photo"),
        ("Architecture", ""),
        ("Food", ""),
        ("Mountains", "Travel"),
        ("Beach", "Travel"),
        ("City Walk", ""),
    ];
    let keywords = [
        "landscape",
        "portrait",
        "street",
        "night",
        "sunset",
        "mountain",
        "sea",
        "architecture",
        "food",
        "cat",
        "film",
        "raw",
        "bw",
        "hdr",
        "macro",
        "travel",
        "hike",
        "snow",
        "spring",
        "autumn",
    ];
    let persons = ["Ana", "Giorgi", "Nino", "Levan", "Masha", "Alex"];

    (0..n)
        .map(|i| {
            let year = 2016 + (i % 10) as i32;
            let month = 1 + (i % 12) as u32;
            let day = 1 + (i % 28) as u32;
            let hour = (i % 24) as u32;
            let minute = (i % 60) as u32;
            let sec = ((i * 7) % 60) as u32;
            let iso = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{sec:02}+04:00");
            let (city, country, code, lat, lon) = cities[i % cities.len()];
            let (alb_title, alb_folder) = albums[i % albums.len()];
            let kw1 = keywords[i % keywords.len()];
            let kw2 = keywords[(i * 3 + 5) % keywords.len()];
            let mut kws = vec![kw1.to_owned()];
            if kw2 != kw1 {
                kws.push(kw2.to_owned());
            }
            let pers = if i % 3 == 0 {
                vec![PersonDraft {
                    uuid: Some(format!("p-{}", i % persons.len())),
                    name: persons[i % persons.len()].to_owned(),
                }]
            } else {
                Vec::new()
            };
            AssetDraft {
                uuid: format!("uuid-{i:06}"),
                rel_path: PathBuf::from(format!("{year:04}/{year:04}-{month:02}-{day:02}/IMG_{i:06}.JPG")),
                original_filename: format!("IMG_{i:06}.JPG"),
                content_hash: Some(format!("{i:064x}")),
                bytes: Some(4_000_000 + (i as u64 * 123)),
                format: Some("jpeg".to_owned()),
                width: Some(6000),
                height: Some(4000),
                capture: CaptureTime::parse(&iso, None),
                gps: if i % 5 != 0 { Some((lat, lon)) } else { None },
                place: PlaceTags {
                    name: Some(city.to_owned()),
                    city: Some(city.to_owned()),
                    state: None,
                    country: Some(country.to_owned()),
                    country_code: Some(code.to_owned()),
                },
                favorite: i % 7 == 0,
                hidden: i % 50 == 0,
                rating: if i % 4 == 0 { Some(1 + (i % 5) as u8) } else { None },
                media: MediaFlags {
                    is_video: i % 20 == 0,
                    is_live: i % 15 == 0,
                    is_edited: i % 8 == 0,
                    has_raw: i % 6 == 0,
                },
                uti: Some("public.jpeg".to_owned()),
                date_added: Some("2026-01-01T00:00:00Z".to_owned()),
                date_modified: None,
                albums: vec![AlbumDraft {
                    uuid: Some(format!("alb-{}", i % albums.len())),
                    title: alb_title.to_owned(),
                    folder_path: alb_folder.to_owned(),
                }],
                keywords: kws,
                persons: pers,
                sidecar_path: None,
            }
        })
        .collect()
}

fn median_ms(mut samples: Vec<Duration>) -> f64 {
    samples.sort();
    let mid = samples.len() / 2;
    samples[mid].as_secs_f64() * 1000.0
}

fn bench<F: FnMut()>(warmups: usize, iters: usize, mut f: F) -> f64 {
    for _ in 0..warmups {
        f();
    }
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        times.push(t0.elapsed());
    }
    median_ms(times)
}

fn verify_parity(sq: &SqliteCatalog, ln: &Catalog) {
    let filters = [
        (
            "all limit 200",
            AssetFilter {
                limit: Some(200),
                ..AssetFilter::default()
            },
        ),
        (
            "year=2022",
            AssetFilter {
                year: Some(2022),
                ..AssetFilter::default()
            },
        ),
        (
            "city=Tbilisi",
            AssetFilter {
                city: Some("Tbilisi".into()),
                ..AssetFilter::default()
            },
        ),
        (
            "keyword=landscape",
            AssetFilter {
                keyword: Some("landscape".into()),
                ..AssetFilter::default()
            },
        ),
        (
            "album=Summer Trip",
            AssetFilter {
                album: Some("Summer Trip".into()),
                ..AssetFilter::default()
            },
        ),
        (
            "favorite=true",
            AssetFilter {
                favorite: Some(true),
                ..AssetFilter::default()
            },
        ),
    ];
    for (name, filter) in &filters {
        let s_rows = sq.query(filter);
        let l_rows = ln.query(filter).unwrap();
        assert_eq!(
            s_rows.len(),
            l_rows.len(),
            "query count mismatch for {name}: sqlite={} lin={}",
            s_rows.len(),
            l_rows.len()
        );
        let s_uuids: Vec<&str> = s_rows.iter().map(|r| r.uuid.as_str()).collect();
        let l_uuids: Vec<&str> = l_rows.iter().map(|r| r.uuid.as_str()).collect();
        assert_eq!(s_uuids, l_uuids, "query order/items mismatch for {name}");
        assert_eq!(
            sq.count(filter),
            ln.count(filter).unwrap(),
            "count mismatch for {name}"
        );
    }
    let s_facets = sq.facets();
    let l_facets = ln.facets().unwrap();
    assert_eq!(s_facets, l_facets, "facets parity mismatch");
    println!("Parity verified: 100% identical query results, counts, and facets for {ASSET_COUNT} assets.");
}

fn main() {
    let drafts = generate_drafts(ASSET_COUNT);
    let tmp = tempfile::tempdir().unwrap();
    let lib_dir = tmp.path().join("library");

    // 1. In-memory bulk ingest
    let sq_ingest_mem = bench(1, 3, || {
        let mut sq = SqliteCatalog::open_in_memory();
        let root = sq.root(&lib_dir);
        sq.apply(root, &drafts);
    });
    let ln_ingest_mem = bench(1, 3, || {
        let mut ln = Catalog::open_in_memory().unwrap();
        let root = ln.root(&lib_dir, RootKind::AppleExport).unwrap();
        ln.apply(root, &drafts).unwrap();
    });

    // 2. Durable on-disk bulk ingest
    let mut disk_round = 0usize;
    let sq_ingest_disk = bench(1, 3, || {
        disk_round += 1;
        let path = tmp.path().join(format!("sq-{disk_round}.sqlite"));
        let mut sq = SqliteCatalog::open(&path);
        let root = sq.root(&lib_dir);
        sq.apply(root, &drafts);
    });
    let mut ln_disk_round = 0usize;
    let ln_ingest_disk = bench(1, 3, || {
        ln_disk_round += 1;
        let path = tmp.path().join(format!("ln-{ln_disk_round}.lin"));
        let mut ln = Catalog::open(&path).unwrap();
        let root = ln.root(&lib_dir, RootKind::AppleExport).unwrap();
        ln.apply(root, &drafts).unwrap();
    });

    // Build durable instances for read/mutation/reopen benchmarks
    let sq_path = tmp.path().join("main.sqlite");
    let mut sq = SqliteCatalog::open(&sq_path);
    let s_root = sq.root(&lib_dir);
    sq.apply(s_root, &drafts);

    let ln_path = tmp.path().join("main.lin");
    let mut ln = Catalog::open(&ln_path).unwrap();
    let l_root = ln.root(&lib_dir, RootKind::AppleExport).unwrap();
    ln.apply(l_root, &drafts).unwrap();

    verify_parity(&sq, &ln);

    let f_all_200 = AssetFilter {
        limit: Some(200),
        ..AssetFilter::default()
    };
    let f_year = AssetFilter {
        year: Some(2022),
        ..AssetFilter::default()
    };
    let f_city = AssetFilter {
        city: Some("Tbilisi".into()),
        ..AssetFilter::default()
    };
    let f_kw = AssetFilter {
        keyword: Some("landscape".into()),
        ..AssetFilter::default()
    };
    let f_album = AssetFilter {
        album: Some("Summer Trip".into()),
        ..AssetFilter::default()
    };
    let f_fav = AssetFilter {
        favorite: Some(true),
        ..AssetFilter::default()
    };

    let results = [
        ("Bulk ingest 10k (in-memory)", sq_ingest_mem, ln_ingest_mem),
        ("Bulk ingest 10k (durable disk)", sq_ingest_disk, ln_ingest_disk),
        (
            "Query all (sorted, limit 200)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.query(&f_all_200));
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.query(&f_all_200).unwrap());
            }),
        ),
        (
            "Query by year (year=2022)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.query(&f_year));
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.query(&f_year).unwrap());
            }),
        ),
        (
            "Query by city (Tbilisi)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.query(&f_city));
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.query(&f_city).unwrap());
            }),
        ),
        (
            "Query by keyword (landscape)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.query(&f_kw));
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.query(&f_kw).unwrap());
            }),
        ),
        (
            "Query by album (Summer Trip)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.query(&f_album));
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.query(&f_album).unwrap());
            }),
        ),
        (
            "Query favorites",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.query(&f_fav));
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.query(&f_fav).unwrap());
            }),
        ),
        (
            "Count (keyword=landscape)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.count(&f_kw));
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.count(&f_kw).unwrap());
            }),
        ),
        (
            "Full facets() (6 facets)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(sq.facets());
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                std::hint::black_box(ln.facets().unwrap());
            }),
        ),
        (
            "Mutate set_rating (durable)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                sq.set_rating(1, 5);
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                ln.set_rating(1, Some(5)).unwrap();
            }),
        ),
        (
            "Mutate add_keyword (durable)",
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                sq.add_keyword(1, "bench-tag");
            }),
            bench(WARMUP_ITERS, BENCH_ITERS, || {
                ln.add_keyword(1, "bench-tag").unwrap();
            }),
        ),
    ];
    drop(sq);
    drop(ln);
    let bench_reopen =
        |warmups: usize, iters: usize, mut f: Box<dyn FnMut() -> Box<dyn std::any::Any>>| -> f64 {
            for _ in 0..warmups {
                drop(f());
            }
            let mut times = Vec::with_capacity(iters);
            for _ in 0..iters {
                let t0 = Instant::now();
                let guard = f();
                times.push(t0.elapsed());
                drop(guard);
            }
            median_ms(times)
        };
    let reopen_sq = bench_reopen(
        1,
        5,
        Box::new(|| {
            let c = SqliteCatalog::open(&sq_path);
            std::hint::black_box(c.facets());
            Box::new(c)
        }),
    );
    let reopen_ln = bench_reopen(
        1,
        5,
        Box::new(|| {
            let c = Catalog::open(&ln_path).unwrap();
            std::hint::black_box(c.facets().unwrap());
            Box::new(c)
        }),
    );

    println!();
    println!(
        "{:<34} | {:>10} | {:>10} | {:>9}",
        "Benchmark (p50, 10k assets)", "SQLite ms", "Lin ms", "Speedup"
    );
    println!("{:-<34}-+-{:-<10}-+-{:-<10}-+-{:-<9}", "", "", "", "");
    for (label, sq_ms, ln_ms) in results {
        let ratio = sq_ms / ln_ms;
        println!("{label:<34} | {sq_ms:>10.3} | {ln_ms:>10.3} | {ratio:>8.2}x");
    }
    println!(
        "{:<34} | {reopen_sq:>10.3} | {reopen_ln:>10.3} | {:>8.2}x",
        "Reopen disk + facets()",
        reopen_sq / reopen_ln
    );
}
