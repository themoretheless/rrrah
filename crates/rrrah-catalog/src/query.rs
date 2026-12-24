//! Read side of the catalog: filtered pages and sidebar facets over `lin`.
//!
//! Uses `AssetSlots` + `LiveIndex` when collections are resident in RAM, and
//! columnar `RecordBatch` projection pushdown (`mmap`) when collections are
//! cold/disk-backed.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::missing_errors_doc,
    clippy::option_option,
    clippy::struct_excessive_bools,
    clippy::struct_field_names,
    clippy::too_many_lines
)]

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use lin::{
    Cell, Column, Db, RecordBatch, Row,
    index::{LiveIndex, PostingList},
    store::row::Shape,
};

use crate::{
    catalog::{Catalog, cell_bool, cell_opt_str, lin_str},
    error::CatalogError,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaFilter {
    #[default]
    Any,
    Photos,
    Videos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    CapturedNewestFirst,
    CapturedOldestFirst,
    AddedNewestFirst,
    PathAscending,
}

#[derive(Debug, Clone, Default)]
pub struct AssetFilter {
    pub root_id: Option<i64>,
    pub year: Option<i32>,
    pub album: Option<String>,
    pub folder: Option<String>,
    pub person: Option<String>,
    pub keyword: Option<String>,
    pub country: Option<String>,
    pub city: Option<String>,
    pub has_gps: Option<bool>,
    pub favorite: Option<bool>,
    pub min_rating: Option<u8>,
    pub media: MediaFilter,
    pub include_hidden: bool,
    pub sort: SortOrder,
    pub offset: u32,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssetRecord {
    pub id: i64,
    pub root_id: i64,
    pub uuid: String,
    pub rel_path: String,
    pub original_filename: Option<String>,
    pub captured_at: Option<String>,
    pub captured_local: Option<String>,
    pub local_date: Option<String>,
    pub year: Option<i32>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub place_name: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
    pub favorite: bool,
    pub hidden: bool,
    pub rating: Option<u8>,
    pub is_video: bool,
    pub is_live: bool,
    pub content_hash: Option<String>,
    pub bytes: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Assets that are byte-for-byte identical: two or more rows sharing the same
/// non-empty `content_hash`.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicateGroup {
    pub content_hash: String,
    pub assets: Vec<AssetRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FacetValue {
    pub label: String,
    pub count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facets {
    pub years: Vec<FacetValue>,
    pub albums: Vec<FacetValue>,
    pub persons: Vec<FacetValue>,
    pub countries: Vec<FacetValue>,
    pub cities: Vec<FacetValue>,
    pub keywords: Vec<FacetValue>,
}

struct AssetSlots {
    shape: Arc<Shape>,
    row_id: Option<usize>,
    root_id: Option<usize>,
    uuid: Option<usize>,
    rel_path: Option<usize>,
    original_filename: Option<usize>,
    captured_at: Option<usize>,
    captured_local: Option<usize>,
    local_date: Option<usize>,
    year: Option<usize>,
    latitude: Option<usize>,
    longitude: Option<usize>,
    place_name: Option<usize>,
    city: Option<usize>,
    state: Option<usize>,
    country: Option<usize>,
    country_code: Option<usize>,
    favorite: Option<usize>,
    hidden: Option<usize>,
    rating: Option<usize>,
    is_video: Option<usize>,
    is_live: Option<usize>,
    content_hash: Option<usize>,
    bytes: Option<usize>,
    width: Option<usize>,
    height: Option<usize>,
    date_added: Option<usize>,
}

impl AssetSlots {
    fn from_row(row: &Row) -> Option<Self> {
        let shape = Arc::clone(row.shape_arc()?);
        Some(Self {
            row_id: shape.position("row_id"),
            root_id: shape.position("root_id"),
            uuid: shape.position("uuid"),
            rel_path: shape.position("rel_path"),
            original_filename: shape.position("original_filename"),
            captured_at: shape.position("captured_at"),
            captured_local: shape.position("captured_local"),
            local_date: shape.position("local_date"),
            year: shape.position("year"),
            latitude: shape.position("latitude"),
            longitude: shape.position("longitude"),
            place_name: shape.position("place_name"),
            city: shape.position("city"),
            state: shape.position("state"),
            country: shape.position("country"),
            country_code: shape.position("country_code"),
            favorite: shape.position("favorite"),
            hidden: shape.position("hidden"),
            rating: shape.position("rating"),
            is_video: shape.position("is_video"),
            is_live: shape.position("is_live"),
            content_hash: shape.position("content_hash"),
            bytes: shape.position("bytes"),
            width: shape.position("width"),
            height: shape.position("height"),
            date_added: shape.position("date_added"),
            shape,
        })
    }

    #[inline]
    fn cell<'a>(&self, row: &'a Row, slot: Option<usize>, name: &str) -> Option<&'a Cell> {
        if row.shape_arc().is_some_and(|s| Arc::ptr_eq(s, &self.shape)) {
            slot.and_then(|i| row.cells().get(i))
        } else {
            row.get(name)
        }
    }
}

#[inline]
fn get_cell<'a>(
    row: &'a Row,
    slots: Option<&AssetSlots>,
    slot: Option<usize>,
    name: &str,
) -> Option<&'a Cell> {
    match slots {
        Some(s) => s.cell(row, slot, name),
        None => row.get(name),
    }
}

fn index_posting<'a>(db: &'a Db, index_name: &str, cell: &Cell) -> Option<&'a PostingList> {
    let idx = db.store.indexes.get(index_name)?;
    let key = LiveIndex::single_cell_key(cell);
    idx.forward.get(&key)
}

#[inline]
fn col_i64(col: &Column, i: usize) -> Option<i64> {
    match col {
        Column::Int { vals, valid } if valid.is_valid(i) => Some(vals[i]),
        Column::Cells(c) => c.get(i).and_then(Cell::as_int),
        _ => None,
    }
}

#[inline]
fn col_f64(col: &Column, i: usize) -> Option<f64> {
    match col {
        Column::Float { vals, valid } if valid.is_valid(i) => Some(vals[i]),
        Column::Int { vals, valid } if valid.is_valid(i) => Some(vals[i] as f64),
        Column::Cells(c) => c.get(i).and_then(Cell::as_f64),
        _ => None,
    }
}

#[inline]
fn col_bool(col: &Column, i: usize) -> bool {
    match col {
        Column::Bool { vals, valid } if valid.is_valid(i) => vals[i],
        Column::Int { vals, valid } if valid.is_valid(i) => vals[i] != 0,
        Column::Cells(c) => cell_bool(c.get(i)),
        _ => false,
    }
}

/// `assets.width` / `assets.height` are nullable positive pixel counts; zero,
/// negative and out-of-range values are treated as unknown.
#[inline]
fn positive_dimension(value: i64) -> Option<u32> {
    u32::try_from(value).ok().filter(|&n| n > 0)
}

fn batch_col<'a>(batch: &'a RecordBatch, name: &str) -> Option<&'a Column> {
    batch
        .names
        .iter()
        .position(|n| n == name)
        .and_then(|idx| batch.cols.get(idx))
}

fn collect_i64_col(col: &Column) -> Vec<i64> {
    let len = col.len();
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        if let Some(v) = col_i64(col, i) {
            out.push(v);
        }
    }
    out
}

