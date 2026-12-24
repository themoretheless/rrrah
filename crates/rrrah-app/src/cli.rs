//! Command-line parsing, metadata inspection, and cache-limit configuration.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::Parser;
use directories::ProjectDirs;
use rrrah_cache::{
    CacheKey, DEFAULT_MAX_DISK_CACHE_BYTES, DEFAULT_RAM_CACHE_BYTES, DiskMosaicCache, SourceFingerprint,
};
use rrrah_core::DecodedMosaic;
use rrrah_decode::{DecodeRequest, DecodeTimings, NativeRawDecoder, RawDecoder};

use crate::loader::prepare_quality_raw;
use crate::{gallery, model_asset};

#[derive(Debug, Clone, Copy, Default, clap::ValueEnum)]
pub(crate) enum UntaggedColor {
    #[default]
    Strict,
    Srgb,
    LinearSrgb,
}
impl UntaggedColor {
    pub(crate) fn apply(self, request: &mut DecodeRequest) {
        request.assume_untagged_srgb = matches!(self, Self::Srgb);
        request.assume_untagged_linear_srgb = matches!(self, Self::LinearSrgb);
    }
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum RlaAlphaChoice {
    Straight,
    Premultiplied,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum RlaFloatOrderChoice {
    Little,
    Big,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum RlaColorChoice {
    Srgb,
    LinearSrgb,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RasterInterpretation {
    pub(crate) color: UntaggedColor,
    pub(crate) pfm_top_down: bool,
    pub(crate) alpha: Option<rrrah_decode::RlaAlphaMode>,
    pub(crate) float_order: Option<rrrah_decode::RlaFloatByteOrder>,
    pub(crate) rla_color: Option<rrrah_decode::RlaColorSpace>,
    pub(crate) pq_white: Option<f32>,
    pub(crate) hlg_display: Option<(f32, f32, f32)>,
    pub(crate) rpf: Option<(
        [u16; 3],
        Option<u16>,
        rrrah_decode::RlaAlphaMode,
        rrrah_decode::RlaColorSpace,
    )>,
}
impl From<UntaggedColor> for RasterInterpretation {
    fn from(color: UntaggedColor) -> Self {
        Self {
            color,
            pfm_top_down: false,
            alpha: None,
            float_order: None,
            rla_color: None,
            pq_white: None,
            hlg_display: None,
            rpf: None,
        }
    }
}
impl RasterInterpretation {
    pub(crate) fn apply(self, request: &mut DecodeRequest) {
        self.color.apply(request);
        request.pfm_top_down = self.pfm_top_down;
        request.rla_alpha_mode = self.alpha;
        request.rla_float_byte_order = self.float_order;
        request.rla_color_space = self.rla_color;
        request.pq_reference_white_nits = self.pq_white;
        request.hlg_display = self.hlg_display;
        request.rpf_interpretation =
            self.rpf.map(
                |(rgb, matte, alpha_mode, color)| rrrah_decode::RpfRasterInterpretation {
                    rgb,
                    matte,
                    alpha_mode,
                    color_space: match color {
                        rrrah_decode::RlaColorSpace::Srgb => rrrah_core::RasterColorSpace::Srgb,
                        rrrah_decode::RlaColorSpace::LinearSrgb => rrrah_core::RasterColorSpace::LinearSrgb,
                    },
                },
            );
    }
}
impl Cli {
    pub(crate) fn raster_interpretation(&self) -> RasterInterpretation {
        RasterInterpretation {
            rpf: self.rpf_rgb.as_ref().zip(self.rpf_alpha).zip(self.rpf_color).map(
                |((rgb, alpha), color)| {
                    (
                        [rgb[0], rgb[1], rgb[2]],
                        self.rpf_matte,
                        match alpha {
                            RlaAlphaChoice::Straight => rrrah_decode::RlaAlphaMode::Straight,
                            RlaAlphaChoice::Premultiplied => rrrah_decode::RlaAlphaMode::Premultiplied,
                        },
                        match color {
                            RlaColorChoice::Srgb => rrrah_decode::RlaColorSpace::Srgb,
                            RlaColorChoice::LinearSrgb => rrrah_decode::RlaColorSpace::LinearSrgb,
                        },
                    )
                },
            ),
            color: self.untagged_color,
            pfm_top_down: self.pfm_top_down,
            pq_white: self.pq_reference_white_nits,
            hlg_display: self
                .hlg_reference_white_nits
                .zip(self.hlg_peak_nits)
                .zip(self.hlg_system_gamma)
                .map(|((white, peak), gamma)| (white, peak, gamma)),
            rla_color: self.rla_color.map(|color| match color {
                RlaColorChoice::Srgb => rrrah_decode::RlaColorSpace::Srgb,
                RlaColorChoice::LinearSrgb => rrrah_decode::RlaColorSpace::LinearSrgb,
            }),
            float_order: self.rla_float_byte_order.map(|order| match order {
                RlaFloatOrderChoice::Little => rrrah_decode::RlaFloatByteOrder::Little,
                RlaFloatOrderChoice::Big => rrrah_decode::RlaFloatByteOrder::Big,
            }),
            alpha: self.rla_alpha.map(|value| match value {
                RlaAlphaChoice::Straight => rrrah_decode::RlaAlphaMode::Straight,
                RlaAlphaChoice::Premultiplied => rrrah_decode::RlaAlphaMode::Premultiplied,
            }),
        }
    }
}

pub(crate) fn parse_pq_white(value: &str) -> Result<f32, String> {
    let white: f32 = value
        .parse()
        .map_err(|_| "Expected a luminance number".to_owned())?;
    if !white.is_finite() || !(1.0..=10000.0).contains(&white) {
        return Err("Reference white must be between 1 and 10000 cd/m²".to_owned());
    }
    Ok(white)
}

pub(crate) fn parse_hlg_gamma(value: &str) -> Result<f32, String> {
    let gamma: f32 = value.parse().map_err(|_| "Expected a gamma number".to_owned())?;
    if !gamma.is_finite() || !(0.1..=4.0).contains(&gamma) {
        return Err("HLG gamma must be between 0.1 and 4".to_owned());
    }
    Ok(gamma)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum DemosaicAlgorithmChoice {
    #[default]
    Auto,
    Nearest,
    Bilinear,
    SmoothHue,
    LarochePrescott,
    HamiltonAdams,
    #[value(alias = "mhc")]
    MalvarHeCutler,
    Ppg,
    Vng,
    Rcd,
    Ahd,
    Lmmse,
    Dcb,
    Igv,
    Amaze,
    AmazeVng,
    AmazeLmmse,
    RcdVng,
    RcdLmmse,
    DcbVng,
    XtransDirectional,
    XtransMarkesteijn,
    XtransMarkesteijn3Pass,
    XtransDual,
    QuadBayer,
    NonaBayer,
    HexadecaBayer,
    #[value(alias = "generic")]
    GenericCfa,
}

impl From<DemosaicAlgorithmChoice> for rrrah_core::develop::DemosaicAlgorithm {
    fn from(choice: DemosaicAlgorithmChoice) -> Self {
        match choice {
            DemosaicAlgorithmChoice::Auto => Self::Auto,
            DemosaicAlgorithmChoice::Nearest => Self::Nearest,
            DemosaicAlgorithmChoice::Bilinear => Self::Bilinear,
            DemosaicAlgorithmChoice::SmoothHue => Self::SmoothHue,
            DemosaicAlgorithmChoice::LarochePrescott => Self::LarochePrescott,
            DemosaicAlgorithmChoice::HamiltonAdams => Self::HamiltonAdams,
            DemosaicAlgorithmChoice::MalvarHeCutler => Self::MalvarHeCutler,
            DemosaicAlgorithmChoice::Ppg => Self::Ppg,
            DemosaicAlgorithmChoice::Vng => Self::Vng,
            DemosaicAlgorithmChoice::Rcd => Self::Rcd,
            DemosaicAlgorithmChoice::Ahd => Self::Ahd,
            DemosaicAlgorithmChoice::Lmmse => Self::Lmmse,
            DemosaicAlgorithmChoice::Dcb => Self::Dcb,
            DemosaicAlgorithmChoice::Igv => Self::Igv,
            DemosaicAlgorithmChoice::Amaze => Self::Amaze,
            DemosaicAlgorithmChoice::AmazeVng => Self::AmazeVng,
            DemosaicAlgorithmChoice::AmazeLmmse => Self::AmazeLmmse,
            DemosaicAlgorithmChoice::RcdVng => Self::RcdVng,
            DemosaicAlgorithmChoice::RcdLmmse => Self::RcdLmmse,
            DemosaicAlgorithmChoice::DcbVng => Self::DcbVng,
            DemosaicAlgorithmChoice::XtransDirectional => Self::XTransDirectional,
            DemosaicAlgorithmChoice::XtransMarkesteijn => Self::XTransMarkesteijn,
            DemosaicAlgorithmChoice::XtransMarkesteijn3Pass => Self::XTransMarkesteijn3Pass,
            DemosaicAlgorithmChoice::XtransDual => Self::XTransDual,
            DemosaicAlgorithmChoice::QuadBayer => Self::QuadBayer,
            DemosaicAlgorithmChoice::NonaBayer => Self::NonaBayer,
            DemosaicAlgorithmChoice::HexadecaBayer => Self::HexadecaBayer,
            DemosaicAlgorithmChoice::GenericCfa => Self::GenericCfa,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum GpuDemosaicAlgorithmChoice {
    #[default]
    Bilinear,
    SmoothHue,
    #[value(alias = "mhc")]
    MalvarHeCutler,
    Directional,
    Vng,
    Rcd,
}

impl From<GpuDemosaicAlgorithmChoice> for rrrah_gpu::GpuDemosaicAlgorithm {
    fn from(choice: GpuDemosaicAlgorithmChoice) -> Self {
        match choice {
            GpuDemosaicAlgorithmChoice::Bilinear => Self::Bilinear,
            GpuDemosaicAlgorithmChoice::SmoothHue => Self::SmoothHue,
            GpuDemosaicAlgorithmChoice::MalvarHeCutler => Self::MalvarHeCutler,
            GpuDemosaicAlgorithmChoice::Directional => Self::Directional,
            GpuDemosaicAlgorithmChoice::Vng => Self::Vng,
            GpuDemosaicAlgorithmChoice::Rcd => Self::Rcd,
        }
    }
}

pub(crate) fn parse_false_color_passes(value: &str) -> Result<u8, String> {
    let passes: u8 = value
        .parse()
        .map_err(|_| "Expected false-color pass count 0..=4".to_owned())?;
    if passes > 4 {
        return Err("False-color pass count must be between 0 and 4".to_owned());
    }
    Ok(passes)
}

pub(crate) fn parse_unit_float(value: &str) -> Result<f32, String> {
    let v: f32 = value
        .parse()
        .map_err(|_| "Expected a floating-point number in 0.0..=1.0".to_owned())?;
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return Err("Value must be finite and between 0.0 and 1.0".to_owned());
    }
    Ok(v)
}

pub(crate) fn parse_nonnegative_float(value: &str) -> Result<f32, String> {
    let v: f32 = value
        .parse()
        .map_err(|_| "Expected a non-negative floating-point number".to_owned())?;
    if !v.is_finite() || v < 0.0 {
        return Err("Value must be finite and non-negative".to_owned());
    }
    Ok(v)
}

#[derive(Debug, Parser)]
#[command(name = "rrrah", about = "Native RAW and raster image viewer")]
pub(crate) struct Cli {
    /// Explicit alpha association for RLA files; omitted leaves ambiguous alpha refused.
    #[arg(long, value_enum, conflicts_with = "inspect")]
    pub(crate) rla_alpha: Option<RlaAlphaChoice>,
    /// Producer byte order of raw float32 RLA channel records; no automatic guessing.
    #[arg(long, value_enum, conflicts_with = "inspect")]
    pub(crate) rla_float_byte_order: Option<RlaFloatOrderChoice>,
    /// Producer-declared RLA color space; overrides the generic untagged-color setting for RLA.
    #[arg(long, value_enum, conflicts_with = "inspect")]
    pub(crate) rla_color: Option<RlaColorChoice>,
    /// RPF color-bank indices for red, green and blue, explicitly selected.
    #[arg(long, num_args = 3, requires_all = ["rpf_alpha", "rpf_color"])]
    pub(crate) rpf_rgb: Option<Vec<u16>>,
    /// Optional RPF matte-bank index; omit for an opaque import.
    #[arg(long, requires = "rpf_rgb")]
    pub(crate) rpf_matte: Option<u16>,
    #[arg(long, value_enum, requires = "rpf_rgb")]
    pub(crate) rpf_alpha: Option<RlaAlphaChoice>,
    #[arg(long, value_enum, requires = "rpf_rgb")]
    pub(crate) rpf_color: Option<RlaColorChoice>,
    /// PQ reference white in cd/m² (1–10000); enables explicit HDR interpretation.
    #[arg(long, value_parser = parse_pq_white, conflicts_with = "inspect")]
    pub(crate) pq_reference_white_nits: Option<f32>,
    /// HLG reference white in cd/m², for a zero-black display.
    #[arg(long, value_parser = parse_pq_white, requires_all = ["hlg_peak_nits", "hlg_system_gamma"], conflicts_with = "inspect")]
    pub(crate) hlg_reference_white_nits: Option<f32>,
    /// HLG display peak in cd/m² (1–10000).
    #[arg(long, value_parser = parse_pq_white, requires = "hlg_reference_white_nits", conflicts_with = "inspect")]
    pub(crate) hlg_peak_nits: Option<f32>,
    /// HLG system gamma (0.1–4); depends on display and viewing conditions.
    #[arg(long, value_parser = parse_hlg_gamma, requires = "hlg_reference_white_nits", conflicts_with = "inspect")]
    pub(crate) hlg_system_gamma: Option<f32>,
    /// Explicit untagged color: srgb for LDR; linear-srgb for linear data with unspecified primaries.
    #[arg(long, value_enum, default_value = "strict", conflicts_with = "inspect")]
    pub(crate) untagged_color: UntaggedColor,
    /// Interpret PFM rows as Adobe-style top-down (default: bottom-up).
    #[arg(long, conflicts_with = "inspect")]
    pub(crate) pfm_top_down: bool,
    /// Develop RAW on the CPU with AHD/X-Trans and spatial highlight recovery.
    #[arg(long)]
    pub(crate) raw_quality: bool,
    /// Select CPU demosaicing algorithm (implies --raw-quality).
    #[arg(long, value_enum)]
    pub(crate) demosaic: Option<DemosaicAlgorithmChoice>,
    /// Contrast threshold (0.0..=1.0) for dual demosaicing algorithms (implies --raw-quality).
    #[arg(long, value_parser = parse_unit_float)]
    pub(crate) dual_contrast_threshold: Option<f32>,
    /// Median colour-difference false-colour suppression passes (0..=4; >0 implies --raw-quality).
    #[arg(long, value_parser = parse_false_color_passes)]
    pub(crate) false_color_passes: Option<u8>,
    /// Pre-demosaic Bayer G1/G2 green equilibration strength (0.0..=1.0; >0 implies --raw-quality).
    #[arg(long, value_parser = parse_unit_float)]
    pub(crate) green_equilibration: Option<f32>,
    /// Pre-demosaic CFA impulse / hot-pixel outlier threshold (>0 implies --raw-quality).
    #[arg(long, value_parser = parse_nonnegative_float)]
    pub(crate) impulse_threshold: Option<f32>,
    /// Post-demosaic high-contrast chromatic fringe suppression (implies --raw-quality).
    #[arg(long)]
    pub(crate) defringe: bool,
    /// Select GPU fragment/compute demosaicing algorithm for fast 2x2 Bayer preview.
    #[arg(long, value_enum, default_value = "bilinear")]
    pub(crate) gpu_demosaic: GpuDemosaicAlgorithmChoice,
    /// Compute full-resolution calibrated Bayer on GPU before raster presentation.
    #[arg(long)]
    pub(crate) gpu_raw_compute: bool,
    /// Disable spatial highlight recovery in the quality path.
    #[arg(long)]
    pub(crate) no_highlight_recovery: bool,
    /// Monotone tone points, e.g. 0:0,0.25:0.15,0.75:0.9,1:1; implies quality.
    #[arg(long)]
    pub(crate) tone_curve: Option<String>,
    /// Decode and print metadata/timings without opening a window.
    #[arg(long)]
    pub(crate) inspect: bool,
    /// Select a zero-based page, texture or scientific-array section.
    #[arg(long, default_value_t = 0)]
    pub(crate) image_index: usize,
    /// Explicit scalar window: NRRD/MRC raw units, FITS/DICOM rescaled units; minimum maximum.
    #[arg(long, num_args = 2, allow_hyphen_values = true, value_names = ["MIN", "MAX"])]
    pub(crate) window: Option<Vec<f32>>,
    /// Disable RAW, raster and model caches, swap and neighbour preloading.
    #[arg(long)]
    pub(crate) no_cache: bool,
    /// Override the cache directory.
    #[arg(long)]
    pub(crate) cache_dir: Option<PathBuf>,
    #[arg(long)]
    pub(crate) disk_cache_mb: Option<u64>,
    #[arg(long)]
    pub(crate) disk_cache_count: Option<usize>,
    #[arg(long)]
    pub(crate) disk_cache_ttl_secs: Option<u64>,
    /// Pixel capacity held by active/pending persistent-cache writes, in MiB.
    #[arg(long, default_value_t = 128)]
    pub(crate) cache_write_queue_mb: u64,
    /// Shared cap for RAW restore and retained background-write reservations; not total process RAM.
    #[arg(long)]
    pub(crate) managed_memory_mb: Option<u64>,
    /// Shared owned RAW/raster/model/thumbnail GPU resource cap in MiB; excludes staging/driver retention.
    #[arg(long)]
    pub(crate) gpu_memory_mb: Option<u64>,
    /// GPU API: auto, metal, vulkan, dx12 or gl; explicit choices never fall back.
    #[arg(long, default_value = "auto")]
    pub(crate) gpu_backend: rrrah_gpu::GpuBackend,
    /// Adapter vendor filter: any or nvidia; nvidia refuses other vendors.
    #[arg(long, default_value = "any")]
    pub(crate) gpu_vendor: rrrah_gpu::GpuVendor,
    /// Unified in-memory cache budget in MiB across RAW, raster, and model assets (0 disables).
    #[arg(long)]
    pub(crate) ram_cache_mb: Option<u64>,
    /// Maximum resident entries in the unified RAM cache (0 rejects all entries).
    #[arg(long)]
    pub(crate) ram_cache_count: Option<usize>,
    /// RAM-entry lifetime in seconds since insertion; hits do not renew it.
    #[arg(long)]
    pub(crate) ram_cache_ttl_secs: Option<u64>,
    /// Unified temporary swap capacity in MiB across RAW, raster, and model assets (0 disables).
    #[arg(long, default_value_t = 0)]
    pub(crate) swap_mb: u64,
    /// Maximum temporary swap objects.
    #[arg(long)]
    pub(crate) swap_count: Option<usize>,
    /// Temporary swap-entry lifetime since publication, in seconds.
    #[arg(long)]
    pub(crate) swap_ttl_secs: Option<u64>,
    /// Pixel/geometry capacity retained by pending/in-flight swap writes, in MiB.
    #[arg(long, default_value_t = 128)]
    pub(crate) swap_queue_mb: u64,
    /// Maximum waiting swap writes, excluding the active write (0 disables spills).
    #[arg(long, default_value_t = 4, value_parser = parse_swap_queue_count)]
    pub(crate) swap_queue_count: usize,
    /// RAM capacity of live assets restored from swap, in MiB (0 rejects restores).
    #[arg(long, default_value_t = 512)]
    pub(crate) swap_restore_mb: u64,
    /// Files to preload behind the current frame in the direction of navigation.
    #[arg(long, visible_alias = "prefetch-previous", default_value_t = gallery::PREFETCH_BEHIND)]
    pub(crate) prefetch_behind: usize,
    /// Files to preload ahead in the direction of navigation; zero disables that side.
    #[arg(long, visible_alias = "prefetch-next", default_value_t = gallery::PREFETCH_AHEAD)]
    pub(crate) prefetch_ahead: usize,
    /// Lin catalog of the photo manager (default: the app data directory).
    #[arg(long, value_name = "PATH", conflicts_with = "path")]
    pub(crate) catalog: Option<PathBuf>,
    /// Import the JSON written by `osxphotos query --json`.
    #[arg(long, value_name = "MANIFEST")]
    pub(crate) import_apple: Option<PathBuf>,
    /// Root directory that owns imported originals; required with --import-apple.
    #[arg(long, value_name = "DIR")]
    pub(crate) library: Option<PathBuf>,
    /// Files are already exported as `<uuid>_<name>` under --library; do not copy.
    #[arg(long, requires = "import_apple")]
    pub(crate) library_exported: bool,
    /// Import metadata without writing it into files or sidecars.
    #[arg(long, visible_alias = "no-sidecars", requires = "import_apple")]
    pub(crate) no_metadata: bool,
    /// Never embed XMP into JPEG/PNG; always write a sidecar instead.
    #[arg(long, requires = "import_apple")]
    pub(crate) no_embed: bool,
    /// Stage and report the import without writing files or catalog rows.
    #[arg(long, requires = "import_apple")]
    pub(crate) dry_run: bool,
    /// Stop after this many manifest entries; zero imports everything.
    #[arg(long, default_value_t = 0, requires = "import_apple")]
    pub(crate) import_limit: usize,
    /// Print catalog statistics, facets and a sample page as JSON; opens no window.
    #[arg(long, conflicts_with = "path")]
    pub(crate) catalog_stats: bool,
    /// Open the embedded photo library browser in the unified window.
    #[arg(long, conflicts_with_all = ["path", "catalog_stats", "import_apple"])]
    pub(crate) library_ui: bool,
    /// Write an incremental snapshot backup of every library root and the catalog.
    #[arg(long, value_name = "DIR", conflicts_with_all = ["path", "catalog_stats", "import_apple", "library_ui", "verify_backup", "restore_backup"])]
    pub(crate) backup: Option<PathBuf>,
    /// Snapshots to retain in the backup directory; one keeps a single mirror.
    #[arg(long, default_value_t = rrrah_catalog::snapshot::DEFAULT_KEEP, requires = "backup")]
    pub(crate) backup_keep: usize,
    /// Report what the backup would copy without writing anything.
    #[arg(long, requires = "backup")]
    pub(crate) backup_dry_run: bool,
    /// Copy unchanged files instead of hard-linking them; snapshots become
    /// independent at the cost of full disk usage.
    #[arg(long, requires = "backup")]
    pub(crate) backup_copy: bool,
    /// Verify the newest snapshot in this backup directory against its manifest.
    #[arg(long, value_name = "DIR", conflicts_with_all = ["path", "catalog_stats", "import_apple", "library_ui", "backup", "restore_backup"])]
    pub(crate) verify_backup: Option<PathBuf>,
    /// Verify and restore the newest snapshot from this backup directory into `--restore-into`.
    #[arg(long, value_name = "DIR", requires = "restore_into", conflicts_with_all = ["path", "catalog_stats", "import_apple", "library_ui", "backup", "verify_backup"])]
    pub(crate) restore_backup: Option<PathBuf>,
    /// Target (empty or non-existent) directory for `--restore-backup`.
    #[arg(long, value_name = "DIR", requires = "restore_backup")]
    pub(crate) restore_into: Option<PathBuf>,
    #[arg(value_name = "IMAGE")]
    pub(crate) path: Option<PathBuf>,
}

pub(crate) fn parse_swap_queue_count(value: &str) -> Result<usize, String> {
    let count = value.parse::<usize>().map_err(|error| error.to_string())?;
    if count > rrrah_cache::MAX_SWAP_QUEUE_COUNT {
        return Err(format!("must be at most {}", rrrah_cache::MAX_SWAP_QUEUE_COUNT));
    }
    Ok(count)
}

impl Cli {
    pub(crate) fn ram_cache_limits(&self) -> rrrah_cache::CacheLimits {
        rrrah_cache::CacheLimits {
            max_bytes: self
                .ram_cache_mb
                .map_or(DEFAULT_RAM_CACHE_BYTES, |mb| mb.saturating_mul(1024 * 1024)),
            max_entries: self.ram_cache_count,
            ttl: self.ram_cache_ttl_secs.map(Duration::from_secs),
        }
    }
    pub(crate) fn swap_config(&self) -> Option<rrrah_cache::ImageSwapConfig> {
        (!self.no_cache && self.swap_mb > 0 && self.swap_count != Some(0)).then_some(
            rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits {
                    max_bytes: self.swap_mb.saturating_mul(1024 * 1024),
                    max_entries: self.swap_count,
                    ttl: self.swap_ttl_secs.map(Duration::from_secs),
                },
                queue_bytes: self.swap_queue_mb.saturating_mul(1024 * 1024),
                queue_count: self.swap_queue_count,
                restore_bytes: self.swap_restore_mb.saturating_mul(1024 * 1024),
            },
        )
    }
    pub(crate) fn disk_limits(&self) -> rrrah_cache::CacheLimits {
        rrrah_cache::CacheLimits {
            max_bytes: self
                .disk_cache_mb
                .map_or(DEFAULT_MAX_DISK_CACHE_BYTES, |mb| mb.saturating_mul(1024 * 1024)),
            max_entries: self.disk_cache_count,
            ttl: self.disk_cache_ttl_secs.map(Duration::from_secs),
        }
    }
    pub(crate) fn scalar_window(&self) -> Result<Option<rrrah_decode::ScalarWindow>> {
        self.window
            .as_ref()
            .map(|bounds| rrrah_decode::ScalarWindow::new(bounds[0], bounds[1]).map_err(Into::into))
            .transpose()
    }
}

// Queue occupancy counts references, not new allocations. Pixel owners retain
// their original managed reservation while a write job holds them.
pub(crate) fn retained_queue_budget(bytes: u64) -> rrrah_cache::MemoryBudget {
    rrrah_cache::MemoryBudget::new(bytes)
}

pub(crate) fn disk_cache_with_limits(root: PathBuf, limits: rrrah_cache::CacheLimits) -> DiskMosaicCache {
    DiskMosaicCache::with_max_bytes(root, limits.max_bytes)
        .with_max_entries(limits.max_entries)
        .with_ttl(limits.ttl)
}

pub(crate) fn default_cache_dir() -> Option<PathBuf> {
    ProjectDirs::from("org", "rrrah", "rrrah").map(|dirs| dirs.cache_dir().join("mosaics"))
}

#[cfg(test)]
pub(crate) fn inspect(
    path: &PathBuf,
    cache_root: Option<&std::path::Path>,
    no_cache: bool,
    image_index: usize,
    scalar_window: Option<rrrah_decode::ScalarWindow>,
) -> Result<()> {
    inspect_with_limits(
        path,
        cache_root,
        no_cache,
        image_index,
        scalar_window,
        rrrah_cache::CacheLimits::bytes(DEFAULT_MAX_DISK_CACHE_BYTES),
        None,
        None,
    )
}

pub(crate) fn inspect_with_limits(
    path: &PathBuf,
    cache_root: Option<&std::path::Path>,
    no_cache: bool,
    image_index: usize,
    scalar_window: Option<rrrah_decode::ScalarWindow>,
    disk_limits: rrrah_cache::CacheLimits,
    managed_budget: Option<&rrrah_core::MemoryBudget>,
    development: Option<&rrrah_core::develop::DevelopOptions>,
) -> Result<()> {
    let started = Instant::now();
    let mut decode_request = DecodeRequest::new(path);
    decode_request.image_index = image_index;
    decode_request.memory_budget = managed_budget.cloned();
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb")) {
        if scalar_window.is_some() {
            bail!("scalar window does not apply to a model");
        }
        let model_asset::ModelAsset::Glb(asset) =
            model_asset::ModelAsset::decode(&decode_request).map_err(|e| anyhow::anyhow!(e.to_string()))?
        else {
            unreachable!("GLB inspection dispatch");
        };
        let triangles: usize = asset
            .scene()
            .instances()
            .map(|instance| {
                asset
                    .primitives_for_mesh(instance.mesh)
                    .unwrap_or_default()
                    .iter()
                    .map(|primitive| primitive.triangles)
                    .sum::<usize>()
            })
            .sum();
        println!(
            "GLB: {} instances, {} triangles, {} unique primitives, {} decoded images, bounds {:?}, decoded in {:.2?}",
            asset.scene().instances().count(),
            triangles,
            asset.primitives().len(),
            asset.images().len(),
            asset.bounds(),
            started.elapsed()
        );
        print_managed_budget(managed_budget);
        return Ok(());
    }
    if rrrah_decode::is_supported_model_path(path) {
        if scalar_window.is_some() {
            bail!("scalar window does not apply to a model");
        }
        let mesh = rrrah_decode::decode_model(&decode_request)?;
        println!(
            "{}: {} triangles, bounds {:?}, decoded in {:.2?}",
            mesh.format_name(),
            mesh.triangle_count(),
            mesh.bounds(),
            started.elapsed()
        );
        print_managed_budget(managed_budget);
        return Ok(());
    }

    if rrrah_decode::image_source_kind(&decode_request)? == rrrah_decode::ImageSourceKind::Raster {
        let raster = if let Some(window) = scalar_window {
            rrrah_decode::decode_raster_with_window(&decode_request, window)?
        } else {
            rrrah_decode::decode_raster(&decode_request)?
        };
        let precision = match raster.pixels() {
            rrrah_core::RasterPixels::Rgba8(_) => "RGBA8",
            rrrah_core::RasterPixels::Rgba16(_) => "RGBA16",
            rrrah_core::RasterPixels::Rgba32Float(_) => "RGBA32F",
        };
        println!(
            "raster: {}x{} {precision}, image_index={image_index}, image_count={}",
            raster.width(),
            raster.height(),
            raster.image_count()
        );
        let color_space = match raster.color_space() {
            rrrah_core::RasterColorSpace::Icc(profile) => format!("ICC ({} bytes)", profile.len()),
            other => format!("{other:?}"),
        };
        println!(
            "color_space: {color_space}, sample_scale: {}",
            raster.sample_scale()
        );
        println!("total: {:.2?}", started.elapsed());
        print_managed_budget(managed_budget);
        return Ok(());
    }
    if scalar_window.is_some() {
        bail!("--window requires a scientific scalar array");
    }
    if image_index != 0 {
        bail!("sensor image index {image_index} is unsupported");
    }
    let recipe = NativeRawDecoder
        .mosaic_recipe(&decode_request)
        .map_err(|error| anyhow::anyhow!(error))?;
    let cache = cache_root.map(|root| disk_cache_with_limits(root.to_path_buf(), disk_limits));
    let fingerprint = if no_cache {
        None
    } else {
        Some(SourceFingerprint::from_path(path).context("fingerprint RAW")?)
    };
    if let (Some(cache), Some(fingerprint)) = (&cache, &fingerprint) {
        let key = CacheKey::for_mosaic_recipe(fingerprint, 0, recipe);
        if let Some(hit) = cache
            .load_with_cancel(key, managed_budget, || false)
            .context("read decoded-mosaic cache")?
        {
            inspect_development(&hit.mosaic, &decode_request, development)?;
            print_metadata(&hit.mosaic, true, hit.elapsed, started.elapsed(), None);
            print_managed_budget(managed_budget);
            return Ok(());
        }
    }
    let output = NativeRawDecoder
        .decode(&decode_request)
        .map_err(|error| anyhow::anyhow!(error))?;
    if let (Some(cache), Some(fingerprint)) = (&cache, &fingerprint) {
        let key = CacheKey::for_mosaic_recipe(fingerprint, 0, recipe);
        match cache.store(key, &output.mosaic) {
            Ok(_) => {}
            Err(
                error @ (rrrah_cache::CacheError::DiskCountExceeded { .. }
                | rrrah_cache::CacheError::DiskBudgetExceeded { .. }),
            ) => {
                log::debug!("decoded RAW without cache admission: {error}");
            }
            Err(error) => return Err(error).context("write decoded-mosaic cache"),
        }
    }
    inspect_development(&output.mosaic, &decode_request, development)?;
    print_metadata(
        &output.mosaic,
        false,
        output.timings.total,
        started.elapsed(),
        Some(&output.timings),
    );
    print_managed_budget(managed_budget);
    Ok(())
}

pub(crate) fn print_managed_budget(budget: Option<&rrrah_core::MemoryBudget>) {
    if let Some(budget) = budget {
        println!(
            "managed_memory: used={}, peak={}, limit={}",
            budget.used(),
            budget.peak(),
            budget.limit()
        );
    }
}

pub(crate) fn print_metadata(
    mosaic: &DecodedMosaic,
    cache_hit: bool,
    decode_time: Duration,
    total: Duration,
    decode: Option<&DecodeTimings>,
) {
    let metadata = &mosaic.metadata;
    println!("source: {} {}", metadata.make, metadata.model);
    println!(
        "raw: {}x{} {}-bit cpp={} pixels={} bytes={}",
        metadata.width,
        metadata.height,
        metadata.bits_per_sample,
        metadata.components_per_pixel,
        mosaic.pixels.len(),
        mosaic.byte_len()
    );
    println!(
        "photometric: {:?}, cfa: {:?}, crop: {:?}, orientation: {:?}",
        metadata.photometric,
        metadata.cfa,
        metadata.effective_crop(),
        metadata.orientation
    );
    println!(
        "cache_hit: {cache_hit}, decode_or_cache: {:.2?}, total: {:.2?}",
        decode_time, total
    );
    if let Some(timings) = decode
        && let Some(native) = timings.native
    {
        println!(
            "native_crx: source={:.2?}, parse={:.2?}, workers={}, planes=[{:.2?}, {:.2?}, {:.2?}, {:.2?}], plane_wall={:.2?}, interleave={:.2?}",
            timings.source_open,
            timings.decoder_select,
            native.worker_count,
            native.plane_decode[0],
            native.plane_decode[1],
            native.plane_decode[2],
            native.plane_decode[3],
            native.plane_wall,
            native.interleave,
        );
    }
    if let Some(timings) = decode
        && let Some(dng) = timings.dng
    {
        println!(
            "native_dng: source={:.2?}, header={:.2?}, ifd_walk={:.2?}, raw_ifd={:.2?}, storage={:.2?}, unpack={:.2?}, linearize={:.2?}, metadata={:.2?}",
            timings.source_open,
            dng.tiff_header,
            dng.ifd_walk,
            dng.raw_ifd_select,
            dng.storage_plan,
            dng.pixel_unpack,
            dng.linearization,
            dng.metadata,
        );
    }
    println!("embedded JPEG is not used by this path");
}
pub(crate) fn parse_tone_curve(text: &str) -> Result<rrrah_core::develop::MonotoneCurve> {
    let points = text
        .split(',')
        .map(|p| {
            let (x, y) = p.split_once(':').context("tone curve points must use x:y")?;
            Ok((x.trim().parse::<f64>()?, y.trim().parse::<f64>()?))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(rrrah_core::develop::MonotoneCurve::new(&points)?)
}

pub(crate) fn inspect_development(
    mosaic: &DecodedMosaic,
    request: &DecodeRequest,
    settings: Option<&rrrah_core::develop::DevelopOptions>,
) -> Result<()> {
    let started = Instant::now();
    if let Some((raster, options)) =
        prepare_quality_raw(mosaic, request, settings).map_err(anyhow::Error::msg)?
    {
        println!(
            "quality_raw: {}x{}, scene-linear RGBA32F, demosaic={}, false_color_passes={}, highlight_recovery={}, develop={:.2?}, display_curve_points={}",
            raster.width(),
            raster.height(),
            options.demosaic.as_str(),
            options.false_color_passes,
            options.recover_highlights,
            started.elapsed(),
            options.curve.points().len()
        );
    }
    Ok(())
}
