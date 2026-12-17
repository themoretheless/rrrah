//! Lin-backed catalog: schema migration, root registration, batched upsert,
//! hybrid cold/mmap persistence, and non-blocking background warming.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicI64, Ordering},
    },
};

use lin::{
    Cell, Db, OpenOpts, RecordBatch, Row, SyncMode,
    ast::{CmpOp, Field, Pred, Record, Stmt, Value},
    index::LiveIndex,
};

use crate::{
    date::{CaptureTime, utc_now_iso},
    error::{CatalogError, io_error},
    ingest::{AlbumDraft, AssetDraft, PersonDraft, PlaceTags},
    schema::{
        DDL, DDL_V2_VISUAL_HASHES, DDL_V3_LOCAL_DEDUP, DDL_V4_GRADIENT_DEDUP, DDL_V5_PHASH_DEDUP,
        DDL_V6_RANK_DEDUP, SCHEMA_VERSION,
    },
    tags::AssetTags,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    AppleExport,
    Folder,
}

impl RootKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppleExport => "apple_export",
            Self::Folder => "folder",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub assets: u64,
    pub albums: u64,
    pub keywords: u64,
    pub persons: u64,
    pub roots: u64,
}

/// One registered library root: a directory the catalog paths are relative to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootInfo {
    pub id: i64,
    pub path: PathBuf,
    pub kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApplyStats {
    pub assets: u64,
}

#[derive(Debug)]
struct IdCounters {
    roots: AtomicI64,
    assets: AtomicI64,
    albums: AtomicI64,
    keywords: AtomicI64,
    persons: AtomicI64,
    links: AtomicI64,
}