fn resolve_album_ids(db: &mut Db, title: &str) -> Result<Vec<i64>, CatalogError> {
    if db.store.is_disk_backed("albums") {
        let batch = db.run_batch(&format!(
            "albums | title == {} | {{ row_id }} | take all",
            lin_str(title)
        ))?;
        return Ok(batch_col(&batch, "row_id")
            .map(collect_i64_col)
            .unwrap_or_default());
    }
    let albums = db.store.collection("albums");
    let mut ids = Vec::new();
    if let Some(postings) = index_posting(db, "albums[title]", &Cell::from_text(title)) {
        postings.for_each_ordered(false, |idx| {
            if let Some(id) = albums
                .get(idx)
                .and_then(|r| r.get("row_id"))
                .and_then(Cell::as_int)
            {
                ids.push(id);
            }
            true
        });
    } else {
        for r in albums {
            if r.get("title").and_then(Cell::text) == Some(title)
                && let Some(id) = r.get("row_id").and_then(Cell::as_int)
            {
                ids.push(id);
            }
        }
    }
    Ok(ids)
}

const MAX_BITSET_ID: usize = 1_048_576;
const MAX_COUNTER_ID: usize = 65_536;

struct IdSet {
    words: Vec<u64>,
    overflow: HashSet<i64>,
    count: usize,
}

impl IdSet {
    fn new() -> Self {
        Self {
            words: Vec::new(),
            overflow: HashSet::new(),
            count: 0,
        }
    }

    fn with_max_hint(max_hint: usize) -> Self {
        let words = if max_hint > 0 && max_hint <= MAX_BITSET_ID {
            vec![0u64; (max_hint >> 6) + 1]
        } else {
            Vec::new()
        };
        Self {
            words,
            overflow: HashSet::new(),
            count: 0,
        }
    }

    #[inline]
    fn insert(&mut self, id: i64) {
        if let Ok(u) = usize::try_from(id)
            && u < MAX_BITSET_ID
        {
            let word_idx = u >> 6;
            if word_idx >= self.words.len() {
                self.words.resize(word_idx + 1, 0);
            }
            let mask = 1u64 << (u & 63);
            let w = &mut self.words[word_idx];
            if (*w & mask) == 0 {
                *w |= mask;
                self.count += 1;
            }
            return;
        }
        if self.overflow.insert(id) {
            self.count += 1;
        }
    }

    #[inline]
    fn contains(&self, id: i64) -> bool {
        if let Ok(u) = usize::try_from(id)
            && u < MAX_BITSET_ID
        {
            let word_idx = u >> 6;
            return self
                .words
                .get(word_idx)
                .is_some_and(|&w| ((w >> (u & 63)) & 1) != 0);
        }
        self.overflow.contains(&id)
    }

    #[inline]
    fn len(&self) -> usize {
        self.count
    }

    fn collect_all(&self) -> Vec<i64> {
        let mut out = Vec::with_capacity(self.count);
        for (wi, &word) in self.words.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let tz = w.trailing_zeros() as usize;
                out.push(((wi << 6) + tz) as i64);
                w &= w - 1;
            }
        }
        out.extend(self.overflow.iter().copied());
        out
    }
}

struct IdCounter {
    dense: Vec<u64>,
    overflow: HashMap<i64, u64>,
}

impl IdCounter {
    fn new() -> Self {
        Self {
            dense: Vec::new(),
            overflow: HashMap::new(),
        }
    }

    #[inline]
    fn inc(&mut self, id: i64) {
        if let Ok(u) = usize::try_from(id)
            && u < MAX_COUNTER_ID
        {
            if u >= self.dense.len() {
                self.dense.resize(u + 1, 0);
            }
            self.dense[u] += 1;
            return;
        }
        *self.overflow.entry(id).or_default() += 1;
    }

    #[inline]
    fn get(&self, id: i64) -> u64 {
        if let Ok(u) = usize::try_from(id)
            && u < MAX_COUNTER_ID
        {
            return self.dense.get(u).copied().unwrap_or(0);
        }
        self.overflow.get(&id).copied().unwrap_or(0)
    }
}

struct YearCounter {
    recent: [u64; 201], // 1900..=2100
    other: HashMap<i64, u64>,
}

impl YearCounter {
    fn new() -> Self {
        Self {
            recent: [0u64; 201],
            other: HashMap::new(),
        }
    }

    #[inline]
    fn inc(&mut self, year: i64) {
        if (1900..=2100).contains(&year) {
            self.recent[(year - 1900) as usize] += 1;
        } else {
            *self.other.entry(year).or_default() += 1;
        }
    }

    fn into_sorted_pairs(self) -> Vec<(i64, u64)> {
        let mut pairs: Vec<(i64, u64)> = self
            .recent
            .into_iter()
            .enumerate()
            .filter(|(_, c)| *c > 0)
            .map(|(idx, c)| (1900 + idx as i64, c))
            .collect();
        pairs.extend(self.other);
        pairs.sort_unstable_by_key(|pair| std::cmp::Reverse(pair.0));
        pairs
    }
}

fn resolve_folder_album_ids(db: &mut Db, folder: &str) -> Result<Vec<i64>, CatalogError> {
    if db.store.is_disk_backed("albums") {
        let batch = db.run_batch("albums | { row_id, folder_path } | take all")?;
        let Some(id_col) = batch_col(&batch, "row_id") else {
            return Ok(Vec::new());
        };
        let Some(fp_col) = batch_col(&batch, "folder_path") else {
            return Ok(Vec::new());
        };
        let mut ids = Vec::new();
        for i in 0..batch.n() {
            let fp = fp_col.text_at(i).unwrap_or("");
            if (fp == folder || (fp.starts_with(folder) && fp.as_bytes().get(folder.len()) == Some(&b'/')))
                && let Some(id) = col_i64(id_col, i)
            {
                ids.push(id);
            }
        }
        return Ok(ids);
    }
    Ok(db
        .store
        .collection("albums")
        .iter()
        .filter(|r| {
            let fp = r.get("folder_path").and_then(Cell::text).unwrap_or("");
            fp == folder || (fp.starts_with(folder) && fp.as_bytes().get(folder.len()) == Some(&b'/'))
        })
        .filter_map(|r| r.get("row_id").and_then(Cell::as_int))
        .collect())
}

