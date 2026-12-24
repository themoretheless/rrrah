//! Rrrah unified desktop binary entrypoint.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::collapsible_if,
    clippy::large_enum_variant,
    clippy::too_many_lines,
    clippy::match_same_arms,
    clippy::redundant_guards,
    clippy::needless_pass_by_value,
    clippy::uninlined_format_args,
    clippy::unnested_or_patterns,
    clippy::while_let_loop,
    clippy::too_many_arguments
)]

use anyhow::{Result, bail};
use clap::Parser;

mod accessibility;
mod asset_cache;
mod cache_maintenance;
mod cache_telemetry;
mod cache_writer;
mod catalog_cli;
mod cli;
mod curve_ui;
mod decode_gate;
mod drop_inspection;
mod edit_journal;
#[cfg(debug_assertions)]
mod edit_qualification;
mod edit_store;
mod editor;
mod filmstrip_ui;
#[cfg(test)]
mod first30_remaining;
mod gallery;
mod glb_cache;
mod glb_view;
mod gpu_budget;
#[cfg(debug_assertions)]
mod gpu_recovery_probe;
mod gpu_state;
mod histogram_worker;
mod loader;
mod model_asset;
#[cfg(test)]
mod model_collection_tests;
mod model_swap;
mod model_upload_worker;
mod pipeline_telemetry;
mod raster_lod_worker;
mod raster_playback;
mod raster_viewport;
mod raw_load_policy;
mod source_validation;
mod viewer_app;

#[cfg(test)]
mod dicom_pipeline_tests;
#[cfg(test)]
mod external_collection_qualification;
#[cfg(test)]
mod folder_worker_qualification;
#[cfg(test)]
mod large_psd_pipeline_tests;
#[cfg(test)]
mod linear_pfm_viewer_tests;
#[cfg(test)]
#[path = "../../rrrah-gpu/tests/common/mod.rs"]
mod navigation_metal_readback;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use cache_telemetry::CacheTelemetry;
pub(crate) use cache_writer::CacheWriter;
#[allow(unused_imports)]
pub(crate) use cli::{Cli, UntaggedColor, default_cache_dir, disk_cache_with_limits, retained_queue_budget};
pub(crate) use decode_gate::DecodeGate;
#[allow(unused_imports)]
pub(crate) use loader::{
    CachedModel, ForegroundLoader, LoadEvent, LoadRequest, LoaderWake, ModelDisplayKey, ModelLoadError,
    RasterCacheLoadError, RasterDisplayKey, RasterLoadError, WakeEvent, app_model_path,
    load_raster_for_display_typed, model_display_key, prefetch_source_fits, raster_display_key,
    retryable_memory_pressure,
};
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use loader::{
    ModelCache, RasterDisplayCache, load_cached_raster_for_display, load_cached_raster_mode,
    load_cached_raster_mode_resolving_key, load_cached_raster_with, load_raster_for_display,
    model_cache_with_swap, preload_model, preload_raster, preload_raster_with_lease, preload_raw,
    raster_cache_with_swap, retain_prefetched_raster,
};
#[cfg(debug_assertions)]
#[allow(unused_imports)]
pub(crate) use winit::event_loop::ActiveEventLoop;
#[allow(unused_imports)]
pub(crate) use {
    gpu_state::DeferredThumbnail,
    rrrah_gpu::ViewParameters,
    std::{
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        time::{Duration, Instant},
    },
    viewer_app::{App, is_supported_image},
};

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use {
    clap::Parser as _,
    crossbeam_channel::{Receiver, Sender, bounded, unbounded},
    gallery::NavDirection,
    gpu_state::{DeviceLossSignal, TelemetryState, UploadCompletions, viewer_device_limits},
    loader::{
        ForegroundFlight, ForegroundIdentity, finish_foreground_flight, preload_model_window,
        retry_model_load_after_pressure, thumbnail_loader_with_cancel,
    },
    rrrah_cache::{CacheKey, SourceFingerprint},
    rrrah_core::DecodedMosaic,
    rrrah_decode::{DecodeRequest, GenerationToken},
    std::thread,
    tests::foreground_loader_tests,
};

