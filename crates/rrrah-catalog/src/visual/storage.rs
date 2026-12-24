//! `lin` persistence helpers for visual hashes, local/rank/gradient descriptors,
//! pHash signatures, and missing-feature discovery.
#![allow(clippy::cast_possible_wrap, clippy::missing_errors_doc)]

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use lin::{Cell, Db, RecordBatch, Row, Value};
use rrrah_dedup::pixels::PIXEL_RECIPE_VERSION;

use super::{
    GRADIENT_FEATURE_RECIPE_VERSION, LOCAL_FEATURE_RECIPE_VERSION, PHASH_FEATURE_RECIPE_VERSION,
    RANK_FEATURE_RECIPE_VERSION, StoredGradientFeatures, StoredLocalFeatures, StoredPhashFeatures,
    StoredRankFeatures, StoredVisualHash,
    codec::{
        FastBuildHasher, FastHashMap, FastHashSet, decode_color_sig, decode_gradient_features,
        decode_local_features, decode_phash_variants, decode_rank_features, decode_variants,
        encode_color_sig, encode_gradient_features, encode_local_features, encode_phash_variants,
        encode_variants,
    },
};
use crate::{
    AssetFilter, Catalog, CatalogError,
    catalog::{update_asset_fields, val_str},
};

fn decode_rows_parallel<T: Send>(rows: &[Row], map_row: impl Fn(&Row) -> Option<T> + Sync) -> Vec<T> {
    if rows.len() < 64 {
        return rows.iter().filter_map(map_row).collect();
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .clamp(2, 8)
        .min(rows.len());
    let chunk_size = rows.len().div_ceil(workers).max(1);
    let chunks: Vec<Vec<T>> = std::thread::scope(|scope| {
        let handles: Vec<_> = rows
            .chunks(chunk_size)
            .map(|chunk| {
                let map_ref = &map_row;
                scope.spawn(move || {
                    let mut local = Vec::with_capacity(chunk.len());
                    for row in chunk {
                        if let Some(item) = map_ref(row) {
                            local.push(item);
                        }
                    }
                    local
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let total: usize = chunks.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for mut chunk in chunks {
        out.append(&mut chunk);
    }
    out
}

fn promote_and_collect_recipes(db: &mut Db, table: &str) -> Result<FastHashMap<i64, i64>, CatalogError> {
    if db.store.is_disk_backed(table) {
        db.store.try_promote_disk_col(table)?;
    }
    let rows = db.store.collection(table);
    let mut existing = FastHashMap::with_capacity_and_hasher(rows.len(), FastBuildHasher);
    for row in rows {
        if let Some(id) = row.get("asset_id").and_then(Cell::as_int) {
            let recipe = row.get("recipe").and_then(Cell::as_int).unwrap_or(0);
            existing.insert(id, recipe);
        }
    }
    Ok(existing)
}

fn make_schema(cols: &[&str]) -> Arc<[String]> {
    cols.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>().into()
}

fn valid_recipe(row: &Row) -> Option<u32> {
    row.get("recipe")
        .and_then(Cell::as_int)
        .filter(|&r| r >= 1)
        .and_then(|r| u32::try_from(r).ok())
}

fn positive_dim(row: &Row, col: &str) -> u32 {
    row.get(col)
        .and_then(Cell::as_int)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0)
}

impl Catalog {
    fn with_collection_rows<T>(&self, table: &str, f: impl FnOnce(&[Row]) -> T) -> Result<T, CatalogError> {
        let mut db = self.lock_db();
        if db.store.is_disk_backed(table) {
            let rows = db.run(&format!("{table} | take all"))?.into_rows();
            Ok(f(&rows))
        } else {
            Ok(f(db.store.collection(table)))
        }
    }

    fn collect_recipe_asset_ids(
        &self,
        table: &str,
        exact_recipe: i64,
        expected_variants_hex_len: Option<usize>,
    ) -> Result<FastHashSet<i64>, CatalogError> {
        self.with_collection_rows(table, |rows| {
            let mut ids = FastHashSet::with_capacity_and_hasher(rows.len(), FastBuildHasher);
            for row in rows {
                if row.get("recipe").and_then(Cell::as_int) != Some(exact_recipe) {
                    continue;
                }
                if let Some(hex_len) = expected_variants_hex_len {
                    let valid = row
                        .get("variants")
                        .and_then(Cell::text)
                        .is_some_and(|s| s.len() == hex_len && s.bytes().all(|b| b.is_ascii_hexdigit()));
                    if !valid {
                        continue;
                    }
                }
                if let Some(asset_id) = row.get("asset_id").and_then(Cell::as_int) {
                    ids.insert(asset_id);
                }
            }
            ids
        })
    }

    /// Non-hidden, non-video assets lacking any current-recipe `visual_hashes`,
    /// `local_features`, `gradient_features`, `phash_features`, or `rank_features`.
    pub fn assets_missing_visual_hash(&self) -> Result<Vec<(i64, PathBuf)>, CatalogError> {
        let have_visual = self.collect_recipe_asset_ids(
            "visual_hashes",
            i64::from(PIXEL_RECIPE_VERSION),
            Some(8 * 4 * 16),
        )?;
        let have_local =
            self.collect_recipe_asset_ids("local_features", i64::from(LOCAL_FEATURE_RECIPE_VERSION), None)?;
        let have_grad = self.collect_recipe_asset_ids(
            "gradient_features",
            i64::from(GRADIENT_FEATURE_RECIPE_VERSION),
            None,
        )?;
        let have_phash = self.collect_recipe_asset_ids(
            "phash_features",
            i64::from(PHASH_FEATURE_RECIPE_VERSION),
            Some(8 * 16),
        )?;
        let have_rank =
            self.collect_recipe_asset_ids("rank_features", i64::from(RANK_FEATURE_RECIPE_VERSION), None)?;
        let roots: HashMap<i64, PathBuf> = self.roots()?.into_iter().map(|r| (r.id, r.path)).collect();
        let assets = self.query(&AssetFilter {
            include_hidden: false,
            limit: None,
            ..AssetFilter::default()
        })?;
        let mut missing = Vec::new();
        for asset in assets {
            if asset.is_video
                || (have_visual.contains(&asset.id)
                    && have_local.contains(&asset.id)
                    && have_grad.contains(&asset.id)
                    && have_phash.contains(&asset.id)
                    && have_rank.contains(&asset.id))
            {
                continue;
            }
            if let Some(root) = roots.get(&asset.root_id) {
                missing.push((asset.id, root.join(&asset.rel_path)));
            }
        }
        Ok(missing)
    }

    pub fn visual_hash_count(&self) -> Result<u64, CatalogError> {
        let db = self.lock_db();
        Ok(db.store.get_col_count("visual_hashes") as u64)
    }

    /// Persists new perceptual fingerprints and backfills missing asset dimensions.
    pub fn upsert_visual_hashes(&mut self, rows: &[StoredVisualHash]) -> Result<usize, CatalogError> {
        self.ensure_writable()?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut db = self.lock_db();
        if db.store.is_disk_backed("assets") {
            db.store.try_promote_disk_col("assets")?;
        }
        let existing = promote_and_collect_recipes(&mut db, "visual_hashes")?;

        let missing_dims: HashSet<i64> = db
            .store
            .collection("assets")
            .iter()
            .filter_map(|row| {
                let id = row.get("row_id").and_then(Cell::as_int)?;
                let has_w = row.get("width").and_then(Cell::as_int).is_some_and(|w| w > 0);
                let has_h = row.get("height").and_then(Cell::as_int).is_some_and(|h| h > 0);
                (!has_w || !has_h).then_some(id)
            })
            .collect();

        let cols = make_schema(&[
            "id", "asset_id", "recipe", "h0", "h1", "h2", "h3", "variants", "mean_r", "mean_g", "mean_b",
            "stddev", "width", "height",
        ]);
        let mut batch = RecordBatch::with_capacity(cols, rows.len());
        let mut dim_updates = Vec::new();
        let mut seen_in_call = HashSet::new();

        for row in rows {
            if existing.get(&row.asset_id) == Some(&i64::from(row.recipe))
                || !seen_in_call.insert(row.asset_id)
            {
                continue;
            }
            if existing.contains_key(&row.asset_id) {
                db.execute(&format!(
                    "delete visual_hashes[asset_id == {}] cas each",
                    row.asset_id
                ))?;
            }
            let primary = row.variants[0];
            batch.push_cells([
                Cell::from_text(format!("vh-{}", row.asset_id)),
                Cell::Int(row.asset_id),
                Cell::Int(i64::from(row.recipe)),
                Cell::Int(primary[0] as i64),
                Cell::Int(primary[1] as i64),
                Cell::Int(primary[2] as i64),
                Cell::Int(primary[3] as i64),
                Cell::from_text(encode_variants(&row.variants)),
                Cell::Float(row.mean_linear_rgb[0]),
                Cell::Float(row.mean_linear_rgb[1]),
                Cell::Float(row.mean_linear_rgb[2]),
                Cell::Float(row.luminance_stddev),
                Cell::Int(i64::from(row.width)),
                Cell::Int(i64::from(row.height)),
            ]);
            if row.width > 0 && row.height > 0 && missing_dims.contains(&row.asset_id) {
                dim_updates.push((row.asset_id, row.width, row.height));
            }
        }

        let inserted = batch.n();
        if inserted > 0 {
            db.insert_batch("visual_hashes", &batch)?;
        }
        for (asset_id, width, height) in dim_updates {
            let _ = update_asset_fields(
                &mut db,
                asset_id,
                &asset_id.to_string(),
                vec![
                    ("width".to_owned(), Value::Int(i64::from(width))),
                    ("height".to_owned(), Value::Int(i64::from(height))),
                    ("updated_at".to_owned(), val_str(&crate::date::utc_now_iso())),
                ],
            );
        }
        Ok(inserted)
    }

    pub fn load_visual_hashes(&self) -> Result<Vec<StoredVisualHash>, CatalogError> {
        let target_recipe = i64::from(PIXEL_RECIPE_VERSION);
        self.with_collection_rows("visual_hashes", |rows| {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                if row.get("recipe").and_then(Cell::as_int) != Some(target_recipe) {
                    continue;
                }
                let Some(asset_id) = row.get("asset_id").and_then(Cell::as_int) else {
                    continue;
                };
                let Some(variants_str) = row.get("variants").and_then(Cell::text) else {
                    continue;
                };
                let Some(variants) = decode_variants(variants_str) else {
                    continue;
                };
                let mean_r = row.get("mean_r").and_then(Cell::as_f64).unwrap_or(0.0);
                let mean_g = row.get("mean_g").and_then(Cell::as_f64).unwrap_or(0.0);
                let mean_b = row.get("mean_b").and_then(Cell::as_f64).unwrap_or(0.0);
                let stddev = row.get("stddev").and_then(Cell::as_f64).unwrap_or(0.0);
                out.push(StoredVisualHash {
                    asset_id,
                    recipe: PIXEL_RECIPE_VERSION,
                    variants,
                    mean_linear_rgb: [mean_r, mean_g, mean_b],
                    luminance_stddev: stddev,
                    width: positive_dim(row, "width"),
                    height: positive_dim(row, "height"),
                });
            }
            out
        })
    }

    pub fn upsert_local_features(&mut self, rows: &[StoredLocalFeatures]) -> Result<usize, CatalogError> {
        self.ensure_writable()?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut db = self.lock_db();
        let existing = promote_and_collect_recipes(&mut db, "local_features")?;
        let cols = make_schema(&[
            "id",
            "asset_id",
            "recipe",
            "width",
            "height",
            "pixel_digest",
            "features",
        ]);
        let mut batch = RecordBatch::with_capacity(cols, rows.len());
        let mut seen = HashSet::new();
        for row in rows {
            if existing.get(&row.asset_id) == Some(&i64::from(row.recipe)) || !seen.insert(row.asset_id) {
                continue;
            }
            if existing.contains_key(&row.asset_id) {
                db.execute(&format!(
                    "delete local_features[asset_id == {}] cas each",
                    row.asset_id
                ))?;
            }
            batch.push_cells([
                Cell::from_text(format!("lf-{}", row.asset_id)),
                Cell::Int(row.asset_id),
                Cell::Int(i64::from(row.recipe)),
                Cell::Int(i64::from(row.width)),
                Cell::Int(i64::from(row.height)),
                Cell::from_text(&row.pixel_digest),
                Cell::from_text(encode_local_features(&row.features)),
            ]);
        }
        let inserted = batch.n();
        if inserted > 0 {
            db.insert_batch("local_features", &batch)?;
        }
        Ok(inserted)
    }

    pub fn load_local_features(&self) -> Result<Vec<StoredLocalFeatures>, CatalogError> {
        let target_recipe = LOCAL_FEATURE_RECIPE_VERSION;
        self.with_collection_rows("local_features", |rows| {
            decode_rows_parallel(rows, |row| {
                let recipe = valid_recipe(row).filter(|&r| r == target_recipe)?;
                let asset_id = row.get("asset_id").and_then(Cell::as_int)?;
                let pixel_digest = row
                    .get("pixel_digest")
                    .and_then(Cell::text)
                    .unwrap_or("")
                    .to_owned();
                let features = row
                    .get("features")
                    .and_then(Cell::text)
                    .and_then(decode_local_features)
                    .unwrap_or_default();
                Some(StoredLocalFeatures {
                    asset_id,
                    recipe,
                    width: positive_dim(row, "width"),
                    height: positive_dim(row, "height"),
                    pixel_digest,
                    features,
                })
            })
        })
    }

    /// Reads only `(asset_id, width, height, pixel_digest)` from `local_features`
    /// without hex-decoding the `features` descriptor blob.
    pub fn load_pixel_digests(&self) -> Result<Vec<(i64, u32, u32, String)>, CatalogError> {
        let target_recipe = LOCAL_FEATURE_RECIPE_VERSION;
        self.with_collection_rows("local_features", |rows| {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                if valid_recipe(row).as_ref().is_none_or(|&r| r != target_recipe) {
                    continue;
                }
                let Some(asset_id) = row.get("asset_id").and_then(Cell::as_int) else {
                    continue;
                };
                let width = positive_dim(row, "width");
                let height = positive_dim(row, "height");
                let pixel_digest = row
                    .get("pixel_digest")
                    .and_then(Cell::text)
                    .unwrap_or("")
                    .to_owned();
                if width > 0 && height > 0 && !pixel_digest.is_empty() {
                    out.push((asset_id, width, height, pixel_digest));
                }
            }
            out
        })
    }

    pub fn upsert_gradient_features(
        &mut self,
        rows: &[StoredGradientFeatures],
    ) -> Result<usize, CatalogError> {
        self.ensure_writable()?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut db = self.lock_db();
        let existing = promote_and_collect_recipes(&mut db, "gradient_features")?;
        let cols = make_schema(&["id", "asset_id", "recipe", "width", "height", "features"]);
        let mut batch = RecordBatch::with_capacity(cols, rows.len());
        let mut seen = HashSet::new();
        for row in rows {
            if existing.get(&row.asset_id) == Some(&i64::from(row.recipe)) || !seen.insert(row.asset_id) {
                continue;
            }
            if existing.contains_key(&row.asset_id) {
                db.execute(&format!(
                    "delete gradient_features[asset_id == {}] cas each",
                    row.asset_id
                ))?;
            }
            batch.push_cells([
                Cell::from_text(format!("gf-{}", row.asset_id)),
                Cell::Int(row.asset_id),
                Cell::Int(i64::from(row.recipe)),
                Cell::Int(i64::from(row.width)),
                Cell::Int(i64::from(row.height)),
                Cell::from_text(encode_gradient_features(&row.features)),
            ]);
        }
        let inserted = batch.n();
        if inserted > 0 {
            db.insert_batch("gradient_features", &batch)?;
        }
        Ok(inserted)
    }

    pub fn load_gradient_features(&self) -> Result<Vec<StoredGradientFeatures>, CatalogError> {
        let target_recipe = GRADIENT_FEATURE_RECIPE_VERSION;
        self.with_collection_rows("gradient_features", |rows| {
            decode_rows_parallel(rows, |row| {
                let recipe = valid_recipe(row).filter(|&r| r == target_recipe)?;
                let asset_id = row.get("asset_id").and_then(Cell::as_int)?;
                let features = row
                    .get("features")
                    .and_then(Cell::text)
                    .and_then(decode_gradient_features)
                    .unwrap_or_default();
                Some(StoredGradientFeatures {
                    asset_id,
                    recipe,
                    width: positive_dim(row, "width"),
                    height: positive_dim(row, "height"),
                    features,
                })
            })
        })
    }

    pub fn upsert_rank_features(&mut self, rows: &[StoredRankFeatures]) -> Result<usize, CatalogError> {
        self.ensure_writable()?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut db = self.lock_db();
        let existing = promote_and_collect_recipes(&mut db, "rank_features")?;
        let cols = make_schema(&[
            "id",
            "asset_id",
            "recipe",
            "width",
            "height",
            "container_digest",
            "features",
        ]);
        let mut batch = RecordBatch::with_capacity(cols, rows.len());
        let mut seen = HashSet::new();
        for row in rows {
            if existing.get(&row.asset_id) == Some(&i64::from(row.recipe)) || !seen.insert(row.asset_id) {
                continue;
            }
            if existing.contains_key(&row.asset_id) {
                db.execute(&format!(
                    "delete rank_features[asset_id == {}] cas each",
                    row.asset_id
                ))?;
            }
            batch.push_cells([
                Cell::from_text(format!("rf-{}", row.asset_id)),
                Cell::Int(row.asset_id),
                Cell::Int(i64::from(row.recipe)),
                Cell::Int(i64::from(row.width)),
                Cell::Int(i64::from(row.height)),
                Cell::from_text(&row.container_digest),
                Cell::from_text(encode_local_features(&row.features)),
            ]);
        }
        let inserted = batch.n();
        if inserted > 0 {
            db.insert_batch("rank_features", &batch)?;
        }
        Ok(inserted)
    }

    pub fn load_rank_features(&self) -> Result<Vec<StoredRankFeatures>, CatalogError> {
        let target_recipe = RANK_FEATURE_RECIPE_VERSION;
        self.with_collection_rows("rank_features", |rows| {
            decode_rows_parallel(rows, |row| {
                let recipe = valid_recipe(row).filter(|&r| r == target_recipe)?;
                let asset_id = row.get("asset_id").and_then(Cell::as_int)?;
                let container_digest = row
                    .get("container_digest")
                    .and_then(Cell::text)
                    .unwrap_or("")
                    .to_owned();
                let features = row
                    .get("features")
                    .and_then(Cell::text)
                    .and_then(decode_rank_features)
                    .unwrap_or_default();
                Some(StoredRankFeatures {
                    asset_id,
                    recipe,
                    width: positive_dim(row, "width"),
                    height: positive_dim(row, "height"),
                    container_digest,
                    features,
                })
            })
        })
    }

    pub fn load_container_digests(&self) -> Result<Vec<(i64, String)>, CatalogError> {
        self.with_collection_rows("rank_features", |rows| {
            let mut out = Vec::new();
            for row in rows {
                let Some(asset_id) = row.get("asset_id").and_then(Cell::as_int) else {
                    continue;
                };
                let digest = row.get("container_digest").and_then(Cell::text).unwrap_or("");
                if !digest.is_empty() {
                    out.push((asset_id, digest.to_owned()));
                }
            }
            out
        })
    }

    pub fn upsert_phash_features(&mut self, rows: &[StoredPhashFeatures]) -> Result<usize, CatalogError> {
        self.ensure_writable()?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut db = self.lock_db();
        let existing = promote_and_collect_recipes(&mut db, "phash_features")?;
        let cols = make_schema(&["id", "asset_id", "recipe", "phash", "variants", "color_sig"]);
        let mut batch = RecordBatch::with_capacity(cols, rows.len());
        let mut seen = HashSet::new();
        for row in rows {
            if existing.get(&row.asset_id) == Some(&i64::from(row.recipe)) || !seen.insert(row.asset_id) {
                continue;
            }
            if existing.contains_key(&row.asset_id) {
                db.execute(&format!(
                    "delete phash_features[asset_id == {}] cas each",
                    row.asset_id
                ))?;
            }
            batch.push_cells([
                Cell::from_text(format!("pf-{}", row.asset_id)),
                Cell::Int(row.asset_id),
                Cell::Int(i64::from(row.recipe)),
                Cell::Int(row.variants[0] as i64),
                Cell::from_text(encode_phash_variants(&row.variants)),
                Cell::from_text(encode_color_sig(&row.color_sig)),
            ]);
        }
        let inserted = batch.n();
        if inserted > 0 {
            db.insert_batch("phash_features", &batch)?;
        }
        Ok(inserted)
    }

    pub fn load_phash_features(&self) -> Result<Vec<StoredPhashFeatures>, CatalogError> {
        let target_recipe = i64::from(PHASH_FEATURE_RECIPE_VERSION);
        self.with_collection_rows("phash_features", |rows| {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                if row.get("recipe").and_then(Cell::as_int) != Some(target_recipe) {
                    continue;
                }
                let Some(asset_id) = row.get("asset_id").and_then(Cell::as_int) else {
                    continue;
                };
                let Some(variants) = row
                    .get("variants")
                    .and_then(Cell::text)
                    .and_then(decode_phash_variants)
                else {
                    continue;
                };
                let color_sig = row
                    .get("color_sig")
                    .and_then(Cell::text)
                    .and_then(decode_color_sig)
                    .unwrap_or([0; 24]);
                out.push(StoredPhashFeatures {
                    asset_id,
                    recipe: PHASH_FEATURE_RECIPE_VERSION,
                    variants,
                    color_sig,
                });
            }
            out
        })
    }
}