fn resolve_links_by_fk(
    db: &mut Db,
    table: &str,
    fk_col_name: &str,
    index_name: &str,
    fk_ids: &[i64],
) -> Result<IdSet, CatalogError> {
    if fk_ids.is_empty() {
        return Ok(IdSet::new());
    }
    if db.store.is_disk_backed(table) {
        let mut set = IdSet::new();
        if fk_ids.len() <= 32 {
            let list = fk_ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
            let batch = db.run_batch(&format!(
                "{table} | {fk_col_name} in [{list}] | {{ asset_id }} | take all"
            ))?;
            if let Some(col) = batch_col(&batch, "asset_id") {
                for i in 0..batch.n() {
                    if let Some(aid) = col_i64(col, i) {
                        set.insert(aid);
                    }
                }
            }
        } else {
            let fk_set: HashSet<i64> = fk_ids.iter().copied().collect();
            let batch = db.run_batch(&format!("{table} | {{ {fk_col_name}, asset_id }} | take all"))?;
            if let (Some(fk_c), Some(a_c)) = (batch_col(&batch, fk_col_name), batch_col(&batch, "asset_id")) {
                for i in 0..batch.n() {
                    if let (Some(fk), Some(aid)) = (col_i64(fk_c, i), col_i64(a_c, i))
                        && fk_set.contains(&fk)
                    {
                        set.insert(aid);
                    }
                }
            }
        }
        return Ok(set);
    }

    let links = db.store.collection(table);
    let mut set = IdSet::with_max_hint(db.store.get_col_count("assets"));
    for &fk_id in fk_ids {
        if let Some(postings) = index_posting(db, index_name, &Cell::Int(fk_id)) {
            postings.for_each_ordered(false, |idx| {
                if let Some(aid) = links
                    .get(idx)
                    .and_then(|r| r.get("asset_id"))
                    .and_then(Cell::as_int)
                {
                    set.insert(aid);
                }
                true
            });
        } else {
            for r in links {
                if r.get(fk_col_name).and_then(Cell::as_int) == Some(fk_id)
                    && let Some(aid) = r.get("asset_id").and_then(Cell::as_int)
                {
                    set.insert(aid);
                }
            }
        }
    }
    Ok(set)
}

struct RelationSets {
    album_assets: Option<IdSet>,
    folder_assets: Option<IdSet>,
    person_assets: Option<IdSet>,
    keyword_assets: Option<IdSet>,
}

impl RelationSets {
    fn from_filter(db: &mut Db, filter: &AssetFilter) -> Result<Self, CatalogError> {
        let album_assets = match filter.album.as_deref() {
            Some(title) => {
                let ids = resolve_album_ids(db, title)?;
                Some(resolve_links_by_fk(
                    db,
                    "album_assets",
                    "album_id",
                    "album_assets[album_id]",
                    &ids,
                )?)
            }
            None => None,
        };

        let folder_assets = match filter.folder.as_deref() {
            Some(folder) => {
                let ids = resolve_folder_album_ids(db, folder)?;
                Some(resolve_links_by_fk(
                    db,
                    "album_assets",
                    "album_id",
                    "album_assets[album_id]",
                    &ids,
                )?)
            }
            None => None,
        };

        let person_assets = match filter.person.as_deref() {
            Some(name) => {
                let ids: Vec<i64> = if db.store.is_disk_backed("persons") {
                    let batch = db.run_batch(&format!(
                        "persons | name == {} | {{ row_id }} | take all",
                        lin_str(name)
                    ))?;
                    batch_col(&batch, "row_id")
                        .map(collect_i64_col)
                        .unwrap_or_default()
                } else {
                    let persons = db.store.collection("persons");
                    let mut out = Vec::new();
                    if let Some(postings) = index_posting(db, "persons[name]", &Cell::from_text(name)) {
                        postings.for_each_ordered(false, |idx| {
                            if let Some(id) = persons
                                .get(idx)
                                .and_then(|r| r.get("row_id"))
                                .and_then(Cell::as_int)
                            {
                                out.push(id);
                            }
                            true
                        });
                    } else {
                        for r in persons {
                            if r.get("name").and_then(Cell::text) == Some(name)
                                && let Some(id) = r.get("row_id").and_then(Cell::as_int)
                            {
                                out.push(id);
                            }
                        }
                    }
                    out
                };
                Some(resolve_links_by_fk(
                    db,
                    "asset_persons",
                    "person_id",
                    "asset_persons[person_id]",
                    &ids,
                )?)
            }
            None => None,
        };

        let keyword_assets = match filter.keyword.as_deref() {
            Some(path) => {
                let ids: Vec<i64> = if db.store.is_disk_backed("keywords") {
                    let batch = db.run_batch(&format!(
                        "keywords | path == {} | {{ row_id }} | take all",
                        lin_str(path)
                    ))?;
                    batch_col(&batch, "row_id")
                        .map(collect_i64_col)
                        .unwrap_or_default()
                } else {
                    let keywords = db.store.collection("keywords");
                    let mut out = Vec::new();
                    if let Some(postings) = index_posting(db, "keywords[path]", &Cell::from_text(path)) {
                        postings.for_each_ordered(false, |idx| {
                            if let Some(id) = keywords
                                .get(idx)
                                .and_then(|r| r.get("row_id"))
                                .and_then(Cell::as_int)
                            {
                                out.push(id);
                            }
                            false
                        });
                    } else if let Some(id) = keywords
                        .iter()
                        .find(|r| r.get("path").and_then(Cell::text) == Some(path))
                        .and_then(|r| r.get("row_id").and_then(Cell::as_int))
                    {
                        out.push(id);
                    }
                    out
                };
                Some(resolve_links_by_fk(
                    db,
                    "asset_keywords",
                    "keyword_id",
                    "asset_keywords[keyword_id]",
                    &ids,
                )?)
            }
            None => None,
        };

        Ok(Self {
            album_assets,
            folder_assets,
            person_assets,
            keyword_assets,
        })
    }

    #[inline]
    fn matches(&self, asset_id: i64) -> bool {
        if let Some(set) = &self.album_assets
            && !set.contains(asset_id)
        {
            return false;
        }
        if let Some(set) = &self.folder_assets
            && !set.contains(asset_id)
        {
            return false;
        }
        if let Some(set) = &self.person_assets
            && !set.contains(asset_id)
        {
            return false;
        }
        if let Some(set) = &self.keyword_assets
            && !set.contains(asset_id)
        {
            return false;
        }
        true
    }

    fn has_any(&self) -> bool {
        self.album_assets.is_some()
            || self.folder_assets.is_some()
            || self.person_assets.is_some()
            || self.keyword_assets.is_some()
    }

    /// Returns the intersected candidate IDs when at least one relation filter is set
    /// and the smallest set is empty or small enough to push down into `row_id in [...]`.
    fn candidate_ids(&self, max_pushdown: usize) -> Option<Vec<i64>> {
        let sets: [&Option<IdSet>; 4] = [
            &self.album_assets,
            &self.folder_assets,
            &self.person_assets,
            &self.keyword_assets,
        ];
        let smallest = sets.iter().filter_map(|s| s.as_ref()).min_by_key(|s| s.len())?;
        if smallest.len() == 0 {
            return Some(Vec::new());
        }
        if smallest.len() > max_pushdown {
            return None;
        }
        let mut ids = smallest.collect_all();
        ids.retain(|&id| self.matches(id));
        Some(ids)
    }
}

fn build_cold_pred_pipe(filter: &AssetFilter) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !filter.include_hidden {
        parts.push("hidden == false".to_owned());
    }
    if let Some(root_id) = filter.root_id {
        parts.push(format!("root_id == {root_id}"));
    }
    if let Some(year) = filter.year {
        parts.push(format!("year == {year}"));
    }
    if let Some(country) = filter.country.as_deref() {
        parts.push(format!("country == {}", lin_str(country)));
    }
    if let Some(city) = filter.city.as_deref() {
        parts.push(format!("city == {}", lin_str(city)));
    }
    match filter.has_gps {
        Some(true) => parts.push("latitude is not null and longitude is not null".to_owned()),
        Some(false) => parts.push("latitude is null".to_owned()),
        None => {}
    }
    if let Some(favorite) = filter.favorite {
        parts.push(format!("favorite == {favorite}"));
    }
    if let Some(min_rating) = filter.min_rating {
        parts.push(format!("rating is not null and rating >= {min_rating}"));
    }
    match filter.media {
        MediaFilter::Any => {}
        MediaFilter::Photos => parts.push("is_video == false".to_owned()),
        MediaFilter::Videos => parts.push("is_video == true".to_owned()),
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" | {}", parts.join(" and "))
    }
}