fn main() -> Result<()> {
    env_logger::init();
    let cli = Cli::parse();
    let raster_interpretation = cli.raster_interpretation();
    let development = if cli.raw_quality
        || cli.demosaic.is_some()
        || cli.dual_contrast_threshold.is_some()
        || cli.false_color_passes.is_some()
        || cli.green_equilibration.is_some()
        || cli.impulse_threshold.is_some()
        || cli.defringe
        || cli.tone_curve.is_some()
        || cli.no_highlight_recovery
    {
        let curve = match &cli.tone_curve {
            Some(points) => cli::parse_tone_curve(points)?,
            None => rrrah_core::develop::MonotoneCurve::identity(),
        };
        Some(rrrah_core::develop::DevelopOptions {
            recover_highlights: !cli.no_highlight_recovery,
            curve,
            demosaic: cli
                .demosaic
                .map_or(rrrah_core::develop::DemosaicAlgorithm::Auto, Into::into),
            dual_contrast_threshold: cli.dual_contrast_threshold.unwrap_or(0.04),
            false_color_passes: cli.false_color_passes.unwrap_or(0),
            green_equilibration: cli.green_equilibration.unwrap_or(0.0),
            impulse_threshold: cli.impulse_threshold.unwrap_or(0.0),
            suppress_fringe: cli.defringe,
        })
    } else {
        None
    };
    if cli.image_index != 0 && cli.path.is_none() {
        bail!("--image-index requires an image path");
    }
    let scalar_window = cli.scalar_window()?;
    if scalar_window.is_some() && cli.path.is_none() {
        bail!("--window requires an image path");
    }
    let disk_limits = cli.disk_limits();
    let swap_config = cli.swap_config();
    let cache_root = cli.cache_dir.clone().or_else(default_cache_dir);
    if let Some(manifest) = cli.import_apple.clone() {
        let Some(library) = cli.library.clone() else {
            bail!("--import-apple requires --library <DIR>");
        };
        catalog_cli::ensure_library(&library)?;
        let catalog = catalog_cli::resolve_catalog_path(cli.catalog.clone())?;
        return catalog_cli::run_import(&catalog_cli::ImportCommand {
            catalog,
            manifest,
            library,
            exported: cli.library_exported,
            write_metadata: !cli.no_metadata,
            embed: !cli.no_embed,
            dry_run: cli.dry_run,
            limit: (cli.import_limit > 0).then_some(cli.import_limit),
        });
    }
    if cli.catalog_stats {
        let catalog = catalog_cli::resolve_catalog_path(cli.catalog.clone())?;
        return catalog_cli::run_stats(&catalog_cli::StatsCommand { catalog, sample: 20 });
    }
    if let Some(destination) = cli.backup.clone() {
        let catalog = catalog_cli::resolve_catalog_path(cli.catalog.clone())?;
        return catalog_cli::run_backup(&catalog_cli::BackupCommand {
            catalog,
            destination,
            keep: cli.backup_keep,
            dry_run: cli.backup_dry_run,
            copy: cli.backup_copy,
        });
    }
    if let Some(destination) = cli.verify_backup.clone() {
        return catalog_cli::run_verify(&destination);
    }
    if let (Some(backup), Some(into)) = (cli.restore_backup.clone(), cli.restore_into.clone()) {
        return catalog_cli::run_restore(&backup, &into);
    }
    if cli.inspect {
        let path = cli
            .path
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("--inspect requires an image path"))?;
        if !path.is_file() {
            bail!("image path is not a regular file: {}", path.display());
        }
        cli::inspect_with_limits(
            path,
            cache_root.as_deref(),
            cli.no_cache,
            cli.image_index,
            scalar_window,
            disk_limits,
            cli.managed_memory_mb
                .map(|mb| rrrah_core::MemoryBudget::new(mb.saturating_mul(1024 * 1024)))
                .as_ref(),
            development.as_ref(),
        )
    } else {
        let ram_cache_limits = cli.ram_cache_limits();
        let gpu_budgets = gpu_budget::GpuBudgetSet::from_mb(cli.gpu_memory_mb);
        viewer_app::run_viewer(
            cli.path,
            cache_root,
            cli.no_cache,
            ram_cache_limits,
            cli.image_index,
            disk_limits,
            scalar_window,
            gallery::PrefetchWindow {
                behind: cli.prefetch_behind,
                ahead: cli.prefetch_ahead,
            },
            raster_interpretation,
            swap_config,
            cli.cache_write_queue_mb.saturating_mul(1024 * 1024),
            cli.managed_memory_mb
                .map(|mb| rrrah_cache::MemoryBudget::new(mb.saturating_mul(1024 * 1024))),
            gpu_budgets,
            cli.gpu_backend,
            cli.gpu_vendor,
            cli.gpu_demosaic.into(),
            cli.gpu_raw_compute,
            development,
            cli.library_ui,
            cli.catalog,
        )
    }
}
