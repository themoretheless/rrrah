//! Non-blocking background worker pool that extracts all multi-lane `rrrah-dedup`
//! evidence in one pass per image: normalized pixel digest, 256-bit global dHash,
//! and spatial oriented-scale BRIEF features for crop/rotation matching.
#![allow(
    clippy::cast_precision_loss,
    clippy::items_after_statements,
    clippy::needless_pass_by_value,
    clippy::option_option,
    clippy::too_many_lines
)]

use std::{
    collections::HashSet,
    fmt::Write as _,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{JoinHandle, spawn},
};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rrrah_catalog::{
    GRADIENT_FEATURE_RECIPE_VERSION, LOCAL_FEATURE_RECIPE_VERSION, PHASH_FEATURE_RECIPE_VERSION,
    RANK_FEATURE_RECIPE_VERSION, StoredGradientFeatures, StoredLocalFeatures, StoredPhashFeatures,
    StoredRankFeatures, StoredVisualHash, compute_phash_and_color_sig,
};
use rrrah_core::MemoryBudget;
use rrrah_decode::DecodeRequest;
use rrrah_dedup::{
    animated::{AnimationBudget, AnimationKind, decode_animation},
    exposure::calibrate_rank_exposure_into,
    gradient::{GradientCellRecipe, extract_spatial_gradients_with_recipe},
    gradient_scale::extract_spatial_gradient_scales,
    linear::LinearRgbaView,
    local::{LocalPolicy, extract_spatial_oriented},
    ordinal::extract_rank_oriented,
    pages::{PageKind, decode_pages},
    pixels::{PIXEL_RECIPE_VERSION, Rgba8View},
    pyramid::{PyramidPolicy, extract_spatial_oriented_pyramid},
};

use crate::thumbs::{self, ThumbJob};

pub const VISUAL_FINGERPRINT_EDGE: u32 = 256;

#[derive(Debug, Clone)]
pub struct DedupFeatures {
    pub visual: StoredVisualHash,
    pub local: StoredLocalFeatures,
    pub gradients: StoredGradientFeatures,
    pub phash: StoredPhashFeatures,
    pub rank: StoredRankFeatures,
}

#[derive(Debug)]
pub struct VisualHashService {
    job_tx: Option<Sender<(i64, PathBuf)>>,
    result_rx: Receiver<Option<DedupFeatures>>,
    workers: Vec<JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    enqueued_ids: HashSet<i64>,
    enqueued: usize,
    completed: usize,
}

impl VisualHashService {
    #[must_use]
    pub fn spawn_with_wakeup(wakeup: crate::jobs::Wakeup) -> Self {
        let worker_count = std::thread::available_parallelism()
            .map_or(4, std::num::NonZero::get)
            .clamp(2, 6);
        let (job_tx, job_rx) = unbounded::<(i64, PathBuf)>();
        let (result_tx, result_rx) = unbounded::<Option<DedupFeatures>>();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let rx = job_rx.clone();
            let tx = result_tx.clone();
            let cancel_flag = Arc::clone(&cancel);
            let wakeup = wakeup.clone();
            let builder = std::thread::Builder::new().name(format!("rrrah-visual-dedup-{index}"));
            let handle = builder
                .spawn(move || {
                    for (asset_id, path) in rx {
                        if cancel_flag.load(Ordering::Relaxed) {
                            break;
                        }
                        let outcome = compute_dedup_features(asset_id, path, &cancel_flag);
                        if tx.send(outcome).is_err() {
                            break;
                        }
                        wakeup.notify();
                    }
                })
                .unwrap_or_else(|_| spawn(|| {}));
            workers.push(handle);
        }
        Self {
            job_tx: Some(job_tx),
            result_rx,
            workers,
            cancel,
            enqueued_ids: HashSet::new(),
            enqueued: 0,
            completed: 0,
        }
    }

    pub fn enqueue(&mut self, items: impl IntoIterator<Item = (i64, PathBuf)>) {
        let Some(tx) = &self.job_tx else {
            return;
        };
        for item in items {
            if !self.enqueued_ids.insert(item.0) {
                continue;
            }
            if tx.send(item).is_ok() {
                self.enqueued += 1;
            }
        }
    }

    pub fn try_recv(&mut self) -> Option<Option<DedupFeatures>> {
        match self.result_rx.try_recv() {
            Ok(outcome) => {
                self.completed += 1;
                Some(outcome)
            }
            Err(_) => None,
        }
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.completed < self.enqueued
    }

    #[must_use]
    pub fn progress(&self) -> (usize, usize) {
        (self.completed.min(self.enqueued), self.enqueued)
    }
}