/// Pick the smallest indexed `PostingList` on `assets` matching any active filter predicate.
fn best_asset_posting<'a>(db: &'a Db, filter: &AssetFilter) -> Option<Option<&'a PostingList>> {
    let mut candidates: [Option<Option<&'a PostingList>>; 4] = [None, None, None, None];
    let mut len = 0usize;

    if let Some(year) = filter.year
        && db.store.indexes.contains_key("assets[year]")
    {
        candidates[len] = Some(index_posting(db, "assets[year]", &Cell::Int(i64::from(year))));
        len += 1;
    }
    if let Some(city) = filter.city.as_deref()
        && db.store.indexes.contains_key("assets[city]")
    {
        candidates[len] = Some(index_posting(db, "assets[city]", &Cell::from_text(city)));
        len += 1;
    }
    if let Some(country) = filter.country.as_deref()
        && db.store.indexes.contains_key("assets[country]")
    {
        candidates[len] = Some(index_posting(db, "assets[country]", &Cell::from_text(country)));
        len += 1;
    }
    if let Some(fav) = filter.favorite
        && db.store.indexes.contains_key("assets[favorite]")
    {
        candidates[len] = Some(index_posting(db, "assets[favorite]", &Cell::Bool(fav)));
        len += 1;
    }

    if len == 0 {
        return None;
    }

    let mut best: Option<&'a PostingList> = None;
    for entry in candidates[..len].iter().flatten() {
        match entry {
            None => return Some(None),
            Some(list) => {
                if best.is_none_or(|b| list.count() < b.count()) {
                    best = Some(list);
                }
            }
        }
    }
    Some(best)
}

#[inline]
fn row_matches(
    row: &Row,
    slots: Option<&AssetSlots>,
    filter: &AssetFilter,
    relations: &RelationSets,
) -> bool {
    if !filter.include_hidden && cell_bool(get_cell(row, slots, slots.and_then(|s| s.hidden), "hidden")) {
        return false;
    }
    if let Some(root_id) = filter.root_id
        && get_cell(row, slots, slots.and_then(|s| s.root_id), "root_id").and_then(Cell::as_int)
            != Some(root_id)
    {
        return false;
    }
    if let Some(year) = filter.year
        && get_cell(row, slots, slots.and_then(|s| s.year), "year").and_then(Cell::as_int)
            != Some(i64::from(year))
    {
        return false;
    }
    if let Some(country) = filter.country.as_deref()
        && get_cell(row, slots, slots.and_then(|s| s.country), "country").and_then(Cell::text)
            != Some(country)
    {
        return false;
    }
    if let Some(city) = filter.city.as_deref()
        && get_cell(row, slots, slots.and_then(|s| s.city), "city").and_then(Cell::text) != Some(city)
    {
        return false;
    }
    match filter.has_gps {
        Some(true) => {
            if get_cell(row, slots, slots.and_then(|s| s.latitude), "latitude")
                .and_then(Cell::as_f64)
                .is_none()
                || get_cell(row, slots, slots.and_then(|s| s.longitude), "longitude")
                    .and_then(Cell::as_f64)
                    .is_none()
            {
                return false;
            }
        }
        Some(false) => {
            let has_latitude = get_cell(row, slots, slots.and_then(|s| s.latitude), "latitude")
                .and_then(Cell::as_f64)
                .is_some();
            if has_latitude {
                return false;
            }
        }
        None => {}
    }
    if let Some(favorite) = filter.favorite
        && cell_bool(get_cell(row, slots, slots.and_then(|s| s.favorite), "favorite")) != favorite
    {
        return false;
    }
    if let Some(min_rating) = filter.min_rating {
        let Some(rating) =
            get_cell(row, slots, slots.and_then(|s| s.rating), "rating").and_then(Cell::as_int)
        else {
            return false;
        };
        if rating < i64::from(min_rating) {
            return false;
        }
    }
    match filter.media {
        MediaFilter::Any => {}
        MediaFilter::Photos => {
            if cell_bool(get_cell(row, slots, slots.and_then(|s| s.is_video), "is_video")) {
                return false;
            }
        }
        MediaFilter::Videos => {
            if !cell_bool(get_cell(row, slots, slots.and_then(|s| s.is_video), "is_video")) {
                return false;
            }
        }
    }
    let Some(asset_id) = get_cell(row, slots, slots.and_then(|s| s.row_id), "row_id").and_then(Cell::as_int)
    else {
        return false;
    };
    relations.matches(asset_id)
}

#[inline]
fn extract_sort_key<'a>(
    row: &'a Row,
    slots: Option<&AssetSlots>,
    sort: SortOrder,
) -> (&'a Row, Option<&'a str>, i64) {
    let key = match sort {
        SortOrder::CapturedNewestFirst | SortOrder::CapturedOldestFirst => {
            get_cell(row, slots, slots.and_then(|s| s.captured_at), "captured_at").and_then(Cell::text)
        }
        SortOrder::AddedNewestFirst => {
            get_cell(row, slots, slots.and_then(|s| s.date_added), "date_added").and_then(Cell::text)
        }
        SortOrder::PathAscending => {
            get_cell(row, slots, slots.and_then(|s| s.rel_path), "rel_path").and_then(Cell::text)
        }
    };
    let row_id = get_cell(row, slots, slots.and_then(|s| s.row_id), "row_id")
        .and_then(Cell::as_int)
        .unwrap_or(0);
    (row, key, row_id)
}