impl IdCounters {
    fn from_db(db: &mut Db) -> Self {
        let max_id = |db: &mut Db, col: &str| -> i64 {
            if db.store.is_disk_backed(col) {
                if let Ok(batch) = db.run_batch(&format!("{col} | {{ row_id }} | take all"))
                    && let Some((vals, valid)) = batch.cols.first().and_then(|c| c.as_i64())
                {
                    return vals
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| valid.is_valid(*i))
                        .map(|(_, &v)| v)
                        .max()
                        .unwrap_or(0);
                }
                return db.store.get_col_count(col) as i64;
            }
            let rows = db.store.collection(col);
            let Some(first) = rows.first() else {
                return 0;
            };
            if let Some(shape) = first.shape_arc().cloned()
                && let Some(slot) = shape.position("row_id")
            {
                return rows
                    .iter()
                    .filter_map(|r| {
                        if r.shape_arc().is_some_and(|s| Arc::ptr_eq(s, &shape)) {
                            r.cells().get(slot).and_then(Cell::as_int)
                        } else {
                            r.get("row_id").and_then(Cell::as_int)
                        }
                    })
                    .max()
                    .unwrap_or(0);
            }
            rows.iter()
                .filter_map(|r| r.get("row_id").and_then(Cell::as_int))
                .max()
                .unwrap_or(0)
        };
        let roots = max_id(db, "roots");
        let assets = max_id(db, "assets");
        let albums = max_id(db, "albums");
        let keywords = max_id(db, "keywords");
        let persons = max_id(db, "persons");
        let max_link = ["album_assets", "asset_keywords", "asset_persons", "sidecars"]
            .into_iter()
            .map(|col| db.store.get_col_count(col) as i64)
            .sum::<i64>();
        Self {
            roots: AtomicI64::new(roots),
            assets: AtomicI64::new(assets),
            albums: AtomicI64::new(albums),
            keywords: AtomicI64::new(keywords),
            persons: AtomicI64::new(persons),
            links: AtomicI64::new(max_link),
        }
    }

    fn next_root(&self) -> i64 {
        self.roots.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn next_asset(&self) -> i64 {
        self.assets.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn next_album(&self) -> i64 {
        self.albums.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn next_keyword(&self) -> i64 {
        self.keywords.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn next_person(&self) -> i64 {
        self.persons.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn next_link(&self) -> i64 {
        self.links.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[derive(Clone)]
pub struct Catalog {
    pub(crate) db: Arc<Mutex<Db>>,
    path: PathBuf,
    counters: Arc<IdCounters>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("path", &self.path)
            .field("counters", &self.counters)
            .finish_non_exhaustive()
    }
}

impl Catalog {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, CatalogError> {
        let path = path.as_ref().to_owned();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|error| io_error("create catalog directory", parent, error))?;
        }
        let mut db = if path.is_file() {
            Db::import_backup(&path)?
        } else {
            Db::open_with(
                &path,
                OpenOpts {
                    sync: SyncMode::Normal,
                    cold: true,
                },
            )?
        };
        Self::migrate(&mut db)?;
        let counters = Arc::new(IdCounters::from_db(&mut db));
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            path,
            counters,
        })
    }

    pub fn open_in_memory() -> Result<Self, CatalogError> {
        let mut db = Db::empty();
        Self::migrate(&mut db)?;
        let counters = Arc::new(IdCounters::from_db(&mut db));
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            path: PathBuf::from(":memory:"),
            counters,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn lock_db(&self) -> MutexGuard<'_, Db> {
        self.db.lock().expect("catalog mutex poisoned")
    }

    /// Spawns a low-priority background thread that progressively warms cold
    /// `mmap`-backed collections into RAM without blocking startup or queries.
    /// Stops early if the [`Catalog`] is dropped.
    pub fn warm_in_background(&self) {
        let weak = Arc::downgrade(&self.db);
        let _ = std::thread::Builder::new()
            .name("rrrah-catalog-warm".to_owned())
            .spawn(move || {
                const TABLES: [&str; 14] = [
                    "roots",
                    "albums",
                    "keywords",
                    "persons",
                    "album_assets",
                    "asset_keywords",
                    "asset_persons",
                    "sidecars",
                    "visual_hashes",
                    "local_features",
                    "gradient_features",
                    "phash_features",
                    "rank_features",
                    "assets",
                ];
                for table in TABLES {
                    let Some(arc) = weak.upgrade() else {
                        return;
                    };
                    if let Ok(mut db) = arc.lock()
                        && db.store.is_disk_backed(table)
                    {
                        let _ = db.store.try_promote_disk_col(table);
                    }
                    drop(arc);
                    std::thread::yield_now();
                }
            });
    }

    fn migrate(db: &mut Db) -> Result<(), CatalogError> {
        if db.catalog.collection("meta").is_none() {
            db.execute_batch(DDL)?;
            db.execute(&format!(
                "insert meta {{ id: \"schema_version\", val: \"{SCHEMA_VERSION}\" }}"
            ))?;
            return Ok(());
        }
        let found = get_row_by_id(db, "meta", "schema_version")
            .and_then(|row| row.get("val").and_then(Cell::text).map(str::to_owned))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        if found > SCHEMA_VERSION {
            return Err(CatalogError::SchemaTooNew {
                found,
                supported: SCHEMA_VERSION,
            });
        }
        if found < 2 {
            if db.catalog.collection("visual_hashes").is_none() {
                db.execute_batch(DDL_V2_VISUAL_HASHES)?;
            }
        }
        if found < 3 {
            if db.catalog.collection("local_features").is_none() {
                db.execute_batch(DDL_V3_LOCAL_DEDUP)?;
            }
        }
        if found < 4 {
            if db.catalog.collection("gradient_features").is_none() {
                db.execute_batch(DDL_V4_GRADIENT_DEDUP)?;
            }
        }
        if found < 5 {
            if db.catalog.collection("phash_features").is_none() {
                db.execute_batch(DDL_V5_PHASH_DEDUP)?;
            }
        }
        if found < 6 {
            if db.catalog.collection("rank_features").is_none() {
                db.execute_batch(DDL_V6_RANK_DEDUP)?;
            }
        }
        if found < SCHEMA_VERSION {
            db.execute(&format!(
                "update meta[id == \"schema_version\"] cas each {{ val: \"{SCHEMA_VERSION}\" }}"
            ))?;
        }
        Ok(())
    }

    #[must_use]
    pub fn schema_version(&self) -> u32 {
        let mut db = self.lock_db();
        get_row_by_id(&mut db, "meta", "schema_version")
            .and_then(|row| row.get("val").and_then(Cell::text).map(str::to_owned))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    }

    pub fn root(&self, path: &Path, kind: RootKind) -> Result<i64, CatalogError> {
        let display = path.to_string_lossy().into_owned();
        let mut db = self.lock_db();
        if db.store.is_disk_backed("roots") {
            let _ = db.store.try_promote_disk_col("roots");
        }
        if let Some(existing) = db
            .store
            .collection("roots")
            .iter()
            .find(|r| r.get("path").and_then(Cell::text) == Some(display.as_str()))
        {
            let row_id = existing.get("row_id").and_then(Cell::as_int).unwrap_or(0);
            let id = existing
                .get("id")
                .and_then(Cell::text)
                .map(str::to_owned)
                .unwrap_or_else(|| row_id.to_string());
            db.execute(&format!(
                "update roots[id == {}] cas each {{ kind: {} }}",
                lin_str(&id),
                lin_str(kind.as_str())
            ))?;
            return Ok(row_id);
        }
        let row_id = self.counters.next_root();
        let now = utc_now_iso();
        db.execute(&format!(
            "insert roots {{ id: {}, row_id: {row_id}, path: {}, kind: {}, added_at: {} }}",
            lin_str(&row_id.to_string()),
            lin_str(&display),
            lin_str(kind.as_str()),
            lin_str(&now)
        ))?;
        Ok(row_id)
    }

    pub fn counts(&self) -> Result<Counts, CatalogError> {
        let db = self.lock_db();
        Ok(Counts {
            assets: db.store.get_col_count("assets") as u64,
            albums: db.store.get_col_count("albums") as u64,
            keywords: db.store.get_col_count("keywords") as u64,
            persons: db.store.get_col_count("persons") as u64,
            roots: db.store.get_col_count("roots") as u64,
        })
    }

    pub fn roots(&self) -> Result<Vec<RootInfo>, CatalogError> {
        let mut db = self.lock_db();
        let rows: Vec<Row> = if db.store.is_disk_backed("roots") {
            db.run("roots | take all")?.into_rows()
        } else {
            db.store.collection("roots").to_vec()
        };
        let mut roots: Vec<RootInfo> = rows
            .iter()
            .filter_map(|row| {
                let id = row.get("row_id").and_then(Cell::as_int)?;
                let path = row.get("path").and_then(Cell::text)?;
                let kind = row.get("kind").and_then(Cell::text)?;
                Some(RootInfo {
                    id,
                    path: PathBuf::from(path),
                    kind: kind.to_owned(),
                })
            })
            .collect();
        roots.sort_by_key(|r| r.id);
        Ok(roots)
    }

    /// Look up the numeric asset ID for a UUID.
    pub fn asset_id_by_uuid(&self, uuid: &str) -> Result<Option<i64>, CatalogError> {
        let mut db = self.lock_db();
        if db.store.is_disk_backed("assets") {
            let batch = db.run_batch(&format!(
                "assets | uuid == {} | {{ row_id }} | take 1",
                lin_str(uuid)
            ))?;
            return Ok(batch
                .cols
                .first()
                .and_then(|c| c.as_i64())
                .and_then(|(vals, valid)| (!vals.is_empty() && valid.is_valid(0)).then_some(vals[0])));
        }
        Ok(db
            .store
            .collection("assets")
            .iter()
            .find(|r| r.get("uuid").and_then(Cell::text) == Some(uuid))
            .and_then(|r| r.get("row_id").and_then(Cell::as_int)))
    }

    pub(crate) fn existing_uuids_for_root(&self, root_id: i64) -> Result<HashSet<String>, CatalogError> {
        let mut db = self.lock_db();
        let mut out = HashSet::new();
        if db.store.is_disk_backed("assets") {
            let batch = db.run_batch(&format!("assets | root_id == {root_id} | {{ uuid }} | take all"))?;
            if let Some(col) = batch.cols.first() {
                for i in 0..batch.n() {
                    if let Some(uuid) = col.text_at(i) {
                        out.insert(uuid.to_owned());
                    }
                }
            }
            return Ok(out);
        }
        for row in db.store.collection("assets") {
            if row.get("root_id").and_then(Cell::as_int) == Some(root_id)
                && let Some(uuid) = row.get("uuid").and_then(Cell::text)
            {
                out.insert(uuid.to_owned());
            }
        }
        Ok(out)
    }

    /// Stored BLAKE3 content hash for an asset, if recorded.
    pub fn content_hash_of(&self, asset_id: i64) -> Result<Option<String>, CatalogError> {
        let mut db = self.lock_db();
        Ok(get_row_by_id(&mut db, "assets", &asset_id.to_string())
            .and_then(|r| cell_opt_str(r.get("content_hash"))))
    }

    /// Absolute root and relative path of one asset.
    pub fn asset_location(&self, asset_id: i64) -> Result<(PathBuf, PathBuf), CatalogError> {
        let mut db = self.lock_db();
        let id_str = asset_id.to_string();
        let asset = get_row_by_id(&mut db, "assets", &id_str)
            .ok_or_else(|| CatalogError::Invalid(format!("asset {asset_id} not found")))?;
        let root_id = asset
            .get("root_id")
            .and_then(Cell::as_int)
            .ok_or_else(|| CatalogError::Invalid(format!("asset {asset_id} missing root_id")))?;
        let rel_path = asset
            .get("rel_path")
            .and_then(Cell::text)
            .map(str::to_owned)
            .ok_or_else(|| CatalogError::Invalid(format!("asset {asset_id} missing rel_path")))?;
        let root_row = get_row_by_id(&mut db, "roots", &root_id.to_string())
            .ok_or_else(|| CatalogError::Invalid(format!("root {root_id} not found")))?;
        let root = root_row
            .get("path")
            .and_then(Cell::text)
            .ok_or_else(|| CatalogError::Invalid(format!("root {root_id} missing path")))?;
        Ok((PathBuf::from(root), PathBuf::from(rel_path)))
    }

    /// Everything the XMP projection needs for one asset.
    pub fn tag_snapshot(&self, asset_id: i64) -> Result<AssetTags, CatalogError> {
        let mut db = self.lock_db();
        let asset = get_row_by_id(&mut db, "assets", &asset_id.to_string())
            .ok_or_else(|| CatalogError::Invalid(format!("asset {asset_id} not found")))?;
        let captured_local = cell_opt_str(asset.get("captured_local"));
        let tz_offset = asset.get("tz_offset").and_then(Cell::as_int);
        let latitude = asset.get("latitude").and_then(Cell::as_f64);
        let longitude = asset.get("longitude").and_then(Cell::as_f64);
        let place_name = cell_opt_str(asset.get("place_name"));
        let city = cell_opt_str(asset.get("city"));
        let state = cell_opt_str(asset.get("state"));
        let country = cell_opt_str(asset.get("country"));
        let country_code = cell_opt_str(asset.get("country_code"));
        let favorite = cell_bool(asset.get("favorite"));
        let rating = asset
            .get("rating")
            .and_then(Cell::as_int)
            .and_then(|v| u8::try_from(v).ok());

        let capture = captured_local
            .as_deref()
            .and_then(|text| CaptureTime::parse(text, tz_offset));
        let gps = match (latitude, longitude) {
            (Some(lat), Some(lon)) => Some((lat, lon)),
            _ => None,
        };
        let albums = albums_of_locked(&mut db, asset_id)?;
        let keywords = keywords_of_locked(&mut db, asset_id)?;
        let persons = persons_of_locked(&mut db, asset_id)?;
        Ok(AssetTags {
            capture,
            gps,
            place: PlaceTags {
                name: place_name,
                city,
                state,
                country,
                country_code,
            },
            albums,
            keywords,
            persons,
            favorite,
            rating,
        })
    }

    pub fn albums_of(&self, asset_id: i64) -> Result<Vec<AlbumDraft>, CatalogError> {
        let mut db = self.lock_db();
        albums_of_locked(&mut db, asset_id)
    }

    pub fn keywords_of(&self, asset_id: i64) -> Result<Vec<String>, CatalogError> {
        let mut db = self.lock_db();
        keywords_of_locked(&mut db, asset_id)
    }

    pub fn persons_of(&self, asset_id: i64) -> Result<Vec<PersonDraft>, CatalogError> {
        let mut db = self.lock_db();
        persons_of_locked(&mut db, asset_id)
    }

    /// Sets the capture year while keeping month/day/time/offset; `None`
    /// clears the capture date entirely.
    pub fn set_year(&mut self, asset_id: i64, year: Option<i32>) -> Result<(), CatalogError> {
        let snapshot = self.tag_snapshot(asset_id)?;
        let capture =
            match year {
                None => None,
                Some(year) => {
                    if !(1..=9999).contains(&year) {
                        return Err(CatalogError::Invalid(format!("year {year} is outside 1..=9999")));
                    }
                    match snapshot.capture {
                        Some(capture) => Some(capture.with_year(year).ok_or_else(|| {
                            CatalogError::Invalid(format!("year {year} cannot be applied"))
                        })?),
                        None => Some(
                            CaptureTime::parse(&format!("{year:04}-01-01"), Some(0))
                                .ok_or_else(|| CatalogError::Invalid(format!("year {year} is not a date")))?,
                        ),
                    }
                }
            };
        let now = utc_now_iso();
        let id_str = asset_id.to_string();
        let mut db = self.lock_db();
        let fields = match &capture {
            Some(capture) => vec![
                ("captured_at".to_owned(), val_str(&capture.utc_iso())),
                ("captured_local".to_owned(), val_str(&capture.local_iso())),
                (
                    "tz_offset".to_owned(),
                    Value::Int(i64::from(capture.offset_seconds)),
                ),
                ("local_date".to_owned(), val_str(&capture.local_date_iso())),
                ("year".to_owned(), Value::Int(i64::from(capture.local.year))),
                ("month".to_owned(), Value::Int(i64::from(capture.local.month))),
                ("day".to_owned(), Value::Int(i64::from(capture.local.day))),
                ("updated_at".to_owned(), val_str(&now)),
            ],
            None => vec![
                ("captured_at".to_owned(), val_null()),
                ("captured_local".to_owned(), val_null()),
                ("tz_offset".to_owned(), val_null()),
                ("local_date".to_owned(), val_null()),
                ("year".to_owned(), val_null()),
                ("month".to_owned(), val_null()),
                ("day".to_owned(), val_null()),
                ("updated_at".to_owned(), val_str(&now)),
            ],
        };
        update_asset_fields(&mut db, asset_id, &id_str, fields)
    }

    pub fn set_city(&mut self, asset_id: i64, city: Option<&str>) -> Result<(), CatalogError> {
        let value = city.map(str::trim).filter(|v| !v.is_empty());
        let id_str = asset_id.to_string();
        let now = utc_now_iso();
        let mut db = self.lock_db();
        let fields = vec![
            ("city".to_owned(), value.map_or_else(val_null, val_str)),
            ("updated_at".to_owned(), val_str(&now)),
        ];
        update_asset_fields(&mut db, asset_id, &id_str, fields)
    }

    pub fn add_album(&mut self, asset_id: i64, title: &str, folder_path: &str) -> Result<i64, CatalogError> {
        let title = title.trim();
        if title.is_empty() {
            return Err(CatalogError::Invalid("album title is empty".to_owned()));
        }
        let folder_path = folder_path.trim().trim_matches('/');
        let id_str = asset_id.to_string();
        let mut db = self.lock_db();
        if db.store.is_disk_backed("albums") {
            db.store.try_promote_disk_col("albums")?;
        }
        if db.store.is_disk_backed("album_assets") {
            db.store.try_promote_disk_col("album_assets")?;
        }
        let existing_album_id = db
            .store
            .indexes
            .get("albums[title]")
            .and_then(|idx| {
                idx.forward
                    .get(&LiveIndex::single_cell_key(&Cell::from_text(title)))
            })
            .and_then(|postings| {
                let albums = db.store.collection("albums");
                let mut found = None;
                postings.for_each_ordered(false, |i| {
                    if let Some(r) = albums.get(i)
                        && r.get("folder_path").and_then(Cell::text).unwrap_or("") == folder_path
                    {
                        found = r.get("row_id").and_then(Cell::as_int);
                        return false;
                    }
                    true
                });
                found
            });
        if let Some(album_id) = existing_album_id {
            let mut already_linked = false;
            if let Some(postings) = db
                .store
                .indexes
                .get("album_assets[asset_id]")
                .and_then(|idx| idx.forward.get(&LiveIndex::single_cell_key(&Cell::Int(asset_id))))
            {
                let links = db.store.collection("album_assets");
                postings.for_each_ordered(false, |i| {
                    if links
                        .get(i)
                        .and_then(|r| r.get("album_id"))
                        .and_then(Cell::as_int)
                        == Some(album_id)
                    {
                        already_linked = true;
                        return false;
                    }
                    true
                });
            }
            if already_linked {
                return Ok(album_id);
            }
        }
        update_asset_fields(
            &mut db,
            asset_id,
            &id_str,
            vec![("updated_at".to_owned(), val_str(&utc_now_iso()))],
        )?;
        let album_id = match existing_album_id {
            Some(id) => id,
            None => {
                let new_id = self.counters.next_album();
                insert_record(
                    &mut db,
                    "albums",
                    vec![
                        ("id".to_owned(), val_str(&new_id.to_string())),
                        ("row_id".to_owned(), Value::Int(new_id)),
                        ("title".to_owned(), val_str(title)),
                        ("folder_path".to_owned(), val_str(folder_path)),
                    ],
                )?;
                new_id
            }
        };
        let link_id = self.counters.next_link();
        insert_record(
            &mut db,
            "album_assets",
            vec![
                ("id".to_owned(), val_str(&format!("aa-{link_id}"))),
                ("album_id".to_owned(), Value::Int(album_id)),
                ("asset_id".to_owned(), Value::Int(asset_id)),
            ],
        )?;
        Ok(album_id)
    }

    pub fn add_keyword(&mut self, asset_id: i64, keyword: &str) -> Result<(), CatalogError> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(CatalogError::Invalid("keyword is empty".to_owned()));
        }
        let id_str = asset_id.to_string();
        let mut db = self.lock_db();
        if db.store.is_disk_backed("keywords") {
            db.store.try_promote_disk_col("keywords")?;
        }
        if db.store.is_disk_backed("asset_keywords") {
            db.store.try_promote_disk_col("asset_keywords")?;
        }
        let existing_kw_id = db
            .store
            .indexes
            .get("keywords[path]")
            .and_then(|idx| {
                idx.forward
                    .get(&LiveIndex::single_cell_key(&Cell::from_text(keyword)))
            })
            .and_then(|postings| {
                let keywords = db.store.collection("keywords");
                let mut found = None;
                postings.for_each_ordered(false, |i| {
                    found = keywords
                        .get(i)
                        .and_then(|r| r.get("row_id"))
                        .and_then(Cell::as_int);
                    false
                });
                found
            });
        if let Some(keyword_id) = existing_kw_id {
            let mut already_linked = false;
            if let Some(postings) = db
                .store
                .indexes
                .get("asset_keywords[asset_id]")
                .and_then(|idx| idx.forward.get(&LiveIndex::single_cell_key(&Cell::Int(asset_id))))
            {
                let links = db.store.collection("asset_keywords");
                postings.for_each_ordered(false, |i| {
                    if links
                        .get(i)
                        .and_then(|r| r.get("keyword_id"))
                        .and_then(Cell::as_int)
                        == Some(keyword_id)
                    {
                        already_linked = true;
                        return false;
                    }
                    true
                });
            }
            if already_linked {
                return Ok(());
            }
        }
        update_asset_fields(
            &mut db,
            asset_id,
            &id_str,
            vec![("updated_at".to_owned(), val_str(&utc_now_iso()))],
        )?;
        let keyword_id = match existing_kw_id {
            Some(id) => id,
            None => {
                let new_id = self.counters.next_keyword();
                insert_record(
                    &mut db,
                    "keywords",
                    vec![
                        ("id".to_owned(), val_str(&new_id.to_string())),
                        ("row_id".to_owned(), Value::Int(new_id)),
                        ("path".to_owned(), val_str(keyword)),
                    ],
                )?;
                new_id
            }
        };
        let link_id = self.counters.next_link();
        insert_record(
            &mut db,
            "asset_keywords",
            vec![
                ("id".to_owned(), val_str(&format!("ak-{link_id}"))),
                ("asset_id".to_owned(), Value::Int(asset_id)),
                ("keyword_id".to_owned(), Value::Int(keyword_id)),
                ("source".to_owned(), val_str("user")),
            ],
        )?;
        Ok(())
    }

    pub fn set_favorite(&mut self, asset_id: i64, favorite: bool) -> Result<(), CatalogError> {
        let id_str = asset_id.to_string();
        let mut db = self.lock_db();
        update_asset_fields(
            &mut db,
            asset_id,
            &id_str,
            vec![
                ("favorite".to_owned(), Value::Bool(favorite)),
                ("updated_at".to_owned(), val_str(&utc_now_iso())),
            ],
        )
    }

    /// Re-hashes the asset after its bytes changed (embedded metadata edits),
    /// so the catalog identity keeps matching the file on disk.
    pub fn refresh_content_hash(&mut self, asset_id: i64) -> Result<String, CatalogError> {
        let (root, rel_path) = self.asset_location(asset_id)?;
        let hash = hash_path(&root.join(rel_path))?;
        let id_str = asset_id.to_string();
        let mut db = self.lock_db();
        update_asset_fields(
            &mut db,
            asset_id,
            &id_str,
            vec![
                ("content_hash".to_owned(), val_str(&hash)),
                ("updated_at".to_owned(), val_str(&utc_now_iso())),
            ],
        )?;
        Ok(hash)
    }

    pub fn set_content_hashes(&mut self, updates: &[(i64, String)]) -> Result<usize, CatalogError> {
        if updates.is_empty() {
            return Ok(0);
        }
        let now = utc_now_iso();
        let mut db = self.lock_db();
        for (asset_id, hash) in updates {
            let id_str = asset_id.to_string();
            update_asset_fields(
                &mut db,
                *asset_id,
                &id_str,
                vec![
                    ("content_hash".to_owned(), val_str(hash)),
                    ("updated_at".to_owned(), val_str(&now)),
                ],
            )?;
        }
        Ok(updates.len())
    }

    pub fn set_rating(&mut self, asset_id: i64, rating: Option<u8>) -> Result<(), CatalogError> {
        if let Some(rating) = rating
            && !(1..=5).contains(&rating)
        {
            return Err(CatalogError::Invalid(format!("rating {rating} is outside 1..=5")));
        }
        let id_str = asset_id.to_string();
        let mut db = self.lock_db();
        let rating_val = match rating {
            Some(r) => Value::Int(i64::from(r)),
            None => val_null(),
        };
        update_asset_fields(
            &mut db,
            asset_id,
            &id_str,
            vec![
                ("rating".to_owned(), rating_val),
                ("updated_at".to_owned(), val_str(&utc_now_iso())),
            ],
        )
    }

    /// Removes one asset and every relation that points at it.
    ///
    /// Deletes the `assets` row plus all rows for that asset in `album_assets`,
    /// `asset_keywords`, `asset_persons` and `sidecars` (all sources, not only
    /// Apple's). Album, keyword and person rows themselves are left in place as
    /// orphans, matching a re-import. Nothing on disk is touched.
    ///
    /// Returns `Ok(false)` when no asset with `asset_id` exists.
    pub fn remove_asset(&mut self, asset_id: i64) -> Result<bool, CatalogError> {
        let mut db = self.lock_db();
        for col in [
            "assets",
            "album_assets",
            "asset_keywords",
            "asset_persons",
            "sidecars",
            "visual_hashes",
            "local_features",
            "gradient_features",
            "phash_features",
            "rank_features",
        ] {
            if db.store.is_disk_backed(col) {
                db.store.try_promote_disk_col(col)?;
            }
        }
        let id_str = asset_id.to_string();
        if db.store.get_by_id("assets", &id_str).is_none() {
            return Ok(false);
        }
        db.execute(&format!("delete assets[id == {}] cas each", lin_str(&id_str)))?;
        for table in [
            "album_assets",
            "asset_keywords",
            "asset_persons",
            "sidecars",
            "visual_hashes",
            "local_features",
            "gradient_features",
            "phash_features",
            "rank_features",
        ] {
            let has_links = db
                .store
                .collection(table)
                .iter()
                .any(|row| row.get("asset_id").and_then(Cell::as_int) == Some(asset_id));
            if has_links {
                db.execute(&format!("delete {table}[asset_id == {asset_id}] cas each"))?;
            }
        }
        Ok(true)
    }

    /// Exports a portable snapshot backup file to `target`.
    pub fn export_backup(&self, target: &Path) -> Result<(), CatalogError> {
        let mut db = self.lock_db();
        db.export_backup(target)?;
        Ok(())
    }

    /// Replaces everything the importer owns for one asset in batched writes.
    /// Relations with `source = 'apple'` are cleared first on re-import so
    /// removed albums, keywords and people disappear, while `source = 'user'`
    /// rows survive.
    pub fn apply(&mut self, root_id: i64, drafts: &[AssetDraft]) -> Result<ApplyStats, CatalogError> {
        if drafts.is_empty() {
            return Ok(ApplyStats::default());
        }
        let now = utc_now_iso();
        let mut db = self.lock_db();

        for col in [
            "assets",
            "albums",
            "keywords",
            "persons",
            "album_assets",
            "asset_keywords",
            "asset_persons",
            "sidecars",
        ] {
            if db.store.is_disk_backed(col) {
                db.store.try_promote_disk_col(col)?;
            }
        }

        // Index existing entities once so bulk ingest is O(N) with zero per-row queries.
        let mut existing_assets: HashMap<String, i64> = HashMap::new();
        for row in db.store.collection("assets") {
            if let (Some(uuid), Some(row_id)) = (
                row.get("uuid").and_then(Cell::text),
                row.get("row_id").and_then(Cell::as_int),
            ) {
                existing_assets.insert(uuid.to_owned(), row_id);
            }
        }

        let mut album_by_uuid: HashMap<String, i64> = HashMap::new();
        let mut album_by_key: HashMap<(String, String), i64> = HashMap::new();
        for row in db.store.collection("albums") {
            if let Some(row_id) = row.get("row_id").and_then(Cell::as_int) {
                if let Some(u) = row.get("uuid").and_then(Cell::text) {
                    album_by_uuid.insert(u.to_owned(), row_id);
                }
                if let Some(t) = row.get("title").and_then(Cell::text) {
                    let f = row.get("folder_path").and_then(Cell::text).unwrap_or("");
                    album_by_key.insert((t.to_owned(), f.to_owned()), row_id);
                }
            }
        }

        let mut keyword_by_path: HashMap<String, i64> = HashMap::new();
        for row in db.store.collection("keywords") {
            if let (Some(p), Some(row_id)) = (
                row.get("path").and_then(Cell::text),
                row.get("row_id").and_then(Cell::as_int),
            ) {
                keyword_by_path.insert(p.to_owned(), row_id);
            }
        }

        let mut person_by_uuid: HashMap<String, i64> = HashMap::new();
        let mut person_by_name: HashMap<String, i64> = HashMap::new();
        for row in db.store.collection("persons") {
            if let Some(row_id) = row.get("row_id").and_then(Cell::as_int) {
                if let Some(u) = row.get("uuid").and_then(Cell::text) {
                    person_by_uuid.insert(u.to_owned(), row_id);
                }
                if let Some(n) = row.get("name").and_then(Cell::text) {
                    person_by_name.insert(n.to_owned(), row_id);
                }
            }
        }

        let mut existing_album_links: HashSet<(i64, i64)> = HashSet::new();
        let mut existing_kw_links: HashSet<(i64, i64)> = HashSet::new();
        let mut existing_person_links: HashSet<(i64, i64)> = HashSet::new();

        // Check if any draft updates an existing asset; if so, remove old apple links/rows.
        let mut update_ids: HashSet<i64> = HashSet::new();
        for draft in drafts {
            if let Some(&id) = existing_assets.get(&draft.uuid) {
                update_ids.insert(id);
            }
        }
        if !update_ids.is_empty() {
            let has_aa: HashSet<i64> = db
                .store
                .collection("album_assets")
                .iter()
                .filter_map(|r| r.get("asset_id").and_then(Cell::as_int))
                .collect();
            let has_ak: HashSet<i64> = db
                .store
                .collection("asset_keywords")
                .iter()
                .filter(|r| r.get("source").and_then(Cell::text) == Some("apple"))
                .filter_map(|r| r.get("asset_id").and_then(Cell::as_int))
                .collect();
            let has_ap: HashSet<i64> = db
                .store
                .collection("asset_persons")
                .iter()
                .filter(|r| r.get("source").and_then(Cell::text) == Some("apple"))
                .filter_map(|r| r.get("asset_id").and_then(Cell::as_int))
                .collect();
            let has_sc: HashSet<i64> = db
                .store
                .collection("sidecars")
                .iter()
                .filter_map(|r| r.get("asset_id").and_then(Cell::as_int))
                .collect();

            for &id in &update_ids {
                let id_str = id.to_string();
                db.execute(&format!("delete assets[id == {}] cas each", lin_str(&id_str)))?;
                if has_aa.contains(&id) {
                    db.execute(&format!("delete album_assets[asset_id == {id}] cas each"))?;
                }
                if has_ak.contains(&id) {
                    db.execute(&format!(
                        "delete asset_keywords[asset_id == {id} and source == \"apple\"] cas each"
                    ))?;
                }
                if has_ap.contains(&id) {
                    db.execute(&format!(
                        "delete asset_persons[asset_id == {id} and source == \"apple\"] cas each"
                    ))?;
                }
                if has_sc.contains(&id) {
                    db.execute(&format!("delete sidecars[asset_id == {id}] cas each"))?;
                }
            }
            for row in db.store.collection("asset_keywords") {
                if let (Some(a), Some(k)) = (
                    row.get("asset_id").and_then(Cell::as_int),
                    row.get("keyword_id").and_then(Cell::as_int),
                ) && update_ids.contains(&a)
                {
                    existing_kw_links.insert((a, k));
                }
            }
            for row in db.store.collection("asset_persons") {
                if let (Some(a), Some(p)) = (
                    row.get("asset_id").and_then(Cell::as_int),
                    row.get("person_id").and_then(Cell::as_int),
                ) && update_ids.contains(&a)
                {
                    existing_person_links.insert((a, p));
                }
            }
        }

        let asset_cols: Arc<[String]> = [
            "id",
            "row_id",
            "uuid",
            "root_id",
            "rel_path",
            "original_filename",
            "content_hash",
            "format",
            "bytes",
            "width",
            "height",
            "captured_at",
            "captured_local",
            "tz_offset",
            "local_date",
            "year",
            "month",
            "day",
            "latitude",
            "longitude",
            "place_name",
            "city",
            "state",
            "country",
            "country_code",
            "favorite",
            "hidden",
            "rating",
            "is_video",
            "is_live",
            "is_edited",
            "has_raw",
            "uti",
            "date_added",
            "date_modified",
            "imported_at",
            "updated_at",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into();

        let album_cols: Arc<[String]> = ["id", "row_id", "uuid", "title", "folder_path"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into();
        let album_asset_cols: Arc<[String]> = ["id", "album_id", "asset_id"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into();
        let keyword_cols: Arc<[String]> = ["id", "row_id", "path"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into();
        let asset_kw_cols: Arc<[String]> = ["id", "asset_id", "keyword_id", "source"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into();
        let person_cols: Arc<[String]> = ["id", "row_id", "uuid", "name"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into();
        let asset_person_cols: Arc<[String]> = ["id", "asset_id", "person_id", "source"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into();
        let sidecar_cols: Arc<[String]> = ["id", "asset_id", "path", "written_at", "content_hash"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .into();

        let mut assets_batch = RecordBatch::with_capacity(asset_cols, drafts.len());
        let mut albums_batch = RecordBatch::empty(album_cols);
        let mut album_assets_batch = RecordBatch::with_capacity(album_asset_cols, drafts.len());
        let mut keywords_batch = RecordBatch::empty(keyword_cols);
        let mut asset_kw_batch = RecordBatch::with_capacity(asset_kw_cols, drafts.len() * 2);
        let mut persons_batch = RecordBatch::empty(person_cols);
        let mut asset_person_batch = RecordBatch::with_capacity(asset_person_cols, drafts.len());
        let mut sidecar_batch = RecordBatch::empty(sidecar_cols);

        let now_cell = Cell::from_text(&now);
        let apple_cell = Cell::from_text("apple");
        let mut stats = ApplyStats::default();

        for draft in drafts {
            let asset_id = match existing_assets.get(&draft.uuid) {
                Some(&id) => id,
                None => {
                    let id = self.counters.next_asset();
                    existing_assets.insert(draft.uuid.clone(), id);
                    id
                }
            };
            stats.assets += 1;

            let rel_path = draft.rel_path.to_string_lossy().into_owned();
            let (utc, capture_local, offset, local_date, year, month, day) = match &draft.capture {
                Some(capture) => (
                    Cell::from_text(capture.utc_iso()),
                    Cell::from_text(capture.local_iso()),
                    Cell::Int(i64::from(capture.offset_seconds)),
                    Cell::from_text(capture.local_date_iso()),
                    Cell::Int(i64::from(capture.local.year)),
                    Cell::Int(i64::from(capture.local.month)),
                    Cell::Int(i64::from(capture.local.day)),
                ),
                None => (
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                    Cell::Null,
                ),
            };
            let (lat, lon) = match draft.gps {
                Some((a, b)) => (Cell::Float(a), Cell::Float(b)),
                None => (Cell::Null, Cell::Null),
            };
            let bytes = draft
                .bytes
                .map_or(Cell::Null, |v| Cell::Int(i64::try_from(v).unwrap_or(i64::MAX)));

            assets_batch.push_cells([
                Cell::from_text(asset_id.to_string()),
                Cell::Int(asset_id),
                Cell::from_text(&draft.uuid),
                Cell::Int(root_id),
                Cell::from_text(rel_path),
                Cell::from_text(&draft.original_filename),
                opt_text_cell(draft.content_hash.as_deref()),
                opt_text_cell(draft.format.as_deref()),
                bytes,
                draft.width.map_or(Cell::Null, |v| Cell::Int(i64::from(v))),
                draft.height.map_or(Cell::Null, |v| Cell::Int(i64::from(v))),
                utc,
                capture_local,
                offset,
                local_date,
                year,
                month,
                day,
                lat,
                lon,
                opt_text_cell(draft.place.name.as_deref()),
                opt_text_cell(draft.place.city.as_deref()),
                opt_text_cell(draft.place.state.as_deref()),
                opt_text_cell(draft.place.country.as_deref()),
                opt_text_cell(draft.place.country_code.as_deref()),
                Cell::Bool(draft.favorite),
                Cell::Bool(draft.hidden),
                draft.rating.map_or(Cell::Null, |v| Cell::Int(i64::from(v))),
                Cell::Bool(draft.media.is_video),
                Cell::Bool(draft.media.is_live),
                Cell::Bool(draft.media.is_edited),
                Cell::Bool(draft.media.has_raw),
                opt_text_cell(draft.uti.as_deref()),
                opt_text_cell(draft.date_added.as_deref()),
                opt_text_cell(draft.date_modified.as_deref()),
                now_cell.clone(),
                now_cell.clone(),
            ]);

            for album in &draft.albums {
                let album_id = if let Some(uuid) = &album.uuid
                    && let Some(&id) = album_by_uuid.get(uuid)
                {
                    id
                } else if let Some(&id) = album_by_key.get(&(album.title.clone(), album.folder_path.clone()))
                {
                    id
                } else {
                    let id = self.counters.next_album();
                    if let Some(uuid) = &album.uuid {
                        album_by_uuid.insert(uuid.clone(), id);
                    }
                    album_by_key.insert((album.title.clone(), album.folder_path.clone()), id);
                    albums_batch.push_cells([
                        Cell::from_text(id.to_string()),
                        Cell::Int(id),
                        opt_text_cell(album.uuid.as_deref()),
                        Cell::from_text(&album.title),
                        Cell::from_text(&album.folder_path),
                    ]);
                    id
                };
                if existing_album_links.insert((album_id, asset_id)) {
                    let link_id = self.counters.next_link();
                    album_assets_batch.push_cells([
                        Cell::from_text(format!("aa-{link_id}")),
                        Cell::Int(album_id),
                        Cell::Int(asset_id),
                    ]);
                }
            }

            for kw in &draft.keywords {
                let kw_id = if let Some(&id) = keyword_by_path.get(kw) {
                    id
                } else {
                    let id = self.counters.next_keyword();
                    keyword_by_path.insert(kw.clone(), id);
                    keywords_batch.push_cells([
                        Cell::from_text(id.to_string()),
                        Cell::Int(id),
                        Cell::from_text(kw),
                    ]);
                    id
                };
                if existing_kw_links.insert((asset_id, kw_id)) {
                    let link_id = self.counters.next_link();
                    asset_kw_batch.push_cells([
                        Cell::from_text(format!("ak-{link_id}")),
                        Cell::Int(asset_id),
                        Cell::Int(kw_id),
                        apple_cell.clone(),
                    ]);
                }
            }

            for person in &draft.persons {
                let person_id = if let Some(uuid) = &person.uuid
                    && let Some(&id) = person_by_uuid.get(uuid)
                {
                    id
                } else if let Some(&id) = person_by_name.get(&person.name) {
                    id
                } else {
                    let id = self.counters.next_person();
                    if let Some(uuid) = &person.uuid {
                        person_by_uuid.insert(uuid.clone(), id);
                    }
                    person_by_name.insert(person.name.clone(), id);
                    persons_batch.push_cells([
                        Cell::from_text(id.to_string()),
                        Cell::Int(id),
                        opt_text_cell(person.uuid.as_deref()),
                        Cell::from_text(&person.name),
                    ]);
                    id
                };
                if existing_person_links.insert((asset_id, person_id)) {
                    let link_id = self.counters.next_link();
                    asset_person_batch.push_cells([
                        Cell::from_text(format!("ap-{link_id}")),
                        Cell::Int(asset_id),
                        Cell::Int(person_id),
                        apple_cell.clone(),
                    ]);
                }
            }

            if let Some(sidecar) = &draft.sidecar_path {
                sidecar_batch.push_cells([
                    Cell::from_text(format!("sc-{asset_id}")),
                    Cell::Int(asset_id),
                    Cell::from_text(&sidecar.0),
                    now_cell.clone(),
                    Cell::from_text(&sidecar.1),
                ]);
            }
        }

        if !albums_batch.is_empty() {
            db.insert_batch("albums", &albums_batch)?;
        }
        if !keywords_batch.is_empty() {
            db.insert_batch("keywords", &keywords_batch)?;
        }
        if !persons_batch.is_empty() {
            db.insert_batch("persons", &persons_batch)?;
        }
        if !assets_batch.is_empty() {
            db.insert_batch("assets", &assets_batch)?;
        }
        if !album_assets_batch.is_empty() {
            db.insert_batch("album_assets", &album_assets_batch)?;
        }
        if !asset_kw_batch.is_empty() {
            db.insert_batch("asset_keywords", &asset_kw_batch)?;
        }
        if !asset_person_batch.is_empty() {
            db.insert_batch("asset_persons", &asset_person_batch)?;
        }
        if !sidecar_batch.is_empty() {
            db.insert_batch("sidecars", &sidecar_batch)?;
        }

        Ok(stats)
    }
}

pub(crate) fn get_row_by_id(db: &mut Db, col: &str, id: &str) -> Option<Row> {
    if !db.store.is_disk_backed(col) {
        return db.store.get_by_id(col, id).cloned();
    }
    db.run(&format!("{col} | id == {} | take 1", lin_str(id)))
        .ok()
        .and_then(|h| h.into_rows().into_iter().next())
}

#[inline]
pub(crate) fn val_str(s: &str) -> Value {
    Value::String(Arc::from(s))
}

#[inline]
fn val_null() -> Value {
    Value::Name("null".to_owned())
}

fn insert_record(db: &mut Db, collection: &str, fields: Vec<(String, Value)>) -> Result<(), CatalogError> {
    db.run_stmt(Stmt::Insert {
        collection: collection.to_owned(),
        records: vec![Record { fields }],
        edges: Vec::new(),
    })?;
    Ok(())
}

pub(crate) fn update_asset_fields(
    db: &mut Db,
    asset_id: i64,
    id_str: &str,
    fields: Vec<(String, Value)>,
) -> Result<(), CatalogError> {
    let stmt = Stmt::Update {
        collection: "assets".to_owned(),
        pred: Some(Pred::Cmp {
            field: Field::name("id"),
            op: CmpOp::Eq,
            value: val_str(id_str),
        }),
        cas: None,
        cas_each: true,
        record: Record { fields },
    };
    match db.run_stmt(stmt) {
        Ok(handle) if handle.done.n > 0 => Ok(()),
        Ok(_) => Err(CatalogError::Invalid(format!("asset {asset_id} not found"))),
        Err(err) if err.to_string().contains("no matching row") => {
            Err(CatalogError::Invalid(format!("asset {asset_id} not found")))
        }
        Err(err) => Err(CatalogError::Lin(err)),
    }
}

fn albums_of_locked(db: &mut Db, asset_id: i64) -> Result<Vec<AlbumDraft>, CatalogError> {
    let album_ids: HashSet<i64> = if db.store.is_disk_backed("album_assets") {
        let batch = db.run_batch(&format!(
            "album_assets | asset_id == {asset_id} | {{ album_id }} | take all"
        ))?;
        batch
            .cols
            .first()
            .and_then(|c| c.as_i64())
            .map(|(vals, valid)| {
                vals.iter()
                    .enumerate()
                    .filter(|(i, _)| valid.is_valid(*i))
                    .map(|(_, &v)| v)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        db.store
            .collection("album_assets")
            .iter()
            .filter(|r| r.get("asset_id").and_then(Cell::as_int) == Some(asset_id))
            .filter_map(|r| r.get("album_id").and_then(Cell::as_int))
            .collect()
    };
    if album_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Row> = if db.store.is_disk_backed("albums") {
        db.run("albums | take all")?.into_rows()
    } else {
        db.store.collection("albums").to_vec()
    };
    let mut out: Vec<AlbumDraft> = rows
        .iter()
        .filter(|r| {
            r.get("row_id")
                .and_then(Cell::as_int)
                .is_some_and(|id| album_ids.contains(&id))
        })
        .filter_map(|r| {
            Some(AlbumDraft {
                uuid: cell_opt_str(r.get("uuid")),
                title: r.get("title").and_then(Cell::text)?.to_owned(),
                folder_path: r.get("folder_path").and_then(Cell::text).unwrap_or("").to_owned(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.folder_path.cmp(&b.folder_path).then(a.title.cmp(&b.title)));
    Ok(out)
}

fn keywords_of_locked(db: &mut Db, asset_id: i64) -> Result<Vec<String>, CatalogError> {
    let kw_ids: HashSet<i64> = if db.store.is_disk_backed("asset_keywords") {
        let batch = db.run_batch(&format!(
            "asset_keywords | asset_id == {asset_id} | {{ keyword_id }} | take all"
        ))?;
        batch
            .cols
            .first()
            .and_then(|c| c.as_i64())
            .map(|(vals, valid)| {
                vals.iter()
                    .enumerate()
                    .filter(|(i, _)| valid.is_valid(*i))
                    .map(|(_, &v)| v)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        db.store
            .collection("asset_keywords")
            .iter()
            .filter(|r| r.get("asset_id").and_then(Cell::as_int) == Some(asset_id))
            .filter_map(|r| r.get("keyword_id").and_then(Cell::as_int))
            .collect()
    };
    if kw_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Row> = if db.store.is_disk_backed("keywords") {
        db.run("keywords | take all")?.into_rows()
    } else {
        db.store.collection("keywords").to_vec()
    };
    let mut out: Vec<String> = rows
        .iter()
        .filter(|r| {
            r.get("row_id")
                .and_then(Cell::as_int)
                .is_some_and(|id| kw_ids.contains(&id))
        })
        .filter_map(|r| r.get("path").and_then(Cell::text).map(str::to_owned))
        .collect();
    out.sort();
    Ok(out)
}

fn persons_of_locked(db: &mut Db, asset_id: i64) -> Result<Vec<PersonDraft>, CatalogError> {
    let person_ids: HashSet<i64> = if db.store.is_disk_backed("asset_persons") {
        let batch = db.run_batch(&format!(
            "asset_persons | asset_id == {asset_id} | {{ person_id }} | take all"
        ))?;
        batch
            .cols
            .first()
            .and_then(|c| c.as_i64())
            .map(|(vals, valid)| {
                vals.iter()
                    .enumerate()
                    .filter(|(i, _)| valid.is_valid(*i))
                    .map(|(_, &v)| v)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        db.store
            .collection("asset_persons")
            .iter()
            .filter(|r| r.get("asset_id").and_then(Cell::as_int) == Some(asset_id))
            .filter_map(|r| r.get("person_id").and_then(Cell::as_int))
            .collect()
    };
    if person_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Row> = if db.store.is_disk_backed("persons") {
        db.run("persons | take all")?.into_rows()
    } else {
        db.store.collection("persons").to_vec()
    };
    let mut out: Vec<PersonDraft> = rows
        .iter()
        .filter(|r| {
            r.get("row_id")
                .and_then(Cell::as_int)
                .is_some_and(|id| person_ids.contains(&id))
        })
        .filter_map(|r| {
            Some(PersonDraft {
                uuid: cell_opt_str(r.get("uuid")),
                name: r.get("name").and_then(Cell::text)?.to_owned(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub(crate) fn cell_opt_str(cell: Option<&Cell>) -> Option<String> {
    cell.and_then(Cell::text).map(str::to_owned)
}

pub(crate) fn cell_bool(cell: Option<&Cell>) -> bool {
    match cell {
        Some(Cell::Bool(b)) => *b,
        Some(Cell::Int(n)) => *n != 0,
        _ => false,
    }
}

fn opt_text_cell(value: Option<&str>) -> Cell {
    match value {
        Some(s) => Cell::from_text(s),
        None => Cell::Null,
    }
}

pub(crate) fn lin_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn hash_path(path: &Path) -> Result<String, CatalogError> {
    let mut file = fs::File::open(path).map_err(|error| io_error("open for hashing", path, error))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| io_error("read for hashing", path, error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}