impl Drop for VisualHashService {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.job_tx.take();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn srgb_to_linear_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let s = i as f32 / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        })
    })
}

fn hex_digest(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn compute_dedup_features(asset_id: i64, path: PathBuf, cancel: &AtomicBool) -> Option<DedupFeatures> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let job = ThumbJob {
        uuid: asset_id.to_string(),
        path: path.clone(),
    };
    let (src_w, src_h, thumb) = thumbs::load_with_source_size(&job, VISUAL_FINGERPRINT_EDGE)?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let max_pixels = u64::from(thumb.width) * u64::from(thumb.height);
    let view = Rgba8View::new(thumb.width, thumb.height, &thumb.rgba, max_pixels).ok()?;
    let digest = view.pixel_digest(|| cancel.load(Ordering::Relaxed)).ok()?;
    let pixel_digest = hex_digest(&digest);

    let lut = srgb_to_linear_lut();
    let mut linear = Vec::with_capacity(thumb.rgba.len());
    for chunk in thumb.rgba.as_chunks::<4>().0 {
        linear.push(lut[chunk[0] as usize]);
        linear.push(lut[chunk[1] as usize]);
        linear.push(lut[chunk[2] as usize]);
        linear.push(f32::from(chunk[3]) / 255.0);
    }

    let linear_view = LinearRgbaView::new(thumb.width, thumb.height, &linear, max_pixels, || {
        cancel.load(Ordering::Relaxed)
    })
    .ok()?;
    let fp = linear_view.fingerprint(|| cancel.load(Ordering::Relaxed)).ok()?;

    let local_policy = LocalPolicy {
        max_pixels,
        max_candidates: usize::try_from(max_pixels).unwrap_or(65_536).max(1),
        max_features: 64,
        minimum_corner_score: 1e-4,
    };
    let local_pyramid_policy = PyramidPolicy {
        local: local_policy,
        max_levels: 3,
        max_total_pixels: max_pixels.saturating_mul(2).max(1),
        max_total_features: 96,
    };
    let features = extract_spatial_oriented_pyramid(&linear_view, local_pyramid_policy, 4, 4, 2, || {
        cancel.load(Ordering::Relaxed)
    })
    .or_else(|_| {
        extract_spatial_oriented(&linear_view, local_policy, 4, 4, 2, || {
            cancel.load(Ordering::Relaxed)
        })
    })
    .unwrap_or_default();

    let grad_policy = LocalPolicy {
        max_pixels,
        max_candidates: usize::try_from(max_pixels).unwrap_or(65_536).max(1),
        max_features: 24,
        minimum_corner_score: 1e-4,
    };
    let grad_pyramid_policy = PyramidPolicy {
        local: grad_policy,
        max_levels: 3,
        max_total_pixels: max_pixels.saturating_mul(3).max(1),
        max_total_features: 48,
    };
    let grad_features = extract_spatial_gradient_scales(
        &linear_view,
        grad_pyramid_policy,
        &[1.0, std::f64::consts::SQRT_2, 2.0],
        max_pixels.saturating_mul(3).max(1),
        GradientCellRecipe::Interpolated,
        (4, 4, 2),
        || cancel.load(Ordering::Relaxed),
    )
    .or_else(|_| {
        extract_spatial_gradients_with_recipe(
            &linear_view,
            grad_policy,
            32 * 512,
            GradientCellRecipe::Interpolated,
            (4, 4, 2),
            || cancel.load(Ordering::Relaxed),
        )
    })
    .unwrap_or_default();

    let rank_policy = LocalPolicy {
        max_pixels,
        max_candidates: usize::try_from(max_pixels).unwrap_or(65_536).max(1),
        max_features: 64,
        minimum_corner_score: 1e-4,
    };
    let mut rank_scratch = vec![0.0_f32; linear.len()];
    let rank_features = match calibrate_rank_exposure_into(
        &linear_view,
        &mut rank_scratch,
        max_pixels.saturating_mul(3).max(1),
        || cancel.load(Ordering::Relaxed),
    ) {
        Ok((calibrated, _)) => {
            extract_rank_oriented(&calibrated, rank_policy, || cancel.load(Ordering::Relaxed))
        }
        Err(_) => extract_rank_oriented(&linear_view, rank_policy, || cancel.load(Ordering::Relaxed)),
    }
    .unwrap_or_default();
    drop(rank_scratch);

    let (w, h) = if src_w > 0 && src_h > 0 {
        (src_w, src_h)
    } else {
        (thumb.width, thumb.height)
    };
    let (phash_variants, color_sig) = compute_phash_and_color_sig(thumb.width, thumb.height, &thumb.rgba);
    let container_digest = compute_container_digest(&path, cancel);

    Some(DedupFeatures {
        visual: StoredVisualHash {
            asset_id,
            recipe: PIXEL_RECIPE_VERSION,
            variants: fp.variants,
            mean_linear_rgb: fp.mean_linear_rgb,
            luminance_stddev: fp.luminance_stddev,
            width: w,
            height: h,
        },
        local: StoredLocalFeatures {
            asset_id,
            recipe: LOCAL_FEATURE_RECIPE_VERSION,
            width: w,
            height: h,
            pixel_digest,
            features,
        },
        gradients: StoredGradientFeatures {
            asset_id,
            recipe: GRADIENT_FEATURE_RECIPE_VERSION,
            width: w,
            height: h,
            features: grad_features,
        },
        phash: StoredPhashFeatures {
            asset_id,
            recipe: PHASH_FEATURE_RECIPE_VERSION,
            variants: phash_variants,
            color_sig,
        },
        rank: StoredRankFeatures {
            asset_id,
            recipe: RANK_FEATURE_RECIPE_VERSION,
            width: w,
            height: h,
            container_digest,
            features: rank_features,
        },
    })
}