#[inline]
fn cmp_sort_tuple<T>(
    a: &(T, Option<&str>, i64),
    b: &(T, Option<&str>, i64),
    sort: SortOrder,
) -> std::cmp::Ordering {
    match sort {
        SortOrder::CapturedNewestFirst | SortOrder::AddedNewestFirst => match (a.1, b.1) {
            (Some(sa), Some(sb)) => sb.cmp(sa).then_with(|| b.2.cmp(&a.2)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.2.cmp(&a.2),
        },
        SortOrder::CapturedOldestFirst => match (a.1, b.1) {
            (Some(sa), Some(sb)) => sa.cmp(sb).then_with(|| a.2.cmp(&b.2)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.2.cmp(&b.2),
        },
        SortOrder::PathAscending => a.1.unwrap_or("").cmp(b.1.unwrap_or("")),
    }
}

fn map_asset(row: &Row, slots: Option<&AssetSlots>) -> AssetRecord {
    AssetRecord {
        id: get_cell(row, slots, slots.and_then(|s| s.row_id), "row_id")
            .and_then(Cell::as_int)
            .unwrap_or(0),
        root_id: get_cell(row, slots, slots.and_then(|s| s.root_id), "root_id")
            .and_then(Cell::as_int)
            .unwrap_or(0),
        uuid: cell_opt_str(get_cell(row, slots, slots.and_then(|s| s.uuid), "uuid")).unwrap_or_default(),
        rel_path: cell_opt_str(get_cell(row, slots, slots.and_then(|s| s.rel_path), "rel_path"))
            .unwrap_or_default(),
        original_filename: cell_opt_str(get_cell(
            row,
            slots,
            slots.and_then(|s| s.original_filename),
            "original_filename",
        )),
        captured_at: cell_opt_str(get_cell(
            row,
            slots,
            slots.and_then(|s| s.captured_at),
            "captured_at",
        )),
        captured_local: cell_opt_str(get_cell(
            row,
            slots,
            slots.and_then(|s| s.captured_local),
            "captured_local",
        )),
        local_date: cell_opt_str(get_cell(
            row,
            slots,
            slots.and_then(|s| s.local_date),
            "local_date",
        )),
        year: get_cell(row, slots, slots.and_then(|s| s.year), "year")
            .and_then(Cell::as_int)
            .and_then(|v| i32::try_from(v).ok()),
        latitude: get_cell(row, slots, slots.and_then(|s| s.latitude), "latitude").and_then(Cell::as_f64),
        longitude: get_cell(row, slots, slots.and_then(|s| s.longitude), "longitude").and_then(Cell::as_f64),
        place_name: cell_opt_str(get_cell(
            row,
            slots,
            slots.and_then(|s| s.place_name),
            "place_name",
        )),
        city: cell_opt_str(get_cell(row, slots, slots.and_then(|s| s.city), "city")),
        state: cell_opt_str(get_cell(row, slots, slots.and_then(|s| s.state), "state")),
        country: cell_opt_str(get_cell(row, slots, slots.and_then(|s| s.country), "country")),
        country_code: cell_opt_str(get_cell(
            row,
            slots,
            slots.and_then(|s| s.country_code),
            "country_code",
        )),
        favorite: cell_bool(get_cell(row, slots, slots.and_then(|s| s.favorite), "favorite")),
        hidden: cell_bool(get_cell(row, slots, slots.and_then(|s| s.hidden), "hidden")),
        rating: get_cell(row, slots, slots.and_then(|s| s.rating), "rating")
            .and_then(Cell::as_int)
            .and_then(|v| u8::try_from(v).ok()),
        is_video: cell_bool(get_cell(row, slots, slots.and_then(|s| s.is_video), "is_video")),
        is_live: cell_bool(get_cell(row, slots, slots.and_then(|s| s.is_live), "is_live")),
        content_hash: cell_opt_str(get_cell(
            row,
            slots,
            slots.and_then(|s| s.content_hash),
            "content_hash",
        )),
        bytes: get_cell(row, slots, slots.and_then(|s| s.bytes), "bytes")
            .and_then(Cell::as_int)
            .and_then(|v| u64::try_from(v).ok()),
        width: get_cell(row, slots, slots.and_then(|s| s.width), "width")
            .and_then(Cell::as_int)
            .and_then(positive_dimension),
        height: get_cell(row, slots, slots.and_then(|s| s.height), "height")
            .and_then(Cell::as_int)
            .and_then(positive_dimension),
    }
}

const COLD_ASSET_PROJECTION: &str = "{ row_id, root_id, uuid, rel_path, original_filename, \
    captured_at, captured_local, local_date, year, latitude, longitude, place_name, \
    city, state, country, country_code, favorite, hidden, rating, is_video, is_live, \
    content_hash, bytes, width, height, date_added }";

fn map_batch_row(batch: &RecordBatch, i: usize) -> AssetRecord {
    let s = |name: &str| {
        batch_col(batch, name)
            .and_then(|c| c.text_at(i))
            .map(str::to_owned)
    };
    let n = |name: &str| batch_col(batch, name).and_then(|c| col_i64(c, i));
    let f = |name: &str| batch_col(batch, name).and_then(|c| col_f64(c, i));
    let b = |name: &str| batch_col(batch, name).is_some_and(|c| col_bool(c, i));
    AssetRecord {
        id: n("row_id").unwrap_or(0),
        root_id: n("root_id").unwrap_or(0),
        uuid: s("uuid").unwrap_or_default(),
        rel_path: s("rel_path").unwrap_or_default(),
        original_filename: s("original_filename"),
        captured_at: s("captured_at"),
        captured_local: s("captured_local"),
        local_date: s("local_date"),
        year: n("year").and_then(|v| i32::try_from(v).ok()),
        latitude: f("latitude"),
        longitude: f("longitude"),
        place_name: s("place_name"),
        city: s("city"),
        state: s("state"),
        country: s("country"),
        country_code: s("country_code"),
        favorite: b("favorite"),
        hidden: b("hidden"),
        rating: n("rating").and_then(|v| u8::try_from(v).ok()),
        is_video: b("is_video"),
        is_live: b("is_live"),
        content_hash: s("content_hash"),
        bytes: n("bytes").and_then(|v| u64::try_from(v).ok()),
        width: n("width").and_then(positive_dimension),
        height: n("height").and_then(positive_dimension),
    }
}

fn query_cold(
    db: &mut Db,
    filter: &AssetFilter,
    relations: &RelationSets,
) -> Result<Vec<AssetRecord>, CatalogError> {
    let pred_pipe = build_cold_pred_pipe(filter);
    let sort_col_name = match filter.sort {
        SortOrder::CapturedNewestFirst | SortOrder::CapturedOldestFirst => "captured_at",
        SortOrder::AddedNewestFirst => "date_added",
        SortOrder::PathAscending => "rel_path",
    };

    // Two-step projection when paging without a broad materialization:
    // read ONLY (row_id, sort_col) first, sort/slice, then fetch full columns for the page.
    if let Some(limit) = filter.limit
        && limit <= 500
    {
        let key_batch = db.run_batch(&format!(
            "assets{pred_pipe} | {{ row_id, {sort_col_name} }} | take all"
        ))?;
        let Some(id_col) = batch_col(&key_batch, "row_id") else {
            return Ok(Vec::new());
        };
        let key_col = batch_col(&key_batch, sort_col_name);
        let has_rel = relations.has_any();
        let mut matched: Vec<(usize, Option<&str>, i64)> = Vec::new();
        for i in 0..key_batch.n() {
            let Some(row_id) = col_i64(id_col, i) else {
                continue;
            };
            if has_rel && !relations.matches(row_id) {
                continue;
            }
            let key = key_col.and_then(|c| c.text_at(i));
            matched.push((i, key, row_id));
        }
        let offset = filter.offset as usize;
        if offset >= matched.len() {
            return Ok(Vec::new());
        }
        let end = offset.saturating_add(limit as usize).min(matched.len());
        if end < matched.len() && end > 0 {
            matched.select_nth_unstable_by(end - 1, |a, b| cmp_sort_tuple(a, b, filter.sort));
            matched[..end].sort_unstable_by(|a, b| cmp_sort_tuple(a, b, filter.sort));
        } else {
            matched.sort_unstable_by(|a, b| cmp_sort_tuple(a, b, filter.sort));
        }
        let page_ids: Vec<i64> = matched[offset..end].iter().map(|(_, _, id)| *id).collect();
        if page_ids.is_empty() {
            return Ok(Vec::new());
        }
        let in_list = page_ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
        let full = db.run_batch(&format!(
            "assets | row_id in [{in_list}] | {COLD_ASSET_PROJECTION} | take all"
        ))?;
        let mut by_id: HashMap<i64, AssetRecord> = HashMap::with_capacity(full.n());
        for i in 0..full.n() {
            let rec = map_batch_row(&full, i);
            by_id.insert(rec.id, rec);
        }
        return Ok(page_ids.into_iter().filter_map(|id| by_id.remove(&id)).collect());
    }

    let pushdown_ids = relations.candidate_ids(2000);
    if let Some(ids) = &pushdown_ids
        && ids.is_empty()
    {
        return Ok(Vec::new());
    }
    let full_pipe = match &pushdown_ids {
        Some(ids) => {
            let in_list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
            if pred_pipe.is_empty() {
                format!("assets | row_id in [{in_list}] | {COLD_ASSET_PROJECTION} | take all")
            } else {
                format!("assets{pred_pipe} | row_id in [{in_list}] | {COLD_ASSET_PROJECTION} | take all")
            }
        }
        None => format!("assets{pred_pipe} | {COLD_ASSET_PROJECTION} | take all"),
    };
    let batch = db.run_batch(&full_pipe)?;
    let Some(id_col) = batch_col(&batch, "row_id") else {
        return Ok(Vec::new());
    };
    let key_col = batch_col(&batch, sort_col_name);
    let check_rel = relations.has_any() && pushdown_ids.is_none();
    let mut matched: Vec<(usize, Option<&str>, i64)> = Vec::new();
    for i in 0..batch.n() {
        let Some(row_id) = col_i64(id_col, i) else {
            continue;
        };
        if check_rel && !relations.matches(row_id) {
            continue;
        }
        let key = key_col.and_then(|c| c.text_at(i));
        matched.push((i, key, row_id));
    }
    let offset = filter.offset as usize;
    if offset >= matched.len() {
        return Ok(Vec::new());
    }
    let end = match filter.limit {
        Some(limit) => offset.saturating_add(limit as usize).min(matched.len()),
        None => matched.len(),
    };
    if end < matched.len() && end > 0 {
        matched.select_nth_unstable_by(end - 1, |a, b| cmp_sort_tuple(a, b, filter.sort));
        matched[..end].sort_unstable_by(|a, b| cmp_sort_tuple(a, b, filter.sort));
    } else {
        matched.sort_unstable_by(|a, b| cmp_sort_tuple(a, b, filter.sort));
    }
    Ok(matched[offset..end]
        .iter()
        .map(|(idx, _, _)| map_batch_row(&batch, *idx))
        .collect())
}

impl Catalog {
    pub fn query(&self, filter: &AssetFilter) -> Result<Vec<AssetRecord>, CatalogError> {
        let mut db = self.lock_db();
        let relations = RelationSets::from_filter(&mut db, filter)?;
        if db.store.is_disk_backed("assets") {
            return query_cold(&mut db, filter, &relations);
        }

        let assets = db.store.collection("assets");
        let slots = assets.first().and_then(AssetSlots::from_row);
        let slots_ref = slots.as_ref();

        let mut matched: Vec<(&Row, Option<&str>, i64)> = match best_asset_posting(&db, filter) {
            Some(None) => return Ok(Vec::new()),
            Some(Some(postings)) => {
                let mut out = Vec::with_capacity(postings.count().min(assets.len()));
                postings.for_each_ordered(false, |idx| {
                    if let Some(row) = assets.get(idx)
                        && row_matches(row, slots_ref, filter, &relations)
                    {
                        out.push(extract_sort_key(row, slots_ref, filter.sort));
                    }
                    true
                });
                out
            }
            None => assets
                .iter()
                .filter(|row| row_matches(row, slots_ref, filter, &relations))
                .map(|row| extract_sort_key(row, slots_ref, filter.sort))
                .collect(),
        };

        let offset = filter.offset as usize;
        if offset >= matched.len() {
            return Ok(Vec::new());
        }
        let end = match filter.limit {
            Some(limit) => offset.saturating_add(limit as usize).min(matched.len()),
            None => matched.len(),
        };
        if end < matched.len() && end > 0 {
            matched.select_nth_unstable_by(end - 1, |a, b| cmp_sort_tuple(a, b, filter.sort));
            matched[..end].sort_unstable_by(|a, b| cmp_sort_tuple(a, b, filter.sort));
        } else {
            matched.sort_unstable_by(|a, b| cmp_sort_tuple(a, b, filter.sort));
        }

        Ok(matched[offset..end]
            .iter()
            .map(|(row, _, _)| map_asset(row, slots_ref))
            .collect())
    }

    /// Exact duplicate groups: two or more assets sharing the same non-empty
    /// `content_hash`. Hidden assets are included and videos are not excluded;
    /// assets without a content hash are ignored.
    ///
    /// Members are ordered by `(rel_path, uuid)`; groups are ordered by their
    /// first member's `(rel_path, uuid)` with `content_hash` as a final
    /// tie-break. Ordering is deterministic regardless of row order.
    pub fn duplicate_groups(&self) -> Result<Vec<DuplicateGroup>, CatalogError> {
        let assets = self.query(&AssetFilter {
            include_hidden: true,
            limit: None,
            ..AssetFilter::default()
        })?;

        let mut buckets: HashMap<String, Vec<AssetRecord>> = HashMap::new();
        for asset in assets {
            let Some(hash) = asset.content_hash.as_deref() else {
                continue;
            };
            if hash.trim().is_empty() {
                continue;
            }
            buckets.entry(hash.to_owned()).or_default().push(asset);
        }

        let mut groups: Vec<DuplicateGroup> = buckets
            .into_iter()
            .filter(|(_, members)| members.len() >= 2)
            .map(|(content_hash, mut assets)| {
                assets.sort_by(|a, b| a.rel_path.cmp(&b.rel_path).then_with(|| a.uuid.cmp(&b.uuid)));
                DuplicateGroup { content_hash, assets }
            })
            .collect();
        groups.sort_by(|a, b| {
            let a_first = &a.assets[0];
            let b_first = &b.assets[0];
            a_first
                .rel_path
                .cmp(&b_first.rel_path)
                .then_with(|| a_first.uuid.cmp(&b_first.uuid))
                .then_with(|| a.content_hash.cmp(&b.content_hash))
        });
        Ok(groups)
    }

    pub fn count(&self, filter: &AssetFilter) -> Result<u64, CatalogError> {
        let mut db = self.lock_db();
        let relations = RelationSets::from_filter(&mut db, filter)?;
        if db.store.is_disk_backed("assets") {
            let pred_pipe = build_cold_pred_pipe(filter);
            let batch = db.run_batch(&format!("assets{pred_pipe} | {{ row_id }} | take all"))?;
            if !relations.has_any() {
                return Ok(batch.n() as u64);
            }
            let Some(id_col) = batch_col(&batch, "row_id") else {
                return Ok(0);
            };
            let mut count = 0u64;
            for i in 0..batch.n() {
                if let Some(id) = col_i64(id_col, i)
                    && relations.matches(id)
                {
                    count += 1;
                }
            }
            return Ok(count);
        }

        let assets = db.store.collection("assets");
        let slots = assets.first().and_then(AssetSlots::from_row);
        let slots_ref = slots.as_ref();

        let n = match best_asset_posting(&db, filter) {
            Some(None) => 0,
            Some(Some(postings)) => {
                let mut count = 0usize;
                postings.for_each_ordered(false, |idx| {
                    if let Some(row) = assets.get(idx)
                        && row_matches(row, slots_ref, filter, &relations)
                    {
                        count += 1;
                    }
                    true
                });
                count
            }
            None => assets
                .iter()
                .filter(|row| row_matches(row, slots_ref, filter, &relations))
                .count(),
        };
        Ok(n as u64)
    }

    pub fn root_counts(&self) -> Result<HashMap<i64, u64>, CatalogError> {
        let mut db = self.lock_db();
        let mut counts = HashMap::new();
        if db.store.is_disk_backed("assets") {
            let batch = db.run_batch("assets | hidden == false | { root_id } | take all")?;
            if let Some(col) = batch_col(&batch, "root_id") {
                for i in 0..batch.n() {
                    if let Some(root_id) = col_i64(col, i) {
                        *counts.entry(root_id).or_default() += 1;
                    }
                }
            }
            return Ok(counts);
        }
        let assets = db.store.collection("assets");
        let slots = assets.first().and_then(AssetSlots::from_row);
        let slots_ref = slots.as_ref();
        let hidden_slot = slots_ref.and_then(|s| s.hidden);
        let root_slot = slots_ref.and_then(|s| s.root_id);
        for row in assets {
            if cell_bool(get_cell(row, slots_ref, hidden_slot, "hidden")) {
                continue;
            }
            if let Some(root_id) = get_cell(row, slots_ref, root_slot, "root_id").and_then(Cell::as_int) {
                *counts.entry(root_id).or_default() += 1;
            }
        }
        Ok(counts)
    }

    pub fn facets(&self) -> Result<Facets, CatalogError> {
        let mut db = self.lock_db();

        let (years, countries, cities) = if db.store.is_disk_backed("assets") {
            let batch = db.run_batch("assets | hidden == false | { year, country, city } | take all")?;
            let year_col = batch_col(&batch, "year");
            let country_col = batch_col(&batch, "country");
            let city_col = batch_col(&batch, "city");
            let mut year_counts = YearCounter::new();
            let mut country_counts: HashMap<&str, u64> = HashMap::new();
            let mut city_counts: HashMap<&str, u64> = HashMap::new();
            for i in 0..batch.n() {
                if let Some(y) = year_col.and_then(|c| col_i64(c, i)) {
                    year_counts.inc(y);
                }
                if let Some(country) = country_col.and_then(|c| c.text_at(i))
                    && !country.is_empty()
                {
                    *country_counts.entry(country).or_default() += 1;
                }
                if let Some(city) = city_col.and_then(|c| c.text_at(i))
                    && !city.is_empty()
                {
                    *city_counts.entry(city).or_default() += 1;
                }
            }
            build_asset_facets(year_counts, country_counts, city_counts)
        } else {
            let assets = db.store.collection("assets");
            let slots = assets.first().and_then(AssetSlots::from_row);
            let slots_ref = slots.as_ref();
            let hidden_slot = slots_ref.and_then(|s| s.hidden);
            let year_slot = slots_ref.and_then(|s| s.year);
            let country_slot = slots_ref.and_then(|s| s.country);
            let city_slot = slots_ref.and_then(|s| s.city);
            let mut year_counts = YearCounter::new();
            let mut country_counts: HashMap<&str, u64> = HashMap::new();
            let mut city_counts: HashMap<&str, u64> = HashMap::new();
            for row in assets {
                if cell_bool(get_cell(row, slots_ref, hidden_slot, "hidden")) {
                    continue;
                }
                if let Some(year) = get_cell(row, slots_ref, year_slot, "year").and_then(Cell::as_int) {
                    year_counts.inc(year);
                }
                if let Some(country) = get_cell(row, slots_ref, country_slot, "country").and_then(Cell::text)
                    && !country.is_empty()
                {
                    *country_counts.entry(country).or_default() += 1;
                }
                if let Some(city) = get_cell(row, slots_ref, city_slot, "city").and_then(Cell::text)
                    && !city.is_empty()
                {
                    *city_counts.entry(city).or_default() += 1;
                }
            }
            build_asset_facets(year_counts, country_counts, city_counts)
        };

        let album_counts = count_fk_col(&mut db, "album_assets", "album_id")?;
        let mut albums = collect_labeled_facets(&mut db, "albums", "title", &album_counts)?;
        albums.sort_unstable_by(|a, b| a.label.cmp(&b.label));

        let person_counts = count_fk_col(&mut db, "asset_persons", "person_id")?;
        let mut persons = collect_labeled_facets(&mut db, "persons", "name", &person_counts)?;
        persons.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
        persons.truncate(1000);

        let kw_counts = count_fk_col(&mut db, "asset_keywords", "keyword_id")?;
        let mut keywords = collect_labeled_facets(&mut db, "keywords", "path", &kw_counts)?;
        keywords.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
        keywords.truncate(1000);

        Ok(Facets {
            years,
            albums,
            persons,
            countries,
            cities,
            keywords,
        })
    }
}

fn build_asset_facets(
    year_counts: YearCounter,
    country_counts: HashMap<&str, u64>,
    city_counts: HashMap<&str, u64>,
) -> (Vec<FacetValue>, Vec<FacetValue>, Vec<FacetValue>) {
    let year_pairs = year_counts.into_sorted_pairs();
    let years = year_pairs
        .into_iter()
        .map(|(y, count)| FacetValue {
            label: y.to_string(),
            count,
        })
        .collect();

    let mut countries: Vec<FacetValue> = country_counts
        .into_iter()
        .map(|(label, count)| FacetValue {
            label: label.to_owned(),
            count,
        })
        .collect();
    countries.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));

    let mut cities: Vec<FacetValue> = city_counts
        .into_iter()
        .map(|(label, count)| FacetValue {
            label: label.to_owned(),
            count,
        })
        .collect();
    cities.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
    cities.truncate(1000);

    (years, countries, cities)
}

fn count_fk_col(db: &mut Db, table: &str, fk_col: &str) -> Result<IdCounter, CatalogError> {
    let mut counts = IdCounter::new();
    if db.store.is_disk_backed(table) {
        let batch = db.run_batch(&format!("{table} | {{ {fk_col} }} | take all"))?;
        if let Some(col) = batch_col(&batch, fk_col) {
            for i in 0..batch.n() {
                if let Some(id) = col_i64(col, i) {
                    counts.inc(id);
                }
            }
        }
    } else {
        for row in db.store.collection(table) {
            if let Some(id) = row.get(fk_col).and_then(Cell::as_int) {
                counts.inc(id);
            }
        }
    }
    Ok(counts)
}

fn collect_labeled_facets(
    db: &mut Db,
    table: &str,
    label_col: &str,
    counts: &IdCounter,
) -> Result<Vec<FacetValue>, CatalogError> {
    if db.store.is_disk_backed(table) {
        let batch = db.run_batch(&format!("{table} | {{ row_id, {label_col} }} | take all"))?;
        let Some(id_col) = batch_col(&batch, "row_id") else {
            return Ok(Vec::new());
        };
        let Some(lbl_col) = batch_col(&batch, label_col) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for i in 0..batch.n() {
            if let Some(id) = col_i64(id_col, i) {
                let count = counts.get(id);
                if count > 0
                    && let Some(label) = lbl_col.text_at(i)
                {
                    out.push(FacetValue {
                        label: label.to_owned(),
                        count,
                    });
                }
            }
        }
        return Ok(out);
    }
    Ok(db
        .store
        .collection(table)
        .iter()
        .filter_map(|row| {
            let id = row.get("row_id").and_then(Cell::as_int)?;
            let count = counts.get(id);
            if count == 0 {
                return None;
            }
            let label = row.get(label_col).and_then(Cell::text)?;
            Some(FacetValue {
                label: label.to_owned(),
                count,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{
        catalog::Catalog,
        date::CaptureTime,
        ingest::{AlbumDraft, AssetDraft, MediaFlags, PersonDraft, PlaceTags},
        tags::TagPolicy,
    };

    fn draft(uuid: &str, year: i32, city: Option<&str>, favorite: bool) -> AssetDraft {
        AssetDraft {
            uuid: uuid.to_owned(),
            rel_path: PathBuf::from(format!("{year}/{uuid}.jpg")),
            original_filename: format!("{uuid}.jpg"),
            content_hash: None,
            bytes: Some(10),
            format: Some("jpeg".into()),
            width: Some(1),
            height: Some(1),
            capture: CaptureTime::parse(&format!("{year}-05-17T09:30:00-04:00"), None),
            gps: city.map(|_| (41.6938, 44.8015)),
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

    fn seeded() -> Catalog {
        let mut catalog = Catalog::open_in_memory().unwrap();
        let root = catalog
            .root(
                std::path::Path::new("/library"),
                crate::catalog::RootKind::AppleExport,
            )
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
        let _ = TagPolicy::default();
        catalog
    }

    #[test]
    fn filters_by_year_album_and_place() {
        let catalog = seeded();
        let mut filter = AssetFilter {
            year: Some(2021),
            ..AssetFilter::default()
        };
        assert_eq!(catalog.query(&filter).unwrap().len(), 2);
        filter = AssetFilter {
            album: Some("Trip".into()),
            ..AssetFilter::default()
        };
        assert_eq!(catalog.query(&filter).unwrap().len(), 3);
        filter = AssetFilter {
            folder: Some("Travel".into()),
            ..AssetFilter::default()
        };
        assert_eq!(catalog.query(&filter).unwrap().len(), 3);
        filter = AssetFilter {
            city: Some("Batumi".into()),
            ..AssetFilter::default()
        };
        let found = catalog.query(&filter).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].uuid, "B");
        filter = AssetFilter {
            has_gps: Some(false),
            ..AssetFilter::default()
        };
        assert_eq!(catalog.query(&filter).unwrap().len(), 1);
        filter = AssetFilter {
            favorite: Some(true),
            ..AssetFilter::default()
        };
        assert_eq!(catalog.query(&filter).unwrap().len(), 1);
    }

    #[test]
    fn newest_first_and_paging() {
        let catalog = seeded();
        let filter = AssetFilter {
            limit: Some(1),
            ..AssetFilter::default()
        };
        let page = catalog.query(&filter).unwrap();
        assert_eq!(page.len(), 1);
        // B and C share a capture instant; the later row wins the tie.
        assert_eq!(page[0].uuid, "C");
        let page = catalog
            .query(&AssetFilter {
                limit: Some(1),
                offset: 1,
                ..AssetFilter::default()
            })
            .unwrap();
        assert_eq!(page[0].uuid, "B");
        let oldest = catalog
            .query(&AssetFilter {
                sort: SortOrder::CapturedOldestFirst,
                limit: Some(1),
                ..AssetFilter::default()
            })
            .unwrap();
        assert_eq!(oldest[0].uuid, "A");
    }

    #[test]
    fn facets_report_counts() {
        let catalog = seeded();
        let facets = catalog.facets().unwrap();
        assert_eq!(
            facets.years,
            vec![
                FacetValue {
                    label: "2021".into(),
                    count: 2
                },
                FacetValue {
                    label: "2020".into(),
                    count: 1
                },
            ]
        );
        assert_eq!(facets.albums.len(), 1);
        assert_eq!(facets.albums[0].count, 3);
        assert!(
            facets
                .cities
                .iter()
                .any(|city| city.label == "Tbilisi" && city.count == 1)
        );
        assert_eq!(catalog.count(&AssetFilter::default()).unwrap(), 3);
    }

    #[test]
    fn root_id_min_rating_and_root_counts_work_hot_and_cold() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("catalog.lin");
        let mut catalog = Catalog::open(&db_path).unwrap();
        let r1 = catalog
            .root(dir.path().join("f1").as_path(), crate::RootKind::Folder)
            .unwrap();
        let r2 = catalog
            .root(dir.path().join("f2").as_path(), crate::RootKind::Folder)
            .unwrap();
        let draft = |uuid: &str, rating: Option<u8>| AssetDraft {
            uuid: uuid.into(),
            rel_path: format!("{uuid}.jpg").into(),
            original_filename: format!("{uuid}.jpg"),
            content_hash: None,
            bytes: Some(10),
            format: Some("jpg".into()),
            width: None,
            height: None,
            capture: None,
            gps: None,
            place: PlaceTags::default(),
            favorite: false,
            hidden: false,
            rating,
            media: MediaFlags::default(),
            uti: None,
            date_added: None,
            date_modified: None,
            albums: vec![],
            keywords: vec![],
            persons: vec![],
            sidecar_path: None,
        };
        catalog
            .apply(r1, &[draft("u1", Some(5)), draft("u2", Some(2))])
            .unwrap();
        catalog.apply(r2, &[draft("u3", None)]).unwrap();

        let counts_hot = catalog.root_counts().unwrap();
        assert_eq!(counts_hot.get(&r1), Some(&2));
        assert_eq!(counts_hot.get(&r2), Some(&1));
        assert_eq!(
            catalog
                .query(&AssetFilter {
                    root_id: Some(r1),
                    ..AssetFilter::default()
                })
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            catalog
                .query(&AssetFilter {
                    min_rating: Some(3),
                    ..AssetFilter::default()
                })
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            catalog
                .count(&AssetFilter {
                    min_rating: Some(1),
                    ..AssetFilter::default()
                })
                .unwrap(),
            2
        );

        drop(catalog);
        let cold = Catalog::open(&db_path).unwrap();
        let counts_cold = cold.root_counts().unwrap();
        assert_eq!(counts_cold.get(&r1), Some(&2));
        assert_eq!(counts_cold.get(&r2), Some(&1));
        assert_eq!(
            cold.query(&AssetFilter {
                root_id: Some(r2),
                ..AssetFilter::default()
            })
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            cold.query(&AssetFilter {
                min_rating: Some(1),
                ..AssetFilter::default()
            })
            .unwrap()
            .len(),
            2
        );
        assert_eq!(
            cold.count(&AssetFilter {
                min_rating: Some(5),
                ..AssetFilter::default()
            })
            .unwrap(),
            1
        );
    }
}