fn compute_container_digest(path: &Path, cancel: &AtomicBool) -> String {
    if cancel.load(Ordering::Relaxed) {
        return String::new();
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return String::new();
    };
    let ext = ext.to_ascii_lowercase();
    enum Kind {
        Anim(&'static str, AnimationKind),
        Page(&'static str, PageKind),
    }
    let kind = match ext.as_str() {
        "gif" => Kind::Anim("gif", AnimationKind::Gif),
        "apng" => Kind::Anim("apng", AnimationKind::Apng),
        "png" => {
            let Ok(mut file) = std::fs::File::open(path) else {
                return String::new();
            };
            let mut prefix = [0u8; 256];
            let Ok(n) = file.read(&mut prefix) else {
                return String::new();
            };
            if prefix[..n].windows(4).any(|w| w == b"acTL") {
                Kind::Anim("apng", AnimationKind::Apng)
            } else {
                return String::new();
            }
        }
        "webp" => {
            let Ok(mut file) = std::fs::File::open(path) else {
                return String::new();
            };
            let mut prefix = [0u8; 64];
            let Ok(n) = file.read(&mut prefix) else {
                return String::new();
            };
            if prefix[..n].windows(4).any(|w| w == b"ANIM") {
                Kind::Anim("webp", AnimationKind::Webp)
            } else {
                return String::new();
            }
        }
        "tif" | "tiff" => Kind::Page("tiff", PageKind::Tiff),
        "ico" | "cur" => Kind::Page("icon", PageKind::Icon),
        "dcx" => Kind::Page("dcx", PageKind::Dcx),
        _ => return String::new(),
    };
    let request = DecodeRequest::new(path);
    let limits = AnimationBudget {
        max_frames: 64,
        max_pixels: 8_000_000,
        max_file_bytes: 32 * 1024 * 1024,
    };
    let budget = MemoryBudget::new(32 * 1024 * 1024);
    match kind {
        Kind::Anim(tag, anim_kind) => {
            let Ok(anim) = decode_animation(&request, anim_kind, limits, &budget, || {
                cancel.load(Ordering::Relaxed)
            }) else {
                return String::new();
            };
            if anim.frame_count() <= 1 {
                return String::new();
            }
            match anim.timeline_digest(|| cancel.load(Ordering::Relaxed)) {
                Ok(digest) => format!("anim:{tag}:{}", hex_digest(&digest)),
                Err(_) => String::new(),
            }
        }
        Kind::Page(tag, page_kind) => {
            let Ok(pages) = decode_pages(&request, page_kind, limits, &budget, || {
                cancel.load(Ordering::Relaxed)
            }) else {
                return String::new();
            };
            if pages.page_count() <= 1 {
                return String::new();
            }
            match pages.page_digest(|| cancel.load(Ordering::Relaxed)) {
                Ok(digest) => format!("pages:{tag}:{}", hex_digest(&digest)),
                Err(_) => String::new(),
            }
        }
    }
}
