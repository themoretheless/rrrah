//! Unit and qualification tests extracted from `main.rs`.

#[allow(unused_imports)]
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use clap::Parser;
use crossbeam_channel::{Receiver, TryRecvError, bounded, unbounded};
use rrrah_cache::{
    CacheKey, DEFAULT_MAX_DISK_CACHE_BYTES, DEFAULT_RAM_CACHE_BYTES, DiskMosaicCache, MosaicRamCache,
    SourceFingerprint,
};
use rrrah_decode::{DecodeRequest, GenerationToken, NativeRawDecoder, RawDecoder};
use rrrah_gpu::{HudRenderer, RawRenderer, ViewParameters};

#[allow(unused_imports)]
use crate::cli::*;
#[allow(unused_imports)]
use crate::gpu_state::*;
#[allow(unused_imports)]
use crate::loader::*;
#[allow(unused_imports)]
use crate::viewer_app::*;
#[allow(unused_imports)]
use crate::*;
#[allow(unused_imports)]
use crate::{
    accessibility, asset_cache, cache_maintenance, cache_telemetry,
    cache_telemetry::{CacheTelemetry, CacheTelemetrySnapshot},
    cache_writer,
    cache_writer::CacheWriter,
    catalog_cli, curve_ui, decode_gate,
    decode_gate::{DecodeGate, ForegroundTicket},
    drop_inspection, edit_journal, edit_store, editor, filmstrip_ui,
    filmstrip_ui::{FolderStrip, THUMB_CACHE_CAPACITY, ThumbCache},
    gallery,
    gallery::NavDirection,
    glb_cache, glb_view, gpu_budget, histogram_worker, model_asset, model_swap, model_upload_worker,
    pipeline_telemetry,
    pipeline_telemetry::{
        CacheRoute, FrameSubmitTimings, FrontendTimings, PipelineSnapshot, PipelineStageState, RawKind,
    },
    raster_lod_worker, raster_playback, raster_viewport, raw_load_policy, source_validation,
};
#[cfg(debug_assertions)]
#[allow(unused_imports)]
use crate::{edit_qualification, gpu_recovery_probe};
#[cfg(test)]
#[allow(unused_imports)]
use crate::{first30_remaining, model_collection_tests, navigation_metal_readback};

#[cfg(test)]
mod device_loss_signal_tests {
    use super::*;
    #[test]
    #[ignore = "actual Metal tiny RAW atlas budget and old-layout pixel comparison"]
    fn tiny_raw_atlas_budget_preserves_sdr_hdr_for_every_algorithm_metal() {
        let gpu = navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("tiny RAW atlas adapter: {}", gpu.adapter_name());
        for (width, height) in [(16, 16), (7, 31), (31, 4)] {
            let mosaic = navigation_metal_readback::pattern_mosaic(width, height, 65535.0, |x, y| {
                (1000 + (x * 431 + y * 127) % 30000) as u16
            });
            let size = [64, 64];
            let fit = (32.0 / width as f32).min(32.0 / height as f32);
            let cover = (64.0 / width as f32).max(64.0 / height as f32);
            let view = ViewParameters {
                viewport: [64.0, 64.0],
                zoom: cover / fit,
                ..Default::default()
            };
            for algorithm in rrrah_gpu::GpuDemosaicAlgorithm::ALL {
                let halo = algorithm.min_tile_halo();
                for hdr in [false, true] {
                    let format = if hdr {
                        wgpu::TextureFormat::Rgba16Float
                    } else {
                        wgpu::TextureFormat::Rgba8UnormSrgb
                    };
                    let mut reference = RawRenderer::new(&gpu.device, format);
                    reference.set_demosaic_algorithm(&gpu.queue, algorithm);
                    assert_eq!(reference.demosaic_algorithm(), algorithm);
                    reference
                        .upload_mosaic_with_tiling(
                            &gpu.device,
                            &gpu.queue,
                            &mosaic,
                            rrrah_gpu::TilingOverrides {
                                tile_size: Some(1024 - halo * 2),
                                tile_halo: Some(halo),
                            },
                        )
                        .unwrap();
                    reference.update_view(&gpu.queue, view);
                    let budget = rrrah_core::MemoryBudget::new(1024 * 1024);
                    let mut compact = RawRenderer::new_with_budget(&gpu.device, format, budget.clone());
                    compact.set_demosaic_algorithm(&gpu.queue, algorithm);
                    assert_eq!(compact.demosaic_algorithm(), algorithm);
                    compact.upload_mosaic(&gpu.device, &gpu.queue, &mosaic).unwrap();
                    compact.update_view(&gpu.queue, view);
                    assert!(budget.used() < 4096);
                    if hdr {
                        reference
                            .set_output_mode(&gpu.queue, rrrah_gpu::RawOutputMode::SceneLinear)
                            .unwrap();
                        compact
                            .set_output_mode(&gpu.queue, rrrah_gpu::RawOutputMode::SceneLinear)
                            .unwrap();
                        assert_eq!(
                            gpu.render_existing_raw_half(&compact, size),
                            gpu.render_existing_raw_half(&reference, size)
                        );
                    } else {
                        assert_eq!(
                            gpu.render_existing_raw(&compact, size).pixels,
                            gpu.render_existing_raw(&reference, size).pixels
                        );
                    }
                    drop(compact);
                    assert_eq!(budget.used(), 0);
                }
                eprintln!(
                    "tiny RAW atlas {width}x{height} algorithm={algorithm:?}: SDR/HDR exact vs old1024 atlas; managed GPU<4096; final=0"
                );
            }
        }
    }

    #[test]
    #[ignore = "actual Metal HUD view/frame preservation across two independent devices"]
    fn hud_view_and_pixels_survive_independent_device_recreation_metal() {
        let size = [320, 240];
        let cards = vec![rrrah_gpu::HudCard::new("RECOVERY", "READY", "bounded cache and GPU state"); 48];
        let gpu = navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("HUD first device: {}", gpu.adapter_name());
        let mut hud = HudRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8UnormSrgb, [320.0, 240.0]);
        hud.zoom_cards_by(1.37);
        hud.update_cards(&gpu.device, &gpu.queue, &cards);
        hud.scroll_cards_by(73.0);
        hud.update_cards(&gpu.device, &gpu.queue, &cards);
        let view = hud.cards_view();
        // Responsive dashboard fits all cards; preserve its actual clamped
        // scroll (zero here) rather than requiring an impossible offset.
        assert_ne!(view[0].to_bits(), 0.75_f32.to_bits());
        let reference = gpu.read_frame(size, |encoder, target| hud.encode(encoder, target));
        assert!(
            reference
                .pixels
                .chunks_exact(4)
                .any(|pixel| pixel[..3].iter().any(|&v| v != 0))
        );
        drop(hud);
        drop(gpu);
        let gpu = navigation_metal_readback::qualification_gpu().expect("actual replacement GPU required");
        eprintln!("HUD replacement device: {}", gpu.adapter_name());
        let mut hud = HudRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8UnormSrgb, [320.0, 240.0]);
        hud.restore_cards_view(view);
        hud.update_cards(&gpu.device, &gpu.queue, &cards);
        assert_eq!(hud.cards_view().map(f32::to_bits), view.map(f32::to_bits));
        let restored = gpu.read_frame(size, |encoder, target| hud.encode(encoder, target));
        assert_eq!(restored.pixels, reference.pixels);
        eprintln!(
            "HUD independent-device recreation: zoom/scroll bits and whole320x240 SDR frame exact; no window loss injected"
        );
    }

    #[test]
    fn destruction_is_ignored_and_first_loss_survives_duplicate_notifications() {
        let signal = DeviceLossSignal::default();
        assert!(!signal.report(wgpu::DeviceLostReason::Destroyed, "normal teardown".into()));
        assert!(signal.take().is_none());
        let other = signal.clone();
        assert!(other.report(wgpu::DeviceLostReason::Unknown, "first failure".into()));
        assert!(signal.report(wgpu::DeviceLostReason::Unknown, "later notification".into()));
        assert_eq!(signal.take().as_deref(), Some("first failure"));
        assert!(signal.take().is_none());
        assert!(!other.report(wgpu::DeviceLostReason::Destroyed, "old device teardown".into()));
        assert!(signal.take().is_none());
    }
}

#[cfg(test)]
pub(crate) mod foreground_loader_tests {
    #[test]
    fn rla_straight_and_premultiplied_use_distinct_cached_pixels() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("associated.rla");
        let mut bytes = vec![0u8; 744];
        bytes[2..4].copy_from_slice(&1u16.to_be_bytes());
        let window: Vec<_> = bytes[..8].to_vec();
        bytes[8..16].copy_from_slice(&window);
        for (offset, value) in [(20, 3u16), (22, 1), (658, 8), (662, 8)] {
            bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
        }
        bytes[740..744].copy_from_slice(&744u32.to_be_bytes());
        for channel in [[64, 128], [32, 64], [16, 32], [128, 255]] {
            bytes.extend_from_slice(&[0, 3, 254, channel[0], channel[1]]);
        }
        std::fs::write(&path, bytes).unwrap();
        let budget = rrrah_cache::MemoryBudget::new(4096);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        request.assume_untagged_srgb = true;
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(4096));
        request.rla_alpha_mode = Some(rrrah_decode::RlaAlphaMode::Straight);
        let (straight, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        request.rla_alpha_mode = Some(rrrah_decode::RlaAlphaMode::Premultiplied);
        let (associated, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (straight.pixels(), associated.pixels())
        else {
            panic!()
        };
        assert_ne!(a[0].to_bits(), b[0].to_bits());
        assert_eq!(a[3].to_bits(), b[3].to_bits());
        let linear = |encoded: f64| {
            if encoded <= 0.04045 {
                encoded / 12.92
            } else {
                ((encoded + 0.055) / 1.055).powf(2.4)
            }
        };
        assert!((f64::from(a[0]) - linear(64.0 / 255.0)).abs() < 3e-7);
        assert!((f64::from(b[0]) - linear(64.0 / 128.0)).abs() < 3e-7);
        assert_eq!(cache.len(), 2);
        for mode in [
            rrrah_decode::RlaAlphaMode::Straight,
            rrrah_decode::RlaAlphaMode::Premultiplied,
        ] {
            request.rla_alpha_mode = Some(mode);
            let (hit, _) =
                load_cached_raster_with(&request, None, &mut cache, || panic!("alpha policy cache miss"))
                    .unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(pixels) = hit.pixels() else {
                panic!()
            };
            let expected = if mode == rrrah_decode::RlaAlphaMode::Straight {
                a
            } else {
                b
            };
            assert!(pixels.ptr_eq(expected));
        }
        drop((straight, associated, cache));
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn rla_cli_policy_reaches_requests_and_thumbnail_loader() {
        let cli =
            Cli::try_parse_from(["rrrah", "--rla-alpha", "straight", "--untagged-color", "srgb"]).unwrap();
        let policy = cli.raster_interpretation();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/rla-8-c3-a8-mixed1.rla");
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        policy.apply(&mut request);
        assert_eq!(request.rla_alpha_mode, Some(rrrah_decode::RlaAlphaMode::Straight));
        let (ready, _) = load_raster_for_display_typed(&request, None).unwrap();
        drop(ready);
        let loader = thumbnail_loader_with_cancel(Arc::new(DecodeGate::new()), Some(budget.clone()), policy);
        let generation = Arc::new(AtomicU64::new(1));
        let thumbnail = loader(
            gallery::ThumbnailJob {
                index: 0,
                source: path,
                edge: 32,
            },
            GenerationToken::new(generation, 1),
        )
        .expect("configured RLA thumbnail must load");
        drop(thumbnail);
        assert_eq!(budget.used(), 0);
        let strict = Cli::try_parse_from(["rrrah"]).unwrap().raster_interpretation();
        strict.apply(&mut request);
        assert_eq!(request.rla_alpha_mode, None);
        assert!(!request.assume_untagged_srgb);
        assert!(Cli::try_parse_from(["rrrah", "--rla-alpha", "unknown"]).is_err());
        let premultiplied = Cli::try_parse_from(["rrrah", "--rla-alpha", "premultiplied"])
            .unwrap()
            .raster_interpretation();
        premultiplied.apply(&mut request);
        assert_eq!(
            request.rla_alpha_mode,
            Some(rrrah_decode::RlaAlphaMode::Premultiplied)
        );
    }
    #[test]
    fn rla_offset_canvas_thumbnail_preserves_extent_and_releases_budget() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("offset.rla");
        let mut source = include_bytes!("../../../tests/fixtures/raster/rla-8-c3-a8-mixed1.rla").to_vec();
        for (offset, coordinate) in [(0, -2i16), (2, 142), (4, -1), (6, 4)] {
            source[offset..offset + 2].copy_from_slice(&coordinate.to_be_bytes());
        }
        std::fs::write(&path, source).unwrap();
        let policy = Cli::try_parse_from(["rrrah", "--rla-alpha", "straight", "--untagged-color", "srgb"])
            .unwrap()
            .raster_interpretation();
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let loader = thumbnail_loader_with_cancel(Arc::new(DecodeGate::new()), Some(budget.clone()), policy);
        let generation = Arc::new(AtomicU64::new(1));
        let job = gallery::ThumbnailJob {
            index: 7,
            source: path,
            edge: 145,
        };
        let thumbnail = loader(job.clone(), GenerationToken::new(generation.clone(), 1)).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height, thumbnail.index), (145, 6, 7));
        // Transparent canvas is composited over the thumbnail's declared linear background.
        let background = ((1.055f64 * 0.018f64.powf(1.0 / 2.4) - 0.055) * 255.0).round() as u8;
        for y in 0..6usize {
            for x in 0..145usize {
                if !(2..142).contains(&x) || !(2..5).contains(&y) {
                    assert_eq!(
                        &thumbnail.pixels[(y * 145 + x) * 4..(y * 145 + x + 1) * 4],
                        &[background, background, background, 255]
                    );
                }
            }
        }
        assert!(budget.used() >= 145 * 6 * 4);
        drop(thumbnail);
        assert_eq!(budget.used(), 0);
        generation.store(2, Ordering::Release);
        assert!(loader(job.clone(), GenerationToken::new(generation.clone(), 1)).is_none());
        assert_eq!(budget.used(), 0);
        let short = rrrah_cache::MemoryBudget::new(145 * 6 * 8 - 1);
        let limited = thumbnail_loader_with_cancel(Arc::new(DecodeGate::new()), Some(short.clone()), policy);
        assert!(limited(job, GenerationToken::new(generation, 2)).is_none());
        assert_eq!(short.used(), 0);
    }
    #[test]
    fn hlg_display_cli_separates_all_policy_fields_and_reaches_thumbnail() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/avif-hlg10-color-svt.avif");
        let cli = Cli::try_parse_from([
            "rrrah",
            "--hlg-reference-white-nits",
            "100",
            "--hlg-peak-nits",
            "1000",
            "--hlg-system-gamma",
            "1.2",
        ])
        .unwrap();
        let policy = cli.raster_interpretation();
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        policy.apply(&mut request);
        assert_eq!(request.hlg_display, Some((100., 1000., 1.2)));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let (first, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        request.hlg_display = Some((100., 2000., 1.2));
        let (second, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(a) = first.pixels() else {
            panic!()
        };
        let rrrah_core::RasterPixels::Rgba32Float(b) = second.pixels() else {
            panic!()
        };
        assert!(
            a.iter()
                .zip(b.iter())
                .enumerate()
                .all(|(i, (a, b))| if i % 4 == 3 {
                    a == b
                } else {
                    (*a * 2. - b).abs() < 0.00001
                })
        );
        request.hlg_display = Some((100., 2000., 1.4));
        let (third, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(c) = third.pixels() else {
            panic!()
        };
        assert!(b.iter().zip(c.iter()).any(|(b, c)| b.to_bits() != c.to_bits()));
        request.hlg_display = Some((200., 2000., 1.4));
        let (fourth, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        assert_eq!(cache.len(), 4);
        policy.apply(&mut request);
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("HLG policy must reuse its own entry")
        })
        .unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(h) = hit.pixels() else {
            panic!()
        };
        assert!(a.ptr_eq(h));
        request.hlg_display = None;
        assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
        drop((first, second, third, fourth, hit, cache));
        assert_eq!(budget.used(), 0);
        let loader = thumbnail_loader_with_cancel(Arc::new(DecodeGate::new()), Some(budget.clone()), policy);
        let thumbnail = loader(
            gallery::ThumbnailJob {
                index: 0,
                source: path,
                edge: 32,
            },
            GenerationToken::new(Arc::new(AtomicU64::new(1)), 1),
        )
        .unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (32, 16));
        drop(thumbnail);
        assert_eq!(budget.used(), 0);
        policy.apply(&mut request);
        Cli::try_parse_from(["rrrah"])
            .unwrap()
            .raster_interpretation()
            .apply(&mut request);
        assert_eq!(request.hlg_display, None);
        for flag in [
            "--hlg-reference-white-nits",
            "--hlg-peak-nits",
            "--hlg-system-gamma",
        ] {
            assert!(Cli::try_parse_from(["rrrah", flag, "100"]).is_err());
        }
        for gamma in ["0", "NaN", "inf", "4.1"] {
            assert!(
                Cli::try_parse_from([
                    "rrrah",
                    "--hlg-reference-white-nits",
                    "100",
                    "--hlg-peak-nits",
                    "1000",
                    "--hlg-system-gamma",
                    gamma
                ])
                .is_err()
            );
        }
    }
    #[test]
    fn gamma_png_explicit_primaries_isolate_ram_swap_and_invalid_policy() {
        let bytes = include_bytes!("../../../tests/fixtures/raster/gamma-only-cache-policy.png");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gamma-only.png");
        std::fs::write(&path, bytes).unwrap();
        let root = rrrah_cache::MemoryBudget::new(512 * 1024);
        let policies = [
            [0.64, 0.33, 0.30, 0.60, 0.15, 0.06, 0.3127, 0.3290],
            [0.68, 0.32, 0.265, 0.69, 0.15, 0.06, 0.3127, 0.3290],
        ];
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(root.clone());
        let mut snapshots = Vec::new();
        let mut weight = 0;
        for xy in policies {
            request.png_assumed_rgb_primaries = Some(xy);
            let (frame, _) = load_raster_for_display_typed(&request, None).unwrap();
            weight = frame.capacity_bytes();
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            snapshots.push(values.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
            drop(frame);
            assert_eq!(root.used(), 0);
        }
        assert_ne!(
            snapshots[0], snapshots[1],
            "the two uncached interpretations must differ"
        );
        let disk = tempfile::tempdir().unwrap();
        let swap = rrrah_cache::RasterSwapCache::new_with_budgets(
            disk.path(),
            rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits {
                    max_bytes: 65536,
                    max_entries: Some(2),
                    ttl: None,
                },
                queue_bytes: weight,
                queue_count: 1,
                restore_bytes: weight * 2,
            },
            rrrah_cache::MemoryBudget::new(weight),
            root.clone(),
        )
        .unwrap();
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: weight,
            max_entries: Some(1),
            ttl: None,
        });
        cache.enable_swap(swap);
        for selected in 0..2 {
            request.png_assumed_rgb_primaries = Some(policies[selected]);
            let (frame, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            assert_eq!(
                values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                snapshots[selected],
                "selected={selected}: warm cache must respect explicit primaries"
            );
            drop(frame);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), weight);
        }
        request.png_assumed_rgb_primaries = Some([f64::NAN; 8]);
        assert!(
            load_cached_raster_for_display(&request, None, &mut cache).is_err(),
            "invalid primaries must not bypass validation through a warm hit"
        );
        assert_eq!(root.used(), weight);
        for selected in [0, 1, 0, 1] {
            request.png_assumed_rgb_primaries = Some(policies[selected]);
            let before = cache.swap().unwrap().stats().reads;
            let (frame, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("each primaries policy must restore its own swap entry")
            })
            .unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            assert_eq!(
                values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                snapshots[selected]
            );
            assert_eq!(cache.swap().unwrap().stats().reads, before + 1);
            drop(frame);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), weight);
            assert_eq!(cache.len(), 1);
        }
        assert_eq!(cache.swap().unwrap().stats().errors, 0);
        drop(cache);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn narrow_png_pq_white_policies_remain_distinct_through_count_one_swap() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/png-narrow-pq-chromatic-alpha-16.png");
        let budget = rrrah_cache::MemoryBudget::new(512 * 1024);
        let weight = 64 * 48 * 16;
        let directory = tempfile::tempdir().unwrap();
        let swap = rrrah_cache::RasterSwapCache::new_with_budgets(
            directory.path(),
            rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits {
                    max_bytes: 1024 * 1024,
                    max_entries: Some(2),
                    ttl: None,
                },
                queue_bytes: weight,
                queue_count: 1,
                // Keep the visible restored frame while admitting its replacement.
                restore_bytes: weight * 2,
            },
            rrrah_cache::MemoryBudget::new(weight),
            budget.clone(),
        )
        .unwrap();
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: weight,
            max_entries: Some(1),
            ttl: None,
        });
        cache.enable_swap(swap);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        let mut snapshots = Vec::new();
        for white in [100., 200.] {
            request.pq_reference_white_nits = Some(white);
            let (frame, assumed) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            assert!(!assumed);
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            snapshots.push(values.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
            drop(frame);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(cache.len(), 1);
            assert_eq!(budget.used(), weight);
        }
        for (index, (a, b)) in snapshots[0].iter().zip(&snapshots[1]).enumerate() {
            let (a, b) = (f32::from_bits(*a), f32::from_bits(*b));
            if index % 4 == 3 {
                assert_eq!(a, b);
            } else {
                assert!((a * 0.5 - b).abs() < 0.00001);
            }
        }
        for selected in [0, 1, 0, 1] {
            request.pq_reference_white_nits = Some(if selected == 0 { 100. } else { 200. });
            let reads = cache.swap().unwrap().stats().reads;
            let (frame, assumed) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("each HDR policy must restore its own swap entry without decoding")
            })
            .unwrap();
            assert!(!assumed);
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            assert_eq!(
                values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                snapshots[selected]
            );
            assert_eq!(cache.swap().unwrap().stats().reads, reads + 1);
            drop(frame);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(budget.used(), weight);
            assert_eq!(cache.len(), 1);
        }
        assert_eq!(cache.swap().unwrap().stats().errors, 0);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn hlg_all_policy_fields_survive_count_one_swap() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/avif-hlg10-color-svt.avif");
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(root.clone());
        let policies = [
            (100., 1000., 1.2),
            (200., 1000., 1.2),
            (100., 2000., 1.2),
            (100., 1000., 1.4),
        ];
        let mut snapshots = Vec::new();
        let mut weight = 0;
        for policy in policies {
            request.hlg_display = Some(policy);
            let (frame, assumed) = load_raster_for_display_typed(&request, None).unwrap();
            assert!(!assumed);
            weight = frame.capacity_bytes();
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            snapshots.push(values.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
            drop(frame);
            assert_eq!(root.used(), 0);
        }
        for i in 0..policies.len() {
            for j in i + 1..policies.len() {
                assert_ne!(snapshots[i], snapshots[j]);
            }
        }
        let disk = tempfile::tempdir().unwrap();
        let swap = rrrah_cache::RasterSwapCache::new_with_budgets(
            disk.path(),
            rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits {
                    max_bytes: 1024 * 1024,
                    max_entries: Some(4),
                    ttl: None,
                },
                queue_bytes: weight,
                queue_count: 1,
                restore_bytes: weight * 2,
            },
            rrrah_cache::MemoryBudget::new(weight),
            root.clone(),
        )
        .unwrap();
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: weight,
            max_entries: Some(1),
            ttl: None,
        });
        cache.enable_swap(swap);
        for selected in 0..policies.len() {
            request.hlg_display = Some(policies[selected]);
            let (frame, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            assert_eq!(
                values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                snapshots[selected]
            );
            drop(frame);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), weight);
        }
        for policy in [
            None,
            Some((0., 1000., 1.2)),
            Some((100., f32::NAN, 1.2)),
            Some((100., 1000., f32::INFINITY)),
        ] {
            request.hlg_display = policy;
            assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
            assert_eq!(root.used(), weight);
        }
        for selected in [0, 2, 1, 3, 2, 0, 3, 1] {
            request.hlg_display = Some(policies[selected]);
            let reads = cache.swap().unwrap().stats().reads;
            let (frame, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("HLG policy must restore its own disk entry without decoding")
            })
            .unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
                panic!()
            };
            assert_eq!(
                values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                snapshots[selected]
            );
            assert_eq!(cache.swap().unwrap().stats().reads, reads + 1);
            drop(frame);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(cache.len(), 1);
            assert_eq!(root.used(), weight);
        }
        assert_eq!(cache.swap().unwrap().stats().errors, 0);
        drop(cache);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn hdr_expired_ram_and_swap_redecode_without_invalidating_held_pixels() {
        for (name, pq, hlg) in [
            ("png-narrow-pq-chromatic-alpha-16.png", Some(100.), None),
            ("avif-hlg10-color-svt.avif", None, Some((100., 1000., 1.2))),
        ] {
            let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/raster")
                    .join(name),
            );
            request.memory_budget = Some(root.clone());
            request.pq_reference_white_nits = pq;
            request.hlg_display = hlg;
            let (held, _) = load_raster_for_display_typed(&request, None).unwrap();
            let weight = held.capacity_bytes();
            let rrrah_core::RasterPixels::Rgba32Float(original) = held.pixels() else {
                panic!()
            };
            let expected = original.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
            let disk = tempfile::tempdir().unwrap();
            let expired = rrrah_cache::CacheLimits {
                max_bytes: 1024 * 1024,
                max_entries: Some(1),
                ttl: Some(Duration::ZERO),
            };
            let swap = rrrah_cache::RasterSwapCache::new_with_budgets(
                disk.path(),
                rrrah_cache::ImageSwapConfig {
                    limits: expired,
                    queue_bytes: weight,
                    queue_count: 1,
                    restore_bytes: weight * 2,
                },
                rrrah_cache::MemoryBudget::new(weight),
                root.clone(),
            )
            .unwrap();
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
                max_bytes: weight,
                max_entries: Some(1),
                ttl: Some(Duration::ZERO),
            });
            cache.enable_swap(swap);
            let key = raster_display_key(&request, None).unwrap();
            assert!(cache.insert(key, held.clone()));
            assert_eq!(cache.spill_expired(), 1);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(cache.swap().unwrap().stats().writes, 1);
            let reads = cache.swap().unwrap().stats().reads;
            let mut decodes = 0;
            let (fresh, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                decodes += 1;
                load_raster_for_display_typed(&request, None)
            })
            .unwrap();
            assert_eq!(decodes, 1, "{name}: expired disk entry must not restore");
            assert_eq!(cache.swap().unwrap().stats().reads, reads);
            let rrrah_core::RasterPixels::Rgba32Float(values) = fresh.pixels() else {
                panic!()
            };
            assert!(!original.ptr_eq(values));
            assert_eq!(values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), expected);
            assert_eq!(original.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), expected);
            drop(cache);
            assert_eq!(root.used(), weight * 2);
            drop(fresh);
            assert_eq!(root.used(), weight);
            drop(held);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn pq_white_cli_separates_cache_and_reaches_thumbnail() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/avif-pq10-svt.avif");
        let cli = Cli::try_parse_from(["rrrah", "--pq-reference-white-nits", "100"]).unwrap();
        let policy = cli.raster_interpretation();
        let budget = rrrah_cache::MemoryBudget::new(512 * 1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        policy.apply(&mut request);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let (first, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        request.pq_reference_white_nits = Some(200.);
        let (second, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(a) = first.pixels() else {
            panic!()
        };
        let rrrah_core::RasterPixels::Rgba32Float(b) = second.pixels() else {
            panic!()
        };
        assert_eq!(cache.len(), 2);
        assert!(
            a.iter()
                .zip(b.iter())
                .enumerate()
                .all(|(i, (a, b))| if i % 4 == 3 {
                    a == b
                } else {
                    (a / 2. - b).abs() < 0.00001
                })
        );
        request.pq_reference_white_nits = Some(100.);
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("PQ white must hit its own cache entry")
        })
        .unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(h) = hit.pixels() else {
            panic!()
        };
        assert!(a.ptr_eq(h));
        drop((first, second, hit, cache));
        assert_eq!(budget.used(), 0);
        let loader = thumbnail_loader_with_cancel(Arc::new(DecodeGate::new()), Some(budget.clone()), policy);
        let thumbnail = loader(
            gallery::ThumbnailJob {
                index: 0,
                source: path,
                edge: 32,
            },
            GenerationToken::new(Arc::new(AtomicU64::new(1)), 1),
        )
        .unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (32, 16));
        drop(thumbnail);
        assert_eq!(budget.used(), 0);
        Cli::try_parse_from(["rrrah"])
            .unwrap()
            .raster_interpretation()
            .apply(&mut request);
        assert_eq!(request.pq_reference_white_nits, None);
        for value in ["0", "NaN", "inf", "10001"] {
            assert!(Cli::try_parse_from(["rrrah", "--pq-reference-white-nits", value]).is_err());
        }
    }
    #[test]
    fn rla_linear_color_cli_preserves_hdr_and_separates_cached_transfer() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/rla-float32-le-hdr-oiio.rla");
        let cli = Cli::try_parse_from([
            "rrrah",
            "--rla-color",
            "linear-srgb",
            "--rla-float-byte-order",
            "little",
            "--rla-alpha",
            "straight",
        ])
        .unwrap();
        let policy = cli.raster_interpretation();
        let budget = rrrah_cache::MemoryBudget::new(4096);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        policy.apply(&mut request);
        assert_eq!(
            request.rla_color_space,
            Some(rrrah_decode::RlaColorSpace::LinearSrgb)
        );
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(4096));
        let (linear, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(pixels) = linear.pixels() else {
            panic!()
        };
        assert_eq!(pixels.as_ref(), &[4.0, 2.0, -0.5, 1.0, 4.0, 2.0, -0.5, 1.0]);
        request.rla_color_space = Some(rrrah_decode::RlaColorSpace::Srgb);
        let (encoded, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(other) = encoded.pixels() else {
            panic!()
        };
        assert_ne!(pixels[0].to_bits(), other[0].to_bits());
        assert_eq!(cache.len(), 2);
        request.rla_color_space = Some(rrrah_decode::RlaColorSpace::LinearSrgb);
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("linear color must hit its own existing entry")
        })
        .unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(hit_pixels) = hit.pixels() else {
            panic!()
        };
        assert!(pixels.ptr_eq(hit_pixels));
        drop(hit);
        let loader = thumbnail_loader_with_cancel(Arc::new(DecodeGate::new()), Some(budget.clone()), policy);
        let thumbnail = loader(
            gallery::ThumbnailJob {
                index: 0,
                source: path,
                edge: 32,
            },
            GenerationToken::new(Arc::new(AtomicU64::new(1)), 1),
        )
        .unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (2, 1));
        drop((thumbnail, linear, encoded, cache));
        assert_eq!(budget.used(), 0);
        Cli::try_parse_from(["rrrah"])
            .unwrap()
            .raster_interpretation()
            .apply(&mut request);
        assert_eq!(request.rla_color_space, None);
        assert!(Cli::try_parse_from(["rrrah", "--rla-color", "auto"]).is_err());
    }
    #[test]
    fn rla_float_cli_reaches_decode_and_thumbnail_and_clears_defaults() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/rla-float32-le-hdr-oiio.rla");
        let cli = Cli::try_parse_from([
            "rrrah",
            "--rla-float-byte-order",
            "little",
            "--rla-alpha",
            "straight",
            "--untagged-color",
            "srgb",
        ])
        .unwrap();
        let policy = cli.raster_interpretation();
        let budget = rrrah_cache::MemoryBudget::new(4096);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        policy.apply(&mut request);
        assert_eq!(
            request.rla_float_byte_order,
            Some(rrrah_decode::RlaFloatByteOrder::Little)
        );
        let (prepared, _) = load_raster_for_display_typed(&request, None).unwrap();
        assert_eq!((prepared.width(), prepared.height()), (2, 1));
        drop(prepared);
        let loader = thumbnail_loader_with_cancel(Arc::new(DecodeGate::new()), Some(budget.clone()), policy);
        let owner = Arc::new(AtomicU64::new(1));
        let thumbnail = loader(
            gallery::ThumbnailJob {
                index: 0,
                source: path,
                edge: 32,
            },
            GenerationToken::new(owner, 1),
        )
        .unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (2, 1));
        drop(thumbnail);
        assert_eq!(budget.used(), 0);
        Cli::try_parse_from(["rrrah"])
            .unwrap()
            .raster_interpretation()
            .apply(&mut request);
        assert_eq!(request.rla_float_byte_order, None);
        assert!(load_raster_for_display_typed(&request, None).is_err());
        assert_eq!(budget.used(), 0);
        let big = Cli::try_parse_from(["rrrah", "--rla-float-byte-order", "big"]).unwrap();
        big.raster_interpretation().apply(&mut request);
        assert_eq!(
            request.rla_float_byte_order,
            Some(rrrah_decode::RlaFloatByteOrder::Big)
        );
        assert!(Cli::try_parse_from(["rrrah", "--rla-float-byte-order", "native"]).is_err());
    }
    #[test]
    fn rla_float_byte_order_isolated_in_actual_display_cache() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/rla-float32-le-hdr-oiio.rla");
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        request.assume_untagged_srgb = true;
        request.rla_alpha_mode = Some(rrrah_decode::RlaAlphaMode::Straight);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(4096));
        request.rla_float_byte_order = Some(rrrah_decode::RlaFloatByteOrder::Little);
        let (little, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        request.rla_float_byte_order = Some(rrrah_decode::RlaFloatByteOrder::Big);
        let (big, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(little_pixels) = little.pixels() else {
            panic!()
        };
        let rrrah_core::RasterPixels::Rgba32Float(big_pixels) = big.pixels() else {
            panic!()
        };
        assert_ne!(little_pixels[0].to_bits(), big_pixels[0].to_bits());
        assert_eq!(cache.len(), 2);
        request.rla_float_byte_order = None;
        assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
        for (order, expected) in [
            (rrrah_decode::RlaFloatByteOrder::Little, &little),
            (rrrah_decode::RlaFloatByteOrder::Big, &big),
        ] {
            request.rla_float_byte_order = Some(order);
            let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("byte-order-specific result must hit its existing cache entry")
            })
            .unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(a) = hit.pixels() else {
                panic!()
            };
            let rrrah_core::RasterPixels::Rgba32Float(b) = expected.pixels() else {
                panic!()
            };
            assert!(a.ptr_eq(b));
        }
        drop((little, big, cache));
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn rla_cache_alpha_policy_cannot_bypass_strict_refusal() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/rla-8-c3-a8-mixed1.rla");
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        request.assume_untagged_srgb = true;
        request.rla_alpha_mode = Some(rrrah_decode::RlaAlphaMode::Straight);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let (ready, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        request.rla_alpha_mode = None;
        assert!(
            load_cached_raster_for_display(&request, None, &mut cache).is_err(),
            "strict RLA policy must not reuse the straight-alpha cache entry"
        );
        request.rla_alpha_mode = Some(rrrah_decode::RlaAlphaMode::Straight);
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("straight-alpha frame should remain cached")
        })
        .unwrap();
        drop((ready, hit, cache));
        assert_eq!(budget.used(), 0);
    }
    #[test]
    #[ignore = "requires pinned AI source corpus; set RRRAH_AI_CORPUS"]
    fn real_ai_pages_use_shared_ram_hits_and_independent_prefetch_keys() {
        qualify_real_ai_pages(None);
    }
    #[test]
    #[ignore = "requires pinned AI corpus and actual Metal for cached production-page transport"]
    fn real_ai_cached_pages_preserve_metal_sdr_hdr_under_full_pressure() {
        assert_eq!(std::env::var("RRRAH_GPU_BACKEND").as_deref(), Ok("metal"));
        let gpu = navigation_metal_readback::qualification_gpu().expect("actual Metal required");
        eprintln!("real AI cache adapter: {}", gpu.adapter_name());
        qualify_real_ai_pages(Some(&gpu));
    }
    #[test]
    #[ignore = "requires pinned VectorApple original and actual Metal; observes render scratch admission"]
    fn real_ai_cancel_after_render_scratch_admission_recovers_metal() {
        assert_eq!(std::env::var("RRRAH_GPU_BACKEND").as_deref(), Ok("metal"));
        let source =
            PathBuf::from(std::env::var_os("RRRAH_AI_CORPUS").expect("AI corpus")).join("VectorApple.ai");
        let hash = std::process::Command::new("shasum")
            .args(["-a", "256"])
            .arg(&source)
            .output()
            .unwrap();
        assert!(hash.status.success());
        assert_eq!(
            String::from_utf8(hash.stdout).unwrap().split_whitespace().next(),
            Some("c5fc34346629c3379cee6065c45b7de0b620be822604551d1463d8e691b03d06")
        );
        let gpu = navigation_metal_readback::qualification_gpu().expect("actual Metal required");
        eprintln!("AI render cancellation adapter: {}", gpu.adapter_name());
        let reference_root = rrrah_core::MemoryBudget::new(64 * 1024 * 1024);
        let mut reference_request = DecodeRequest::new(&source);
        reference_request.memory_budget = Some(reference_root.clone());
        let (reference, _) = load_raster_for_display_typed(&reference_request, None).unwrap();
        let view = rrrah_gpu::ViewParameters {
            viewport: [128., 96.],
            ..Default::default()
        };
        let sdr = gpu.render_raster(&reference, view, [128, 96]).pixels;
        let hdr = gpu.render_raster_half(&reference, view, [128, 96]);
        let budget = rrrah_core::MemoryBudget::new(64 * 1024 * 1024);
        let generation = Arc::new(AtomicU64::new(1));
        let mut request = DecodeRequest::new(&source);
        request.memory_budget = Some(budget.clone());
        request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
        // Two owned source copies plus final RGBA8 and renderer pixmap credit.
        // More live credit proves renderer scratch admission after page setup.
        let before_scratch = std::fs::metadata(&source).unwrap().len() * 2 + 301 * 246 * 8;
        let worker = thread::spawn(move || load_raster_for_display_typed(&request, None));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut observed = 0;
        while Instant::now() < deadline && !worker.is_finished() {
            observed = observed.max(budget.used());
            if observed > before_scratch {
                break;
            }
            thread::yield_now();
        }
        generation.store(2, Ordering::Release);
        let result = worker.join().unwrap();
        assert!(
            observed > before_scratch,
            "renderer scratch never observed: {observed} <= {before_scratch}"
        );
        assert!(matches!(
            result,
            Err(RasterLoadError::Decode(rrrah_decode::RasterDecodeError::Source(
                rrrah_decode::DecodeError::Cancelled
            )))
        ));
        assert_eq!(budget.used(), 0);
        let mut latest = DecodeRequest::new(&source);
        latest.memory_budget = Some(budget.clone());
        latest.cancellation = Some(GenerationToken::new(generation, 2));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(32 * 1024 * 1024));
        let (retry, _) = load_cached_raster_for_display(&latest, None, &mut cache).unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (reference.pixels(), retry.pixels())
        else {
            panic!()
        };
        assert_eq!(&a[..], &b[..]);
        assert_eq!(gpu.render_raster(&retry, view, [128, 96]).pixels, sdr);
        assert_eq!(gpu.render_raster_half(&retry, view, [128, 96]), hdr);
        drop((reference, retry, cache));
        assert_eq!((budget.used(), reference_root.used()), (0, 0));
        eprintln!(
            "AI render cancellation: live_credit={observed}; setup_credit={before_scratch}; typed_cancelled; retry_samples_Metal_SDR_HDR_exact; root=0; reference_root=0; appearance_unqualified"
        );
    }
    fn qualify_real_ai_pages(gpu: Option<&navigation_metal_readback::GpuReadback>) {
        let corpus = PathBuf::from(std::env::var("RRRAH_AI_CORPUS").unwrap());
        for (name, expected) in [
            (
                "VectorApple.ai",
                "c5fc34346629c3379cee6065c45b7de0b620be822604551d1463d8e691b03d06",
            ),
            (
                "one.ai",
                "97786949c268233a446e1738fb9c2f941e4d109811bd2f972948cdb7a45d64b4",
            ),
        ] {
            let hash = std::process::Command::new("shasum")
                .args(["-a", "256"])
                .arg(corpus.join(name))
                .output()
                .unwrap();
            assert!(hash.status.success());
            assert_eq!(
                String::from_utf8(hash.stdout).unwrap().split_whitespace().next(),
                Some(expected)
            );
        }
        let budget = rrrah_cache::MemoryBudget::new(64 * 1024 * 1024);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(32 * 1024 * 1024));
        let gate = Arc::new(DecodeGate::new());
        for (name, index, extent, count) in [
            ("VectorApple.ai", 0, (301, 246), 1),
            ("one.ai", 0, (1366, 768), 2),
            ("one.ai", 1, (177, 175), 2),
        ] {
            let mut request = DecodeRequest::new(corpus.join(name));
            request.image_index = index;
            request.memory_budget = Some(budget.clone());
            let (original, _) = if index == 0 {
                load_cached_raster_with(&request, None, &mut cache, || {
                    load_raster_for_display_typed(&request, None)
                })
                .unwrap()
            } else {
                preload_raster(&request, None, &mut cache, &gate).unwrap()
            };
            let used = budget.used();
            let view = rrrah_gpu::ViewParameters {
                viewport: [128., 96.],
                ..Default::default()
            };
            let expected = gpu.map(|gpu| {
                (
                    gpu.render_raster(&original, view, [128, 96]).pixels,
                    gpu.render_raster_half(&original, view, [128, 96]),
                )
            });
            let pressure = budget.try_reserve(budget.available_bytes()).unwrap();
            assert_eq!(budget.available_bytes(), 0);
            let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("resident AI was decoded again")
            })
            .unwrap();
            assert_eq!((hit.width(), hit.height()), extent);
            assert_eq!((hit.image_index(), hit.image_count()), (index, count));
            let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                (original.pixels(), hit.pixels())
            else {
                panic!()
            };
            assert!(a.ptr_eq(b));
            if let (Some(gpu), Some((sdr, hdr))) = (gpu, expected) {
                assert_eq!(gpu.render_raster(&hit, view, [128, 96]).pixels, sdr);
                assert_eq!(gpu.render_raster_half(&hit, view, [128, 96]), hdr);
                eprintln!(
                    "real AI cache page: {name}; index={index}; shared_full_pressure_hit; Metal_SDR_HDR_exact"
                );
            }
            drop(pressure);
            assert_eq!(budget.used(), used);
        }
        assert_eq!(cache.len(), 3);
        drop(cache);
        assert_eq!(budget.used(), 0);
        eprintln!("real AI cache: pages=3; independent_keys=3; root=0; appearance_unqualified");
    }
    #[test]
    fn invalid_float_icc_does_not_pollute_raster_cache_or_evict_visible_pixels() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/pattern.profiled.png");
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let (visible, _) = load_cached_raster_with(&request, None, &mut cache, || {
            load_raster_for_display_typed(&request, None)
        })
        .unwrap();
        let decoded = rrrah_decode::decode_raster_file(&path).unwrap();
        let invalid = rrrah_core::DecodedRaster::new(
            1,
            1,
            rrrah_core::RasterPixels::Rgba32Float(Arc::new(vec![4.0, 0.5, 0.5, 1.0]).into()),
            decoded.color_space().clone(),
        )
        .unwrap()
        .try_manage_pixels(&budget)
        .unwrap();
        let used = budget.used();
        let peak = budget.peak();
        let mut other = request.clone();
        other.image_index = 1;
        let mut calls = 0;
        let error = load_cached_raster_with(&other, None, &mut cache, || {
            calls += 1;
            rrrah_decode::prepare_raster_for_display_with_budget(&invalid, Some(&budget))
                .map(|frame| (frame, false))
                .map_err(RasterLoadError::Color)
        })
        .unwrap_err();
        assert_eq!(error, rrrah_decode::RasterColorError::InvalidInput.to_string());
        assert_eq!(calls, 1);
        assert_eq!(cache.len(), 1);
        assert_eq!(budget.used(), used);
        assert_eq!(budget.peak(), peak);
        let (hit, _) =
            load_cached_raster_with(&request, None, &mut cache, || panic!("visible pixels evicted")).unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (visible.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        drop(invalid);
        let (retry, _) = load_cached_raster_with(&other, None, &mut cache, || {
            Ok((visible.clone().with_image_selection(1, 2).unwrap(), false))
        })
        .unwrap();
        assert_eq!(cache.len(), 2);
        assert_eq!(retry.image_index(), 1);
        drop((retry, hit, visible, cache));
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn missing_pdf_font_failure_preserves_visible_cache_and_retries_same_path() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pdf");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("font.pdf");
        let original = include_str!("../../../tests/fixtures/pdf/nested-inherited-font.pdf");
        let broken = original.replace("/F0 5 0 R", "/F1 5 0 R");
        assert_ne!(broken, original);
        std::fs::write(&path, broken).unwrap();
        let root = rrrah_cache::MemoryBudget::new(65536);
        let mut visible_request = DecodeRequest::new(fixtures.join("red-green-pages.pdf"));
        visible_request.memory_budget = Some(root.clone());
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(root.clone());
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 65536,
            max_entries: Some(2),
            ttl: None,
        });
        let (visible, _) = load_cached_raster_for_display(&visible_request, None, &mut cache).unwrap();
        let used = root.used();
        let gate = Arc::new(DecodeGate::new());
        for prefetch in [false, true] {
            let result = if prefetch {
                preload_raster(&request, None, &mut cache, &gate)
            } else {
                load_cached_raster_for_display(&request, None, &mut cache)
            };
            let error = result.unwrap_err();
            assert!(error.contains("missing font resource"), "{error}");
            assert_eq!(cache.len(), 1);
            assert_eq!(root.used(), used);
            assert!(cache.get_visible_lease_for(&visible).is_some());
            let pressure = root.try_reserve(root.available_bytes()).unwrap();
            let (hit, _) = load_cached_raster_with(&visible_request, None, &mut cache, || {
                panic!("failed PDF evicted visible frame")
            })
            .unwrap();
            let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                (visible.pixels(), hit.pixels())
            else {
                panic!()
            };
            assert!(a.ptr_eq(b));
            assert!(b.chunks_exact(4).all(|pixel| pixel == [1., 0., 0., 1.]));
            drop((hit, pressure));
            assert_eq!(root.used(), used);
        }
        // Repair the same file, exercising source identity and releasing the
        // failed prefetch's gate permit rather than using a separate request key.
        std::fs::write(&path, original).unwrap();
        let (repaired, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert_eq!(cache.len(), 2);
        assert_eq!((repaired.width(), repaired.height()), (100, 20));
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("repaired PDF did not enter RAM cache")
        })
        .unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (repaired.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        drop((hit, repaired, visible, cache));
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn incomplete_pdf_prefetch_is_not_cached_and_next_decode_can_run() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pdf");
        let budget = rrrah_cache::MemoryBudget::new(65536);
        let mut broken = DecodeRequest::new(fixtures.join("corrupt-embedded-jpeg.pdf"));
        broken.memory_budget = Some(budget.clone());
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(65536));
        let gate = Arc::new(DecodeGate::new());
        let error = preload_raster(&broken, None, &mut cache, &gate).unwrap_err();
        assert!(error.contains("embedded image decode failure"), "{error}");
        assert_eq!(cache.len(), 0);
        assert!(budget.peak() > 800);
        assert_eq!(budget.used(), 0);
        // A failed render must release its prefetch permit as well as buffers.
        let mut good = DecodeRequest::new(fixtures.join("red-green-pages.pdf"));
        good.memory_budget = Some(budget.clone());
        let (red, _) = preload_raster(&good, None, &mut cache, &gate).unwrap();
        assert_eq!(cache.len(), 1);
        let (hit, _) = load_cached_raster_with(&good, None, &mut cache, || {
            panic!("successful retry was not cached")
        })
        .unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(pixels) = hit.pixels() else {
            panic!()
        };
        assert!(pixels.chunks_exact(4).all(|pixel| pixel == [1., 0., 0., 1.]));
        drop((hit, red, cache));
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn pdf_selected_page_preload_keeps_distinct_cache_keys_and_visible_page() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pdf/red-green-pages.pdf");
        let budget = rrrah_cache::MemoryBudget::new(65536);
        let mut first = DecodeRequest::new(&path);
        first.memory_budget = Some(budget.clone());
        let mut second = first.clone();
        second.image_index = 1;
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(65536));
        let (red, _) = load_cached_raster_with(&first, None, &mut cache, || {
            load_raster_for_display_typed(&first, None)
        })
        .unwrap();
        let gate = Arc::new(DecodeGate::new());
        let (green, _) = preload_raster(&second, None, &mut cache, &gate).unwrap();
        assert_eq!(cache.len(), 2);
        let (red_hit, _) =
            load_cached_raster_with(&first, None, &mut cache, || panic!("page zero decoded again")).unwrap();
        let (green_hit, _) = load_cached_raster_mode(&second, None, &mut cache, false, || {
            panic!("page one decoded again")
        })
        .unwrap();
        for (page, hit, index, color) in [
            (&red, &red_hit, 0, [1., 0., 0., 1.]),
            (&green, &green_hit, 1, [0., 1., 0., 1.]),
        ] {
            assert_eq!((hit.image_index(), hit.image_count()), (index, 2));
            let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                (page.pixels(), hit.pixels())
            else {
                panic!()
            };
            assert!(a.ptr_eq(b));
            assert!(b.chunks_exact(4).all(|p| p == color));
        }
        // Prefetched page remains unpinned, so count shrink retains visible page 0.
        let victims = cache
            .set_limits(rrrah_cache::CacheLimits {
                max_bytes: 65536,
                max_entries: Some(1),
                ttl: None,
            })
            .unwrap();
        assert_eq!(cache.len(), 1);
        assert_eq!(victims.len(), 1);
        let (hit, _) = load_cached_raster_with(&first, None, &mut cache, || {
            panic!("visible page evicted by prefetch")
        })
        .unwrap();
        assert_eq!(hit.image_index(), 0);
        drop((red, green, red_hit, green_hit, hit, victims, cache));
        assert_eq!(budget.used(), 0);
    }
    use super::*;

    #[test]
    #[ignore = "requires Metal device and RRRAH_SONY_SR2_CORPUS pinned source"]
    fn metal_upload_retains_raw_lease_until_submission_completion() {
        let path = PathBuf::from(std::env::var("RRRAH_SONY_SR2_CORPUS").unwrap()).join("3221.sr2");
        let budget = rrrah_cache::MemoryBudget::new(128 * 1024 * 1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        let mosaic = NativeRawDecoder.decode(&request).unwrap().mosaic;
        let bytes = mosaic.pixels.capacity_bytes();
        let fingerprint = SourceFingerprint::from_path(&path).unwrap();
        let key = CacheKey::for_mosaic(&fingerprint, 0);
        let mut cache = MosaicRamCache::new(bytes);
        assert!(cache.insert(key, mosaic));
        let lease = cache.get_lease(&key).unwrap();
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        rrrah_gpu::GpuBackend::Metal.configure(&mut descriptor).unwrap();
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: None,
            force_fallback_adapter: false,
            power_preference: wgpu::PowerPreference::HighPerformance,
            apply_limit_buckets: false,
        }))
        .unwrap();
        assert_eq!(adapter.get_info().backend, wgpu::Backend::Metal);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let completions = UploadCompletions::default();
        let mut renderer = rrrah_gpu::RawRenderer::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb);
        renderer.upload_mosaic(&device, &queue, &lease).unwrap();
        assert!(cache.set_limits(rrrah_cache::CacheLimits::bytes(0)).is_none());
        submit_upload_lease(&queue, &completions, lease);
        let deadline = Instant::now() + Duration::from_secs(5);
        while completions.poll(&device).unwrap() {
            assert!(
                Instant::now() < deadline,
                "upload callback needs presentation to complete"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(completions.pending.load(Ordering::Acquire), 0);
        assert!(cache.set_limits(rrrah_cache::CacheLimits::bytes(0)).is_some());
        assert_eq!(budget.used(), 0);
        let raster_budget = rrrah_cache::MemoryBudget::new(16);
        let raster = rrrah_core::DecodedRaster::new(
            1,
            1,
            rrrah_core::RasterPixels::Rgba32Float(Arc::new(vec![4.0, -0.0, -0.5, 1.0]).into()),
            rrrah_core::RasterColorSpace::LinearSrgb,
        )
        .unwrap()
        .try_manage_pixels(&raster_budget)
        .unwrap();
        let mut rasters = rrrah_cache::RasterRamCache::new(rrrah_cache::CacheLimits::bytes(16));
        assert!(rasters.insert(1u8, raster));
        let lease = rasters.get_lease(&1).unwrap();
        let mut raster_renderer = rrrah_gpu::RasterRenderer::new_linear_hdr(&device);
        raster_renderer.upload(&device, &queue, &lease).unwrap();
        assert!(rasters.set_limits(rrrah_cache::CacheLimits::bytes(0)).is_none());
        let submission = submit_upload_lease(&queue, &completions, lease);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .unwrap();
        assert!(rasters.set_limits(rrrah_cache::CacheLimits::bytes(0)).is_some());
        assert_eq!(raster_budget.used(), 0);
        for name in [
            "triangle.stl",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
            "off-attributes-binary.off",
        ] {
            let model_budget = rrrah_cache::MemoryBudget::new(64 * 1024);
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/models")
                    .join(name),
            );
            request.memory_budget = Some(model_budget.clone());
            let model = rrrah_decode::decode_model(&request).unwrap();
            let mut models =
                rrrah_cache::LeaseCache::new(rrrah_cache::CacheLimits::bytes(model.capacity_bytes()));
            let bytes = model.capacity_bytes();
            models.insert(1u8, model, bytes).unwrap();
            let lease = models.get(&1).unwrap();
            let mut renderer = rrrah_gpu::ModelRenderer::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb);
            renderer.upload(&device, lease.triangles()).unwrap();
            assert!(models.set_limits(rrrah_cache::CacheLimits::bytes(0)).is_none());
            let submission = submit_upload_lease(&queue, &completions, lease);
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .unwrap();
            assert!(models.set_limits(rrrah_cache::CacheLimits::bytes(0)).is_some());
            assert_eq!(model_budget.used(), 0, "retained mesh: {name}");
        }
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn source_kind_pressure_preserves_visible_then_releases_unpinned_raw() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let path = root.join("tests/IMG_9043.CR3");
        let output = rrrah_decode::decode_file(&path).unwrap();
        let bytes = output.mosaic.pixels.capacity_bytes();
        let budget = rrrah_cache::MemoryBudget::new(bytes);
        let mosaic = output.mosaic.try_manage_pixels(&budget).unwrap();
        let fingerprint = SourceFingerprint::from_path(&path).unwrap();
        let key = CacheKey::for_mosaic(&fingerprint, 0);
        let mut cache = MosaicRamCache::new(bytes);
        assert!(cache.insert_visible(key, mosaic));
        let mut request = DecodeRequest::new(root.join("tests/fixtures/raster/pattern.tif"));
        request.memory_budget = Some(budget.clone());
        assert!(matches!(
            image_source_kind_with_pressure(&request, &mut Some(&mut cache), None, None),
            Err(rrrah_decode::RasterDecodeError::Source(
                rrrah_decode::DecodeError::Memory(_)
            ))
        ));
        assert_eq!(cache.len(), 1);
        assert_eq!(budget.used(), bytes);
        cache.mark_visible(&CacheKey::for_mosaic(&fingerprint, 1));
        request.memory_budget = Some(rrrah_core::MemoryBudget::new(0));
        assert!(image_source_kind_with_pressure(&request, &mut Some(&mut cache), None, None).is_err());
        assert_eq!(cache.len(), 1);
        assert_eq!(budget.used(), bytes);
        request.memory_budget = Some(budget.clone());
        assert_eq!(
            image_source_kind_with_pressure(&request, &mut Some(&mut cache), None, None).unwrap(),
            rrrah_decode::ImageSourceKind::Raster
        );
        assert!(cache.is_empty());
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn cli_prefetch_counts_support_defaults_aliases_and_disabled_sides() {
        let defaults = Cli::try_parse_from(["rrrah"]).unwrap();
        assert_eq!((defaults.prefetch_behind, defaults.prefetch_ahead), (2, 5));
        let configured =
            Cli::try_parse_from(["rrrah", "--prefetch-previous", "0", "--prefetch-next", "12"]).unwrap();
        assert_eq!((configured.prefetch_behind, configured.prefetch_ahead), (0, 12));
        assert!(Cli::try_parse_from(["rrrah", "--prefetch-ahead", "-1"]).is_err());
    }

    #[test]
    fn cli_ram_limits_are_independent_and_optional() {
        let defaults = Cli::try_parse_from(["rrrah"]).unwrap();
        assert!(defaults.ram_cache_count.is_none());
        assert!(defaults.ram_cache_ttl_secs.is_none());
        let configured = Cli::try_parse_from([
            "rrrah",
            "--ram-cache-mb",
            "512",
            "--ram-cache-count",
            "8",
            "--ram-cache-ttl-secs",
            "30",
        ])
        .unwrap();
        assert_eq!(configured.ram_cache_mb, Some(512));
        assert_eq!(configured.ram_cache_count, Some(8));
        assert_eq!(configured.ram_cache_ttl_secs, Some(30));
        assert!(Cli::try_parse_from(["rrrah", "--ram-cache-count", "-1"]).is_err());
    }

    #[test]
    fn glb_production_loader_prefetch_and_mixed_model_events() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let glb = base.join("glb/BoxTextured.glb");
        let off = base.join("models/off-triangle.off");
        assert!(is_supported_image(&glb));
        assert!(foreground_neighbour_supported(&glb));
        let root = rrrah_core::MemoryBudget::new(8 * 1024 * 1024);
        let zero = rrrah_cache::CacheLimits::bytes(0);
        let (tx, rx) = unbounded();
        let (prefetch, warmed) = unbounded();
        let dir = tempfile::tempdir().unwrap();
        let swap = rrrah_cache::ImageSwapConfig {
            limits: rrrah_cache::CacheLimits::bytes(4 * 1024 * 1024),
            queue_bytes: 2 * 1024 * 1024,
            queue_count: 2,
            restore_bytes: 2 * 1024 * 1024,
        };
        let mut loader = ForegroundLoader::new(
            Some(dir.path().to_path_buf()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: 2 * 1024 * 1024,
                max_entries: Some(2),
                ttl: None,
            },
            tx,
            LoaderWake::ObservePrefetch(prefetch),
            Arc::new(DecodeGate::new()),
            Arc::new(CacheTelemetry::new(false, 0)),
            Some(swap),
            zero,
            0,
            Some(root.clone()),
            gallery::PrefetchWindow { behind: 1, ahead: 1 },
            UntaggedColor::Strict.into(),
        )
        .unwrap();
        let generation = loader
            .submit_request_with_prefetch(off.clone(), 0, None, true, Some(vec![glb.clone()]))
            .unwrap();
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            LoadEvent::ModelReady {
                generation: g,
                mesh: model_asset::ModelAsset::Geometry(m),
                ..
            } => {
                assert_eq!(g, generation);
                assert_eq!(m.format_name(), "OFF");
            }
            other => panic!("expected native geometry event, got {other:?}"),
        }
        let (g, path, retained) = warmed.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!((g, path, retained), (generation, glb.clone(), true));
        let generation = loader.submit(glb).unwrap();
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            LoadEvent::ModelReady {
                generation: g,
                mesh,
                lease,
                ..
            } => {
                assert_eq!(g, generation);
                assert_eq!(mesh.format_name(), "GLB");
                assert_eq!(mesh.triangle_count(), 12);
                assert!(lease.is_some());
            }
            other => panic!("expected native GLB event, got {other:?}"),
        }
        loader.shutdown();
        drop(loader);
        drop(rx);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn glb_inspection_native_assets_and_memory_limits() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/glb/BoxTextured.glb");
        let root = rrrah_core::MemoryBudget::new(4 * 1024 * 1024);
        assert!(
            inspect_with_limits(
                &path,
                None,
                true,
                0,
                None,
                rrrah_cache::CacheLimits::bytes(0),
                Some(&root),
                None
            )
            .is_ok()
        );
        assert_eq!(root.used(), 0);
        assert!(inspect(&path, None, true, 1, None).is_err());
        assert!(
            inspect(
                &path,
                None,
                true,
                0,
                Some(rrrah_decode::ScalarWindow::new(0., 1.).unwrap())
            )
            .is_err()
        );
        let small = rrrah_core::MemoryBudget::new(1);
        assert!(
            inspect_with_limits(
                &path,
                None,
                true,
                0,
                None,
                rrrah_cache::CacheLimits::bytes(0),
                Some(&small),
                None
            )
            .is_err()
        );
        assert_eq!(small.used(), 0);
    }

    #[test]
    fn off_discovery_inspection_and_frame_boundary() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-attributes-binary.off");
        assert!(is_supported_image(&path));
        assert!(is_supported_image(Path::new("mesh.OFF")));
        assert!(gallery::scan_folder(path.parent().unwrap()).contains(&path));
        inspect(&path, None, true, 0, None).unwrap();
        assert!(inspect(&path, None, true, 1, None).is_err());
        let model = rrrah_decode::decode_model(&DecodeRequest::new(&path)).unwrap();
        assert_eq!(model.format_name(), "OFF");
        assert_eq!(model.triangle_count(), 1);
    }

    #[test]
    fn ply_discovery_and_float64_inspection_are_connected() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models/ply-offset64-be.ply");
        assert!(is_supported_image(&path));
        assert!(gallery::scan_folder(path.parent().unwrap()).contains(&path));
        inspect(&path, None, true, 0, None).unwrap();
        let model = rrrah_decode::decode_model(&DecodeRequest::new(&path)).unwrap();
        assert_eq!(model.format_name(), "PLY");
        assert_eq!(
            model.triangles().next().unwrap()[1][0] - model.triangles().next().unwrap()[0][0],
            2.
        );
        assert!(inspect(&path, None, true, 1, None).is_err());
        assert!(
            inspect(
                &path,
                None,
                true,
                0,
                Some(rrrah_decode::ScalarWindow::new(0., 1.).unwrap())
            )
            .is_err()
        );
    }

    #[test]
    fn obj_uses_common_model_discovery_and_inspection() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models/concave.obj");
        assert!(is_supported_image(&path));
        assert!(gallery::scan_folder(path.parent().unwrap()).contains(&path));
        inspect(&path, None, true, 0, None).unwrap();
        assert!(inspect(&path, None, true, 1, None).is_err());
        let model = rrrah_decode::decode_model(&DecodeRequest::new(&path)).unwrap();
        assert_eq!(model.format_name(), "OBJ");
        assert_eq!(model.triangle_count(), 4);
        assert_eq!(model.triangles().len(), 4);
    }

    #[test]
    fn stl_discovery_inspection_and_thumbnail_boundary() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("rrrah-model-app-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("triangle.STL");
        std::fs::write(&path, b"solid triangle\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid triangle\n").unwrap();
        assert!(is_supported_image(&path));
        assert!(gallery::scan_folder(&root).contains(&path));
        inspect(&path, None, true, 0, None).unwrap();
        assert!(inspect(&path, None, true, 1, None).is_err());
        assert!(
            inspect(
                &path,
                None,
                true,
                0,
                Some(rrrah_decode::ScalarWindow::new(0., 1.).unwrap())
            )
            .is_err()
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancelled_thumbnail_viewport_does_not_open_source_or_allocate() {
        let budget = rrrah_core::MemoryBudget::new(1024);
        let loader = thumbnail_loader_with_cancel(
            Arc::new(DecodeGate::new()),
            Some(budget.clone()),
            UntaggedColor::Strict.into(),
        );
        let token = GenerationToken::new(Arc::new(AtomicU64::new(2)), 1);
        assert!(
            loader(
                gallery::ThumbnailJob {
                    index: 0,
                    source: PathBuf::from("missing-viewport-thumbnail.png"),
                    edge: 128,
                },
                token
            )
            .is_none()
        );
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.peak(), 0);
    }

    #[test]
    #[ignore = "requires external Sony DSC-F828 SRF fixture"]
    fn raw_thumbnail_source_and_preview_share_managed_root() {
        let job = gallery::ThumbnailJob {
            index: 0,
            source: PathBuf::from(std::env::var("RRRAH_SRF_SOURCE").unwrap()),
            edge: 128,
        };
        let denied = rrrah_core::MemoryBudget::new(32 * 1024 * 1024);
        let loader = thumbnail_loader(Arc::new(DecodeGate::new()), Some(denied.clone()));
        assert!(loader(job.clone()).is_none());
        assert_eq!(denied.used(), 0);
        let budget = rrrah_core::MemoryBudget::new(64 * 1024 * 1024);
        let loader = thumbnail_loader(Arc::new(DecodeGate::new()), Some(budget.clone()));
        let ready = loader(job).unwrap();
        assert_eq!((ready.width, ready.height), (128, 96));
        assert_eq!(budget.used(), 128 * 96 * 4);
        assert!(budget.peak() >= 17393344 + 16531200);
        drop(ready);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn raster_thumbnail_uses_shared_budget_and_last_owner_credit() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/pattern.profiled.png");
        let job = gallery::ThumbnailJob {
            index: 0,
            source,
            edge: 16,
        };
        let denied = rrrah_core::MemoryBudget::new(0);
        let loader = thumbnail_loader(Arc::new(DecodeGate::new()), Some(denied.clone()));
        assert!(loader(job.clone()).is_none());
        assert_eq!(denied.used(), 0);
        let budget = rrrah_core::MemoryBudget::new(1024 * 1024);
        let loader = thumbnail_loader(Arc::new(DecodeGate::new()), Some(budget.clone()));
        let ready = loader(job).unwrap();
        assert!(ready.pixels.is_managed());
        assert_eq!(budget.used(), 1024);
        let held = ready.clone();
        drop(ready);
        assert_eq!(budget.used(), 1024);
        drop(held);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn pict_filmstrip_uses_explicit_viewer_policy_and_releases_last_owner() {
        let budget = rrrah_core::MemoryBudget::new(4096);
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pict/red-rectangle-v2.pict");
        let job = || gallery::ThumbnailJob {
            index: 7,
            source: path.clone(),
            edge: 3,
        };
        let token = || GenerationToken::new(Arc::new(AtomicU64::new(0)), 0);
        let gate = Arc::new(DecodeGate::new());
        let strict =
            thumbnail_loader_with_cancel(gate.clone(), Some(budget.clone()), UntaggedColor::Strict.into());
        assert!(strict(job(), token()).is_none());
        assert_eq!(budget.used(), 0);
        let assumed = thumbnail_loader_with_cancel(gate, Some(budget.clone()), UntaggedColor::Srgb.into());
        let thumbnail = assumed(job(), token()).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (3, 2));
        assert_eq!(&thumbnail.pixels[..4], &[36, 36, 36, 255]);
        assert_eq!(&thumbnail.pixels[4..8], &[255, 0, 0, 255]);
        assert_eq!(budget.used(), 24);
        let held = thumbnail.pixels.clone();
        drop(thumbnail);
        assert_eq!(budget.used(), 24);
        drop(held);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn raster_folder_thumbnail_applies_icc_and_composites_alpha() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/pattern.profiled.png");
        let loader = thumbnail_loader(Arc::new(DecodeGate::new()), None);
        let thumbnail = loader(gallery::ThumbnailJob {
            index: 7,
            source,
            edge: 16,
        })
        .unwrap();
        assert_eq!((thumbnail.index, thumbnail.width, thumbnail.height), (7, 16, 16));
        assert_eq!(&thumbnail.pixels[..4], &[36, 36, 36, 255]);
        let last = &thumbnail.pixels[thumbnail.pixels.len() - 4..];
        for (&actual, expected) in last.iter().zip([255_u8, 255, 238, 255]) {
            assert!(actual.abs_diff(expected) <= 2);
        }
    }

    #[test]
    fn wal_thumbnail_rereads_palette_and_composites_transparency() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("textures")).unwrap();
        std::fs::create_dir(dir.path().join("pics")).unwrap();
        let source = dir.path().join("textures/grid.wal");
        let palette = dir.path().join("pics/colormap.pcx");
        std::fs::write(
            &source,
            include_bytes!("../../../tests/fixtures/raster/palette-grid.wal"),
        )
        .unwrap();
        let mut pcx = include_bytes!("../../../tests/fixtures/raster/wal-colormap.pcx").to_vec();
        std::fs::write(&palette, &pcx).unwrap();
        let palette_time = std::fs::metadata(&palette).unwrap().modified().unwrap();
        let loader = thumbnail_loader(Arc::new(DecodeGate::new()), None);
        let job = gallery::ThumbnailJob {
            index: 0,
            source,
            edge: 16,
        };
        let first = loader(job.clone()).unwrap();
        assert_eq!(&first.pixels[..4], &[0, 0, 0, 255]);
        let at = pcx.len() - 768;
        pcx[at..at + 3].copy_from_slice(&[255, 0, 0]);
        std::fs::write(&palette, pcx).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&palette)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(palette_time))
            .unwrap();
        let second = loader(job).unwrap();
        assert_ne!(first.source_stamp, second.source_stamp);
        assert_eq!(&second.pixels[..4], &[255, 0, 0, 255]);
        assert_eq!(&second.pixels[second.pixels.len() - 4..], &[36, 36, 36, 255]);
    }

    #[test]
    fn navigation_stays_within_decoded_container_bounds() {
        assert_eq!(next_image_index(0, 2, 1), Some(1));
        assert_eq!(next_image_index(1, 2, -1), Some(0));
        for (index, count, dir) in [
            (0, 2, -1),
            (1, 2, 1),
            (0, 1, 1),
            (0, 0, 1),
            (usize::MAX, usize::MAX, 1),
        ] {
            assert_eq!(next_image_index(index, count, dir), None);
        }
    }

    #[test]
    fn selected_raster_reaches_display_preparation() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let mut request = DecodeRequest::new(root.join("wad3-textures.wad"));
        let (first, _) = load_raster_for_display(&request, None).unwrap();
        assert_eq!((first.width(), first.height()), (16, 16));
        assert_eq!((first.image_index(), first.image_count()), (0, 2));
        request.image_index = 1;
        let (second, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(assumed);
        assert_eq!((second.width(), second.height()), (32, 16));
        assert_eq!((second.image_index(), second.image_count()), (1, 2));
        let rrrah_core::RasterPixels::Rgba32Float(pixels) = second.pixels() else {
            panic!()
        };
        assert_eq!(pixels[pixels.len() - 1], 0.0);
        request.image_index = 2;
        assert!(load_raster_for_display(&request, None).is_err());
        request.path = root.join("two-pages.dcx");
        request.image_index = 0;
        let (a, _) = load_raster_for_display(&request, None).unwrap();
        request.image_index = 1;
        let (b, _) = load_raster_for_display(&request, None).unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (a.pixels(), b.pixels())
        else {
            panic!()
        };
        assert_ne!(a.as_slice(), b.as_slice());
        request.image_index = 2;
        assert!(load_raster_for_display(&request, None).is_err());
        request.path = root.join("apng-compose-1-2.apng");
        request.image_index = 2;
        let (frame, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((frame.width(), frame.height()), (5, 3));
        assert_eq!((frame.image_index(), frame.image_count()), (2, 4));
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[1., 0., 0., 1.]);
        assert_eq!(&values[12..16], &[0., 0., 1., 1.]);
        request.path = root.join("gif-animation-disposal-3.gif");
        request.image_index = 3;
        let (frame, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((frame.image_index(), frame.image_count()), (3, 4));
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[1., 0., 0., 1.]);
        assert_eq!(&values[8..12], &[0., 0., 1., 1.]);
        request.path = root.join("webp-animation-0.webp");
        request.image_index = 1;
        let (frame, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((frame.image_index(), frame.image_count()), (1, 4));
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[1., 0., 0., 1.]);
        assert!((values[8] - 127. / 255.).abs() < 1e-7);
        assert!((values[9] - 128. / 255.).abs() < 1e-7);
        assert_eq!(values[11], 1.);
        request.path = root.join("jng-RGB-16-0.jng");
        request.image_index = 0;
        let (frame, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((frame.width(), frame.height()), (8, 3));
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert_eq!(values[3], 32768. / 65535.);
        request.path = root.join("jls-ffmpeg-16-1-0-0.jls");
        request.image_index = 0;
        let (frame, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(assumed);
        assert_eq!((frame.width(), frame.height()), (9, 5));
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert!(values[0] > 0.2 && values[0] < 0.22);
        assert_eq!(&values[..4], &[values[0], values[0], values[0], 1.]);
        assert!((values[4] - 19. / 65535. / 12.92).abs() < 1e-9);
        request.path = root.join("ase-profile-linear.aseprite");
        request.image_index = 2;
        let (frame, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((frame.image_index(), frame.image_count()), (2, 3));
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[80. / 255., 87. / 255., 180. / 255., 128. / 255.]);
        request.path = root.join("jxr-float32-4.jxr");
        request.image_index = 0;
        let (frame, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((frame.width(), frame.height()), (5, 3));
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[2., -0.5, 0.125, 0.]);
        assert_eq!(values[7], 0.25);
        request.path = root.join("ktx2-mips-109-3-lu.ktx2");
        request.image_index = 2;
        let (mip, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((mip.width(), mip.height()), (2, 1));
        assert_eq!((mip.image_index(), mip.image_count()), (2, 4));
        let rrrah_core::RasterPixels::Rgba32Float(values) = mip.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[-0.375, 2., 2.0625, 0.0625]);
        request.path = root.join("ktx-mips-4ch-32-1.ktx");
        request.image_index = 2;
        let (mip, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((mip.width(), mip.height()), (2, 1));
        assert_eq!((mip.image_index(), mip.image_count()), (2, 4));
        let rrrah_core::RasterPixels::Rgba32Float(values) = mip.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[-0.375, 2., 2.0625, 0.0625]);
        request.path = root.join("dds-mips-rgba32-srgb.dds");
        request.image_index = 2;
        let (mip, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((mip.width(), mip.height()), (2, 1));
        assert_eq!((mip.image_index(), mip.image_count()), (2, 4));
        let rrrah_core::RasterPixels::Rgba32Float(values) = mip.pixels() else {
            panic!()
        };
        assert_eq!(values[3], 140. / 255.);
        request.path = root.join("pvr-rgba16-be.pvr");
        request.image_index = 1;
        let (mip, assumed) = load_raster_for_display(&request, None).unwrap();
        assert!(!assumed);
        assert_eq!((mip.width(), mip.height()), (2, 1));
        assert_eq!((mip.image_index(), mip.image_count()), (1, 3));
        let rrrah_core::RasterPixels::Rgba32Float(values) = mip.pixels() else {
            panic!()
        };
        assert!((values[0] - (2.0 / 65535.0 / 12.92)).abs() < 1e-9);
        assert_eq!(values[3], 32768.0 / 65535.0);
        let cli = Cli::try_parse_from(["rrrah", "--image-index", "1", "--inspect", "two-pages.dcx"]).unwrap();
        assert_eq!(cli.image_index, 1);
    }

    #[test]
    fn scientific_window_reaches_selected_plane_and_cli_bounds_are_validated() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let window = rrrah_decode::ScalarWindow::new(-32768., 32767.).unwrap();
        for name in ["nrrd-i16-raw-big.nrrd", "mrc-i16-big.mrc", "fits-i16.fits"] {
            let mut request = DecodeRequest::new(root.join(name));
            request.image_index = 1;
            assert!(load_raster_for_display(&request, None).is_err());
            let (raster, assumed) = load_raster_for_display(&request, Some(window)).unwrap();
            assert!(!assumed);
            assert_eq!((raster.image_index(), raster.image_count()), (1, 2));
            assert_eq!(raster.color_space(), &rrrah_core::RasterColorSpace::LinearSrgb);
            let expected = rrrah_decode::decode_raster(&request).unwrap();
            let (rrrah_core::RasterPixels::Rgba32Float(raw), rrrah_core::RasterPixels::Rgba32Float(display)) =
                (expected.pixels(), raster.pixels())
            else {
                panic!()
            };
            for (raw, display) in raw.chunks_exact(4).zip(display.chunks_exact(4)) {
                let gray = ((raw[0] + 32768.) / 65535.).clamp(0., 1.);
                assert_eq!(display, &[gray, gray, gray, 1.]);
            }
        }
        let cli = Cli::try_parse_from([
            "rrrah",
            "--window",
            "-32768",
            "32767",
            "--image-index",
            "1",
            "volume.mrc",
        ])
        .unwrap();
        assert_eq!(cli.scalar_window().unwrap(), Some(window));
        for bounds in [["1", "1"], ["2", "1"], ["NaN", "2"], ["0", "inf"]] {
            let cli = Cli::try_parse_from(["rrrah", "--window", bounds[0], bounds[1], "volume.mrc"]).unwrap();
            assert!(cli.scalar_window().is_err());
        }
        assert!(Cli::try_parse_from(["rrrah", "--window", "1"]).is_err());
    }
    #[test]
    fn keyboard_windows_shift_center_and_resize_without_invalid_ranges() {
        let window = rrrah_decode::ScalarWindow::new(-10., 10.).unwrap();
        let shifted = adjusted_scalar_window(window, 0.1, 1.).unwrap();
        assert_eq!((shifted.minimum(), shifted.maximum()), (-8., 12.));
        let wider = adjusted_scalar_window(window, 0., 1.25).unwrap();
        assert_eq!((wider.minimum(), wider.maximum()), (-12.5, 12.5));
        assert_eq!(adjusted_scalar_window(wider, 0., 0.8), Some(window));
        assert!(adjusted_scalar_window(window, 0., 0.).is_none());
        assert!(adjusted_scalar_window(window, f64::INFINITY, 1.).is_none());
        assert!(adjusted_scalar_window(window, 0., f64::MAX).is_none());
    }

    #[test]
    fn equivalent_foreground_requests_join_pending_and_active_generation() {
        let root = std::env::temp_dir().join(format!(
            "rrrah-flight-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("source.png");
        std::fs::write(&path, b"source-v1").unwrap();
        let (tx, worker_rx) = bounded(1);
        let mut loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: true,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: Arc::new(DecodeGate::new()),
            telemetry: Arc::new(CacheTelemetry::new(true, 1024)),
            development: None,
        };
        let first = loader.submit(path.clone()).unwrap();
        assert!(
            loader.flight.lock().unwrap().as_ref().unwrap().0.source.is_none(),
            "a fresh selection leaves file fingerprinting to the worker"
        );
        assert_eq!(loader.submit(path.clone()).unwrap(), first);
        assert!(
            loader.flight.lock().unwrap().as_ref().unwrap().0.source.is_none(),
            "a pending duplicate must not read the source on its caller"
        );
        loader.flight.lock().unwrap().as_mut().unwrap().0.source = Some(gallery::SourceStamp::read(&path)); // Simulate the worker starting.
        let active = worker_rx.try_recv().unwrap();
        let token = GenerationToken::new(Arc::clone(&loader.generation), first);
        let gate_generation = loader.decode_gate.speculative_generation();
        let gate_before = gate_generation.load(Ordering::Acquire);
        let neighbours = vec![root.join("previous.png"), root.join("next.png")];
        assert_eq!(
            loader
                .submit_request_with_prefetch(path.clone(), 0, None, true, Some(neighbours.clone()))
                .unwrap(),
            first
        );
        assert_eq!(*active.prefetch_paths.lock().unwrap(), Some(neighbours));
        assert_eq!(
            loader
                .submit_request_with_prefetch(path.clone(), 0, None, true, Some(Vec::new()))
                .unwrap(),
            first
        );
        assert_eq!(*active.prefetch_paths.lock().unwrap(), Some(Vec::new()));
        assert!(!token.is_cancelled());
        assert!(worker_rx.try_recv().is_err());
        let deadline = Instant::now() + Duration::from_secs(5);
        while loader.has_pending_duplicate() {
            assert!(
                loader.poll_duplicate().is_none(),
                "unchanged source must not restart decode"
            );
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(gate_generation.load(Ordering::Acquire), gate_before);
        thread::scope(|scope| {
            let left = scope.spawn(|| loader.submit(path.clone()).unwrap());
            let right = scope.spawn(|| loader.submit(path.clone()).unwrap());
            assert_eq!(left.join().unwrap(), first);
            assert_eq!(right.join().unwrap(), first);
        });
        assert!(!token.is_cancelled());
        assert!(worker_rx.try_recv().is_err());

        // Completing an older job cannot clear a newer job's identity.
        let selected = loader.submit_image(path.clone(), 1).unwrap();
        assert_ne!(selected, first);
        assert!(token.is_cancelled());
        finish_foreground_flight(&loader.flight, first);
        assert_eq!(loader.submit_image(path.clone(), 1).unwrap(), selected);
        let window = rrrah_decode::ScalarWindow::new(0., 1.).unwrap();
        let scalar = loader
            .submit_image_with_window(path.clone(), 1, Some(window))
            .unwrap();
        assert_ne!(scalar, selected);
        loader.development = Some(rrrah_core::develop::DevelopOptions::default());
        let developed = loader
            .submit_image_with_window(path.clone(), 1, Some(window))
            .unwrap();
        assert_ne!(developed, scalar);
        loader.development.as_mut().unwrap().recover_highlights = false;
        let recipe = loader
            .submit_image_with_window(path.clone(), 1, Some(window))
            .unwrap();
        assert_ne!(recipe, developed);
        std::fs::write(&path, b"source-v2-changed").unwrap();
        let joined = loader
            .submit_image_with_window(path.clone(), 1, Some(window))
            .unwrap();
        assert_eq!(joined, recipe);
        let deadline = Instant::now() + Duration::from_secs(5);
        let changed = loop {
            if let Some(result) = loader.poll_duplicate() {
                break result.unwrap();
            }
            assert!(Instant::now() < deadline, "changed source was not reloaded");
            thread::yield_now();
        };
        assert_ne!(changed, recipe);
        let reloaded = worker_rx.try_recv().unwrap();
        assert_eq!(reloaded.generation, changed);
        assert_eq!(reloaded.path, path);
        assert_eq!(reloaded.image_index, 1);
        assert_eq!(reloaded.scalar_window, Some(window));
        assert_eq!(reloaded.development, loader.development);
        drop(reloaded);
        finish_foreground_flight(&loader.flight, changed);
        let retry = loader
            .submit_image_with_window(path.clone(), 1, Some(window))
            .unwrap();
        assert_ne!(retry, changed);
        assert_eq!(
            loader
                .submit_image_with_window(path.clone(), 1, Some(window))
                .unwrap(),
            retry
        );
        std::fs::remove_file(&path).unwrap();
        let missing = loader.submit(path.clone()).unwrap();
        assert_eq!(loader.submit(path).unwrap(), missing);
        // The pending worker has not read this missing source yet; it will
        // publish its failure without requiring another speculative restart.
        drop(active);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changed_source_retry_keeps_explicit_or_disabled_prefetch_plan() {
        for disabled in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("source.png");
            std::fs::write(&path, b"original source").unwrap();
            let plan = if disabled {
                Vec::new()
            } else {
                vec![
                    directory.path().join("previous.png"),
                    directory.path().join("next.png"),
                ]
            };
            let (loader, requests) = loader_with_validator(source_validation::SourceValidator::new());
            let generation = loader
                .submit_request_with_prefetch(path.clone(), 0, None, true, Some(plan.clone()))
                .unwrap();
            let active = requests.try_recv().unwrap();
            loader.flight.lock().unwrap().as_mut().unwrap().0.source =
                Some(gallery::SourceStamp::read(&path));
            std::fs::write(&path, b"changed source with different contents").unwrap();
            // A plain duplicate carries no replacement plan. It must retain
            // the explicit selection when validation restarts the decode.
            assert_eq!(loader.submit(path.clone()).unwrap(), generation);
            let deadline = Instant::now() + Duration::from_secs(5);
            let replacement = loop {
                if let Some(result) = loader.poll_duplicate() {
                    break result.unwrap();
                }
                assert!(Instant::now() < deadline);
                thread::yield_now();
            };
            assert_ne!(replacement, generation);
            let retry = requests.try_recv().unwrap();
            assert_eq!(retry.path, path);
            assert_eq!(*retry.prefetch_paths.lock().unwrap(), Some(plan));
            let active_plan = active.prefetch_paths.lock().unwrap().clone();
            let retry_plan = retry.prefetch_paths.lock().unwrap().clone();
            assert_eq!(active_plan, retry_plan);
        }
    }

    fn loader_with_validator(
        validator: source_validation::SourceValidator,
    ) -> (ForegroundLoader, Receiver<LoadRequest>) {
        let (tx, requests) = bounded(1);
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: true,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: validator,
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: requests.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: Arc::new(DecodeGate::new()),
            telemetry: Arc::new(CacheTelemetry::new(true, 1024)),
            development: None,
        };
        (loader, requests)
    }

    #[test]
    fn animation_prefetch_phase_updates_coalesced_request_without_redecode() {
        let (loader, requests) = loader_with_validator(source_validation::SourceValidator::new());
        let path = PathBuf::from("phase.gif");
        let generation = loader
            .submit_animation_frame(path.clone(), 2, None, true)
            .unwrap();
        let request = requests.try_recv().unwrap();
        assert_eq!(request.raster_prefetch_hint.load(Ordering::Acquire), 2);
        assert_eq!(
            loader
                .submit_animation_frame(path.clone(), 2, None, false)
                .unwrap(),
            generation
        );
        assert_eq!(request.raster_prefetch_hint.load(Ordering::Acquire), 1);
        assert!(requests.try_recv().is_err());
        assert_eq!(
            loader
                .submit_request_with_prefetch(path, 2, None, true, None)
                .unwrap(),
            generation
        );
        assert_eq!(request.raster_prefetch_hint.load(Ordering::Acquire), 0);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn animation_controller_submits_once_and_waits_for_ready_then_presentation() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("animation.gif");
        app.image_index = 0;
        app.image_count = 4;
        let initial = app.foreground_loader.current_generation();
        let elapsed = Instant::now() - Duration::from_secs(1);
        let timing = rrrah_core::RasterAnimationTiming::new(100, 1, 0).unwrap();
        app.ready_generation = Some(initial);
        app.playback.ready(initial, 0, 4, Some(timing));
        app.playback.presented(initial, elapsed);
        app.advance_animation();
        let first = requests.try_recv().unwrap();
        assert_eq!(first.image_index, 1);
        assert_eq!(first.path, app.path);
        assert_eq!(app.pending_image_index, Some((first.generation, 1)));
        assert_eq!(app.pipeline.generation(), first.generation);
        for _ in 0..10 {
            app.advance_animation();
        }
        assert!(requests.try_recv().is_err());
        assert_eq!(app.foreground_loader.current_generation(), first.generation);
        app.ready_generation = Some(first.generation);
        for _ in 0..10 {
            app.advance_animation();
        }
        assert!(requests.try_recv().is_err());
        app.playback.ready(first.generation, 1, 4, Some(timing));
        app.advance_animation();
        assert!(
            requests.try_recv().is_err(),
            "ready without presentation must not advance"
        );
        app.playback.presented(first.generation, elapsed);
        app.advance_animation();
        let second = requests.try_recv().unwrap();
        assert_eq!(second.image_index, 2);
        assert_ne!(second.generation, first.generation);
        assert_eq!(app.pending_image_index, Some((second.generation, 2)));
    }
    #[test]
    fn changed_animation_source_discards_old_repeat_phase_before_retry() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("changed.gif");
        std::fs::write(&path, b"old").unwrap();
        let stamp = gallery::SourceStamp::read(&path);
        let (loader, requests) = loader_with_validator(source_validation::SourceValidator::new());
        let first = loader
            .submit_animation_frame(path.clone(), 1, None, false)
            .unwrap();
        let active = requests.try_recv().unwrap();
        loader.flight.lock().unwrap().as_mut().unwrap().0.source = Some(stamp);
        std::fs::write(&path, b"changed content and size").unwrap();
        assert_eq!(
            loader
                .submit_animation_frame(path.clone(), 1, None, false)
                .unwrap(),
            first
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let replacement = loop {
            if let Some(result) = loader.poll_duplicate() {
                break result.unwrap();
            }
            assert!(Instant::now() < deadline, "source validation did not finish");
            thread::yield_now();
        };
        assert_ne!(replacement, first);
        let retry = requests.try_recv().unwrap();
        assert_eq!(retry.path, path);
        assert_eq!(retry.image_index, 1);
        assert_eq!(retry.generation, replacement);
        assert_eq!(retry.raster_prefetch_hint.load(Ordering::Acquire), 0);
        assert_eq!(active.raster_prefetch_hint.load(Ordering::Acquire), 0);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn animation_controller_final_pass_clears_wrap_hint_and_stops_requests() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("two-passes.gif");
        app.image_count = 3;
        let timing = rrrah_core::RasterAnimationTiming::new(10, 1, 2).unwrap();
        let mut generation = app.foreground_loader.current_generation();
        for step in 0..6 {
            let index = step % 3;
            app.image_index = index;
            app.ready_generation = Some(generation);
            app.pending_image_index = None;
            app.playback.ready(generation, index, 3, Some(timing));
            app.playback
                .presented(generation, Instant::now() - Duration::from_secs(1));
            app.advance_animation();
            if step == 5 {
                assert!(
                    requests.try_recv().is_err(),
                    "finite playback must stop after two passes"
                );
                assert!(app.playback.deadline(generation).is_none());
                for _ in 0..8 {
                    app.advance_animation();
                }
                assert!(requests.try_recv().is_err());
                break;
            }
            let request = requests.try_recv().unwrap();
            assert_eq!(request.image_index, (step + 1) % 3);
            let hint = request.raster_prefetch_hint.load(Ordering::Acquire);
            assert_eq!(hint, if step < 2 { 2 } else { 1 });
            let plan = gallery::container_prefetch_plan(
                3,
                request.image_index,
                Some(index),
                true,
                Some(hint == 2),
                gallery::PrefetchWindow { ahead: 2, behind: 0 },
            );
            assert_eq!(plan.direction, gallery::NavDirection::Forward);
            assert_eq!(plan.cyclic, step < 2);
            if step == 4 {
                assert!(plan.indices.is_empty(), "final frame must not warm a third pass");
            }
            generation = request.generation;
            for _ in 0..8 {
                app.advance_animation();
            }
            assert!(
                requests.try_recv().is_err(),
                "pending frame must not advance twice"
            );
        }
    }

    #[test]
    fn animation_controller_pause_blocks_expired_deadline_until_resume() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("animation.gif");
        app.image_count = 4;
        let generation = app.foreground_loader.current_generation();
        let now = Instant::now();
        let timing = rrrah_core::RasterAnimationTiming::new(100, 1, 0).unwrap();
        app.ready_generation = Some(generation);
        app.playback.ready(generation, 0, 4, Some(timing));
        app.playback.presented(generation, now - Duration::from_secs(1));
        assert_eq!(app.playback.toggle_pause(generation, now), Some(true));
        for _ in 0..10 {
            app.advance_animation();
        }
        assert!(requests.try_recv().is_err());
        assert_eq!(app.foreground_loader.current_generation(), generation);
        app.playback.toggle_pause(generation, Instant::now());
        app.advance_animation();
        assert_eq!(requests.try_recv().unwrap().image_index, 1);
    }
    #[test]
    fn animation_controller_never_replaces_a_new_source_request_with_old_timer() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("old.gif");
        app.image_count = 4;
        let generation = app.foreground_loader.current_generation();
        let timing = rrrah_core::RasterAnimationTiming::new(100, 1, 0).unwrap();
        app.ready_generation = Some(generation);
        app.playback.ready(generation, 0, 4, Some(timing));
        app.playback
            .presented(generation, Instant::now() - Duration::from_secs(1));
        let replacement = app
            .foreground_loader
            .submit_image_with_window(PathBuf::from("replacement.png"), 0, None)
            .unwrap();
        for _ in 0..10 {
            app.advance_animation();
        }
        assert_eq!(app.foreground_loader.current_generation(), replacement);
        let request = requests.try_recv().unwrap();
        assert_eq!(request.path, PathBuf::from("replacement.png"));
        assert_eq!(request.generation, replacement);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn manual_animation_boundary_keeps_active_deadline_and_does_not_submit() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("animation.gif");
        app.image_index = 0;
        app.image_count = 4;
        let generation = app.foreground_loader.current_generation();
        let now = Instant::now();
        let timing = rrrah_core::RasterAnimationTiming::new(100, 1, 3).unwrap();
        app.playback.ready(generation, 0, 4, Some(timing));
        app.playback.presented(generation, now);
        let deadline = app.playback.deadline(generation);
        app.navigate_image(-1);
        assert_eq!(app.playback.deadline(generation), deadline);
        assert_eq!(app.foreground_loader.current_generation(), generation);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn manual_animation_seek_keeps_paused_through_actual_app_submission() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("animation.gif");
        app.image_index = 0;
        app.image_count = 4;
        let generation = app.foreground_loader.current_generation();
        let now = Instant::now();
        let timing = rrrah_core::RasterAnimationTiming::new(100, 1, 3).unwrap();
        app.playback.ready(generation, 0, 4, Some(timing));
        app.playback.presented(generation, now);
        app.playback
            .toggle_pause(generation, now + Duration::from_millis(30));
        app.navigate_image(1);
        let request = requests.try_recv().unwrap();
        assert_eq!(request.image_index, 1);
        assert!(app.playback.is_paused(request.generation));
        assert!(app.playback.deadline(request.generation).is_none());
        app.playback.ready(request.generation, 1, 4, Some(timing));
        app.playback.presented(request.generation, now);
        assert!(app.playback.is_paused(request.generation));
        app.playback.toggle_pause(request.generation, now);
        assert_eq!(
            app.playback.deadline(request.generation),
            Some(now + Duration::from_millis(100))
        );
    }

    pub(crate) fn app_with_drop_inspector(
        inspector: drop_inspection::DropInspector,
    ) -> (App, Receiver<LoadRequest>) {
        app_with_prefetch_windows(
            inspector,
            gallery::PrefetchWindow { behind: 0, ahead: 0 },
            gallery::PrefetchWindow { behind: 0, ahead: 0 },
        )
    }

    fn app_with_prefetch_windows(
        inspector: drop_inspection::DropInspector,
        window: gallery::PrefetchWindow,
        raw_disk_window: gallery::PrefetchWindow,
    ) -> (App, Receiver<LoadRequest>) {
        let (loader, requests) = loader_with_validator(source_validation::SourceValidator::new());
        let gate = loader.decode_gate.clone();
        let telemetry = loader.telemetry.clone();
        let (_, receiver) = unbounded();
        let mut app = App::new(
            PathBuf::new(),
            None,
            true,
            receiver,
            loader,
            gate,
            telemetry,
            window,
            raw_disk_window,
            rrrah_cache::CacheLimits {
                max_bytes: 0,
                max_entries: Some(0),
                ttl: None,
            },
            None,
            gpu_budget::GpuBudgetSet::default(),
            rrrah_gpu::GpuBackend::Auto,
            rrrah_gpu::GpuVendor::Any,
            rrrah_gpu::GpuDemosaicAlgorithm::Bilinear,
            UntaggedColor::Strict.into(),
        );
        app.drop_inspector = inspector;
        (app, requests)
    }

    #[test]
    fn disabled_raw_disk_warmer_preserves_gallery_prefetch_in_both_directions() {
        let (mut app, requests) = app_with_prefetch_windows(
            drop_inspection::DropInspector::new(),
            gallery::PrefetchWindow { behind: 2, ahead: 1 },
            gallery::PrefetchWindow { behind: 0, ahead: 0 },
        );
        let paths: Vec<_> = (0..6)
            .map(|index| PathBuf::from(format!("frame-{index}.png")))
            .collect();
        app.gallery = paths.clone();
        app.gallery_index = Some(2);
        app.path = paths[2].clone();
        for (direction, selected, neighbours) in [(1, 3, [4, 2, 1]), (-1, 2, [1, 3, 4])] {
            app.navigate_gallery(direction);
            let request = requests.try_recv().unwrap();
            assert_eq!(request.path, paths[selected]);
            assert_eq!(
                *request.prefetch_paths.lock().unwrap(),
                Some(neighbours.map(|index| paths[index].clone()).to_vec())
            );
            assert_eq!((app.prefetch_window.behind, app.prefetch_window.ahead), (2, 1));
        }
    }

    #[test]
    fn rapid_page_navigation_accumulates_pending_intent_and_reverses() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("pages.tif");
        app.image_count = 3;
        let mut previous = None;
        for (direction, index) in [(1, 1), (1, 2), (-1, 1), (-1, 0)] {
            app.navigate_image(direction);
            let request = requests.try_recv().unwrap();
            assert_eq!(request.image_index, index);
            assert_eq!(app.image_index, 0, "visible page changes only when accepted");
            assert_eq!(app.image_navigation_index(), index);
            if let Some(token) = previous {
                assert!(GenerationToken::is_cancelled(&token));
            }
            previous = Some(GenerationToken::new(
                app.foreground_loader.generation.clone(),
                request.generation,
            ));
        }
        let generation = app.foreground_loader.current_generation();
        app.navigate_image(-1);
        assert_eq!(app.foreground_loader.current_generation(), generation);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn stale_page_failure_retains_latest_intent_and_current_failure_resets_it() {
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        let (events, receiver) = unbounded();
        app.receiver = receiver;
        app.path = PathBuf::from("pages.tif");
        app.image_count = 3;
        app.navigate_image(1);
        let old = requests.try_recv().unwrap();
        app.navigate_image(1);
        let latest = requests.try_recv().unwrap();
        let raster = rrrah_core::DecodedRaster::new(
            1,
            1,
            rrrah_core::RasterPixels::Rgba32Float(Arc::new(vec![1., 0., 0., 1.]).into()),
            rrrah_core::RasterColorSpace::LinearSrgb,
        )
        .unwrap()
        .with_image_selection(1, 3)
        .unwrap();
        events
            .send(LoadEvent::RasterReady {
                region_store: None,
                generation: old.generation,
                image_index: 1,
                scalar_window: None,
                raster,
                lease: None,
                assumed_srgb: false,
                development: None,
                elapsed: Duration::ZERO,
            })
            .unwrap();
        events
            .send(LoadEvent::Failed {
                generation: old.generation,
                error: "obsolete".into(),
            })
            .unwrap();
        app.drain_load_events();
        assert_eq!(app.image_navigation_index(), 2);
        assert_eq!(app.image_index, 0, "stale raster must not replace visible page");
        events
            .send(LoadEvent::Failed {
                generation: latest.generation,
                error: "current".into(),
            })
            .unwrap();
        app.drain_load_events();
        assert_eq!(app.image_navigation_index(), 0);
        app.navigate_image(1);
        assert_eq!(requests.try_recv().unwrap().image_index, 1);
        app.foreground_loader.cancel_pending();
        assert_eq!(
            app.image_navigation_index(),
            0,
            "cancelled generation cannot steer navigation"
        );
    }

    #[test]
    fn opening_empty_folder_cancels_old_load_and_drains_queued_file() {
        let workspace = tempfile::tempdir().unwrap();
        // Keep sibling-cover discovery inside this test's own directory tree.
        let root = workspace.path().join("empty");
        std::fs::create_dir(&root).unwrap();
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.foreground_loader.submit(root.join("active.png")).unwrap();
        let active = requests.try_recv().unwrap();
        let active_token = GenerationToken::new(app.foreground_loader.generation.clone(), active.generation);
        app.foreground_loader.submit(root.join("queued.png")).unwrap();
        let queued_token = GenerationToken::new(
            app.foreground_loader.generation.clone(),
            app.foreground_loader.current_generation(),
        );
        assert!(!queued_token.is_cancelled());
        app.open_folder(root);
        assert!(active_token.is_cancelled());
        assert!(queued_token.is_cancelled());
        assert!(requests.try_recv().is_err());
        assert!(app.foreground_loader.flight.lock().unwrap().is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.folder_scanner.has_ready() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        app.drain_folder_scan();
        assert!(app.gallery.is_empty());
        assert!(requests.try_recv().is_err());
        drop(active);
    }

    #[test]
    fn opening_empty_folder_never_reloads_previous_animation_from_expired_timer() {
        let workspace = tempfile::tempdir().unwrap();
        // Isolate sibling-cover discovery from unrelated system temporary folders.
        let folder = workspace.path().join("empty");
        std::fs::create_dir(&folder).unwrap();
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("previous.gif");
        app.gallery = vec![app.path.clone()];
        app.gallery_index = Some(0);
        app.image_count = 4;
        let generation = app.foreground_loader.current_generation();
        let timing = rrrah_core::RasterAnimationTiming::new(100, 1, 0).unwrap();
        app.ready_generation = Some(generation);
        app.playback.ready(generation, 0, 4, Some(timing));
        app.playback
            .presented(generation, Instant::now() - Duration::from_secs(1));
        app.open_folder(folder);
        assert_ne!(app.foreground_loader.current_generation(), generation);
        app.advance_animation();
        assert!(requests.try_recv().is_err());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.folder_scanner.has_ready() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        app.drain_folder_scan();
        assert!(app.gallery.is_empty());
        assert_eq!(app.gallery_index, None);
        for _ in 0..10 {
            app.advance_animation();
        }
        assert!(requests.try_recv().is_err());
        assert!(
            app.playback
                .deadline(app.foreground_loader.current_generation())
                .is_none()
        );
        assert_eq!(
            app.path,
            PathBuf::from("previous.gif"),
            "previous visible image may stay while new folder is empty"
        );
    }
    #[test]
    fn passive_empty_sibling_scan_does_not_stop_current_standalone_animation() {
        // Keep sibling-cover discovery inside the fixture.
        let workspace = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir_in(workspace.path()).unwrap();
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("standalone.gif");
        app.image_count = 4;
        let generation = app.foreground_loader.current_generation();
        let timing = rrrah_core::RasterAnimationTiming::new(100, 1, 0).unwrap();
        app.ready_generation = Some(generation);
        app.playback.ready(generation, 0, 4, Some(timing));
        app.playback
            .presented(generation, Instant::now() - Duration::from_secs(1));
        let expected = app.playback.deadline(generation);
        app.request_folder_scan(folder.path().to_owned(), false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.folder_scanner.has_ready() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        app.drain_folder_scan();
        assert!(app.gallery.is_empty());
        assert_eq!(app.playback.deadline(generation), expected);
        app.advance_animation();
        let next = requests.try_recv().unwrap();
        assert_eq!(next.path, PathBuf::from("standalone.gif"));
        assert_eq!(next.image_index, 1);
    }

    #[test]
    fn folder_paths_open_and_prefetch_before_blocked_sibling_covers_finish() {
        let workspace = tempfile::tempdir().unwrap();
        let folder = workspace.path().join("images");
        std::fs::create_dir(&folder).unwrap();
        let paths: Vec<_> = ["a.png", "b.png", "c.png"]
            .into_iter()
            .map(|name| {
                let p = folder.join(name);
                std::fs::write(&p, b"fixture").unwrap();
                p
            })
            .collect();
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let (mut app, requests) = app_with_prefetch_windows(
            drop_inspection::DropInspector::new(),
            gallery::PrefetchWindow { behind: 1, ahead: 2 },
            gallery::PrefetchWindow { behind: 0, ahead: 0 },
        );
        app.folder_scanner = gallery::FolderScanner::with_tile_reader(move |folder, _| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            gallery::sibling_folder_tiles(folder)
        });
        app.open_folder(folder);
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        app.drain_folder_scan();
        let early = requests.try_recv().ok();
        let early_gallery = app.gallery.clone();
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.folder_scanner.has_ready() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        app.drain_folder_scan();
        let late = requests.try_recv().ok();
        let early = early.expect("first image waited for blocked sibling-cover discovery");
        assert_eq!(early.path, paths[0]);
        assert_eq!(early_gallery, paths);
        assert_eq!(*early.prefetch_paths.lock().unwrap(), Some(paths[1..].to_vec()));
        assert!(late.is_none(), "metadata completion reopened the first image");
        assert_eq!(app.gallery_index, Some(0));
        assert!(app.pending_folder_scan.is_none());
    }

    #[test]
    fn late_folder_metadata_preserves_navigation_and_does_not_reopen_first_file() {
        let workspace = tempfile::tempdir().unwrap();
        let folder = workspace.path().join("images");
        std::fs::create_dir(&folder).unwrap();
        let paths: Vec<_> = ["a.png", "b.png", "c.png"]
            .into_iter()
            .map(|name| {
                let p = folder.join(name);
                std::fs::write(&p, b"fixture").unwrap();
                p
            })
            .collect();
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.folder_scanner = gallery::FolderScanner::with_tile_reader(move |folder, _| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            gallery::sibling_folder_tiles(folder)
        });
        app.open_folder(folder);
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        app.drain_folder_scan();
        let first = requests.try_recv().ok();
        app.navigate_gallery(1);
        let second = requests.try_recv().ok();
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.folder_scanner.has_ready() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        app.drain_folder_scan();
        assert_eq!(first.unwrap().path, paths[0]);
        assert_eq!(second.unwrap().path, paths[1]);
        assert_eq!(app.path, paths[1]);
        assert_eq!(app.gallery_index, Some(1));
        assert!(requests.try_recv().is_err());
        assert!(app.pending_folder_metadata.is_none());
        assert!(!app.strip.tiles.is_empty());
    }

    #[test]
    fn empty_folder_paths_clear_old_navigation_before_sibling_metadata_finishes() {
        let workspace = tempfile::tempdir().unwrap();
        let folder = workspace.path().join("empty");
        std::fs::create_dir(&folder).unwrap();
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        app.path = PathBuf::from("previous.png");
        app.gallery = vec![app.path.clone()];
        app.gallery_index = Some(0);
        app.folder_scanner = gallery::FolderScanner::with_tile_reader(move |folder, _| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            gallery::sibling_folder_tiles(folder)
        });
        app.open_folder(folder);
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        app.drain_folder_scan();
        let early_empty = app.gallery.is_empty()
            && app.gallery_index.is_none()
            && app.pending_folder_scan.is_none()
            && app.pending_folder_metadata.is_some();
        app.open_gallery_index(0);
        let reopened = requests.try_recv().ok();
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.folder_scanner.has_ready() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        app.drain_folder_scan();
        assert!(early_empty, "empty paths waited for sibling metadata");
        assert!(reopened.is_none());
        assert!(requests.try_recv().is_err());
        assert!(app.gallery.is_empty());
        assert!(app.pending_folder_metadata.is_none());
    }

    #[test]
    fn empty_folder_scan_clears_previous_navigation_without_reopening_old_files() {
        let workspace = tempfile::tempdir().unwrap();
        // Sibling-cover discovery must stay inside this test's workspace.
        let root = workspace.path().join("empty");
        std::fs::create_dir(&root).unwrap();
        for open_first in [false, true] {
            let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
            let previous = root.join("previous.png");
            app.path = previous.clone();
            app.gallery = vec![previous.clone()];
            app.gallery_index = Some(0);
            app.request_folder_scan(root.clone(), open_first);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !app.folder_scanner.has_ready() {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            app.drain_folder_scan();
            assert!(app.pending_folder_scan.is_none());
            assert!(app.gallery.is_empty());
            assert_eq!(app.gallery_index, None);
            app.open_gallery_index(0);
            assert!(requests.try_recv().is_err());
            assert_eq!(app.path, previous);
        }
    }

    #[test]
    fn rejected_drop_preserves_queued_folder_context_without_opening_it_early() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("collection");
        std::fs::create_dir(&folder).unwrap();
        let image = folder.join("image.png");
        std::fs::write(&image, b"fixture").unwrap();
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let inspector = drop_inspection::DropInspector::with_inspector(move |_| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Err("unsupported drop".into())
        });
        let (mut app, requests) = app_with_drop_inspector(inspector);
        app.request_folder_scan(folder, true);
        let expected_scan = app.pending_folder_scan;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.folder_scanner.has_ready() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        app.open_dropped_path("invalid.zzz".into());
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        app.drain_folder_scan();
        assert_eq!(app.pending_folder_scan, expected_scan);
        assert!(app.folder_scanner.has_ready());
        assert!(requests.try_recv().is_err());
        release.send(()).unwrap();
        while app.pending_drop.is_some() {
            app.drain_dropped_paths();
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(app.status.starts_with("drop rejected:"));
        app.drain_folder_scan();
        assert!(app.pending_folder_scan.is_none());
        assert_eq!(requests.try_recv().unwrap().path, image);
        assert_eq!(app.path, image);
    }

    #[test]
    fn newer_gallery_navigation_cancels_pending_drop() {
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let inspector = drop_inspection::DropInspector::with_inspector(move |_| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(drop_inspection::DropKind::File)
        });
        let (mut app, requests) = app_with_drop_inspector(inspector);
        app.gallery = vec![PathBuf::from("chosen.png")];
        app.open_dropped_path("late.png".into());
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        app.open_gallery_index(0);
        assert!(app.pending_drop.is_none());
        assert_eq!(requests.try_recv().unwrap().path, PathBuf::from("chosen.png"));
        release.send(()).unwrap();
        app.drain_dropped_paths();
        assert_eq!(app.path, PathBuf::from("chosen.png"));
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn cancelled_startup_admission_never_reads_the_source() {
        let generation = Arc::new(AtomicU64::new(2));
        let token = GenerationToken::new(generation, 1);
        assert!(
            admit_foreground_source(Path::new("cancelled.png"), &token, |_| panic!(
                "cancelled source must not be inspected"
            ))
            .is_none()
        );
    }

    #[test]
    fn blocked_startup_admission_does_not_block_navigation_or_publish_obsolete_error() {
        let (loader, requests) = loader_with_validator(source_validation::SourceValidator::new());
        loader.submit_initial("blocked.png".into()).unwrap();
        let active = requests.try_recv().unwrap();
        let token = GenerationToken::new(loader.generation.clone(), active.generation);
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let worker = thread::spawn(move || {
            let result = admit_foreground_source(&active.path, &token, |path| {
                started.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
                Err(rrrah_cache::CacheError::NotAFile(path.to_path_buf()))
            });
            drop(active);
            result
        });
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        let latest = loader.submit("latest.png".into()).unwrap();
        release.send(()).unwrap();
        assert!(worker.join().unwrap().is_none());
        assert_eq!(loader.current_generation(), latest);
        let queued = requests.try_recv().unwrap();
        assert_eq!(queued.path, PathBuf::from("latest.png"));
        assert_eq!(queued.generation, latest);
    }

    #[test]
    fn startup_admission_error_reaches_app_and_later_selection_can_load() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.png");
        let valid = directory.path().join("valid.png");
        std::fs::write(&valid, b"source bytes").unwrap();
        let (mut app, requests) = app_with_drop_inspector(drop_inspection::DropInspector::new());
        let (send, receive) = unbounded();
        app.receiver = receive;
        app.path = missing.clone();
        app.foreground_loader.submit_initial(missing.clone()).unwrap();
        app.raw_prefetcher.begin_foreground();
        let request = requests.try_recv().unwrap();
        let token = GenerationToken::new(app.foreground_loader.generation.clone(), request.generation);
        let error = admit_foreground_source(&missing, &token, gallery::SourceStamp::try_read)
            .unwrap()
            .unwrap_err();
        send.send(LoadEvent::Failed {
            generation: request.generation,
            error,
        })
        .unwrap();
        drop(request);
        app.drain_load_events();
        assert!(app.status.starts_with("image load failed:"));
        assert!(app.status.contains("missing.png"));
        app.gallery = vec![valid.clone()];
        app.open_gallery_index(0);
        let next = requests.try_recv().unwrap();
        assert_eq!(next.path, valid);
        assert_eq!(next.generation, 1);
        assert!(gallery::SourceStamp::try_read(&next.path).is_ok());
        assert!(app.status.starts_with("decoding image"));
    }

    #[test]
    fn blocked_duplicate_validation_keeps_ui_submissions_and_navigation_responsive() {
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let (finished, complete) = bounded(1);
        let validator = source_validation::SourceValidator::with_reader(move |_| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
            finished.send(()).unwrap();
            gallery::SourceStamp::default()
        });
        let (loader, requests) = loader_with_validator(validator);
        let first = loader.submit("first.png".into()).unwrap();
        let active = requests.try_recv().unwrap();
        loader.flight.lock().unwrap().as_mut().unwrap().0.source = Some(gallery::SourceStamp::default());
        let token = GenerationToken::new(loader.generation.clone(), first);
        let speculative = loader.decode_gate.speculative_generation();
        let before = speculative.load(Ordering::Acquire);
        assert_eq!(loader.submit("first.png".into()).unwrap(), first);
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        for _ in 0..100 {
            assert_eq!(loader.submit("first.png".into()).unwrap(), first);
            assert!(loader.poll_duplicate().is_none());
        }
        assert!(!token.is_cancelled());
        assert_eq!(speculative.load(Ordering::Acquire), before);
        assert!(requests.try_recv().is_err());
        let latest = loader.submit("latest.png".into()).unwrap();
        assert_ne!(latest, first);
        assert!(!loader.has_pending_duplicate());
        release.send(()).unwrap();
        complete.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(loader.poll_duplicate().is_none());
        assert_eq!(loader.current_generation(), latest);
        assert_eq!(requests.try_recv().unwrap().path, PathBuf::from("latest.png"));
        drop(active);
    }

    #[test]
    fn new_duplicate_cannot_reuse_validation_completed_before_source_change() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source.png");
        std::fs::write(&path, b"old").unwrap();
        let stamp = gallery::SourceStamp::read(&path);
        let (loader, requests) = loader_with_validator(source_validation::SourceValidator::new());
        let first = loader.submit(path.clone()).unwrap();
        let active = requests.try_recv().unwrap();
        loader.flight.lock().unwrap().as_mut().unwrap().0.source = Some(stamp);
        assert_eq!(loader.submit(path.clone()).unwrap(), first);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !loader
            .duplicate
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .check
            .has_result()
        {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        // The first successful result has not yet been consumed by the UI.
        std::fs::write(&path, b"new").unwrap();
        assert_eq!(loader.submit(path.clone()).unwrap(), first);
        let replacement = loop {
            if let Some(result) = loader.poll_duplicate() {
                break result.unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "new request reused obsolete validation"
            );
            thread::yield_now();
        };
        assert_ne!(replacement, first);
        assert_eq!(requests.try_recv().unwrap().path, path);
        drop(active);
    }

    #[test]
    fn missing_source_duplicate_reloads_once_even_after_original_decode_finishes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source.png");
        std::fs::write(&path, b"original source").unwrap();
        let stamp = gallery::SourceStamp::read(&path);
        let (loader, requests) = loader_with_validator(source_validation::SourceValidator::new());
        let first = loader.submit(path.clone()).unwrap();
        let active = requests.try_recv().unwrap();
        loader.flight.lock().unwrap().as_mut().unwrap().0.source = Some(stamp);
        let token = GenerationToken::new(loader.generation.clone(), first);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(loader.submit(path.clone()).unwrap(), first);
        finish_foreground_flight(&loader.flight, first);
        let deadline = Instant::now() + Duration::from_secs(5);
        let replacement = loop {
            if let Some(result) = loader.poll_duplicate() {
                break result.unwrap();
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        };
        assert_ne!(replacement, first);
        assert!(token.is_cancelled());
        let request = requests.try_recv().unwrap();
        assert_eq!(request.path, path);
        assert_eq!(request.generation, replacement);
        assert!(loader.poll_duplicate().is_none());
        assert!(requests.try_recv().is_err());
        drop(active);
    }

    #[test]
    fn dropping_foreground_loader_invalidates_an_unsuperseded_active_token() {
        let (tx, worker_rx) = bounded(1);
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: true,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: Arc::new(DecodeGate::new()),
            telemetry: Arc::new(CacheTelemetry::new(true, 1024)),
            development: None,
        };
        loader.submit(PathBuf::from("shutdown-only-active.cr3")).unwrap();
        let active = worker_rx.try_recv().unwrap();
        let token = GenerationToken::new(Arc::clone(&loader.generation), active.generation);
        assert!(!token.is_cancelled());
        drop(loader);
        assert!(token.is_cancelled());
        assert!(matches!(worker_rx.try_recv(), Err(TryRecvError::Disconnected)));
        drop(active);
    }

    #[test]
    fn dropping_foreground_loader_cancels_active_and_drains_pending_work() {
        let (tx, worker_rx) = bounded(1);
        let gate = Arc::new(DecodeGate::new());
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: true,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: Arc::clone(&gate),
            telemetry: Arc::new(CacheTelemetry::new(true, 1024)),
            development: None,
        };
        loader.submit(PathBuf::from("shutdown-active.cr3")).unwrap();
        let active = worker_rx.try_recv().unwrap();
        let active_token = GenerationToken::new(Arc::clone(&loader.generation), active.generation);
        let permit = active
            .foreground
            .acquire_decode(|| active_token.is_cancelled())
            .unwrap();
        assert!(!active_token.is_cancelled());
        loader.submit(PathBuf::from("shutdown-pending.cr3")).unwrap();
        let pending_token = GenerationToken::new(Arc::clone(&loader.generation), loader.current_generation());
        let flight = Arc::clone(&loader.flight);
        assert!(!pending_token.is_cancelled());
        drop(loader);
        assert!(active_token.is_cancelled());
        assert!(pending_token.is_cancelled());
        assert!(flight.lock().unwrap().is_none());
        assert!(matches!(worker_rx.try_recv(), Err(TryRecvError::Disconnected)));
        // The active permit remains independently owned until its decoder exits.
        drop(permit);
        drop(active);
        assert!(gate.acquire_prefetch(|| false).is_some());
    }

    #[test]
    fn known_prefetch_windows_bypass_scanning_and_keep_exact_priority() {
        let selected = Path::new("collection/050000.png");
        let window = gallery::PrefetchWindow { behind: 2, ahead: 5 };
        for known in [
            Vec::new(),
            vec![
                PathBuf::from("collection/050001.png"),
                PathBuf::from("collection/049999.png"),
            ],
        ] {
            let result =
                resolve_foreground_prefetch_paths(Some(known.clone()), selected, None, window, |_| {
                    panic!("known window rescanned directory")
                });
            assert_eq!(result, known);
        }
    }

    #[test]
    fn unknown_prefetch_window_scans_once_and_preserves_backward_order() {
        let scans = std::cell::Cell::new(0);
        let paths: Vec<_> = (0..100_000)
            .map(|index| PathBuf::from(format!("collection/{index:06}.png")))
            .collect();
        let selected = paths[50_000].clone();
        let previous = paths[50_001].clone();
        let expected =
            [49_999, 49_998, 49_997, 49_996, 49_995, 50_001, 50_002].map(|index| paths[index].clone());
        let result = resolve_foreground_prefetch_paths(
            None,
            &selected,
            Some(&previous),
            gallery::PrefetchWindow { behind: 2, ahead: 5 },
            |folder| {
                assert_eq!(folder, Path::new("collection"));
                scans.set(scans.get() + 1);
                Some(paths)
            },
        );
        assert_eq!(scans.get(), 1);
        assert_eq!(result, expected);
        assert!(
            resolve_foreground_prefetch_paths(
                None,
                &selected,
                None,
                gallery::PrefetchWindow::default(),
                |_| None
            )
            .is_empty()
        );
    }

    #[test]
    fn foreground_prefetch_respects_asymmetric_and_disabled_windows() {
        let paths: Vec<_> = (0..8)
            .map(|index| PathBuf::from(format!("collection/{index}.png")))
            .collect();
        for (selected, previous, window, expected) in [
            (
                3,
                2,
                gallery::PrefetchWindow { behind: 1, ahead: 3 },
                vec![4, 5, 6, 2],
            ),
            (6, 5, gallery::PrefetchWindow { behind: 1, ahead: 3 }, vec![7, 5]),
            (1, 2, gallery::PrefetchWindow { behind: 1, ahead: 3 }, vec![0, 2]),
            (3, 2, gallery::PrefetchWindow { behind: 0, ahead: 0 }, vec![]),
        ] {
            let result = resolve_foreground_prefetch_paths(
                None,
                &paths[selected],
                Some(&paths[previous]),
                window,
                |_| Some(paths.clone()),
            );
            assert_eq!(
                result,
                expected
                    .into_iter()
                    .map(|index| paths[index].clone())
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn rapid_submissions_keep_only_the_latest_pending_request() {
        let (tx, worker_rx) = bounded(1);
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: true,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: Arc::new(DecodeGate::new()),
            telemetry: Arc::new(CacheTelemetry::new(true, 1024)),
            development: None,
        };

        loader.submit_initial(PathBuf::from("0.cr3")).unwrap();
        let active = worker_rx.try_recv().unwrap();
        assert!(active.decode_first);
        let active_token = GenerationToken::new(Arc::clone(&loader.generation), active.generation);

        loader.submit(PathBuf::from("1.cr3")).unwrap();
        loader.submit(PathBuf::from("2.cr3")).unwrap();

        assert!(active_token.is_cancelled());
        let pending = worker_rx.try_recv().unwrap();
        assert!(pending.decode_first);
        assert_eq!(pending.path, PathBuf::from("2.cr3"));
        assert_eq!(pending.generation, loader.current_generation());
        assert!(worker_rx.try_recv().is_err());
        loader.submit_image(PathBuf::from("pages.wad"), 1).unwrap();
        loader.submit_image(PathBuf::from("pages.wad"), 2).unwrap();
        let selected = worker_rx.try_recv().unwrap();
        assert_eq!(selected.image_index, 2);
        let window = rrrah_decode::ScalarWindow::new(-10., 100.).unwrap();
        loader
            .submit_image_with_window(PathBuf::from("volume.mrc"), 1, Some(window))
            .unwrap();
        let scalar = worker_rx.try_recv().unwrap();
        assert_eq!(scalar.image_index, 1);
        assert_eq!(scalar.scalar_window, Some(window));
        loader.submit(PathBuf::from("still.png")).unwrap();
        let ordinary = worker_rx.try_recv().unwrap();
        assert_eq!(ordinary.image_index, 0);
        assert_eq!(ordinary.scalar_window, None);
        assert!(ordinary.prefetch_paths.lock().unwrap().is_none());
        let planned = vec![PathBuf::from("next.png"), PathBuf::from("previous.png")];
        loader
            .submit_request_with_prefetch(
                PathBuf::from("selected.png"),
                0,
                None,
                true,
                Some(planned.clone()),
            )
            .unwrap();
        let original_generation = loader.current_generation();
        let reversed = vec![PathBuf::from("previous.png"), PathBuf::from("next.png")];
        assert_eq!(
            loader
                .submit_request_with_prefetch(
                    PathBuf::from("selected.png"),
                    0,
                    None,
                    true,
                    Some(reversed.clone())
                )
                .unwrap(),
            original_generation
        );
        assert_eq!(loader.current_generation(), original_generation);
        let selected = worker_rx.try_recv().unwrap();
        assert_eq!(*selected.prefetch_paths.lock().unwrap(), Some(reversed));
        assert_eq!(selected.generation, original_generation);
        assert!(worker_rx.try_recv().is_err());
        loader
            .submit_request_with_prefetch(PathBuf::from("last.png"), 0, None, true, Some(Vec::new()))
            .unwrap();
        let original_generation = loader.current_generation();
        loader
            .submit_request_with_prefetch(PathBuf::from("last.png"), 0, None, true, Some(planned))
            .unwrap();
        loader
            .submit_request_with_prefetch(PathBuf::from("last.png"), 0, None, true, Some(Vec::new()))
            .unwrap();
        let disabled = worker_rx.try_recv().unwrap();
        assert_eq!(*disabled.prefetch_paths.lock().unwrap(), Some(Vec::new()));
        // The worker may already own the request while the UI revises its plan.
        let new_plan = vec![PathBuf::from("closer.png")];
        assert_eq!(
            loader
                .submit_request_with_prefetch(
                    PathBuf::from("last.png"),
                    0,
                    None,
                    true,
                    Some(new_plan.clone())
                )
                .unwrap(),
            original_generation
        );
        assert_eq!(*disabled.prefetch_paths.lock().unwrap(), Some(new_plan));
        loader
            .submit_request_with_prefetch(PathBuf::from("last.png"), 0, None, true, Some(Vec::new()))
            .unwrap();
        assert_eq!(*disabled.prefetch_paths.lock().unwrap(), Some(Vec::new()));
        assert_eq!(disabled.generation, original_generation);
        assert!(worker_rx.try_recv().is_err());
    }
    #[test]
    fn swap_restore_budget_is_independent_and_accepts_zero() {
        let defaults = Cli::try_parse_from(["rrrah"]).unwrap();
        assert_eq!(defaults.swap_restore_mb, 512);
        assert_eq!(defaults.managed_memory_mb, None);
        let zero = Cli::try_parse_from(["rrrah", "--managed-memory-mb", "0"]).unwrap();
        assert_eq!(zero.managed_memory_mb, Some(0));
        let cli = Cli::try_parse_from([
            "rrrah",
            "--ram-cache-mb",
            "1024",
            "--swap-mb",
            "4096",
            "--swap-queue-mb",
            "64",
            "--swap-restore-mb",
            "0",
        ])
        .unwrap();
        assert_eq!(cli.ram_cache_mb, Some(1024));
        assert_eq!(cli.swap_mb, 4096);
        assert_eq!(cli.swap_queue_mb, 64);
        assert_eq!(cli.swap_restore_mb, 0);
        assert!(Cli::try_parse_from(["rrrah", "--swap-restore-mb", "-1"]).is_err());
    }
    #[test]
    fn disk_cli_limits_are_independent_and_configure_real_cache() {
        let cli = Cli::try_parse_from([
            "rrrah",
            "--disk-cache-mb",
            "16",
            "--disk-cache-count",
            "0",
            "--disk-cache-ttl-secs",
            "30",
        ])
        .unwrap();
        let limits = cli.disk_limits();
        assert_eq!(limits.max_bytes, 16 * 1024 * 1024);
        assert_eq!(limits.max_entries, Some(0));
        assert_eq!(limits.ttl, Some(Duration::from_secs(30)));
        let parent = tempfile::tempdir().unwrap();
        let cache = disk_cache_with_limits(parent.path().to_path_buf(), limits);
        assert_eq!(cache.max_bytes(), limits.max_bytes);
        let defaults = Cli::try_parse_from(["rrrah"]).unwrap().disk_limits();
        assert_eq!(defaults.max_bytes, DEFAULT_MAX_DISK_CACHE_BYTES);
        assert!(defaults.max_entries.is_none());
        assert!(defaults.ttl.is_none());
        assert!(Cli::try_parse_from(["rrrah", "--disk-cache-count", "-1"]).is_err());
    }
    #[test]
    fn raster_cache_hits_share_pixels_and_separate_animation_indices() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/gif-animation-disposal-3.gif");
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let mut request = DecodeRequest::new(path);
        let (first, assumed) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let (hit, hit_assumed) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        assert_eq!(assumed, hit_assumed);
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (first.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        request.image_index = 3;
        let (other, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        assert_eq!(other.image_index(), 3);
        assert_eq!(cache.len(), 2);
    }
    #[test]
    fn text_candidates_load_pages_through_the_raster_display_path() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("notes.txt");
        std::fs::write(&path, "line\n".repeat(130)).unwrap();
        let mut request = DecodeRequest::new(&path);
        // A page is about 5 MiB, so the cache must admit more than one of them.
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(64 * 1024 * 1024));
        let (first, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        assert_eq!((first.image_index(), first.image_count()), (0, 3));
        request.image_index = 2;
        let (last, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        assert_eq!((last.image_index(), last.image_count()), (2, 3));
        // The page index is part of the raster cache key, so pages never share
        // one entry and the second decode is a miss.
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn raster_limits_are_independent_of_raw_limits_and_accept_zero() {
        let defaults = Cli::try_parse_from(["rrrah"]).unwrap().ram_cache_limits();
        assert_eq!(defaults.max_bytes, DEFAULT_RAM_CACHE_BYTES);
        assert!(defaults.max_entries.is_none());
        assert!(defaults.ttl.is_none());
        let cli = Cli::try_parse_from([
            "rrrah",
            "--ram-cache-mb",
            "64",
            "--ram-cache-count",
            "3",
            "--ram-cache-ttl-secs",
            "20",
        ])
        .unwrap();
        let limits = cli.ram_cache_limits();
        assert_eq!(limits.max_bytes, 64 * 1024 * 1024);
        assert_eq!(limits.max_entries, Some(3));
        assert_eq!(limits.ttl, Some(Duration::from_secs(20)));
        assert_eq!(
            Cli::try_parse_from(["rrrah", "--ram-cache-mb", "0"])
                .unwrap()
                .ram_cache_limits()
                .max_bytes,
            0
        );
        assert!(Cli::try_parse_from(["rrrah", "--ram-cache-count", "-1"]).is_err());
    }
    #[test]
    fn raster_cache_does_not_hide_replaced_source_or_merge_scalar_windows() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("changing.gif");
        std::fs::copy(fixtures.join("gif-animation-disposal-3.gif"), &path).unwrap();
        let request = DecodeRequest::new(&path);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        assert!(load_cached_raster_for_display(&request, None, &mut cache).is_ok());
        // Binary filler, not valid text: the replaced source must fail to decode.
        std::fs::write(&path, b"\0\0replaced invalid image\0\0").unwrap();
        assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
        let request = DecodeRequest::new(fixtures.join("mrc-i16-big.mrc"));
        let a = rrrah_decode::ScalarWindow::new(-32768., 32767.).unwrap();
        let b = rrrah_decode::ScalarWindow::new(0., 1000.).unwrap();
        let (first, _) = load_cached_raster_for_display(&request, Some(a), &mut cache).unwrap();
        let (second, _) = load_cached_raster_for_display(&request, Some(b), &mut cache).unwrap();
        let (hit, _) = load_cached_raster_for_display(&request, Some(a), &mut cache).unwrap();
        let (
            rrrah_core::RasterPixels::Rgba32Float(first),
            rrrah_core::RasterPixels::Rgba32Float(second),
            rrrah_core::RasterPixels::Rgba32Float(hit),
        ) = (first.pixels(), second.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(!first.ptr_eq(second));
        assert!(first.ptr_eq(hit));
        assert_ne!(first, second);
        assert_eq!(cache.len(), 3);
    }
    #[test]
    fn raster_cache_hit_does_not_call_decode_admission_closure() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/gif-animation-disposal-3.gif");
        let request = DecodeRequest::new(path);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let result = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("RAM hit waited for decoder admission")
        });
        assert!(result.is_ok());
    }
    #[test]
    fn model_cancelled_resident_does_not_transfer_visible_pin() {
        let request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models/triangle.stl"),
        );
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        cache
            .load(&request, false, || {
                rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
            })
            .unwrap();
        assert!(cache.visible.is_none());
        let mut polls = 0;
        assert!(
            cache
                .load_with_cancel(
                    &request,
                    true,
                    || panic!("resident decoded"),
                    || {
                        polls += 1;
                        polls >= 2
                    }
                )
                .is_err()
        );
        assert!(cache.visible.is_none());
        assert_eq!(cache.entries.len(), 1);
    }

    #[test]
    fn model_cancelled_swap_lookup_does_not_fall_through_to_decode() {
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let cli = Cli::try_parse_from(["rrrah", "--swap-mb", "1"]).unwrap();
        let mut cache = model_cache_with_swap(
            Some(parent.path()),
            false,
            rrrah_cache::CacheLimits::bytes(root.limit()),
            cli.swap_config(),
            Some(&root),
        );
        let request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models/triangle.stl"),
        );
        let mut polls = 0;
        assert!(
            cache
                .load_with_cancel(
                    &request,
                    true,
                    || panic!("cancelled swap fell through to decode"),
                    || {
                        polls += 1;
                        polls >= 2
                    }
                )
                .is_err()
        );
        assert_eq!(polls, 3);
        assert!(cache.entries.is_empty());
        assert!(cache.visible.is_none());
        assert_eq!(root.used(), 0);
        drop(cache);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn model_cache_hit_shares_geometry_and_bypasses_decoder() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-attributes-binary.off");
        let request = DecodeRequest::new(path);
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 1024 * 1024,
            max_entries: Some(1),
            ttl: None,
        });
        let first = cache
            .load(&request, true, || {
                rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
            })
            .unwrap();
        let hit = cache
            .load(&request, true, || {
                panic!("model cache hit requested decode admission")
            })
            .unwrap();
        let (rrrah_decode::DecodedModel::Off(a), rrrah_decode::DecodedModel::Off(b)) = (&first, &hit) else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        assert_eq!(cache.entries.resident_weight(), first.capacity_bytes());
    }
    #[test]
    fn model_cache_policy_is_independent_and_expired_hits_decode_again() {
        let cli = Cli::try_parse_from([
            "rrrah",
            "--ram-cache-mb",
            "16",
            "--ram-cache-count",
            "1",
            "--ram-cache-ttl-secs",
            "0",
        ])
        .unwrap();
        let limits = cli.ram_cache_limits();
        assert_eq!(limits.max_bytes, 16 * 1024 * 1024);
        assert_eq!(limits.max_entries, Some(1));
        assert_eq!(limits.ttl, Some(Duration::ZERO));
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-attributes-binary.off");
        let request = DecodeRequest::new(path);
        let decode = || rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode);
        let mut cache = ModelDisplayCache::new(limits);
        cache.load(&request, true, decode).unwrap();
        let mut called = false;
        cache
            .load(&request, true, || {
                called = true;
                decode()
            })
            .unwrap();
        assert!(called);
        let mut disabled = ModelDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: limits.max_bytes,
            max_entries: Some(0),
            ttl: None,
        });
        disabled.load(&request, true, decode).unwrap();
        assert!(disabled.entries.is_empty());
        assert!(Cli::try_parse_from(["rrrah", "--ram-cache-count", "-1"]).is_err());
    }
    #[test]
    fn rejected_model_transition_restores_the_visible_pin() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-attributes-binary.off");
        let request = DecodeRequest::new(path);
        let model = rrrah_decode::decode_model(&request).unwrap();
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: model.capacity_bytes(),
            max_entries: Some(1),
            ttl: None,
        });
        cache.load(&request, true, || Ok(model.clone())).unwrap();
        let previous = cache.visible.clone().unwrap();
        let mut another = request.clone();
        another.image_index = 1;
        let oversized = rrrah_decode::DecodedModel::Stl(
            Arc::new(rrrah_decode::StlMesh {
                facets: Vec::with_capacity(10000),
                bounds: None,
            })
            .into(),
        );
        cache.load(&another, true, || Ok(oversized.clone())).unwrap();
        assert_eq!(cache.visible.as_ref(), Some(&previous));
        let mut speculative = previous.clone();
        speculative.4 = 2;
        assert!(
            !cache
                .entries
                .insert(speculative, model.clone(), model.capacity_bytes())
                .is_ok()
        );
        assert!(cache.entries.get(&previous).is_some());
    }
    #[test]
    fn speculative_model_admission_cannot_replace_visible_count_one() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-attributes-binary.off");
        let request = DecodeRequest::new(path);
        let model = rrrah_decode::decode_model(&request).unwrap();
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: model.capacity_bytes() * 2,
            max_entries: Some(1),
            ttl: None,
        });
        cache.load(&request, true, || Ok(model.clone())).unwrap();
        let visible = cache.visible.clone();
        let mut background = request.clone();
        background.image_index = 1;
        cache.load(&background, false, || Ok(model.clone())).unwrap();
        assert_eq!(cache.visible, visible);
        assert_eq!(cache.entries.len(), 1);
        cache
            .load(&request, false, || panic!("visible model was displaced"))
            .unwrap();
        assert_eq!(cache.visible, visible);
    }
    #[test]
    fn real_model_preload_is_available_without_foreground_decode() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-attributes-binary.off");
        let request = DecodeRequest::new(path);
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let gate = Arc::new(DecodeGate::new());
        let warmed = preload_model(&request, &mut cache, &gate).unwrap();
        assert!(cache.visible.is_none());
        let hit = cache
            .load(&request, true, || panic!("preloaded model decoded again"))
            .unwrap();
        let (rrrah_decode::DecodedModel::Off(a), rrrah_decode::DecodedModel::Off(b)) = (&warmed, &hit) else {
            panic!()
        };
        assert!(a.ptr_eq(b));
    }
    #[test]
    fn model_retained_prefetch_skips_protected_count_slots_and_retries() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            for by_count in [true, false] {
                let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models");
                let weight = rrrah_decode::decode_model(&DecodeRequest::new(fixtures.join(name)))
                    .unwrap()
                    .capacity_bytes();
                let directory = tempfile::tempdir().unwrap();
                let root = rrrah_core::MemoryBudget::new(128 * 1024);
                let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
                    max_bytes: if by_count { root.limit() } else { weight * 2 },
                    max_entries: by_count.then_some(2),
                    ttl: None,
                });
                let mut selected = DecodeRequest::new(fixtures.join(name));
                selected.memory_budget = Some(root.clone());
                drop(
                    cache
                        .load(&selected, true, || {
                            rrrah_decode::decode_model(&selected).map_err(ModelLoadError::Decode)
                        })
                        .unwrap(),
                );
                let mut nearest = selected.clone();
                nearest.path = directory.path().join(format!("nearest-{name}"));
                std::fs::copy(&selected.path, &nearest.path).unwrap();
                let gate = Arc::new(DecodeGate::new());
                let (model, lease) = preload_model_with_lease(&nearest, &mut cache, &gate).unwrap();
                let lease = lease.unwrap();
                drop(model);
                let visible = cache.visible.clone();
                let mut far = selected.clone();
                far.path = directory.path().join(format!("far-{name}"));
                std::fs::copy(&selected.path, &far.path).unwrap();
                let peak = root.peak();
                assert_eq!(
                    preload_model_with_lease(&far, &mut cache, &gate).unwrap_err(),
                    if by_count {
                        "model prefetch skipped: all count slots are protected"
                    } else {
                        "model prefetch skipped: protected byte budget exhausted"
                    }
                );
                assert_eq!(root.peak(), peak, "refused prefetch allocated geometry: {name}");
                let key = model_display_key(&far);
                assert!(
                    cache
                        .load_with_cancel_resolving_key_mode(
                            || key,
                            false,
                            true,
                            || panic!("protected slots must skip the decoder"),
                            || false
                        )
                        .is_err()
                );
                let (hit, hit_lease) = preload_model_with_lease(&nearest, &mut cache, &gate).unwrap();
                assert!(hit_lease.is_some(), "ready hit must bypass count refusal");
                assert_eq!(cache.visible, visible);
                drop((hit, hit_lease, lease));
                let (retry, retry_lease) = preload_model_with_lease(&far, &mut cache, &gate).unwrap();
                assert!(retry_lease.is_some());
                assert_eq!(cache.visible, visible);
                assert_eq!(cache.entries.len(), 2);
                drop((retry, retry_lease, cache));
                assert_eq!(root.used(), 0);
            }
        }
    }

    #[test]
    fn retained_model_prefetch_cold_decode_reclaims_stale_geometry() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/models")
                .join(name);
            let probe = rrrah_core::MemoryBudget::new(1024 * 1024);
            let mut request = DecodeRequest::new(path.clone());
            request.memory_budget = Some(probe.clone());
            let sample = rrrah_decode::decode_model(&request).unwrap();
            let weight = sample.capacity_bytes();
            let retained = probe.used();
            let working = probe.peak();
            drop(sample);
            assert_eq!(probe.used(), 0);
            let root = rrrah_core::MemoryBudget::new(working + retained);
            request.memory_budget = Some(root.clone());
            let selected_key = model_display_key(&request).unwrap();
            let mut old_key = selected_key.clone();
            old_key.4 = 1;
            let mut candidate_key = selected_key.clone();
            candidate_key.4 = 2;
            let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
                max_bytes: weight * 2,
                max_entries: Some(2),
                ttl: None,
            });
            let selected = rrrah_decode::decode_model(&request).unwrap();
            assert!(cache.insert(selected_key.clone(), selected));
            cache.entries.pin(&selected_key);
            cache.visible = Some(selected_key.clone());
            assert!(cache.insert(old_key.clone(), rrrah_decode::decode_model(&request).unwrap()));
            assert_eq!(root.used(), retained * 2);
            let mut calls = 0;
            let (model, lease) = cache
                .load_with_cancel_resolving_key_mode_with_lease(
                    || Some(candidate_key),
                    false,
                    true,
                    true,
                    || {
                        calls += 1;
                        rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
                    },
                    || false,
                )
                .unwrap();
            assert!(lease.is_some());
            assert_eq!(calls, 2, "{name}: exactly one stale victim must be reclaimed");
            assert!(cache.entries.get(&old_key).is_none());
            let selected = cache
                .load(&request, true, || panic!("selected geometry cannot be displaced"))
                .unwrap();
            assert_eq!(root.used(), retained * 2);
            drop((selected, model, lease, cache));
            assert_eq!(root.used(), 0);
            eprintln!(
                "model cold {name}: measured working={working} retained={retained}; root_limit={}; attempts=2; selected resident; final=0",
                root.limit()
            );
        }
    }

    #[test]
    fn retained_model_prefetch_hands_first_lease_across_ttl() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            let root = rrrah_core::MemoryBudget::new(1024 * 1024);
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/models")
                    .join(name),
            );
            request.memory_budget = Some(root.clone());
            let baseline = rrrah_decode::decode_model(&request).unwrap();
            let key = model_display_key(&request).unwrap();
            let used = root.used();
            for handoff in [false, true] {
                let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
                    max_bytes: baseline.capacity_bytes(),
                    max_entries: Some(1),
                    ttl: Some(Duration::from_millis(100)),
                });
                assert!(cache.insert(key.clone(), baseline.clone()));
                let (model, lease) = cache
                    .load_with_cancel_resolving_key_mode_with_lease(
                        || Some(key.clone()),
                        false,
                        true,
                        handoff,
                        || panic!("warm model must not decode"),
                        || false,
                    )
                    .unwrap();
                assert_eq!(lease.is_some(), handoff);
                std::thread::sleep(Duration::from_millis(150));
                assert!(cache.entries.get(&key).is_none());
                let mut other = key.clone();
                other.4 += 1;
                assert_eq!(cache.entries.can_admit_key_by_count(&other), !handoff);
                if let Some(lease) = &lease {
                    let mut expected = Vec::new();
                    let mut actual = Vec::new();
                    rrrah_cache::SwapPayload::write_payload(
                        &model_swap::ModelPayload(model.clone()),
                        &mut expected,
                    )
                    .unwrap();
                    rrrah_cache::SwapPayload::write_payload(
                        &model_swap::ModelPayload((**lease).clone()),
                        &mut actual,
                    )
                    .unwrap();
                    assert_eq!(actual, expected);
                    assert!(!cache.release_lru_unpinned());
                }
                assert_eq!(root.used(), used);
                drop((lease, model));
                assert!(cache.entries.can_admit_key_by_count(&other));
                drop(cache);
            }
            drop(baseline);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn retained_model_prefetch_reclaims_old_restore_pool_slot() {
        qualify_model_prefetch_reclaims_old_restore_pool_slot(None);
    }
    #[test]
    #[ignore = "actual Metal retained model restore-pool replacement"]
    fn retained_model_prefetch_reclaims_old_restore_pool_slot_metal() {
        let gpu = navigation_metal_readback::qualification_gpu().expect("required actual Metal");
        eprintln!("model retained-slot adapter: {}", gpu.adapter_name());
        qualify_model_prefetch_reclaims_old_restore_pool_slot(Some(&gpu));
    }
    fn qualify_model_prefetch_reclaims_old_restore_pool_slot(
        gpu: Option<&navigation_metal_readback::GpuReadback>,
    ) {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models");
            let directory = tempfile::tempdir().unwrap();
            let root = rrrah_core::MemoryBudget::new(1024 * 1024);
            let requests: Vec<_> = (0..3)
                .map(|index| {
                    let path = directory.path().join(format!("{index}-{name}"));
                    std::fs::copy(fixtures.join(name), &path).unwrap();
                    let mut request = DecodeRequest::new(path);
                    request.memory_budget = Some(root.clone());
                    request
                })
                .collect();
            let sample = rrrah_decode::decode_model(&requests[2]).unwrap();
            let reference = gpu.map(|g| {
                let triangles = sample.triangles().collect::<Vec<_>>();
                (
                    g.render_model(&triangles, [64, 64], 0.4, -0.2).pixels,
                    g.render_model_half(&triangles, [63, 65], 0.4, -0.2),
                )
            });
            let weight = sample.capacity_bytes();
            let mut expected = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&model_swap::ModelPayload(sample), &mut expected)
                .unwrap();
            assert_eq!(root.used(), 0);
            let mut cache = model_cache_with_swap(
                Some(directory.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: weight * 2,
                    max_entries: Some(2),
                    ttl: None,
                },
                Some(rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(65536),
                    queue_bytes: weight,
                    queue_count: 1,
                    restore_bytes: weight * 2,
                }),
                Some(&root),
            );
            for request in &requests {
                let model = rrrah_decode::decode_model(request).unwrap();
                assert_eq!(model.capacity_bytes(), weight);
                cache.swap.as_ref().unwrap().enqueue(
                    model_display_key(request).unwrap(),
                    model_swap::ModelPayload(model),
                );
                cache.swap.as_ref().unwrap().wait_idle().unwrap();
            }
            let selected = cache
                .load(&requests[0], true, || panic!("selected must restore"))
                .unwrap();
            let gate = Arc::new(DecodeGate::new());
            let (old, old_lease) = preload_model_with_lease(&requests[1], &mut cache, &gate).unwrap();
            assert!(old_lease.is_some());
            drop(old);
            assert!(preload_model_with_lease(&requests[2], &mut cache, &gate).is_err());
            assert_eq!(cache.swap.as_ref().unwrap().stats().reads, 2);
            drop(old_lease);
            let (model, lease) = preload_model_with_lease(&requests[2], &mut cache, &gate).unwrap();
            assert!(lease.is_some());
            assert_eq!(cache.swap.as_ref().unwrap().stats().reads, 3);
            let mut actual = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&model_swap::ModelPayload(model.clone()), &mut actual)
                .unwrap();
            assert_eq!(actual, expected);
            if let (Some(g), Some((sdr, hdr))) = (gpu, &reference) {
                let triangles = model.triangles().collect::<Vec<_>>();
                assert_eq!(g.render_model(&triangles, [64, 64], 0.4, -0.2).pixels, *sdr);
                assert_eq!(g.render_model_half(&triangles, [63, 65], 0.4, -0.2), *hdr);
            }
            let visible = cache
                .load(&requests[0], true, || {
                    panic!("visible geometry must remain resident")
                })
                .unwrap();
            cache.swap.as_ref().unwrap().shutdown();
            drop((selected, visible, model, lease, cache));
            assert_eq!(root.used(), 0);
            eprintln!(
                "model retained-slot {name}: protected refusal reads=2; old lease released; replacement reads=3; exact payload{}; selected resident; final=0",
                if gpu.is_some() { " and SDR/HDR" } else { "" }
            );
        }
    }

    #[test]
    fn retained_model_prefetch_avoids_unretainable_swap_reads() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            for policy in 0..3 {
                let by_count = policy == 0;
                let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models");
                let model = rrrah_decode::decode_model(&DecodeRequest::new(fixtures.join(name))).unwrap();
                let weight = model.capacity_bytes();
                let minimum = model.minimum_restore_weight();
                assert!(minimum > 1 && minimum <= weight);
                drop(model);
                let directory = tempfile::tempdir().unwrap();
                let root = rrrah_core::MemoryBudget::new(128 * 1024);
                let cli = Cli::try_parse_from(["rrrah", "--swap-mb", "1"]).unwrap();
                let mut cache = model_cache_with_swap(
                    Some(directory.path()),
                    false,
                    rrrah_cache::CacheLimits {
                        max_bytes: match policy {
                            0 => root.limit(),
                            1 => weight * 2,
                            _ => weight * 2 + minimum / 2,
                        },
                        max_entries: by_count.then_some(2),
                        ttl: None,
                    },
                    cli.swap_config(),
                    Some(&root),
                );
                let mut selected = DecodeRequest::new(fixtures.join(name));
                selected.memory_budget = Some(root.clone());
                drop(
                    cache
                        .load(&selected, true, || {
                            rrrah_decode::decode_model(&selected).map_err(ModelLoadError::Decode)
                        })
                        .unwrap(),
                );
                let mut nearest = selected.clone();
                nearest.path = directory.path().join(format!("nearest-{name}"));
                std::fs::copy(&selected.path, &nearest.path).unwrap();
                let gate = Arc::new(DecodeGate::new());
                let (ready, lease) = preload_model_with_lease(&nearest, &mut cache, &gate).unwrap();
                drop(ready);
                let lease = lease.unwrap();
                let mut far = selected.clone();
                far.path = directory.path().join(format!("far-{name}"));
                std::fs::copy(&selected.path, &far.path).unwrap();
                let far_model = rrrah_decode::decode_model(&far).unwrap();
                let mut expected = Vec::new();
                rrrah_cache::SwapPayload::write_payload(
                    &model_swap::ModelPayload(far_model.clone()),
                    &mut expected,
                )
                .unwrap();
                let far_key = model_display_key(&far).unwrap();
                if policy == 2 {
                    assert!(cache.entries.can_admit_key_by_minimum_weight(&far_key, 1));
                    assert!(!cache.entries.can_admit_key_by_minimum_weight(&far_key, minimum));
                }
                cache
                    .swap
                    .as_ref()
                    .unwrap()
                    .enqueue(far_key.clone(), model_swap::ModelPayload(far_model));
                cache.swap.as_ref().unwrap().wait_idle().unwrap();
                assert_eq!(
                    cache.swap.as_ref().unwrap().minimum_restore_weight(&far_key),
                    Some(minimum)
                );
                let peak = root.peak();
                let used = root.used();
                let visible = cache.visible.clone();
                assert_eq!(
                    preload_model_with_lease(&far, &mut cache, &gate).unwrap_err(),
                    if by_count {
                        "model prefetch skipped: all count slots are protected"
                    } else {
                        "model prefetch skipped: protected byte budget exhausted"
                    }
                );
                assert_eq!(cache.swap.as_ref().unwrap().stats().reads, 0);
                assert_eq!(root.peak(), peak);
                assert_eq!(root.used(), used);
                assert_eq!(cache.visible, visible);
                drop(lease);
                let (retry, lease) = preload_model_with_lease(&far, &mut cache, &gate).unwrap();
                assert!(lease.is_some());
                assert_eq!(cache.swap.as_ref().unwrap().stats().reads, 1);
                let mut actual = Vec::new();
                rrrah_cache::SwapPayload::write_payload(
                    &model_swap::ModelPayload(retry.clone()),
                    &mut actual,
                )
                .unwrap();
                assert_eq!(actual, expected);
                assert_eq!(cache.visible, visible);
                cache.swap.as_ref().unwrap().wait_idle().unwrap();
                cache.swap.as_ref().unwrap().shutdown();
                drop((retry, lease, cache));
                assert_eq!(root.used(), 0);
            }
        }
    }

    #[test]
    fn retained_raster_prefetch_cold_pressure_reclaims_only_unprotected_frames() {
        use rrrah_core::{DecodedRaster, RasterColorSpace, RasterPixels};
        for mode in 0..3 {
            let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/raster/associated-emission-rec709.exr");
            let root = rrrah_core::MemoryBudget::new(32);
            let generation = Arc::new(AtomicU64::new(1));
            let mut request = DecodeRequest::new(source);
            request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
            let mut selected_key = raster_display_key(&request, None).unwrap();
            selected_key.6 = false;
            let mut old_key = selected_key.clone();
            old_key.4 = 1;
            let mut candidate_key = selected_key.clone();
            candidate_key.4 = 2;
            let make = |count| -> Result<(DecodedRaster, bool), RasterLoadError> {
                let pixels = root
                    .try_buffer(count, 0.5f32)
                    .map_err(|error| {
                        RasterLoadError::Decode(rrrah_decode::RasterDecodeError::Source(
                            rrrah_decode::DecodeError::Memory(error),
                        ))
                    })?
                    .freeze();
                Ok((
                    DecodedRaster::new(
                        (count / 4) as u32,
                        1,
                        RasterPixels::Rgba32Float(pixels.into()),
                        RasterColorSpace::LinearSrgb,
                    )
                    .unwrap(),
                    false,
                ))
            };
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
                max_bytes: 32,
                max_entries: Some(2),
                ttl: None,
            });
            assert!(cache.insert_visible(selected_key.clone(), make(4).unwrap().0));
            assert!(cache.insert(old_key.clone(), make(4).unwrap().0));
            assert_eq!(root.used(), 32);
            let mut attempts = 0;
            let result = load_cached_raster_mode_resolving_key_policy_with_lease(
                &request,
                || Some(candidate_key),
                &mut cache,
                false,
                true,
                true,
                true,
                || {
                    attempts += 1;
                    if mode == 1 {
                        generation.store(2, Ordering::Release);
                    }
                    make(if mode == 2 { 12 } else { 4 })
                },
            );
            if mode == 0 {
                let (frame, _, lease) = result.unwrap();
                assert!(lease.is_some());
                assert_eq!(attempts, 2);
                assert!(cache.get_lease(&old_key).is_none());
                drop((frame, lease));
            } else {
                assert!(result.is_err());
                assert_eq!(
                    attempts, 1,
                    "cancelled/individually oversized candidates cannot reclaim"
                );
                assert!(cache.get_lease(&old_key).is_some());
            }
            assert!(
                cache.get_lease(&selected_key).is_some(),
                "selected frame must remain resident"
            );
            assert_eq!(root.used(), 32);
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn retained_raster_prefetch_handoff_keeps_first_lease_across_ttl() {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/associated-emission-rec709.exr");
        let root = rrrah_core::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(source);
        request.memory_budget = Some(root.clone());
        let (warm, assumed) = load_raster_for_display_typed(&request, None).unwrap();
        let mut key = raster_display_key(&request, None).unwrap();
        key.6 = assumed;
        for handoff in [false, true] {
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
                max_bytes: warm.capacity_bytes(),
                max_entries: Some(1),
                ttl: Some(Duration::from_millis(100)),
            });
            assert!(cache.insert(key.clone(), warm.clone()));
            let (frame, actual_assumed, lease) = load_cached_raster_mode_resolving_key_policy_with_lease(
                &request,
                || Some(key.clone()),
                &mut cache,
                false,
                true,
                true,
                handoff,
                || panic!("the warmed frame must be a RAM hit"),
            )
            .unwrap();
            assert_eq!(actual_assumed, assumed);
            assert_eq!(lease.is_some(), handoff);
            std::thread::sleep(Duration::from_millis(150));
            // TTL still forbids new consumers. Only the lease acquired before
            // expiry may protect this frame across its handoff to the worker.
            assert!(cache.get_lease(&key).is_none());
            let mut other = key.clone();
            other.4 += 1;
            assert_eq!(cache.can_admit_key_by_count(&other), !handoff);
            if let Some(lease) = &lease {
                let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                    (frame.pixels(), lease.pixels())
                else {
                    panic!()
                };
                assert!(a.ptr_eq(b));
                assert!(!cache.release_lru_unpinned());
            }
            drop((lease, frame));
            assert!(cache.can_admit_key_by_count(&other));
            drop(cache);
        }
        drop(warm);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn retained_raster_prefetch_reclaims_old_restore_slot_after_window_change() {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/associated-emission-rec709.exr");
        let weight = load_raster_for_display_typed(&DecodeRequest::new(&source), None)
            .unwrap()
            .0
            .capacity_bytes();
        let directory = tempfile::tempdir().unwrap();
        let root = rrrah_core::MemoryBudget::new(1024 * 1024);
        let mut cache = raster_cache_with_swap(
            Some(directory.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: weight * 2,
                max_entries: Some(2),
                ttl: None,
            },
            Some(rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits::bytes(1024 * 1024),
                queue_bytes: weight,
                queue_count: 1,
                restore_bytes: weight * 2,
            }),
            Some(&root),
        );
        let requests: Vec<_> = (0..3)
            .map(|index| {
                let path = directory.path().join(format!("neighbor-{index}.exr"));
                std::fs::copy(&source, &path).unwrap();
                let mut request = DecodeRequest::new(path);
                request.memory_budget = Some(root.clone());
                let (frame, assumed) = load_raster_for_display_typed(&request, None).unwrap();
                let mut key = raster_display_key(&request, None).unwrap();
                key.6 = assumed;
                cache.swap().unwrap().enqueue(key, frame);
                cache.swap().unwrap().wait_idle().unwrap();
                request
            })
            .collect();
        assert_eq!(root.used(), 0);
        let selected = load_cached_raster_for_display(&requests[0], None, &mut cache).unwrap();
        let gate = Arc::new(DecodeGate::new());
        let (old, _, old_lease) = preload_raster_with_lease(&requests[1], None, &mut cache, &gate).unwrap();
        assert!(old_lease.is_some());
        drop(old);
        assert_eq!(root.used(), weight * 2);
        assert!(preload_raster_with_lease(&requests[2], None, &mut cache, &gate).is_err());
        assert_eq!(
            cache.swap().unwrap().stats().reads,
            2,
            "protected slots must not trigger reads"
        );
        drop(old_lease); // New window no longer protects the old neighbor.
        let (new, _, new_lease) = preload_raster_with_lease(&requests[2], None, &mut cache, &gate).unwrap();
        assert!(new_lease.is_some());
        assert_eq!(cache.swap().unwrap().stats().reads, 3);
        assert_eq!(root.used(), weight * 2);
        let hit = load_cached_raster_with(&requests[0], None, &mut cache, || {
            panic!("visible selected frame must remain resident")
        })
        .unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(expected), rrrah_core::RasterPixels::Rgba32Float(actual)) =
            (selected.0.pixels(), new.pixels())
        else {
            panic!()
        };
        assert_eq!(
            bytemuck::cast_slice::<f32, u8>(expected),
            bytemuck::cast_slice::<f32, u8>(actual)
        );
        cache.swap().unwrap().shutdown();
        drop((selected, hit, new, new_lease, cache));
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn retained_raster_prefetch_avoids_unretainable_swap_reads() {
        for policy in 0..3 {
            let by_count = policy == 0;
            let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/raster/associated-emission-rec709.exr");
            let weight = load_raster_for_display_typed(&DecodeRequest::new(&source), None)
                .unwrap()
                .0
                .capacity_bytes();
            let directory = tempfile::tempdir().unwrap();
            let root = rrrah_core::MemoryBudget::new(1024 * 1024);
            let cli = Cli::try_parse_from(["rrrah", "--swap-mb", "1"]).unwrap();
            let mut cache = raster_cache_with_swap(
                Some(directory.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: match policy {
                        0 => root.limit(),
                        1 => weight * 2,
                        _ => weight * 2 + weight / 2,
                    },
                    max_entries: by_count.then_some(2),
                    ttl: None,
                },
                cli.swap_config(),
                Some(&root),
            );
            let mut selected = DecodeRequest::new(&source);
            selected.memory_budget = Some(root.clone());
            drop(load_cached_raster_for_display(&selected, None, &mut cache).unwrap());
            let mut nearest = selected.clone();
            nearest.path = directory.path().join("nearest.exr");
            std::fs::copy(&source, &nearest.path).unwrap();
            let gate = Arc::new(DecodeGate::new());
            let (frame, _, lease) = preload_raster_with_lease(&nearest, None, &mut cache, &gate).unwrap();
            drop(frame);
            let lease = lease.unwrap();
            let mut far = selected.clone();
            far.path = directory.path().join("far.exr");
            std::fs::copy(&source, &far.path).unwrap();
            let (frame, assumed) = load_raster_for_display_typed(&far, None).unwrap();
            let mut expected = Vec::new();
            rrrah_cache::write_raster_payload(&mut expected, &frame).unwrap();
            let mut key = raster_display_key(&far, None).unwrap();
            key.6 = assumed;
            if policy == 2 {
                assert!(cache.can_admit_key_by_minimum_weight(&key, 4));
                assert!(!cache.can_admit_key_by_minimum_weight(&key, weight));
            }
            cache.swap().unwrap().enqueue(key, frame);
            cache.swap().unwrap().wait_idle().unwrap();
            let before = (root.used(), root.peak());
            assert_eq!(
                preload_raster_with_lease(&far, None, &mut cache, &gate).unwrap_err(),
                if by_count {
                    "raster prefetch skipped: all count slots are protected"
                } else {
                    "raster prefetch skipped: protected byte budget exhausted"
                }
            );
            assert_eq!(cache.swap().unwrap().stats().reads, 0);
            assert_eq!((root.used(), root.peak()), before);
            let (hit, _, hit_lease) = preload_raster_with_lease(&nearest, None, &mut cache, &gate).unwrap();
            assert!(hit_lease.is_some());
            drop((hit, hit_lease, lease));
            let (retry, _, lease) = preload_raster_with_lease(&far, None, &mut cache, &gate).unwrap();
            assert!(lease.is_some());
            assert_eq!(cache.swap().unwrap().stats().reads, 1);
            let mut actual = Vec::new();
            rrrah_cache::write_raster_payload(&mut actual, &retry).unwrap();
            assert_eq!(actual, expected);
            let selected = load_cached_raster_with(&selected, None, &mut cache, || {
                panic!("selected raster must remain resident")
            })
            .unwrap();
            cache.swap().unwrap().wait_idle().unwrap();
            cache.swap().unwrap().shutdown();
            drop((selected, retry, lease, cache));
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn empty_stl_remains_admissible_with_its_header_budget() {
        let directory = tempfile::tempdir().unwrap();
        let mut empty = DecodeRequest::new(directory.path().join("empty.stl"));
        std::fs::write(&empty.path, b"solid\nendsolid\n").unwrap();
        let decoded = rrrah_decode::decode_model(&empty).unwrap();
        assert_eq!(decoded.bounds(), None);
        let header = decoded.capacity_bytes();
        assert!(header > 0, "empty geometry still owns a model header");
        drop(decoded);
        let mut selected = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models/triangle.stl"),
        );
        let selected_bytes = rrrah_decode::decode_model(&selected).unwrap().capacity_bytes();
        let root = rrrah_core::MemoryBudget::new(128 * 1024);
        selected.memory_budget = Some(root.clone());
        empty.memory_budget = Some(root.clone());
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(selected_bytes + header));
        drop(
            cache
                .load(&selected, true, || {
                    rrrah_decode::decode_model(&selected).map_err(ModelLoadError::Decode)
                })
                .unwrap(),
        );
        let gate = Arc::new(DecodeGate::new());
        let (model, lease) = preload_model_with_lease(&empty, &mut cache, &gate).unwrap();
        assert_eq!(model.bounds(), None);
        let lease = lease.unwrap();
        drop(model);
        let mut next = empty.clone();
        next.path = directory.path().join("next.stl");
        std::fs::write(&next.path, b"solid\nendsolid\n").unwrap();
        assert_eq!(
            preload_model_with_lease(&next, &mut cache, &gate).unwrap_err(),
            "model prefetch skipped: protected byte budget exhausted"
        );
        drop(lease);
        let (retry, lease) = preload_model_with_lease(&next, &mut cache, &gate).unwrap();
        assert_eq!(retry.bounds(), None);
        assert!(lease.is_some());
        assert_eq!(cache.entries.len(), 2);
        drop((retry, lease, cache));
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn model_prefetch_headroom_skips_cold_load_but_keeps_ready_geometry() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/models/off-attributes-binary.off");
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(root.child(root.limit()));
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(root.limit()));
        let gate = Arc::new(DecodeGate::new());
        let blocker = root.try_reserve(root.limit()).unwrap();
        assert!(
            preload_model(&request, &mut cache, &gate)
                .unwrap_err()
                .contains("source memory headroom")
        );
        assert_eq!(cache.entries.len(), 0);
        drop(blocker);
        let warmed = preload_model(&request, &mut cache, &gate).unwrap();
        let blocker = root.try_reserve(root.available_bytes()).unwrap();
        let hit = preload_model(&request, &mut cache, &gate).unwrap();
        let (rrrah_decode::DecodedModel::Off(a), rrrah_decode::DecodedModel::Off(b)) = (&warmed, &hit) else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        drop(blocker);
        drop(hit);
        drop(warmed);
        drop(cache);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn profiled_jpeg_neighbour_windows_preserve_visible_and_respect_count_size_ttl() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let paths: Vec<_> = (1..=5)
            .map(|i| {
                fixtures.join(format!(
                    "{}-profiled-orientation-{i}.jpg",
                    if i % 2 == 0 { "ycck" } else { "cmyk" }
                ))
            })
            .collect();
        let weight = 17 * 13 * 16;
        for limits in [
            rrrah_cache::CacheLimits::bytes(weight * 2),
            rrrah_cache::CacheLimits {
                max_bytes: weight * 10,
                max_entries: Some(2),
                ttl: None,
            },
        ] {
            let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let request_for = |path| {
                let mut request = DecodeRequest::new(path);
                request.memory_budget = Some(budget.clone());
                request
            };
            let mut cache = RasterDisplayCache::new(limits);
            let gate = Arc::new(DecodeGate::new());
            let visible = request_for(paths[2].clone());
            let (frame, _) = load_cached_raster_for_display(&visible, None, &mut cache).unwrap();
            assert_eq!(frame.capacity_bytes(), weight);
            for direction in [gallery::NavDirection::Forward, gallery::NavDirection::Backward] {
                let planned = gallery::neighbour_prefetch_paths(
                    &paths,
                    2,
                    direction,
                    gallery::PrefetchWindow { behind: 1, ahead: 2 },
                );
                assert_eq!(planned.len(), 3);
                assert_eq!(
                    planned[0],
                    paths[if direction == gallery::NavDirection::Forward {
                        3
                    } else {
                        1
                    }]
                );
                for path in planned {
                    drop(preload_raster(&request_for(path), None, &mut cache, &gate).unwrap());
                    assert_eq!(cache.len(), 2);
                    assert_eq!(cache.resident_bytes(), weight * 2);
                    let (hit, _) = load_cached_raster_with(&visible, None, &mut cache, || {
                        panic!("JPEG prefetch displaced visible image")
                    })
                    .unwrap();
                    let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                        (frame.pixels(), hit.pixels())
                    else {
                        panic!()
                    };
                    assert!(a.ptr_eq(b));
                }
            }
            assert!(cache.set_limits_and_spill(rrrah_cache::CacheLimits {
                max_bytes: weight * 2,
                max_entries: Some(2),
                ttl: Some(Duration::ZERO),
            }));
            drop(preload_raster(&request_for(paths[4].clone()), None, &mut cache, &gate).unwrap());
            cache.spill_expired();
            assert_eq!(cache.len(), 1);
            assert_eq!(cache.resident_bytes(), weight);
            drop(
                load_cached_raster_with(&visible, None, &mut cache, || panic!("TTL expired pinned JPEG"))
                    .unwrap(),
            );
            drop(frame);
            drop(cache);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn raster_prefetch_headroom_preserves_ram_hits_and_recovers_after_pressure() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/gif-animation-disposal-3.gif");
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let decode = root.child(1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(decode);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let gate = Arc::new(DecodeGate::new());
        let blocker = root.try_reserve(root.limit()).unwrap();
        let error = preload_raster(&request, None, &mut cache, &gate).unwrap_err();
        assert!(error.contains("insufficient source memory headroom"));
        assert_eq!(root.used(), root.limit());
        assert_eq!(cache.len(), 0);
        drop(blocker);
        let (warmed, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        let blocker = root.try_reserve(root.available_bytes()).unwrap();
        let (hit, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (warmed.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        drop(blocker);
        drop(hit);
        drop(warmed);
        drop(cache);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn real_raster_preload_preserves_original_pin_and_shares_warmed_storage() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let request = DecodeRequest::new(root.join("gif-animation-disposal-3.gif"));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let gate = Arc::new(DecodeGate::new());
        let (warmed, assumed) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        let (hit, hit_assumed) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("preloaded raster decoded again")
        })
        .unwrap();
        assert_eq!(assumed, hit_assumed);
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (warmed.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        let mut pinned = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 1024 * 1024,
            max_entries: Some(1),
            ttl: None,
        });
        load_cached_raster_for_display(&request, None, &mut pinned).unwrap();
        let mut background = request.clone();
        background.image_index = 1;
        preload_raster(&background, None, &mut pinned, &gate).unwrap();
        load_cached_raster_with(&request, None, &mut pinned, || {
            panic!("background admission displaced visible raster")
        })
        .unwrap();
        assert_eq!(pinned.len(), 1);
    }
    #[test]
    #[ignore = "manual 100000 valid file paths with mixed-format cache navigation"]
    fn hundred_thousand_valid_sources_navigate_with_bounded_prefetch_and_pressure() {
        qualify_hundred_thousand_sources(None);
    }
    #[test]
    #[ignore = "manual100k valid sources with actual Metal SDR/HDR and nearest prefetch protection"]
    fn hundred_thousand_valid_sources_preserve_metal_frames_and_priority() {
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("100k source adapter: {}", gpu.adapter_name());
        qualify_hundred_thousand_sources(Some(&gpu));
        eprintln!(
            "100k source Metal: 512 steps; SDR/HDR exact; nearest protected; full pressure and stale cancellation; final=0"
        );
    }
    fn qualify_hundred_thousand_sources(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let originals: Vec<_> = [
            "pattern.profiled.png",
            "gif-animation-disposal-3.gif",
            "float-none-rec709-declared.exr",
            "rle-hdr-rec709-declared.hdr",
        ]
        .into_iter()
        .map(|name| fixtures.join(name))
        .collect();
        let directory = tempfile::tempdir().unwrap();
        for index in 0..100_000 {
            let original = &originals[index % 4];
            let extension = original.extension().unwrap().to_str().unwrap();
            std::fs::hard_link(original, directory.path().join(format!("{index:06}.{extension}"))).unwrap();
        }
        let start = Instant::now();
        let paths = gallery::scan_folder(directory.path());
        assert_eq!(paths.len(), 100_000);
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut oracle_cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(64 * 1024));
        let mut expected = Vec::new();
        let mut expected_frames = Vec::new();
        let view = rrrah_gpu::ViewParameters {
            viewport: [128., 96.],
            ..Default::default()
        };
        for original in &originals {
            let mut request = DecodeRequest::new(original);
            request.memory_budget = Some(budget.clone());
            let (raster, _) = load_cached_raster_for_display(&request, None, &mut oracle_cache).unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(pixels) = raster.pixels() else {
                panic!()
            };
            expected.push((
                raster.width(),
                raster.height(),
                pixels.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            ));
            expected_frames.push(gpu.map(|gpu| {
                (
                    gpu.render_raster(&raster, view, [128, 96]).pixels,
                    gpu.render_raster_half(&raster, view, [128, 96]),
                )
            }));
        }
        drop(oracle_cache);
        assert_eq!(budget.used(), 0);
        let generation = Arc::new(AtomicU64::new(0));
        let gate = Arc::new(DecodeGate::new());
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 64 * 1024,
            max_entries: Some(2),
            ttl: None,
        });
        let mut protected_count_refusals = 0;
        for step in 0..512usize {
            let selected = match step {
                0 => 0,
                1 => 99_999,
                _ => (step * 7919) % paths.len(),
            };
            let epoch = step as u64 * 2 + 1;
            generation.store(epoch, Ordering::Release);
            let request_for = |path: &Path| {
                let mut request = DecodeRequest::new(path);
                request.memory_budget = Some(budget.clone());
                request.cancellation = Some(GenerationToken::new(generation.clone(), epoch));
                request
            };
            let request = request_for(&paths[selected]);
            let (visible, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(pixels) = visible.pixels() else {
                panic!()
            };
            let reference = &expected[selected % 4];
            assert_eq!((visible.width(), visible.height()), (reference.0, reference.1));
            assert_eq!(
                pixels.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                reference.2
            );
            if let Some(gpu) = gpu {
                let (sdr, hdr) = expected_frames[selected % 4].as_ref().unwrap();
                assert_eq!(gpu.render_raster(&visible, view, [128, 96]).pixels, *sdr);
                assert_eq!(gpu.render_raster_half(&visible, view, [128, 96]), *hdr);
            }
            let direction = if step % 2 == 0 {
                NavDirection::Forward
            } else {
                NavDirection::Backward
            };
            let neighbours = gallery::neighbour_prefetch_paths(
                &paths,
                selected,
                direction,
                gallery::PrefetchWindow { behind: 1, ahead: 2 },
            );
            assert!(neighbours.len() <= 3);
            let nearest = neighbours.first().cloned().unwrap();
            let mut protected = Vec::new();
            for (index, path) in neighbours.into_iter().enumerate() {
                let before = (budget.used(), cache.len(), cache.resident_bytes());
                let lease = match preload_raster_with_lease(&request_for(&path), None, &mut cache, &gate) {
                    Ok((_, _, lease)) => lease,
                    Err(error) => {
                        assert!(index > 0, "nearest neighbour must be retained: {error}");
                        assert_eq!(error, "raster prefetch skipped: all count slots are protected");
                        assert_eq!(cache.len(), 2);
                        assert!(!protected.is_empty());
                        assert_eq!((budget.used(), cache.len(), cache.resident_bytes()), before);
                        protected_count_refusals += 1;
                        None
                    }
                };
                if index == 0 {
                    assert!(lease.is_some());
                }
                if let Some(lease) = lease {
                    protected.push(lease);
                }
                assert!(cache.len() <= 2 && cache.resident_bytes() <= 64 * 1024);
                assert_eq!(
                    pixels.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    reference.2
                );
            }
            let (nearest_hit, _) =
                load_cached_raster_mode(&request_for(&nearest), None, &mut cache, false, || {
                    panic!("100k priority: farther neighbor displaced nearest")
                })
                .unwrap();
            let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                (nearest_hit.pixels(), protected[0].pixels())
            else {
                panic!()
            };
            assert!(a.ptr_eq(b));
            drop(nearest_hit);
            let blocker = budget.try_reserve(budget.available_bytes()).unwrap();
            let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("visible frame decoded under pressure")
            })
            .unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(hit_pixels) = hit.pixels() else {
                panic!()
            };
            assert!(pixels.ptr_eq(hit_pixels));
            drop(hit);
            drop(blocker);
            generation.store(epoch + 1, Ordering::Release);
            let before = (budget.used(), cache.len());
            assert!(preload_raster(&request, None, &mut cache, &gate).is_err());
            assert_eq!((budget.used(), cache.len()), before);
            drop(visible);
            drop(protected);
        }
        assert!(protected_count_refusals > 0);
        drop(cache);
        assert_eq!(budget.used(), 0);
        eprintln!(
            "100k valid-source navigation: seconds={} steps=512 protected_count_refusals={protected_count_refusals} cpu_peak={} final=0",
            start.elapsed().as_secs_f64(),
            budget.peak()
        );
    }

    #[test]
    fn mixed_gallery_reversals_bound_prefetch_and_release_managed_pixels() {
        qualify_mixed_gallery_reversals(None);
    }

    #[test]
    #[ignore = "requires actual GPU for mixed-format prefetch navigation readback"]
    fn mixed_gallery_reversals_preserve_metal_frames_and_prefetch_pressure() {
        let _ = env_logger::Builder::from_env(
            env_logger::Env::default().default_filter_or("wgpu_hal=warn,wgpu_core=warn"),
        )
        .is_test(true)
        .try_init();
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("mixed prefetch navigation adapter: {}", gpu.adapter_name());
        qualify_mixed_gallery_reversals(Some(&gpu));
        eprintln!(
            "mixed prefetch navigation: 120 ping-pong steps; all visible Metal frames exact; stale requests refused; managed root final=0; eight files across seven formats; SDR/HDR exact; linear CLI policy"
        );
    }

    fn qualify_mixed_gallery_reversals(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let paths: Vec<_> = [
            "pattern.profiled.png",
            "gif-animation-disposal-3.gif",
            "float-none-rec709-declared.exr",
            "rle-hdr-rec709-declared.hdr",
            "transport-linear.pfm",
            "hdr-compressed.astc",
            "ravif-8bit-prem.avif",
            "ravif-10bit-prem.avif",
        ]
        .into_iter()
        .map(|name| fixtures.join(name))
        .collect();
        let interpretation = Cli::try_parse_from(["rrrah", "--untagged-color", "linear-srgb"])
            .unwrap()
            .raster_interpretation();
        let params = rrrah_gpu::ViewParameters {
            viewport: [128.0, 96.0],
            ..Default::default()
        };
        let expected_frames = gpu.map(|gpu| {
            paths
                .iter()
                .map(|path| {
                    let mut reference_cache =
                        RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
                    let mut request = DecodeRequest::new(path);
                    interpretation.apply(&mut request);
                    let (reference, _) =
                        load_cached_raster_for_display(&request, None, &mut reference_cache).unwrap();
                    (
                        gpu.render_raster(&reference, params, [128, 96]).pixels,
                        gpu.render_raster_half(&reference, params, [128, 96]),
                    )
                })
                .collect::<Vec<_>>()
        });
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let generation = Arc::new(AtomicU64::new(1));
        let gate = Arc::new(DecodeGate::new());
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 64 * 1024,
            max_entries: Some(2),
            ttl: None,
        });
        let request_for = |index: usize, epoch| {
            let mut request = DecodeRequest::new(paths[index].clone());
            interpretation.apply(&mut request);
            request.memory_budget = Some(budget.clone());
            request.cancellation = Some(GenerationToken::new(generation.clone(), epoch));
            request
        };
        // Repeated ping-pong across formats exercises both ends and reversals.
        for step in 0..120 {
            let period = (paths.len() - 1) * 2;
            let phase = step % period;
            let selected = if phase < paths.len() {
                phase
            } else {
                period - phase
            };
            let epoch = step as u64 + 1;
            generation.store(epoch, Ordering::Release);
            let request = request_for(selected, epoch);
            let (visible, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(pixels) = visible.pixels() else {
                panic!()
            };
            let expected: Vec<_> = pixels.iter().map(|v| v.to_bits()).collect();
            let direction = if phase < paths.len() {
                NavDirection::Forward
            } else {
                NavDirection::Backward
            };
            // Each window spans a full forward/backward period, including both
            // collection boundaries, rather than coupling a policy to one file.
            let window = [
                gallery::PrefetchWindow { behind: 1, ahead: 2 },
                gallery::PrefetchWindow { behind: 0, ahead: 3 },
                gallery::PrefetchWindow { behind: 3, ahead: 0 },
                gallery::PrefetchWindow { behind: 0, ahead: 0 },
            ][(step / period) % 4];
            let neighbours = gallery::neighbour_prefetch_paths(&paths, selected, direction, window);
            assert!(neighbours.len() <= window.behind + window.ahead);
            for path in neighbours {
                let index = paths.iter().position(|p| *p == path).unwrap();
                let neighbour = request_for(index, epoch);
                drop(preload_raster(&neighbour, None, &mut cache, &gate).unwrap());
                assert!(cache.len() <= 2);
                assert!(cache.resident_bytes() <= 64 * 1024);
                assert_eq!(pixels.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), expected);
            }
            // Ready foreground pixels require no allocation under full pressure.
            let blocker = budget.try_reserve(budget.available_bytes()).unwrap();
            let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("visible frame decoded under pressure")
            })
            .unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(hit_pixels) = hit.pixels() else {
                panic!()
            };
            assert!(pixels.ptr_eq(hit_pixels));
            drop(hit);
            drop(blocker);
            generation.store(epoch + 1, Ordering::Release);
            let used = budget.used();
            let count = cache.len();
            assert!(preload_raster(&request, None, &mut cache, &gate).is_err());
            assert_eq!(budget.used(), used);
            assert_eq!(cache.len(), count);
            if let Some(gpu) = gpu {
                let actual = gpu.render_raster(&visible, params, [128, 96]).pixels;
                let reference = &expected_frames.as_ref().unwrap()[selected].0;
                assert!(
                    actual == *reference,
                    "SDR step={step} selected={selected} fixture={} first_diff={:?} actual_prefix={:?} expected_prefix={:?} zero_bytes={} managed_bytes={} cache_entries={}",
                    paths[selected].display(),
                    actual.iter().zip(reference).position(|(a, b)| a != b),
                    &actual[..actual.len().min(16)],
                    &reference[..reference.len().min(16)],
                    actual.iter().filter(|&&v| v == 0).count(),
                    budget.used(),
                    cache.len(),
                );
                assert_eq!(
                    gpu.render_raster_half(&visible, params, [128, 96]),
                    expected_frames.as_ref().unwrap()[selected].1,
                    "HDR step={step} selected={selected}"
                );
            }
            drop(visible);
        }
        drop(cache);
        assert_eq!(budget.used(), 0);
        assert!(budget.peak() <= budget.limit());
    }
    #[test]
    fn rpf_cli_preload_and_cache_keys_keep_explicit_interpretations_separate() {
        let cli = Cli::try_parse_from([
            "rrrah",
            "--rpf-rgb",
            "0",
            "1",
            "2",
            "--rpf-matte",
            "0",
            "--rpf-alpha",
            "straight",
            "--rpf-color",
            "linear-srgb",
        ])
        .unwrap();
        assert!(Cli::try_parse_from(["rrrah", "--rpf-rgb", "0", "1", "2"]).is_err());
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("synthetic.rpf");
        let mut bytes = vec![0u8; 744];
        for (at, value) in [
            (2, 1u16),
            (10, 1),
            (20, 3),
            (22, 1),
            (26, 0xfffd),
            (658, 32),
            (662, 32),
        ] {
            bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
        }
        bytes[400..413].copy_from_slice(b"3ds max : ( )");
        bytes[572..580].copy_from_slice(b"3.00000\0");
        bytes[740..744].copy_from_slice(&744u32.to_be_bytes());
        for channel in [[0.125f32, 1.0], [0.25, 2.0], [0.5, 4.0], [0.25, 0.5]] {
            bytes.extend(8u16.to_be_bytes());
            for value in channel {
                bytes.extend(value.to_bits().to_be_bytes());
            }
        }
        std::fs::write(&path, bytes).unwrap();
        let renamed = parent.path().join("synthetic.CR3");
        std::fs::copy(&path, &renamed).unwrap();
        assert!(foreground_neighbour_supported(&renamed));
        let budget = rrrah_core::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(budget.clone());
        cli.raster_interpretation().apply(&mut request);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let gate = Arc::new(DecodeGate::new());
        let (warmed, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        let mut renamed_request = request.clone();
        renamed_request.path = renamed;
        let (renamed_frame, _) = preload_raster(&renamed_request, None, &mut cache, &gate).unwrap();
        assert_eq!(renamed_frame.pixel_aspect(), Some(1.5));
        let rrrah_core::RasterPixels::Rgba32Float(renamed_pixels) = renamed_frame.pixels() else {
            panic!()
        };
        assert_eq!(renamed_pixels[0], 0.125);
        // Use a separate cache for the renamed-source route so policy-count
        // checks below still count only variants of the original source.
        drop(renamed_frame);
        drop(warmed);
        drop(cache);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let (warmed, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert_eq!(warmed.pixel_aspect(), Some(1.5));
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("configured RPF preload decoded again")
        })
        .unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(a) = warmed.pixels() else {
            panic!()
        };
        let rrrah_core::RasterPixels::Rgba32Float(b) = hit.pixels() else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        let mut changed = request.clone();
        changed.rpf_interpretation.as_mut().unwrap().alpha_mode = rrrah_decode::RlaAlphaMode::Premultiplied;
        let (other, _) = load_cached_raster_for_display(&changed, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(values) = other.pixels() else {
            panic!()
        };
        assert_eq!(a[0], 0.125);
        assert_eq!(values[0], 0.5);
        assert_eq!(cache.len(), 2);
        let mut swapped = request.clone();
        swapped.rpf_interpretation.as_mut().unwrap().rgb = [2, 1, 0];
        let (swapped, _) = load_cached_raster_for_display(&swapped, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(values) = swapped.pixels() else {
            panic!()
        };
        assert_eq!(values[0], 0.5);
        assert_eq!(values[2], 0.125);
        assert_eq!(cache.len(), 3);
        let mut encoded = request.clone();
        encoded.rpf_interpretation.as_mut().unwrap().color_space = rrrah_core::RasterColorSpace::Srgb;
        let (encoded, _) = load_cached_raster_for_display(&encoded, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(values) = encoded.pixels() else {
            panic!()
        };
        assert!(values[0] < a[0]);
        assert_eq!(cache.len(), 4);
        let mut opaque = request.clone();
        opaque.rpf_interpretation.as_mut().unwrap().matte = None;
        let (opaque, _) = load_cached_raster_for_display(&opaque, None, &mut cache).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(values) = opaque.pixels() else {
            panic!()
        };
        assert_eq!(values[3], 1.0);
        assert_eq!(cache.len(), 5);
        Cli::try_parse_from(["rrrah"])
            .unwrap()
            .raster_interpretation()
            .apply(&mut request);
        assert!(request.rpf_interpretation.is_none());
        assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
        assert_eq!(cache.len(), 5);
        drop(warmed);
        drop(hit);
        drop(other);
        drop(swapped);
        drop(encoded);
        drop(opaque);
        drop(cache);
        assert_eq!(budget.used(), 0);
        let mut cache = raster_cache_with_swap(
            Some(parent.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: 1024 * 1024,
                max_entries: Some(1),
                ttl: None,
            },
            Some(rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits::bytes(4096),
                queue_bytes: 1024,
                queue_count: 2,
                restore_bytes: 1024,
            }),
            Some(&budget),
        );
        cli.raster_interpretation().apply(&mut request);
        let (first, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        let mut changed = request.clone();
        changed.rpf_interpretation.as_mut().unwrap().alpha_mode = rrrah_decode::RlaAlphaMode::Premultiplied;
        drop(load_cached_raster_for_display(&changed, None, &mut cache).unwrap());
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(cache.swap().unwrap().stats().writes, 1);
        let (restored, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("configured RPF swap entry decoded again")
        })
        .unwrap();
        assert_eq!(restored.pixel_aspect(), Some(1.5));
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (first.pixels(), restored.pixels())
        else {
            panic!()
        };
        assert_eq!(
            a.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            b.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.swap().unwrap().stats().reads, 1);
        drop(first);
        drop(restored);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn tiff_neighbour_is_classified_and_reuses_preloaded_managed_pixels() {
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/pattern.profiled.tif");
        assert!(foreground_neighbour_supported(&path));
        assert!(foreground_neighbour_supported(Path::new("image.TIFF")));
        assert!(foreground_neighbour_supported(Path::new("image.TIF")));
        assert!(foreground_neighbour_supported(Path::new("notes.txt")));
        assert!(foreground_neighbour_supported(Path::new("README.md")));
        assert!(!foreground_neighbour_supported(Path::new("notes.zzz")));
        // Dedicated camera extensions retain the separate RAW prefetch worker.
        assert!(!foreground_neighbour_supported(Path::new("image.CR3")));
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        assert!(matches!(
            rrrah_decode::image_source_kind(&request).unwrap(),
            rrrah_decode::ImageSourceKind::Raster
        ));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let gate = Arc::new(DecodeGate::new());
        let (warmed, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        let blocker = budget.try_reserve(budget.available_bytes()).unwrap();
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("TIFF neighbour must reuse prepared RAM pixels")
        })
        .unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (warmed.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        assert!(a.is_managed());
        drop(blocker);
        drop(hit);
        drop(warmed);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn viewer_untagged_policy_is_explicit_and_preserves_strict_cache_boundary() {
        assert!(matches!(
            Cli::try_parse_from(["rrrah"]).unwrap().untagged_color,
            UntaggedColor::Strict
        ));
        assert!(Cli::try_parse_from(["rrrah", "--inspect"]).is_ok());
        assert!(Cli::try_parse_from(["rrrah", "--inspect", "--untagged-color", "srgb"]).is_err());
        assert!(Cli::try_parse_from(["rrrah", "--untagged-color", "unknown"]).is_err());
        let budget = rrrah_cache::MemoryBudget::new(4096);
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pict/red-rectangle-v2.pict");
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let gate = Arc::new(DecodeGate::new());
        assert!(preload_raster(&request, None, &mut cache, &gate).is_err());
        assert_eq!(budget.used(), 0);
        let cli = Cli::try_parse_from(["rrrah", "--untagged-color", "srgb"]).unwrap();
        cli.untagged_color.apply(&mut request);
        let (ready, assumed) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert!(assumed);
        UntaggedColor::Strict.apply(&mut request);
        assert!(!request.assume_untagged_srgb && !request.assume_untagged_linear_srgb);
        assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
        drop(ready);
        drop(cache);
        assert_eq!(budget.used(), 0);
        assert!(Cli::try_parse_from(["rrrah", "--untagged-color", "linear-srgb"]).is_ok());
    }

    #[test]
    #[ignore = "requires external SD10 source"]
    fn real_x3f_neighbour_windows_preserve_visible_and_reuse_preload() {
        let source = std::env::var_os("RRRAH_X3F_SOURCE").expect("SD10 source");
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..5)
            .map(|i| {
                let p = dir.path().join(format!("{i}.x3f"));
                std::fs::copy(&source, &p).unwrap();
                p
            })
            .collect();
        let budget = rrrah_cache::MemoryBudget::new(512 * 1024 * 1024);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 512 * 1024 * 1024,
            max_entries: Some(2),
            ttl: None,
        });
        let gate = Arc::new(DecodeGate::new());
        let request_for = |path: PathBuf| {
            let mut request = DecodeRequest::new(path);
            request.memory_budget = Some(budget.clone());
            request
        };
        let visible = request_for(paths[2].clone());
        let (frame, _) = load_cached_raster_for_display(&visible, None, &mut cache).unwrap();
        for direction in [gallery::NavDirection::Forward, gallery::NavDirection::Backward] {
            let planned = gallery::neighbour_prefetch_paths(
                &paths,
                2,
                direction,
                gallery::PrefetchWindow { behind: 1, ahead: 2 },
            );
            assert_eq!(planned.len(), 3);
            assert_eq!(
                planned[0],
                paths[if direction == gallery::NavDirection::Forward {
                    3
                } else {
                    1
                }]
            );
            for path in planned {
                assert!(foreground_neighbour_supported(&path));
                let request = request_for(path);
                let (warmed, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
                let (hit, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                    panic!("preloaded X3F decoded again")
                })
                .unwrap();
                let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                    (warmed.pixels(), hit.pixels())
                else {
                    panic!()
                };
                assert!(a.ptr_eq(b));
                assert_eq!(cache.len(), 2);
                drop(hit);
                drop(warmed);
                drop(
                    load_cached_raster_with(&visible, None, &mut cache, || panic!("visible X3F displaced"))
                        .unwrap(),
                );
            }
        }
        drop(frame);
        drop(cache);
        assert_eq!(budget.used(), 0);
        eprintln!(
            "X3F previous=1 next=2 prefetch both directions; shared RAM hits and visible pin preserved"
        );
    }
    #[test]
    fn pict_neighbour_preload_recovers_from_pressure_and_reuses_managed_pixels() {
        let budget = rrrah_cache::MemoryBudget::new(4096);
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pict/red-rectangle-v2.pict");
        assert!(foreground_neighbour_supported(&path));
        assert!(foreground_neighbour_supported(Path::new("drawing.PCT")));
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        request.assume_untagged_srgb = true;
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 4096,
            max_entries: Some(1),
            ttl: None,
        });
        let gate = Arc::new(DecodeGate::new());
        let pressure = budget.try_reserve(budget.limit()).unwrap();
        assert!(preload_raster(&request, None, &mut cache, &gate).is_err());
        assert_eq!(cache.len(), 0);
        drop(pressure);
        let (warmed, assumed) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert!(assumed);
        let pressure = budget.try_reserve(budget.available_bytes()).unwrap();
        let (hit, hit_assumed) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("preloaded PICT neighbour must not decode again")
        })
        .unwrap();
        assert!(hit_assumed);
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (warmed.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        assert!(a.is_managed());
        assert_eq!(&a[4..8], &[1.0, 0.0, 0.0, 1.0]);
        assert_eq!(a[3], 0.0);
        drop(pressure);
        drop(hit);
        drop(warmed);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn pict_neighbour_windows_obey_count_bytes_and_ttl_without_losing_visible_frame() {
        let directory = tempfile::tempdir().unwrap();
        let source =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pict/red-rectangle-v2.pict");
        let paths: Vec<_> = (0..5)
            .map(|index| {
                let path = directory.path().join(format!("{index}.pict"));
                std::fs::copy(&source, &path).unwrap();
                path
            })
            .collect();
        // Each prepared 3x2 float RGBA frame weighs 96 bytes. Exercise count
        // and byte admission independently with the same actual decode path.
        for limits in [
            rrrah_cache::CacheLimits {
                max_bytes: 4096,
                max_entries: Some(2),
                ttl: None,
            },
            rrrah_cache::CacheLimits {
                max_bytes: 192,
                max_entries: None,
                ttl: None,
            },
        ] {
            let budget = rrrah_cache::MemoryBudget::new(16384);
            let request_for = |path: PathBuf| {
                let mut request = DecodeRequest::new(path);
                request.memory_budget = Some(budget.clone());
                request.assume_untagged_srgb = true;
                request
            };
            let mut cache = RasterDisplayCache::new(limits);
            let gate = Arc::new(DecodeGate::new());
            let visible = request_for(paths[2].clone());
            let (frame, _) = load_cached_raster_for_display(&visible, None, &mut cache).unwrap();
            assert_eq!(frame.capacity_bytes(), 96);
            for direction in [gallery::NavDirection::Forward, gallery::NavDirection::Backward] {
                let planned = gallery::neighbour_prefetch_paths(
                    &paths,
                    2,
                    direction,
                    gallery::PrefetchWindow { behind: 1, ahead: 2 },
                );
                assert_eq!(planned.len(), 3);
                assert_eq!(
                    planned[0],
                    paths[if direction == gallery::NavDirection::Forward {
                        3
                    } else {
                        1
                    }]
                );
                for path in planned {
                    drop(preload_raster(&request_for(path), None, &mut cache, &gate).unwrap());
                    assert_eq!(cache.len(), 2);
                    assert_eq!(cache.resident_bytes(), 192);
                    drop(
                        load_cached_raster_with(&visible, None, &mut cache, || {
                            panic!("neighbour window displaced visible PICT")
                        })
                        .unwrap(),
                    );
                }
            }
            assert!(cache.set_limits_and_spill(rrrah_cache::CacheLimits {
                max_bytes: 192,
                max_entries: Some(2),
                ttl: Some(Duration::ZERO),
            }));
            // TTL is assigned on insertion; changing policy preserves existing
            // entry deadlines. A newly decoded neighbour receives zero TTL.
            assert_eq!(cache.len(), 2);
            drop(preload_raster(&request_for(paths[4].clone()), None, &mut cache, &gate).unwrap());
            cache.spill_expired();
            assert_eq!(cache.len(), 1);
            assert_eq!(cache.resident_bytes(), 96);
            drop(
                load_cached_raster_with(&visible, None, &mut cache, || panic!("TTL expired visible PICT"))
                    .unwrap(),
            );
            drop(frame);
            drop(cache);
            assert_eq!(budget.used(), 0);
        }
    }
    #[test]
    fn queued_navigation_cancels_profiled_jpeg_preload_and_decodes_latest_raster() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let (tx, worker_rx) = bounded(1);
        let gate = Arc::new(DecodeGate::new());
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: false,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: gate.clone(),
            telemetry: Arc::new(CacheTelemetry::new(true, 4096)),
            development: None,
        };
        let first = loader
            .submit(fixtures.join("raster/cmyk-profiled-orientation-1.jpg"))
            .unwrap();
        let active = worker_rx.try_recv().unwrap();
        let token = GenerationToken::new(loader.generation.clone(), first);
        let held = active.foreground.acquire_decode(|| token.is_cancelled()).unwrap();
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let root = budget.clone();
        let worker_gate = gate.clone();
        let stale_token = token.clone();
        let worker = thread::spawn(move || {
            let mut request = DecodeRequest::new(active.path);
            request.memory_budget = Some(root.clone());
            request.cancellation = Some(stale_token);
            request.assume_untagged_srgb = true;
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(root.limit()));
            let result = preload_raster(&request, None, &mut cache, &worker_gate);
            assert!(result.is_err());
            assert_eq!(cache.len(), 0);
        });
        loader
            .submit(fixtures.join("raster/cmyk-profiled-orientation-1.jpg"))
            .unwrap();
        loader
            .submit(fixtures.join("raster/ycck-profiled-orientation-2.jpg"))
            .unwrap();
        let latest = loader
            .submit(fixtures.join("raster/ycck-profiled-orientation-6.jpg"))
            .unwrap();
        assert!(token.is_cancelled());
        drop(held);
        worker.join().unwrap();
        assert_eq!(budget.used(), 0);
        let selected = worker_rx.try_recv().unwrap();
        assert_eq!(selected.generation, latest);
        assert!(worker_rx.try_recv().is_err());
        // Real source decoding and display preparation remain possible after cancellation.
        drop(selected.foreground);
        let mut request = DecodeRequest::new(selected.path);
        request.memory_budget = Some(budget.clone());
        request.cancellation = Some(GenerationToken::new(loader.generation.clone(), latest));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let (ready, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert_eq!((ready.width(), ready.height()), (13, 17));
        assert_eq!(ready.color_space(), &rrrah_core::RasterColorSpace::LinearSrgb);
        drop(ready);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn queued_navigation_cancels_pict_preload_and_decodes_latest_raster() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let (tx, worker_rx) = bounded(1);
        let gate = Arc::new(DecodeGate::new());
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: false,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: gate.clone(),
            telemetry: Arc::new(CacheTelemetry::new(true, 4096)),
            development: None,
        };
        let first = loader
            .submit(fixtures.join("pict/red-rectangle-v2.pict"))
            .unwrap();
        let active = worker_rx.try_recv().unwrap();
        let token = GenerationToken::new(loader.generation.clone(), first);
        let held = active.foreground.acquire_decode(|| token.is_cancelled()).unwrap();
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let root = budget.clone();
        let worker_gate = gate.clone();
        let stale_token = token.clone();
        let worker = thread::spawn(move || {
            let mut request = DecodeRequest::new(active.path);
            request.memory_budget = Some(root.clone());
            request.cancellation = Some(stale_token);
            request.assume_untagged_srgb = true;
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(root.limit()));
            let result = preload_raster(&request, None, &mut cache, &worker_gate);
            assert!(result.is_err());
            assert_eq!(cache.len(), 0);
        });
        loader
            .submit(fixtures.join("pict/red-rectangle-v2.pict"))
            .unwrap();
        loader
            .submit(fixtures.join("raster/pattern.profiled.png"))
            .unwrap();
        let latest = loader
            .submit(fixtures.join("raster/gif-animation-disposal-3.gif"))
            .unwrap();
        assert!(token.is_cancelled());
        drop(held);
        worker.join().unwrap();
        assert_eq!(budget.used(), 0);
        let selected = worker_rx.try_recv().unwrap();
        assert_eq!(selected.generation, latest);
        assert!(worker_rx.try_recv().is_err());
        // Real source decoding and display preparation remain possible after cancellation.
        drop(selected.foreground);
        let mut request = DecodeRequest::new(selected.path);
        request.memory_budget = Some(budget.clone());
        request.cancellation = Some(GenerationToken::new(loader.generation.clone(), latest));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let (ready, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert!(ready.width() > 0);
        drop(ready);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    #[ignore = "requires external SD10 source"]
    fn queued_navigation_cancels_x3f_preload_and_decodes_latest_raster() {
        let source = std::env::var_os("RRRAH_X3F_SOURCE").expect("SD10 source");
        let fixtures = tempfile::tempdir().unwrap();
        for name in ["first.x3f", "second.x3f", "third.x3f"] {
            std::fs::copy(&source, fixtures.path().join(name)).unwrap();
        }
        let (tx, worker_rx) = bounded(1);
        let gate = Arc::new(DecodeGate::new());
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: false,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: gate.clone(),
            telemetry: Arc::new(CacheTelemetry::new(true, 4096)),
            development: None,
        };
        let first = loader.submit(fixtures.path().join("first.x3f")).unwrap();
        let active = worker_rx.try_recv().unwrap();
        let token = GenerationToken::new(loader.generation.clone(), first);
        let held = active.foreground.acquire_decode(|| token.is_cancelled()).unwrap();
        let budget = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let root = budget.clone();
        let worker_gate = gate.clone();
        let stale_token = token.clone();
        let worker = thread::spawn(move || {
            let mut request = DecodeRequest::new(active.path);
            request.memory_budget = Some(root.clone());
            request.cancellation = Some(stale_token);
            request.assume_untagged_srgb = true;
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(root.limit()));
            let result = preload_raster(&request, None, &mut cache, &worker_gate);
            assert!(result.is_err());
            assert_eq!(cache.len(), 0);
        });
        loader.submit(fixtures.path().join("first.x3f")).unwrap();
        loader.submit(fixtures.path().join("second.x3f")).unwrap();
        let latest = loader.submit(fixtures.path().join("third.x3f")).unwrap();
        assert!(token.is_cancelled());
        drop(held);
        worker.join().unwrap();
        assert_eq!(budget.used(), 0);
        let selected = worker_rx.try_recv().unwrap();
        assert_eq!(selected.generation, latest);
        assert!(worker_rx.try_recv().is_err());
        // Real source decoding and display preparation remain possible after cancellation.
        drop(selected.foreground);
        let mut request = DecodeRequest::new(selected.path);
        request.memory_budget = Some(budget.clone());
        request.cancellation = Some(GenerationToken::new(loader.generation.clone(), latest));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let (ready, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert_eq!((ready.width(), ready.height()), (2267, 1513));
        drop(ready);
        drop(cache);
        assert_eq!(budget.used(), 0);
        eprintln!("SD10 queued navigation cancels stale preload; latest generation loads; leases released");
    }

    #[test]
    #[ignore = "requires pinned AI corpus and actual Metal for queued page navigation"]
    fn queued_ai_page_reversal_cancels_stale_preload_and_preserves_metal() {
        assert_eq!(std::env::var("RRRAH_GPU_BACKEND").as_deref(), Ok("metal"));
        let corpus = PathBuf::from(std::env::var_os("RRRAH_AI_CORPUS").expect("AI corpus"));
        for (name, expected) in [
            (
                "VectorApple.ai",
                "c5fc34346629c3379cee6065c45b7de0b620be822604551d1463d8e691b03d06",
            ),
            (
                "one.ai",
                "97786949c268233a446e1738fb9c2f941e4d109811bd2f972948cdb7a45d64b4",
            ),
        ] {
            let hash = std::process::Command::new("shasum")
                .args(["-a", "256"])
                .arg(corpus.join(name))
                .output()
                .unwrap();
            assert!(hash.status.success());
            assert_eq!(
                String::from_utf8(hash.stdout).unwrap().split_whitespace().next(),
                Some(expected)
            );
        }
        let gpu = navigation_metal_readback::qualification_gpu().expect("actual Metal required");
        eprintln!("AI queued navigation adapter: {}", gpu.adapter_name());
        let (tx, worker_rx) = bounded(1);
        let gate = Arc::new(DecodeGate::new());
        let loader = ForegroundLoader {
            edit_admission: Arc::new(std::sync::Mutex::new(None)),
            worker: None,
            decode_first: false,
            automatic_policy: false,
            flight: Arc::new(std::sync::Mutex::new(None)),
            duplicate_validator: source_validation::SourceValidator::new(),
            duplicate: std::sync::Mutex::new(None),
            tx,
            pending: worker_rx.clone(),
            stale_events: None,
            generation: Arc::new(AtomicU64::new(0)),
            decode_gate: gate.clone(),
            telemetry: Arc::new(CacheTelemetry::new(true, 4096)),
            development: None,
        };
        let first = loader.submit(corpus.join("VectorApple.ai")).unwrap();
        let active = worker_rx.try_recv().unwrap();
        let token = GenerationToken::new(loader.generation.clone(), first);
        let held = active.foreground.acquire_decode(|| token.is_cancelled()).unwrap();
        let budget = rrrah_cache::MemoryBudget::new(64 * 1024 * 1024);
        let root = budget.clone();
        let worker_gate = gate.clone();
        let stale_token = token.clone();
        let worker = thread::spawn(move || {
            let mut request = DecodeRequest::new(active.path);
            request.memory_budget = Some(root.clone());
            request.cancellation = Some(stale_token);
            request.assume_untagged_srgb = true;
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(root.limit()));
            let result = preload_raster(&request, None, &mut cache, &worker_gate);
            assert!(result.is_err());
            assert_eq!(cache.len(), 0);
        });
        loader.submit_image(corpus.join("one.ai"), 1).unwrap();
        loader.submit_image(corpus.join("one.ai"), 0).unwrap();
        let latest = loader.submit_image(corpus.join("one.ai"), 1).unwrap();
        assert!(token.is_cancelled());
        drop(held);
        worker.join().unwrap();
        assert_eq!(budget.used(), 0);
        let selected = worker_rx.try_recv().unwrap();
        assert_eq!(selected.generation, latest);
        assert_eq!(selected.path, corpus.join("one.ai"));
        assert_eq!(selected.image_index, 1);
        assert!(worker_rx.try_recv().is_err());
        // Real source decoding and display preparation remain possible after cancellation.
        drop(selected.foreground);
        let mut request = DecodeRequest::new(selected.path);
        request.image_index = selected.image_index;
        request.memory_budget = Some(budget.clone());
        request.cancellation = Some(GenerationToken::new(loader.generation.clone(), latest));
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        let (ready, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
        assert_eq!(
            (
                ready.width(),
                ready.height(),
                ready.image_index(),
                ready.image_count()
            ),
            (177, 175, 1, 2)
        );
        let view = rrrah_gpu::ViewParameters {
            viewport: [128., 96.],
            ..Default::default()
        };
        let sdr = gpu.render_raster(&ready, view, [128, 96]).pixels;
        let hdr = gpu.render_raster_half(&ready, view, [128, 96]);
        let mut neighbour = request.clone();
        neighbour.image_index = 0;
        let (other, _) = preload_raster(&neighbour, None, &mut cache, &gate).unwrap();
        assert_eq!((other.width(), other.height()), (1366, 768));
        assert_eq!(cache.len(), 2);
        let pressure = budget.try_reserve(budget.available_bytes()).unwrap();
        let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("latest AI page decoded under pressure")
        })
        .unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (ready.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        assert_eq!(gpu.render_raster(&hit, view, [128, 96]).pixels, sdr);
        assert_eq!(gpu.render_raster_half(&hit, view, [128, 96]), hdr);
        drop((pressure, hit, other, ready, cache));
        assert_eq!(budget.used(), 0);
        eprintln!(
            "AI queued navigation: page1->page0->page1; stale preload refused; pending_latest_only; independent_keys=2; full_pressure_shared_hit; Metal_SDR_HDR_exact; root=0; appearance_unqualified"
        );
    }

    #[test]
    #[ignore = "requires external SD10 source"]
    fn real_x3f_generation_cancellation_after_sensor_allocation_recovers() {
        let source = PathBuf::from(std::env::var_os("RRRAH_X3F_SOURCE").expect("SD10 source"));
        let budget = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let generation = Arc::new(AtomicU64::new(1));
        let mut request = DecodeRequest::new(source.clone());
        request.memory_budget = Some(budget.clone());
        request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
        let worker = thread::spawn(move || load_raster_for_display_typed(&request, None));
        // The 8 MiB source plus 20 MiB unpacked sensor do not reach 32 MiB;
        // observing more proves admission of processing scratch after unpack.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut observed = 0;
        while std::time::Instant::now() < deadline && !worker.is_finished() {
            observed = observed.max(budget.used());
            if observed > 32 * 1024 * 1024 {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        generation.store(2, Ordering::Release);
        let result = worker.join().unwrap();
        assert!(
            observed > 32 * 1024 * 1024,
            "processing allocation never observed: {observed}"
        );
        assert!(matches!(
            result,
            Err(RasterLoadError::Decode(rrrah_decode::RasterDecodeError::Source(
                rrrah_decode::DecodeError::Cancelled
            )))
        ));
        assert_eq!(budget.used(), 0);
        let mut latest = DecodeRequest::new(source);
        latest.memory_budget = Some(budget.clone());
        latest.cancellation = Some(GenerationToken::new(generation, 2));
        let (ready, _) = load_raster_for_display_typed(&latest, None).unwrap();
        assert_eq!((ready.width(), ready.height()), (2267, 1513));
        drop(ready);
        assert_eq!(budget.used(), 0);
        eprintln!(
            "SD10 in-flight cancellation after observed {observed} bytes; latest generation recovers; leases released"
        );
    }
    #[test]
    fn generation_superseded_after_decode_cancels_color_before_output_admission() {
        for (directory, name) in [
            ("raster", "pattern.profiled.png"),
            ("raster", "gif-animation-disposal-3.gif"),
            ("pict", "red-rectangle-v2.pict"),
            ("pict", "unpacked-xrgb.pict"),
            ("pict", "drop-pad-rgb.pict"),
        ] {
            let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let generation = Arc::new(AtomicU64::new(1));
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures")
                    .join(directory)
                    .join(name),
            );
            request.memory_budget = Some(budget.clone());
            request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
            request.assume_untagged_srgb = directory == "pict";
            let raster = rrrah_decode::decode_raster(&request).unwrap();
            let peak = budget.peak();
            assert!(budget.used() > 0);
            generation.store(2, Ordering::Release);
            assert!(matches!(
                prepare_loaded_raster(&request, raster),
                Err(RasterLoadError::Color(rrrah_decode::RasterColorError::Frame(
                    rrrah_core::RasterError::Cancelled
                )))
            ));
            assert_eq!(budget.peak(), peak, "cancel must precede output allocation");
            assert_eq!(budget.used(), 0);
            request.cancellation = Some(GenerationToken::new(generation.clone(), 2));
            let raster = rrrah_decode::decode_raster(&request).unwrap();
            let (prepared, _) = prepare_loaded_raster(&request, raster).unwrap();
            assert!(prepared.width() > 0 && prepared.height() > 0);
            assert!(budget.used() > 0);
            drop(prepared);
            assert_eq!(
                budget.used(),
                0,
                "new generation releases all decoded and prepared storage"
            );
        }
    }
    #[test]
    fn dpx_cineon_prefetch_keeps_srgb_and_linear_cache_entries_distinct() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        for name in ["dpx-16-be-50-p0.dpx", "cineon-16-be-3-p3.cin"] {
            let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let mut srgb = DecodeRequest::new(fixtures.join(name));
            srgb.memory_budget = Some(budget.clone());
            Cli::try_parse_from(["rrrah", "--untagged-color", "srgb"])
                .unwrap()
                .raster_interpretation()
                .apply(&mut srgb);
            let mut linear = srgb.clone();
            Cli::try_parse_from(["rrrah", "--untagged-color", "linear-srgb"])
                .unwrap()
                .raster_interpretation()
                .apply(&mut linear);
            let gate = Arc::new(DecodeGate::new());
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
            let (a, _) = preload_raster(&srgb, None, &mut cache, &gate).unwrap();
            let (b, _) = preload_raster(&linear, None, &mut cache, &gate).unwrap();
            assert_eq!(cache.len(), 2);
            let (rrrah_core::RasterPixels::Rgba32Float(pa), rrrah_core::RasterPixels::Rgba32Float(pb)) =
                (a.pixels(), b.pixels())
            else {
                panic!()
            };
            assert!(!pa.ptr_eq(pb));
            assert!(
                pa.iter()
                    .zip(pb.iter())
                    .enumerate()
                    .any(|(index, (a, b))| index % 4 != 3 && a < b),
                "policies must produce different prepared colors"
            );
            assert!(
                pa.chunks_exact(4)
                    .zip(pb.chunks_exact(4))
                    .all(|(a, b)| a[3] == b[3])
            );
            let mut strict = srgb.clone();
            Cli::try_parse_from(["rrrah"])
                .unwrap()
                .raster_interpretation()
                .apply(&mut strict);
            assert!(preload_raster(&strict, None, &mut cache, &gate).is_err());
            assert_eq!(cache.len(), 2);
            let pressure = budget.try_reserve(budget.available_bytes()).unwrap();
            for (request, expected) in [(&srgb, pa), (&linear, pb)] {
                let (hit, _) = load_cached_raster_with(request, None, &mut cache, || {
                    panic!("prefetched policy decoded again under pressure")
                })
                .unwrap();
                let rrrah_core::RasterPixels::Rgba32Float(values) = hit.pixels() else {
                    panic!()
                };
                assert!(values.ptr_eq(expected));
            }
            drop(pressure);
            drop(a);
            drop(b);
            drop(cache);
            assert_eq!(budget.used(), 0);
        }
    }
    #[test]
    fn strict_raster_request_cannot_reuse_assumed_color_cache_entry() {
        let temporary = tempfile::tempdir().unwrap();
        let mut pfm = b"PF\n1 1\n-1\n".to_vec();
        for sample in [0.25_f32, 0.5, 2.0] {
            pfm.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(temporary.path().join("pattern.pfm"), pfm).unwrap();
        for (name, linear) in [
            ("pattern.tif", false),
            ("pattern.pfm", true),
            ("pkm-eac-5-4x4.pkm", true),
            ("pkm-eac-6-4x4.pkm", true),
            ("pkm-eac-7-4x4.pkm", true),
            ("pkm-eac-8-4x4.pkm", true),
            ("ktx-eac-9270-le-00.ktx", true),
            ("ktx-eac-9271-le-00.ktx", true),
            ("ktx-eac-9272-be-11.ktx", true),
            ("ktx-eac-9273-be-11.ktx", true),
        ] {
            let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/raster")
                    .join(name),
            );
            if name == "pattern.pfm" {
                request.path = temporary.path().join(name);
            }
            request.memory_budget = Some(budget.clone());
            request.assume_untagged_srgb = !linear;
            request.assume_untagged_linear_srgb = linear;
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
            let (first, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let mut strict = request.clone();
            strict.assume_untagged_srgb = false;
            strict.assume_untagged_linear_srgb = false;
            let mut loads = 0;
            assert!(
                load_cached_raster_with(&strict, None, &mut cache, || {
                    loads += 1;
                    load_raster_for_display_typed(&strict, None)
                })
                .is_err()
            );
            assert_eq!(
                loads, 1,
                "strict request must validate color instead of hitting assumed pixels"
            );
            let (hit, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("failed strict request must preserve the original cache entry")
            })
            .unwrap();
            let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                (first.pixels(), hit.pixels())
            else {
                panic!()
            };
            assert!(a.ptr_eq(b));
            drop(first);
            drop(hit);
            drop(cache);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn linear_texture_policy_isolated_across_ram_expiry_and_swap_restore() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let pkm = (5..=8).map(|kind| (format!("pkm-eac-{kind}-4x4.pkm"), 0usize));
        let ktx = include_str!("../../../tests/fixtures/raster/ktx-eac-manifest.tsv")
            .lines()
            .chain(include_str!("../../../tests/fixtures/raster/ktx-rg-manifest.tsv").lines())
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .map(|line| {
                let mut fields = line.split('\t');
                (
                    fields.next().unwrap().to_owned(),
                    fields.next().unwrap().parse::<usize>().unwrap(),
                )
            });
        let mut cases = 0;
        for (name, index) in pkm.chain(ktx) {
            let parent = tempfile::tempdir().unwrap();
            let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let swap = rrrah_cache::RasterSwapCache::new_with_budgets(
                parent.path(),
                rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits {
                        max_bytes: 65536,
                        max_entries: Some(16),
                        ttl: None,
                    },
                    queue_bytes: 4096,
                    queue_count: 4,
                    restore_bytes: 1024 * 1024,
                },
                rrrah_cache::MemoryBudget::new(4096),
                root.child(1024 * 1024),
            )
            .unwrap();
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
                max_bytes: 1024 * 1024,
                max_entries: Some(1),
                ttl: Some(Duration::ZERO),
            });
            cache.enable_swap(swap);
            let mut request = DecodeRequest::new(fixtures.join(name));
            request.image_index = index;
            request.memory_budget = Some(root.clone());
            request.assume_untagged_linear_srgb = true;
            let (first, assumed) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            assert!(!assumed);
            let rrrah_core::RasterPixels::Rgba32Float(values) = first.pixels() else {
                panic!()
            };
            let expected: Vec<_> = values.iter().map(|v| v.to_bits()).collect();
            let mut strict = request.clone();
            strict.assume_untagged_linear_srgb = false;
            cache.mark_visible(raster_display_key(&strict, None).unwrap());
            assert_eq!(cache.spill_expired(), 1);
            cache.swap().unwrap().wait_idle().unwrap();
            drop(first);
            assert_eq!(root.used(), 0);
            let disk = cache.swap().unwrap().disk_usage().unwrap();
            for encoded in [false, true] {
                strict.assume_untagged_srgb = encoded;
                let mut calls = 0;
                assert!(
                    load_cached_raster_with(&strict, None, &mut cache, || {
                        calls += 1;
                        load_raster_for_display_typed(&strict, None)
                    })
                    .is_err()
                );
                assert_eq!(calls, 1);
                let gate = Arc::new(DecodeGate::new());
                assert!(preload_raster(&strict, None, &mut cache, &gate).is_err());
                assert_eq!(root.used(), 0);
                assert_eq!(cache.swap().unwrap().stats().reads, 0);
                assert_eq!(cache.swap().unwrap().disk_usage().unwrap(), disk);
            }
            let (restored, assumed) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("qualified swap entry must survive strict requests")
            })
            .unwrap();
            assert!(!assumed);
            let rrrah_core::RasterPixels::Rgba32Float(values) = restored.pixels() else {
                panic!()
            };
            assert_eq!(values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), expected);
            assert_eq!(cache.swap().unwrap().stats().reads, 1);
            drop(restored);
            cache.swap().unwrap().shutdown();
            drop(cache);
            assert_eq!(root.used(), 0);
            assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
            cases += 1;
        }
        assert_eq!(cases, 324);
        eprintln!(
            "LINEAR_TEXTURE_COLOR_POLICY cases={cases} refusals={} swap_restores={cases} final=0",
            cases * 4
        );
    }
    #[test]
    fn scientific_preload_retains_window_key_and_bypasses_repeat_decode() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/mrc-i16-big.mrc");
        let request = DecodeRequest::new(path);
        let window = rrrah_decode::ScalarWindow::new(-32768., 32767.).unwrap();
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let gate = Arc::new(DecodeGate::new());
        let (warmed, _) = preload_raster(&request, Some(window), &mut cache, &gate).unwrap();
        let (hit, _) = load_cached_raster_with(&request, Some(window), &mut cache, || {
            panic!("scientific preload decoded again")
        })
        .unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (warmed.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        assert!(
            load_cached_raster_with(&request, None, &mut cache, || Err("missing scalar window".into()))
                .is_err()
        );
    }
    #[test]
    fn speculative_cache_paths_reject_cancelled_requests_and_stale_decode_results() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let generation = Arc::new(AtomicU64::new(1));
        let budget = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut model_request = DecodeRequest::new(root.join("models/off-attributes-binary.off"));
        model_request.memory_budget = Some(budget.clone());
        model_request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
        let mut models = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        assert!(
            models
                .load(&model_request, false, || {
                    let decoded = rrrah_decode::decode_model(&model_request).map_err(|e| e.to_string())?;
                    generation.store(2, Ordering::Release);
                    Ok(decoded)
                })
                .is_err()
        );
        assert!(models.entries.is_empty());
        assert!(budget.peak() > 0);
        assert_eq!(budget.used(), 0);
        assert!(
            models
                .load(&model_request, false, || panic!("cancelled model decoded"))
                .is_err()
        );
        generation.store(3, Ordering::Release);
        let mut raster_request = DecodeRequest::new(root.join("raster/gif-animation-disposal-3.gif"));
        let raster_budget = budget.child(budget.limit());
        raster_request.memory_budget = Some(raster_budget.clone());
        raster_request.cancellation = Some(GenerationToken::new(generation.clone(), 3));
        let mut rasters = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        assert!(
            load_cached_raster_mode(&raster_request, None, &mut rasters, false, || {
                let decoded = load_raster_for_display_typed(&raster_request, None)?;
                generation.store(4, Ordering::Release);
                Ok(decoded)
            })
            .is_err()
        );
        assert!(rasters.is_empty());
        assert!(raster_budget.peak() > 0);
        assert_eq!(raster_budget.used(), 0);
        assert_eq!(budget.used(), 0);
        assert!(
            load_cached_raster_mode(&raster_request, None, &mut rasters, false, || panic!(
                "cancelled raster decoded"
            ))
            .is_err()
        );
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod raster_budget_pressure_tests {
    use super::*;
    #[test]
    fn raster_retry_releases_unpinned_storage_and_preserves_visible() {
        let budget = rrrah_core::MemoryBudget::new(32);
        let make = || {
            rrrah_core::DecodedRaster::new(
                1,
                1,
                rrrah_core::RasterPixels::Rgba32Float(budget.try_buffer(4, 1.0f32).unwrap().freeze().into()),
                rrrah_core::RasterColorSpace::LinearSrgb,
            )
            .unwrap()
        };
        let old = (
            PathBuf::from("visible"),
            0,
            0,
            [0; 32],
            0,
            None,
            false,
            false,
            false,
            None,
            None,
            (None, None, None, None, false, None),
        );
        let neighbour = (
            PathBuf::from("neighbour"),
            0,
            0,
            [0; 32],
            0,
            None,
            false,
            false,
            false,
            None,
            None,
            (None, None, None, None, false, None),
        );
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024));
        assert!(cache.insert_visible(old.clone(), make()));
        assert!(cache.insert(neighbour.clone(), make()));
        let request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/pattern.png"),
        );
        let mut attempts = 0;
        let (loaded, _) = load_cached_raster_with(&request, None, &mut cache, || {
            attempts += 1;
            let pixels = budget.try_buffer(4, 1.0f32).map_err(|e| {
                RasterLoadError::Color(rrrah_decode::RasterColorError::Frame(
                    rrrah_core::RasterError::Memory(e),
                ))
            })?;
            Ok((
                rrrah_core::DecodedRaster::new(
                    1,
                    1,
                    rrrah_core::RasterPixels::Rgba32Float(pixels.freeze().into()),
                    rrrah_core::RasterColorSpace::LinearSrgb,
                )
                .unwrap(),
                false,
            ))
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert!(cache.get(&old).is_some());
        assert!(cache.get(&neighbour).is_none());
        assert_eq!(budget.used(), 32);
        drop(loaded);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod raster_source_pressure_tests {
    use super::*;
    #[test]
    fn tiff_classification_releases_raster_neighbour_and_preserves_visible() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/pattern.tif");
        let bytes = std::fs::metadata(&path).unwrap().len();
        let neighbour_pixels = bytes.div_ceil(16) as usize;
        let budget = rrrah_core::MemoryBudget::new(16 + neighbour_pixels as u64 * 16);
        let make = |width: usize| {
            rrrah_core::DecodedRaster::new(
                width as u32,
                1,
                rrrah_core::RasterPixels::Rgba32Float(
                    budget.try_buffer(width * 4, 1.0f32).unwrap().freeze().into(),
                ),
                rrrah_core::RasterColorSpace::LinearSrgb,
            )
            .unwrap()
        };
        let visible = (
            PathBuf::from("visible"),
            0,
            0,
            [0; 32],
            0,
            None,
            false,
            false,
            false,
            None,
            None,
            (None, None, None, None, false, None),
        );
        let neighbour = (
            PathBuf::from("neighbour"),
            0,
            0,
            [0; 32],
            0,
            None,
            false,
            false,
            false,
            None,
            None,
            (None, None, None, None, false, None),
        );
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(budget.limit()));
        cache.insert_visible(visible.clone(), make(1));
        cache.insert(neighbour.clone(), make(neighbour_pixels));
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(rrrah_core::MemoryBudget::new(0));
        assert!(image_source_kind_with_pressure(&request, &mut None, Some(&mut cache), None).is_err());
        assert_eq!(cache.len(), 2, "impossible admission evicted retained frames");
        assert_eq!(budget.used(), budget.limit());
        request.memory_budget = Some(budget.clone());
        assert!(rrrah_decode::image_source_kind(&request).is_err());
        let kind = image_source_kind_with_pressure(&request, &mut None, Some(&mut cache), None).unwrap();
        assert_eq!(kind, rrrah_decode::ImageSourceKind::Raster);
        assert!(cache.get(&visible).is_some());
        assert!(cache.get(&neighbour).is_none());
        assert_eq!(budget.used(), 16);
        drop(cache);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod raster_gpu_cli_tests {
    use super::*;
    #[test]
    fn raster_gpu_budget_is_opt_in_and_accepts_zero() {
        assert_eq!(Cli::try_parse_from(["rrrah"]).unwrap().gpu_memory_mb, None);
        assert_eq!(
            Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "0"])
                .unwrap()
                .gpu_memory_mb,
            Some(0)
        );
        assert_eq!(
            Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "512"])
                .unwrap()
                .gpu_memory_mb,
            Some(512)
        );
        assert!(Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "-1"]).is_err());
    }
}

#[cfg(test)]
mod model_source_pressure_tests {
    use super::*;
    #[test]
    fn cancelled_model_identity_does_not_publish_key_and_retry_matches() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models/obj-triangle.obj");
        let mut request = DecodeRequest::new(path);
        let expected = model_display_key(&request).unwrap();
        let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
        request.cancellation = Some(GenerationToken::new(generation.clone(), 0));
        assert_eq!(model_display_key(&request), Some(expected.clone()));
        generation.store(1, Ordering::Release);
        assert!(
            model_display_key(&request).is_none(),
            "cancelled model identity must not publish a key"
        );
        request.cancellation = Some(GenerationToken::new(generation, 1));
        assert_eq!(model_display_key(&request), Some(expected));
    }

    #[test]
    fn tiff_classification_releases_only_unpinned_model_storage() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let original =
            rrrah_decode::decode_model(&DecodeRequest::new(root.join("models/off-attributes-binary.off")))
                .unwrap();
        let rrrah_decode::DecodedModel::Off(mesh) = original else {
            panic!()
        };
        let mut mesh = (*mesh).clone();
        mesh.positions.reserve_exact(1024);
        let model = rrrah_decode::DecodedModel::Off(Arc::new(mesh).into());
        let bytes = model.capacity_bytes();
        let budget = rrrah_core::MemoryBudget::new(bytes);
        let model = model.try_manage(&budget).unwrap();
        let key = (PathBuf::from("visible-model"), 0, 0, [0; 32], 0);
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(bytes));
        assert!(cache.entries.insert(key.clone(), model, bytes).is_ok());
        cache.entries.pin(&key);
        cache.visible = Some(key.clone());
        let mut request = DecodeRequest::new(root.join("raster/pattern.tif"));
        request.memory_budget = Some(budget.clone());
        assert!(image_source_kind_with_pressure(&request, &mut None, None, Some(&mut cache)).is_err());
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(budget.used(), bytes);
        cache.entries.unpin(&key);
        cache.visible = None;
        assert_eq!(
            image_source_kind_with_pressure(&request, &mut None, None, Some(&mut cache)).unwrap(),
            rrrah_decode::ImageSourceKind::Raster
        );
        assert_eq!(cache.entries.len(), 0);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod model_retry_tests {
    use super::*;
    #[test]
    fn real_stl_retry_releases_off_neighbour_and_preserves_visible_mesh() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models");
        let visible_model =
            rrrah_decode::decode_model(&DecodeRequest::new(root.join("off-attributes-binary.off"))).unwrap();
        let rrrah_decode::DecodedModel::Off(mesh) = &visible_model else {
            panic!()
        };
        let mut neighbour_mesh = (**mesh).clone();
        neighbour_mesh.positions.reserve_exact(1024);
        let neighbour_model = rrrah_decode::DecodedModel::Off(Arc::new(neighbour_mesh).into());
        let visible_bytes = visible_model.capacity_bytes();
        let total = visible_bytes + neighbour_model.capacity_bytes();
        let budget = rrrah_core::MemoryBudget::new(total);
        let visible_key = (PathBuf::from("visible-off"), 0, 0, [0; 32], 0);
        let neighbour_key = (PathBuf::from("neighbour-off"), 0, 0, [0; 32], 0);
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(total));
        cache
            .entries
            .insert(
                visible_key.clone(),
                visible_model.try_manage(&budget).unwrap(),
                visible_bytes,
            )
            .unwrap();
        cache.entries.pin(&visible_key);
        cache.visible = Some(visible_key.clone());
        let neighbour_bytes = neighbour_model.capacity_bytes();
        cache
            .entries
            .insert(
                neighbour_key.clone(),
                neighbour_model.try_manage(&budget).unwrap(),
                neighbour_bytes,
            )
            .unwrap();
        let mut request = DecodeRequest::new(root.join("triangle.stl"));
        request.memory_budget = Some(rrrah_core::MemoryBudget::new(0));
        assert!(
            cache
                .load(&request, true, || rrrah_decode::decode_model(&request)
                    .map_err(ModelLoadError::Decode))
                .is_err()
        );
        assert_eq!(cache.entries.len(), 2);
        request.memory_budget = Some(budget.clone());
        let mut attempts = 0;
        let loaded = cache
            .load(&request, true, || {
                attempts += 1;
                rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
            })
            .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(loaded.triangle_count(), 1);
        assert!(cache.entries.get(&visible_key).is_some());
        assert!(cache.entries.get(&neighbour_key).is_none());
        assert_eq!(budget.used(), visible_bytes + loaded.capacity_bytes());
        drop(cache);
        assert_eq!(budget.used(), loaded.capacity_bytes());
        drop(loaded);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod model_gpu_cli_tests {
    use super::*;
    #[test]
    fn model_gpu_budget_is_opt_in_and_accepts_zero() {
        assert_eq!(Cli::try_parse_from(["rrrah"]).unwrap().gpu_memory_mb, None);
        assert_eq!(
            Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "0"])
                .unwrap()
                .gpu_memory_mb,
            Some(0)
        );
        assert_eq!(
            Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "128"])
                .unwrap()
                .gpu_memory_mb,
            Some(128)
        );
        assert!(Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "-1"]).is_err());
    }
}

#[cfg(test)]
mod shared_gpu_cli_tests {
    use super::*;
    #[test]
    fn retained_write_queues_do_not_charge_managed_pixels_twice() {
        let root = rrrah_cache::MemoryBudget::new(16);
        let pixels = root.try_buffer(8, 7_u16).unwrap().freeze();
        let swap_queue = retained_queue_budget(16);
        let disk_queue = retained_queue_budget(16);
        let swap_job = (
            pixels.clone(),
            swap_queue.try_reserve(pixels.capacity_bytes()).unwrap(),
        );
        let disk_job = (
            pixels.clone(),
            disk_queue.try_reserve(pixels.capacity_bytes()).unwrap(),
        );
        assert_eq!(root.used(), 16);
        assert!(swap_queue.try_reserve(1).is_err());
        assert!(disk_queue.try_reserve(1).is_err());
        drop(pixels);
        drop(swap_job);
        assert_eq!(swap_queue.used(), 0);
        assert_eq!(root.used(), 16);
        drop(disk_job);
        assert_eq!(disk_queue.used(), 0);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn viewer_gpu_caps_share_parent_and_preserve_local_limits() {
        let cli = Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "3"]).unwrap();
        let budgets = gpu_budget::GpuBudgetSet::from_mb(cli.gpu_memory_mb);
        let raster = budgets.shared().unwrap();
        let model = budgets.shared().unwrap();
        let held = raster.try_reserve(2 * 1024 * 1024).unwrap();
        assert!(model.try_reserve(2 * 1024 * 1024).is_err());
        let remaining = model.try_reserve(1024 * 1024).unwrap();
        drop(held);
        assert!(raster.try_reserve(2 * 1024 * 1024).is_ok());
        drop(remaining);
        let zero = gpu_budget::GpuBudgetSet::from_mb(Some(0));
        assert!(zero.shared().unwrap().try_reserve(1).is_err());
        assert!(Cli::try_parse_from(["rrrah", "--gpu-memory-mb", "-1"]).is_err());
    }
}

#[cfg(test)]
mod raw_gpu_cli_tests {
    use super::*;
    #[test]
    fn removed_per_kind_gpu_flags_are_rejected() {
        for flag in ["--raw-gpu-mb", "--raster-gpu-mb", "--model-gpu-mb"] {
            assert!(Cli::try_parse_from(["rrrah", flag, "1"]).is_err(), "{flag}");
        }
    }
}

#[cfg(test)]
mod raw_swap_admission_tests {
    use super::*;
    fn qualify(gpu: Option<&navigation_metal_readback::GpuReadback>) {
        let root = rrrah_core::MemoryBudget::new(512 * 1024 * 1024);
        let mut request =
            DecodeRequest::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3"));
        request.memory_budget = Some(root.clone());
        let original = NativeRawDecoder.decode(&request).unwrap().mosaic;
        let metadata = original.metadata.clone();
        let weight = original.pixels.capacity_bytes();
        let digest = |mosaic: &rrrah_core::DecodedMosaic| {
            let mut h = blake3::Hasher::new();
            for &value in mosaic.pixels.iter() {
                h.update(&value.to_le_bytes());
            }
            h.finalize()
        };
        let expected = digest(&original);
        let reference = gpu.map(|g| {
            (
                g.render(&original, [64, 64]).pixels,
                g.render_raw_half(&original, [63, 65]),
            )
        });
        let recipe = NativeRawDecoder.mosaic_recipe(&request).unwrap();
        let fingerprint = SourceFingerprint::from_path(&request.path).unwrap();
        let key = CacheKey::for_mosaic_recipe(&fingerprint, 0, recipe);
        let visible = CacheKey::for_mosaic_recipe(
            &SourceFingerprint {
                sampled_blake3: [7; 32],
                ..fingerprint
            },
            0,
            recipe,
        );
        assert_ne!(key, visible);
        let directory = tempfile::tempdir().unwrap();
        let disk = DiskMosaicCache::with_max_bytes(directory.path().join("persistent"), root.limit());
        let mut ram = MosaicRamCache::with_limits(rrrah_cache::CacheLimits {
            max_bytes: weight * 2,
            max_entries: Some(2),
            ttl: None,
        });
        ram.enable_swap(
            rrrah_cache::MosaicSwapCache::new_with_budgets(
                directory.path(),
                rrrah_cache::MosaicSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(root.limit()),
                    queue_bytes: weight,
                    queue_count: 1,
                    restore_bytes: root.limit(),
                },
                retained_queue_budget(weight),
                root.child(root.limit()),
            )
            .unwrap(),
        );
        assert!(ram.insert_visible(visible, original.clone()));
        ram.swap().unwrap().enqueue(key, original);
        ram.swap().unwrap().wait_idle().unwrap();
        let retained = root.used();
        let gate = Arc::new(DecodeGate::new());
        for free in [0, 1] {
            let ticket = gate.request_foreground();
            let epoch = gate.speculative_generation();
            let generation = epoch.load(Ordering::Acquire);
            request.cancellation = Some(GenerationToken::new(epoch.clone(), generation));
            let pressure = root.try_reserve(root.available_bytes() - free).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let (mut returned, result) = thread::scope(|scope| {
                let r = &request;
                let disk = &disk;
                let gate = &gate;
                let worker = scope.spawn(move || {
                    let result = preload_raw_with_lease(r, disk, &mut ram, None, generation, gate);
                    tx.send(()).unwrap();
                    (ram, result)
                });
                let early = rx.recv_timeout(Duration::from_secs(3)).is_ok();
                epoch.fetch_add(1, Ordering::AcqRel);
                drop(ticket);
                let returned = worker.join().unwrap();
                assert!(
                    early,
                    "cached RAW restore pressure entered/waited for the busy native decode gate"
                );
                returned
            });
            let (admitted, lease) = result.unwrap();
            assert!(!admitted);
            assert!(lease.is_none());
            drop(pressure);
            assert_eq!(root.used(), retained);
            assert_eq!(returned.visible(), Some(visible));
            assert_eq!(returned.len(), 1);
            assert_eq!(returned.swap().unwrap().stats().reads, 0);
            assert_eq!(returned.swap().unwrap().stats().errors, 0);
            let owner = returned.get_resident(&visible).unwrap();
            assert_eq!(owner.metadata, metadata);
            drop(owner);
            ram = returned;
        }
        let ticket = gate.request_foreground();
        let epoch = gate.speculative_generation();
        let generation = epoch.load(Ordering::Acquire);
        request.cancellation = Some(GenerationToken::new(epoch, generation));
        let (admitted, lease) =
            preload_raw_with_lease(&request, &disk, &mut ram, None, generation, &gate).unwrap();
        assert!(admitted);
        let lease = lease.unwrap();
        assert_eq!(lease.metadata, metadata);
        assert_eq!(digest(&lease), expected);
        assert_eq!(ram.visible(), Some(visible));
        assert_eq!(ram.swap().unwrap().stats().reads, 1);
        if let (Some(g), Some((sdr, hdr))) = (gpu, reference.as_ref()) {
            assert_eq!(g.render(&lease, [64, 64]).pixels, *sdr);
            assert_eq!(g.render_raw_half(&lease, [63, 65]), *hdr);
        }
        let pressure = root.try_reserve(root.available_bytes()).unwrap();
        let (admitted, warm) =
            preload_raw_with_lease(&request, &disk, &mut ram, None, generation, &gate).unwrap();
        assert!(admitted);
        let warm = warm.unwrap();
        assert!(warm.pixels.ptr_eq(&lease.pixels));
        drop(warm);
        drop(pressure);
        drop(ticket);
        let mut hardcap = MosaicRamCache::new(weight * 2);
        hardcap.enable_swap(
            rrrah_cache::MosaicSwapCache::new_with_budgets(
                directory.path(),
                rrrah_cache::MosaicSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(root.limit()),
                    queue_bytes: weight,
                    queue_count: 1,
                    restore_bytes: 1,
                },
                retained_queue_budget(weight),
                root.child(1),
            )
            .unwrap(),
        );
        hardcap.swap().unwrap().enqueue(key, (*lease).clone());
        hardcap.swap().unwrap().wait_idle().unwrap();
        assert_eq!(hardcap.swap().unwrap().stats().writes, 1);
        let (admitted, fallback) =
            preload_raw_with_lease(&request, &disk, &mut hardcap, None, generation, &gate).unwrap();
        assert!(admitted);
        let fallback = fallback.unwrap();
        assert!(!fallback.pixels.ptr_eq(&lease.pixels));
        assert_eq!(digest(&fallback), expected);
        assert_eq!(fallback.metadata, metadata);
        assert_eq!(hardcap.swap().unwrap().stats().reads, 0);
        assert_eq!(hardcap.swap().unwrap().stats().errors, 0);
        let samples = lease.pixels.len();
        drop(fallback);
        drop(hardcap);
        drop(lease);
        ram.swap().unwrap().wait_idle().unwrap();
        drop(ram);
        assert_eq!(root.used(), 0);
        eprintln!(
            "original CR3: samples={samples}; full/one-byte-free pressure bypasses busy foreground gate; retry bypasses busy gate; sensor digest/metadata{} exact; final=0",
            if gpu.is_some() { " and SDR/HDR" } else { "" }
        );
    }
    #[test]
    #[ignore = "manual original CR3 cached-restore memory refusal and busy-decode-gate retry"]
    fn real_raw_restore_pressure_bypasses_busy_decode_gate() {
        qualify(None);
    }
    #[test]
    #[ignore = "manual original CR3 cached-restore pressure/busy gate and actual Metal SDR/HDR"]
    fn real_raw_restore_pressure_bypasses_busy_decode_gate_metal() {
        let gpu = navigation_metal_readback::qualification_gpu().expect("required Metal");
        qualify(Some(&gpu));
    }
}

#[cfg(test)]
mod raster_swap_admission_tests {
    use super::*;
    fn qualify(gpu: Option<&navigation_metal_readback::GpuReadback>) {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        for (name, pq, hlg) in [
            ("pattern.profiled.png", None, None),
            ("associated-emission-rec709.exr", None, None),
            ("png-narrow-pq-chromatic-alpha-16.png", Some(100.), None),
            ("avif-hlg10-color-svt.avif", None, Some((100., 1000., 1.2))),
        ] {
            let root = rrrah_core::MemoryBudget::new(1024 * 1024);
            let directory = tempfile::tempdir().unwrap();
            let mut request = DecodeRequest::new(fixtures.join(name));
            request.memory_budget = Some(root.clone());
            request.pq_reference_white_nits = pq;
            request.hlg_display = hlg;
            let (original, assumed) = load_raster_for_display_typed(&request, None).unwrap();
            let weight = original.capacity_bytes();
            let mut expected = Vec::new();
            rrrah_cache::write_raster_payload(&mut expected, &original).unwrap();
            let view = rrrah_gpu::ViewParameters {
                viewport: [64., 64.],
                ..Default::default()
            };
            let reference = gpu.map(|g| {
                (
                    g.render_raster(&original, view, [64, 64]).pixels,
                    g.render_raster_half(&original, view, [63, 65]),
                )
            });
            let mut key = raster_display_key(&request, None).unwrap();
            key.6 = assumed;
            let config = rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits::bytes(weight + 65536),
                queue_bytes: weight,
                queue_count: 1,
                restore_bytes: root.limit(),
            };
            let mut cache = raster_cache_with_swap(
                Some(directory.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: weight * 2,
                    max_entries: Some(2),
                    ttl: None,
                },
                Some(config),
                Some(&root),
            );
            cache.swap().unwrap().enqueue(key.clone(), original);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), 0);
            let mut visible = key.clone();
            visible.0 = PathBuf::from("protected-visible");
            assert!(cache.insert_visible(
                visible.clone(),
                load_raster_for_display_typed(&request, None).unwrap().0
            ));
            let retained = root.used();
            for free in [0, 1] {
                let pressure = root.try_reserve(root.available_bytes() - free).unwrap();
                let error = load_cached_raster_mode_resolving_key_policy(
                    &request,
                    || Some(key.clone()),
                    &mut cache,
                    false,
                    true,
                    true,
                    || {
                        panic!(
                            "{name}: restore refusal must not call native/color decode or wait for its gate"
                        )
                    },
                )
                .unwrap_err();
                assert_eq!(
                    error.to_string(),
                    "raster prefetch skipped: swap restore memory admission refused"
                );
                assert_eq!(cache.len(), 1);
                assert_eq!(cache.swap().unwrap().stats().reads, 0);
                assert_eq!(cache.swap().unwrap().stats().errors, 0);
                drop(pressure);
                assert_eq!(root.used(), retained);
            }
            let (restored, actual_assumed) = load_cached_raster_mode_resolving_key_policy(
                &request,
                || Some(key.clone()),
                &mut cache,
                false,
                true,
                true,
                || panic!("{name}: retry must restore the original swap object"),
            )
            .unwrap();
            assert_eq!(actual_assumed, assumed);
            assert_eq!(cache.len(), 2);
            let mut actual = Vec::new();
            rrrah_cache::write_raster_payload(&mut actual, &restored).unwrap();
            assert_eq!(actual, expected);
            if let (Some(g), Some((sdr, hdr))) = (gpu, reference.as_ref()) {
                assert_eq!(g.render_raster(&restored, view, [64, 64]).pixels, *sdr);
                assert_eq!(g.render_raster_half(&restored, view, [63, 65]), *hdr);
            }
            let protected = load_cached_raster_mode_resolving_key_policy(
                &request,
                || Some(visible),
                &mut cache,
                true,
                false,
                false,
                || panic!("visible RAM owner was lost"),
            )
            .unwrap();
            drop(protected);
            let parent = directory.path().join("hardcap");
            let mut hardcap = raster_cache_with_swap(
                Some(&parent),
                false,
                rrrah_cache::CacheLimits::bytes(weight * 2),
                Some(rrrah_cache::ImageSwapConfig {
                    restore_bytes: 1,
                    ..config
                }),
                Some(&root),
            );
            hardcap.swap().unwrap().enqueue(key.clone(), restored.clone());
            hardcap.swap().unwrap().wait_idle().unwrap();
            assert_eq!(hardcap.swap().unwrap().stats().writes, 1);
            let calls = std::cell::Cell::new(0);
            let fallback = load_cached_raster_mode_resolving_key_policy(
                &request,
                || Some(key.clone()),
                &mut hardcap,
                false,
                true,
                true,
                || {
                    calls.set(calls.get() + 1);
                    load_raster_for_display_typed(&request, None)
                },
            )
            .unwrap();
            assert_eq!(calls.get(), 1);
            assert_eq!(hardcap.swap().unwrap().stats().errors, 0);
            assert_eq!(hardcap.swap().unwrap().stats().reads, 0);
            assert!(hardcap.swap().unwrap().minimum_restore_weight(&key).is_some());
            drop(fallback);
            drop(hardcap);
            drop(restored);
            drop(cache);
            assert_eq!(root.used(), 0);
            eprintln!(
                "{name}: transient swap refusal skips native/color decode; visible owner retained; retry exact payload{}; hard-cap native fallback; final=0",
                if gpu.is_some() { " and SDR/HDR" } else { "" }
            );
        }
    }
    #[test]
    fn transient_raster_swap_pressure_skips_decode_and_retries() {
        qualify(None);
    }
    #[test]
    #[ignore = "actual Metal raster prefetch pressure/refusal/retry and exact SDR/HDR"]
    fn transient_raster_swap_pressure_skips_decode_and_retries_metal() {
        let gpu = navigation_metal_readback::qualification_gpu().expect("required Metal");
        qualify(Some(&gpu));
    }
}

#[cfg(test)]
mod model_swap_admission_tests {
    use super::*;
    use rrrah_cache::SwapPayload;
    fn qualify(gpu: Option<&navigation_metal_readback::GpuReadback>) {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models");
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            let root = rrrah_core::MemoryBudget::new(128 * 1024);
            let directory = tempfile::tempdir().unwrap();
            let mut selected = DecodeRequest::new(fixtures.join(name));
            selected.memory_budget = Some(root.clone());
            let mut far = selected.clone();
            far.path = directory.path().join(name);
            std::fs::copy(&selected.path, &far.path).unwrap();
            let original = rrrah_decode::decode_model(&far).unwrap();
            let weight = original.capacity_bytes();
            let triangles = original.triangles().collect::<Vec<_>>();
            let reference = gpu.map(|gpu| {
                let frame = gpu.render_model(&triangles, [64, 64], 0.4, -0.2);
                assert!(
                    frame
                        .pixels
                        .chunks_exact(4)
                        .any(|pixel| pixel != &frame.pixels[..4]),
                    "{name}: nonempty rendered model required"
                );
                (
                    frame.pixels,
                    gpu.render_model_half(&triangles, [63, 65], 0.4, -0.2),
                )
            });
            let mut expected = Vec::new();
            model_swap::ModelPayload(original.clone())
                .write_payload(&mut expected)
                .unwrap();
            let mut cache = model_cache_with_swap(
                Some(directory.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: weight * 2,
                    max_entries: Some(2),
                    ttl: None,
                },
                Some(rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(16 * 1024),
                    queue_bytes: weight,
                    queue_count: 1,
                    restore_bytes: root.limit(),
                }),
                Some(&root),
            );
            let key = model_display_key(&far).unwrap();
            cache
                .swap
                .as_ref()
                .unwrap()
                .enqueue(key.clone(), model_swap::ModelPayload(original));
            cache.swap.as_ref().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), 0);
            drop(
                cache
                    .load(&selected, true, || {
                        rrrah_decode::decode_model(&selected).map_err(ModelLoadError::Decode)
                    })
                    .unwrap(),
            );
            let visible = cache.visible.clone();
            let retained = root.used();
            assert!(retained > 0);
            for free in [0, 1] {
                let pressure = root.try_reserve(root.available_bytes() - free).unwrap();
                let error=cache.load_with_cancel_resolving_key_mode(||Some(key.clone()),false,true,
                    ||panic!("{name}: restore memory refusal must not enter native decode or wait for its gate"),||false).unwrap_err();
                assert_eq!(
                    error,
                    "model prefetch skipped: swap restore memory admission refused"
                );
                assert_eq!(cache.visible, visible);
                assert_eq!(cache.entries.len(), 1);
                assert_eq!(cache.swap.as_ref().unwrap().stats().reads, 0);
                assert_eq!(cache.swap.as_ref().unwrap().stats().errors, 0);
                drop(pressure);
                assert_eq!(root.used(), retained);
            }
            let restored = cache
                .load_with_cancel_resolving_key_mode(
                    || Some(key.clone()),
                    false,
                    true,
                    || panic!("{name}: retry must restore the retained swap object"),
                    || false,
                )
                .unwrap();
            assert_eq!(cache.visible, visible);
            assert_eq!(cache.entries.len(), 2);
            assert_eq!(cache.swap.as_ref().unwrap().stats().reads, 1);
            let mut actual = Vec::new();
            model_swap::ModelPayload(restored.clone())
                .write_payload(&mut actual)
                .unwrap();
            assert_eq!(actual, expected);
            if let (Some(gpu), Some((sdr, hdr))) = (gpu, reference.as_ref()) {
                let triangles = restored.triangles().collect::<Vec<_>>();
                assert_eq!(gpu.render_model(&triangles, [64, 64], 0.4, -0.2).pixels, *sdr);
                assert_eq!(gpu.render_model_half(&triangles, [63, 65], 0.4, -0.2), *hdr);
            }
            // A genuinely too-small configured restore cap may still fall back
            // to native decoding when the shared root itself has headroom.
            let parent = directory.path().join("hardcap");
            let mut hardcap = model_cache_with_swap(
                Some(&parent),
                false,
                rrrah_cache::CacheLimits::bytes(weight * 2),
                Some(rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(16 * 1024),
                    queue_bytes: restored.capacity_bytes(),
                    queue_count: 1,
                    restore_bytes: 1,
                }),
                Some(&root),
            );
            hardcap
                .swap
                .as_ref()
                .unwrap()
                .enqueue(key.clone(), model_swap::ModelPayload(restored.clone()));
            hardcap.swap.as_ref().unwrap().wait_idle().unwrap();
            assert_eq!(hardcap.swap.as_ref().unwrap().stats().writes, 1);
            assert!(
                hardcap
                    .swap
                    .as_ref()
                    .unwrap()
                    .minimum_restore_weight(&key)
                    .unwrap()
                    > 1
            );
            let calls = std::cell::Cell::new(0);
            let fallback = hardcap
                .load_with_cancel_resolving_key_mode(
                    || Some(key.clone()),
                    false,
                    true,
                    || {
                        calls.set(calls.get() + 1);
                        rrrah_decode::decode_model(&far).map_err(ModelLoadError::Decode)
                    },
                    || false,
                )
                .unwrap();
            assert_eq!(calls.get(), 1);
            assert_eq!(hardcap.swap.as_ref().unwrap().stats().reads, 0);
            assert_eq!(hardcap.swap.as_ref().unwrap().stats().errors, 0);
            let mut bytes = Vec::new();
            model_swap::ModelPayload(fallback.clone())
                .write_payload(&mut bytes)
                .unwrap();
            assert_eq!(bytes, expected);
            drop(fallback);
            drop(hardcap);
            drop(restored);
            drop(cache);
            assert_eq!(root.used(), 0);
            eprintln!(
                "{name}: full/one-byte-free pressure skips native fallback; visible pin/swap key retained; retry exact payload{}; final=0",
                if gpu.is_some() { " and SDR/HDR" } else { "" }
            );
        }
    }
    #[test]
    fn transient_model_swap_pressure_skips_speculative_decode_and_retries() {
        qualify(None);
    }
    #[test]
    #[ignore = "actual Metal model prefetch pressure/refusal/retry and exact SDR/HDR"]
    fn transient_model_swap_pressure_skips_speculative_decode_and_retries_metal() {
        let gpu = navigation_metal_readback::qualification_gpu().expect("required Metal");
        eprintln!("model swap admission adapter: {}", gpu.adapter_name());
        qualify(Some(&gpu));
    }
}

#[cfg(test)]
mod managed_model_ttl_tests {
    use super::*;
    #[test]
    fn disabled_ttl_waits_for_request_without_maintenance() {
        let (tx, rx) = bounded(1);
        let worker = thread::spawn(move || {
            receive_with_maintenance(&rx, None, || panic!("disabled TTL must not run maintenance"))
        });
        tx.send(7).unwrap();
        assert_eq!(worker.join().unwrap().unwrap(), 7);
        let (tx, rx) = bounded::<()>(1);
        drop(tx);
        assert!(
            receive_with_maintenance(&rx, None, || {
                panic!("disconnected queue must not run maintenance")
            })
            .is_err()
        );
    }

    #[test]
    fn idle_receive_expires_managed_model_and_accepts_next_request() {
        let request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/models/off-attributes-binary.off"),
        );
        let root = rrrah_core::MemoryBudget::new(128 * 1024);
        let mut request = request;
        request.memory_budget = Some(root.clone());
        let model = rrrah_decode::decode_model(&request).unwrap();
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: root.limit(),
            max_entries: Some(1),
            ttl: Some(Duration::ZERO),
        });
        drop(cache.load(&request, false, || Ok(model.clone())).unwrap());
        drop(model);
        assert!(root.used() > 0);
        let (tx, rx) = bounded(1);
        let mut ticks = 0;
        let received = receive_with_maintenance(&rx, Some(Duration::from_millis(1)), || {
            ticks += 1;
            cache.spill_expired();
            assert!(cache.entries.is_empty());
            assert_eq!(root.used(), 0);
            tx.try_send(42).unwrap();
        })
        .unwrap();
        assert_eq!(received, 42);
        assert_eq!(ticks, 1);
        tx.try_send(43).unwrap();
        assert_eq!(
            receive_with_maintenance(&rx, Some(Duration::from_millis(1)), || {
                panic!("ready foreground work must precede maintenance")
            })
            .unwrap(),
            43
        );
        drop(tx);
        assert!(
            receive_with_maintenance(&rx, Some(Duration::from_millis(1)), || {
                panic!("disconnected worker must terminate")
            })
            .is_err()
        );
    }

    #[test]
    fn expired_model_entry_preserves_visible_and_external_geometry_owners() {
        let request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/models/off-attributes-binary.off"),
        );
        let model = rrrah_decode::decode_model(&request).unwrap();
        let bytes = model.capacity_bytes();
        let budget = rrrah_core::MemoryBudget::new(bytes);
        let model = model.try_manage(&budget).unwrap();
        let held = model.clone();
        let mut cache = ModelDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: bytes,
            max_entries: Some(1),
            ttl: Some(Duration::ZERO),
        });
        let loaded = cache.load(&request, true, || Ok(model.clone())).unwrap();
        drop(model);
        drop(loaded);
        let key = cache.visible.clone().unwrap();
        assert!(cache.entries.get(&key).is_none());
        assert!(!cache.release_lru_unpinned());
        assert_eq!(budget.used(), bytes);
        cache.visible = None;
        cache.entries.unpin(&key);
        assert!(cache.release_lru_unpinned());
        assert_eq!(cache.entries.len(), 0);
        assert_eq!(budget.used(), bytes);
        assert_eq!(held.triangle_count(), 1);
        drop(cache);
        assert_eq!(budget.used(), bytes);
        drop(held);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod raster_swap_viewer_tests {
    use super::*;
    #[test]
    fn cancelled_loads_skip_lazy_key_resolution_and_decode() {
        let mut models = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(4096));
        assert!(
            models
                .load_with_cancel_resolving_key(
                    || panic!("cancelled model fingerprint"),
                    false,
                    || panic!("cancelled model decode"),
                    || true
                )
                .is_err()
        );
        let mut rasters = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(4096));
        let mut request = DecodeRequest::new("missing.png");
        request.cancellation = Some(GenerationToken::new(Arc::new(AtomicU64::new(2)), 1));
        assert!(
            load_cached_raster_mode_resolving_key(
                &request,
                || panic!("cancelled raster fingerprint"),
                &mut rasters,
                false,
                true,
                || panic!("cancelled raster decode")
            )
            .is_err()
        );
        assert!(models.entries.is_empty());
        assert!(rasters.is_empty());
    }
    #[test]
    fn wal_prefetch_replaces_palette_identity_while_old_lease_stays_immutable() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("textures")).unwrap();
        std::fs::create_dir(directory.path().join("pics")).unwrap();
        let path = directory.path().join("textures/grid.wal");
        let palette = directory.path().join("pics/colormap.pcx");
        std::fs::write(
            &path,
            include_bytes!("../../../tests/fixtures/raster/palette-grid.wal"),
        )
        .unwrap();
        let mut pcx = include_bytes!("../../../tests/fixtures/raster/wal-colormap.pcx").to_vec();
        std::fs::write(&palette, &pcx).unwrap();
        let time = std::fs::metadata(&palette).unwrap().modified().unwrap();
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(root.clone());
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 1024 * 1024,
            max_entries: Some(4),
            ttl: None,
        });
        let gate = Arc::new(DecodeGate::new());
        let (first, _, old_lease) = preload_raster_with_lease(&request, None, &mut cache, &gate).unwrap();
        let old_lease = old_lease.expect("old neighbour retained");
        let offset = pcx.len() - 768;
        pcx[offset..offset + 3].copy_from_slice(&[0, 255, 0]);
        std::fs::write(&palette, pcx).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&palette)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(time))
            .unwrap();
        let (second, _, new_lease) = preload_raster_with_lease(&request, None, &mut cache, &gate).unwrap();
        let new_lease = new_lease.expect("new neighbour retained");
        let rrrah_core::RasterPixels::Rgba32Float(old) = first.pixels() else {
            panic!()
        };
        let rrrah_core::RasterPixels::Rgba32Float(new) = second.pixels() else {
            panic!()
        };
        assert_eq!(&old[..4], &[0., 0., 0., 1.]);
        assert_eq!(&new[..4], &[0., 1., 0., 1.]);
        let generation = Arc::new(AtomicU64::new(1));
        request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
        let (stop, stopped) = std::sync::mpsc::channel();
        let watchdog = thread::spawn(move || {
            if stopped.recv_timeout(Duration::from_secs(5)).is_err() {
                generation.store(2, Ordering::Release);
            }
        });
        let ticket = gate.request_foreground();
        // A current prefetch hit must bypass a blocked decode gate.
        let (hit, _, lease) = preload_raster_with_lease(&request, None, &mut cache, &gate).unwrap();
        assert!(lease.is_some());
        let rrrah_core::RasterPixels::Rgba32Float(values) = hit.pixels() else {
            panic!()
        };
        assert_eq!(&values[..4], &[0., 1., 0., 1.]);
        let _ = stop.send(());
        watchdog.join().unwrap();
        drop(ticket);
        drop(hit);
        drop(lease);
        drop(first);
        drop(second);
        drop(cache);
        assert!(root.used() > 0, "neighbour leases retain pixel credits");
        drop(old_lease);
        drop(new_lease);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn raster_fingerprint_cancel_covers_source_and_external_palette_without_key_changes() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("textures")).unwrap();
        std::fs::create_dir(directory.path().join("pics")).unwrap();
        let path = directory.path().join("textures/grid.wal");
        let palette = directory.path().join("pics/colormap.pcx");
        std::fs::write(
            &path,
            include_bytes!("../../../tests/fixtures/raster/palette-grid.wal"),
        )
        .unwrap();
        std::fs::write(
            &palette,
            include_bytes!("../../../tests/fixtures/raster/wal-colormap.pcx"),
        )
        .unwrap();
        let mut request = DecodeRequest::new(&path);
        let mut expected = SourceFingerprint::from_path(&path).unwrap();
        let dependency = SourceFingerprint::from_path(&palette).unwrap();
        let mut hash = blake3::Hasher::new();
        hash.update(b"rrrah/raster-source-dependencies/v1\0");
        hash.update(&expected.sampled_blake3);
        hash.update(&dependency.file_size.to_le_bytes());
        hash.update(&dependency.modified_ns.to_le_bytes());
        hash.update(&dependency.sampled_blake3);
        expected.sampled_blake3 = *hash.finalize().as_bytes();
        let mut checkpoints = 0;
        assert_eq!(
            raster_cache_source_fingerprint_with_cancel(&request, || {
                checkpoints += 1;
                false
            }),
            Some(expected.clone())
        );
        for stop in 1..=checkpoints {
            let mut calls = 0;
            assert!(
                raster_cache_source_fingerprint_with_cancel(&request, || {
                    calls += 1;
                    calls == stop
                })
                .is_none(),
                "stop={stop}"
            );
            assert_eq!(calls, stop);
        }
        let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
        request.cancellation = Some(GenerationToken::new(generation.clone(), 0));
        assert_eq!(raster_cache_source_fingerprint(&request), Some(expected));
        generation.store(1, Ordering::Release);
        assert!(raster_display_key(&request, None).is_none());
        // Cancelling/retrying identity never mutates the source or its dependency.
        request.cancellation = None;
        assert!(raster_display_key(&request, None).is_some());
    }

    #[test]
    fn recognized_raster_with_wal_suffix_has_no_palette_cache_dependency() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("textures")).unwrap();
        std::fs::create_dir(directory.path().join("pics")).unwrap();
        let path = directory.path().join("textures/fake.wal");
        let palette = directory.path().join("pics/colormap.pcx");
        std::fs::write(
            &path,
            include_bytes!("../../../tests/fixtures/raster/pattern.png"),
        )
        .unwrap();
        let request = DecodeRequest::new(&path);
        let original = raster_display_key(&request, None).unwrap();
        assert_eq!(
            original.3,
            SourceFingerprint::from_path(&path).unwrap().sampled_blake3
        );
        std::fs::write(&palette, b"unrelated palette").unwrap();
        assert_eq!(raster_display_key(&request, None).unwrap(), original);
        std::fs::remove_file(&palette).unwrap();
        assert_eq!(raster_display_key(&request, None).unwrap(), original);
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let mut request = request;
        request.memory_budget = Some(root.clone());
        load_cached_raster_for_display(&request, None, &mut cache).unwrap();
        load_cached_raster_with(&request, None, &mut cache, || {
            panic!("recognized PNG must hit RAM")
        })
        .unwrap();
        drop(cache);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn wal_palette_change_invalidates_ram_and_swap_without_changing_wal() {
        qualify_wal_palette_change(None);
    }

    #[test]
    #[ignore = "actual Metal SDR/half-float external WAL palette replacement verification"]
    fn wal_palette_change_ram_swap_and_metal() {
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual Metal required");
        eprintln!("WAL_PALETTE_METAL adapter={}", gpu.adapter_name());
        qualify_wal_palette_change(Some(&gpu));
    }

    fn qualify_wal_palette_change(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        for spilled in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            std::fs::create_dir(directory.path().join("textures")).unwrap();
            std::fs::create_dir(directory.path().join("pics")).unwrap();
            let path = directory.path().join("textures/grid.wal");
            let palette = directory.path().join("pics/colormap.pcx");
            std::fs::write(
                &path,
                include_bytes!("../../../tests/fixtures/raster/palette-grid.wal"),
            )
            .unwrap();
            let mut pcx = include_bytes!("../../../tests/fixtures/raster/wal-colormap.pcx").to_vec();
            std::fs::write(&palette, &pcx).unwrap();
            let palette_time = std::fs::metadata(&palette).unwrap().modified().unwrap();
            let old_palette = SourceFingerprint::from_path(&palette).unwrap();
            let wal = SourceFingerprint::from_path(&path).unwrap();
            let root = rrrah_cache::MemoryBudget::new(8 * 1024 * 1024);
            let mut cache = raster_cache_with_swap(
                Some(directory.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: 1024 * 1024,
                    max_entries: Some(1),
                    ttl: None,
                },
                Some(rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(1024 * 1024),
                    queue_bytes: 1024 * 1024,
                    queue_count: 4,
                    restore_bytes: 1024 * 1024,
                }),
                Some(&root),
            );
            let mut request = DecodeRequest::new(&path);
            request.memory_budget = Some(root.clone());
            let (first, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let old_key = raster_display_key(&request, None).unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(values) = first.pixels() else {
                panic!()
            };
            assert_eq!(&values[..4], &[0., 0., 0., 1.]);
            if spilled {
                let mut other = DecodeRequest::new(
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/pattern.png"),
                );
                other.memory_budget = Some(root.clone());
                load_cached_raster_for_display(&other, None, &mut cache).unwrap();
                cache.swap().unwrap().wait_idle().unwrap();
                assert_eq!(cache.swap().unwrap().stats().writes, 1);
            }
            let at = pcx.len() - 768;
            pcx[at..at + 3].copy_from_slice(&[255, 0, 0]);
            std::fs::write(&palette, &pcx).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&palette)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(palette_time))
                .unwrap();
            let changed = SourceFingerprint::from_path(&palette).unwrap();
            assert_eq!(
                (old_palette.file_size, old_palette.modified_ns),
                (changed.file_size, changed.modified_ns)
            );
            assert_ne!(old_palette.sampled_blake3, changed.sampled_blake3);
            assert_eq!(SourceFingerprint::from_path(&path).unwrap(), wal);
            let calls = std::cell::Cell::new(0);
            let (second, _) = load_cached_raster_with(&request, None, &mut cache, || {
                calls.set(calls.get() + 1);
                load_raster_for_display_typed(&request, None)
            })
            .unwrap();
            assert_eq!(
                calls.get(),
                1,
                "palette change served stale pixels; spilled={spilled}"
            );
            let rrrah_core::RasterPixels::Rgba32Float(values) = second.pixels() else {
                panic!()
            };
            assert_eq!(&values[..4], &[1., 0., 0., 1.]);
            if let Some(gpu) = gpu {
                let original = include_bytes!("../../../tests/fixtures/raster/palette-grid.wal.rgba");
                let wal_bytes = include_bytes!("../../../tests/fixtures/raster/palette-grid.wal");
                let offset = u32::from_le_bytes(wal_bytes[40..44].try_into().unwrap()) as usize;
                let mut changed = original.to_vec();
                for (index, pixel) in changed.chunks_exact_mut(4).enumerate() {
                    if wal_bytes[offset + index] == 0 {
                        pixel.copy_from_slice(&[255, 0, 0, 255]);
                    }
                }
                let view = rrrah_gpu::ViewParameters {
                    viewport: [128., 128.],
                    zoom: 8.,
                    ..Default::default()
                };
                for (actual, oracle) in [(&first, original.as_slice()), (&second, changed.as_slice())] {
                    let raw = rrrah_core::DecodedRaster::new(
                        16,
                        16,
                        rrrah_core::RasterPixels::Rgba8(Arc::new(oracle.to_vec()).into()),
                        rrrah_core::RasterColorSpace::AssumedSrgb,
                    )
                    .unwrap();
                    let expected = rrrah_decode::prepare_raster_for_display(&raw).unwrap();
                    assert_eq!(
                        gpu.render_raster(actual, view, [128, 128]).pixels,
                        gpu.render_raster(&expected, view, [128, 128]).pixels
                    );
                    assert_eq!(
                        gpu.render_raster_half(actual, view, [128, 128]),
                        gpu.render_raster_half(&expected, view, [128, 128])
                    );
                }
            }
            assert_ne!(raster_display_key(&request, None).unwrap(), old_key);
            assert_eq!(
                cache.swap().unwrap().stats().reads,
                0,
                "old palette blob must not be restored"
            );
            cache.swap().unwrap().wait_idle().unwrap();
            std::fs::remove_file(&palette).unwrap();
            assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
            assert_eq!(
                cache.len(),
                1,
                "failed new palette keeps previous valid membership"
            );
            let rrrah_core::RasterPixels::Rgba32Float(values) = first.pixels() else {
                panic!()
            };
            assert_eq!(
                &values[..4],
                &[0., 0., 0., 1.],
                "held previous pixels are immutable"
            );
            drop(first);
            drop(second);
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn decoder_message_cannot_impersonate_protected_count_capacity() {
        let request = DecodeRequest::new("missing-container-source.apng");
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(64));
        let text = "raster prefetch skipped: all count slots are protected";
        let error = load_cached_raster_mode_resolving_key_policy(
            &request,
            || None,
            &mut cache,
            false,
            true,
            false,
            || Err(RasterLoadError::Message(text.into())),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), text);
        assert!(matches!(error, RasterCacheLoadError::Message(_)));
        assert!(cache.is_empty());
    }

    #[test]
    fn protected_count_slots_skip_far_decode_but_keep_hits_and_retry_after_release() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/data");
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
            max_bytes: 1024 * 1024,
            max_entries: Some(2),
            ttl: None,
        });
        let selected = DecodeRequest::new(base.join("apng-16bit-precision.png"));
        load_cached_raster_with(&selected, None, &mut cache, || {
            load_raster_for_display_typed(&selected, None)
        })
        .unwrap();
        let nearest = DecodeRequest::new(base.join("apng-2bit-packed.png"));
        let gate = Arc::new(DecodeGate::new());
        let (_, _, lease) = preload_raster_with_lease(&nearest, None, &mut cache, &gate).unwrap();
        let lease = lease.expect("nearest retained");
        let far = DecodeRequest::new(base.join("apng-1bit-packed.png"));
        let far_key = raster_display_key(&far, None).expect("far source key");
        let error = load_cached_raster_mode_resolving_key_policy(
            &far,
            || Some(far_key.clone()),
            &mut cache,
            false,
            true,
            false,
            || panic!("protected count must skip decode"),
        )
        .unwrap_err();
        assert!(matches!(error, RasterCacheLoadError::ProtectedCount));
        let near_key = raster_display_key(&nearest, None).unwrap();
        load_cached_raster_mode_resolving_key(
            &nearest,
            || Some(near_key),
            &mut cache,
            false,
            true,
            || panic!("cache hit must precede count preflight"),
        )
        .unwrap();
        drop(lease);
        let calls = std::cell::Cell::new(0);
        load_cached_raster_mode_resolving_key(
            &far,
            || Some(far_key),
            &mut cache,
            false,
            true,
            || {
                calls.set(calls.get() + 1);
                load_raster_for_display_typed(&far, None)
            },
        )
        .unwrap();
        assert_eq!(
            calls.get(),
            1,
            "released neighbour makes count admission possible"
        );
    }

    #[test]
    fn count_preflight_keeps_swap_hits_available_when_all_ram_slots_are_protected() {
        let directory = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut cache = raster_cache_with_swap(
            Some(directory.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: 65536,
                max_entries: Some(2),
                ttl: None,
            },
            Some(rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits::bytes(65536),
                queue_bytes: 65536,
                queue_count: 1,
                restore_bytes: 65536,
            }),
            Some(&root),
        );
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/data");
        let request = |name| {
            let mut request = DecodeRequest::new(base.join(name));
            request.memory_budget = Some(root.clone());
            request
        };
        let selected = request("apng-16bit-precision.png");
        load_cached_raster_for_display(&selected, None, &mut cache).unwrap();
        let nearest = request("apng-2bit-packed.png");
        let gate = Arc::new(DecodeGate::new());
        let (_, _, lease) = preload_raster_with_lease(&nearest, None, &mut cache, &gate).unwrap();
        let lease = lease.expect("nearest retained");
        let far = request("apng-1bit-packed.png");
        let (frame, assumed) = load_raster_for_display_typed(&far, None).unwrap();
        let rrrah_core::RasterPixels::Rgba32Float(values) = frame.pixels() else {
            panic!("prepared float")
        };
        let expected: Vec<_> = values.iter().map(|value| value.to_bits()).collect();
        let mut key = raster_display_key(&far, None).unwrap();
        key.6 = assumed;
        cache.swap().unwrap().enqueue(key.clone(), frame);
        cache.swap().unwrap().wait_idle().unwrap();
        let resident = cache.resident_bytes();
        let used = root.used();
        assert!(!cache.can_admit_key_by_count(&key));
        let reads = cache.swap().unwrap().stats().reads;
        let (restored, actual_assumption) = load_cached_raster_mode_resolving_key(
            &far,
            || Some(key),
            &mut cache,
            false,
            true,
            || panic!("swap hit must precede protected-count preflight"),
        )
        .unwrap();
        assert_eq!(actual_assumption, assumed);
        let rrrah_core::RasterPixels::Rgba32Float(values) = restored.pixels() else {
            panic!("restored float")
        };
        assert_eq!(
            values.iter().map(|value| value.to_bits()).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(cache.swap().unwrap().stats().reads, reads + 1);
        assert_eq!((cache.len(), cache.resident_bytes()), (2, resident));
        drop(restored);
        assert_eq!(root.used(), used);
        load_cached_raster_with(&selected, None, &mut cache, || panic!("visible displaced")).unwrap();
        drop(cache);
        assert!(root.used() > 0, "nearest lease still owns managed data");
        drop(lease);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn protected_preloads_return_leases_for_the_loaded_allocation() {
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let gate = Arc::new(DecodeGate::new());
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let mut models = ModelDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        let mut request = DecodeRequest::new(base.join("models/triangle.stl"));
        request.memory_budget = Some(root.clone());
        let (model, lease) = preload_model_with_lease(&request, &mut models, &gate).unwrap();
        let lease = lease.unwrap();
        let (rrrah_decode::DecodedModel::Stl(a), rrrah_decode::DecodedModel::Stl(b)) = (&model, &*lease)
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        drop(model);
        drop(models);
        assert!(root.used() > 0);
        drop(lease);
        assert_eq!(root.used(), 0);
        let mut rasters = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        request.path = base.join("data/apng-16bit-precision.png");
        request.image_index = 1;
        let (frame, assumed, lease) = preload_raster_with_lease(&request, None, &mut rasters, &gate).unwrap();
        assert!(!assumed);
        let lease = lease.unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (frame.pixels(), lease.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        assert_eq!((lease.image_index(), lease.image_count()), (1, 2));
        drop(frame);
        drop(rasters);
        assert_eq!(root.used(), 16);
        drop(lease);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn model_prefetch_priority_survives_count_bytes_and_failed_neighbor() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/models")
                .join(name);
            let weight = rrrah_decode::decode_model(&DecodeRequest::new(&source))
                .unwrap()
                .capacity_bytes();
            for limits in [
                rrrah_cache::CacheLimits {
                    max_bytes: 128 * 1024,
                    max_entries: Some(2),
                    ttl: None,
                },
                rrrah_cache::CacheLimits {
                    max_bytes: weight * 2,
                    max_entries: None,
                    ttl: None,
                },
            ] {
                let root = rrrah_cache::MemoryBudget::new(128 * 1024);
                let dir = tempfile::tempdir().unwrap();
                let mut cache = ModelDisplayCache::new(limits);
                let mut selected = DecodeRequest::new(&source);
                selected.memory_budget = Some(root.clone());
                let model = cache
                    .load(&selected, true, || {
                        rrrah_decode::decode_model(&selected).map_err(ModelLoadError::Decode)
                    })
                    .unwrap();
                drop(model);
                let mut bad = selected.clone();
                bad.path = dir.path().join("corrupt.stl");
                std::fs::write(&bad.path, b"truncated").unwrap();
                assert!(
                    cache
                        .load(&bad, false, || rrrah_decode::decode_model(&bad)
                            .map_err(ModelLoadError::Decode))
                        .is_err()
                );
                assert!(cache.prefetch_lease(&bad).is_none());
                assert_eq!(cache.entries.len(), 1);
                let mut nearest = selected.clone();
                nearest.path = dir.path().join(format!("nearest-{name}"));
                std::fs::copy(&source, &nearest.path).unwrap();
                let model = cache
                    .load(&nearest, false, || {
                        rrrah_decode::decode_model(&nearest).map_err(ModelLoadError::Decode)
                    })
                    .unwrap();
                let protected = cache.prefetch_lease(&nearest).unwrap();
                drop(model);
                let mut farther = selected.clone();
                farther.path = dir.path().join(format!("farther-{name}"));
                std::fs::copy(&source, &farther.path).unwrap();
                let model = cache
                    .load(&farther, false, || {
                        rrrah_decode::decode_model(&farther).map_err(ModelLoadError::Decode)
                    })
                    .unwrap();
                drop(model);
                let hit = cache
                    .load(&nearest, false, || {
                        panic!("farther model displaced protected nearest: {name}")
                    })
                    .unwrap();
                drop(hit);
                assert_eq!(cache.entries.len(), 2);
                drop(protected);
                let model = cache
                    .load(&farther, false, || {
                        rrrah_decode::decode_model(&farther).map_err(ModelLoadError::Decode)
                    })
                    .unwrap();
                drop(model);
                assert!(cache.prefetch_lease(&nearest).is_none());
                drop(cache);
                assert_eq!(root.used(), 0);
            }
        }
    }

    #[test]
    fn nearest_prefetched_raster_survives_count_and_byte_pressure_after_failed_neighbor() {
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_path = bad_dir.path().join("corrupt.png");
        std::fs::write(&bad_path, b"\x89PNG\r\n\x1a\ntruncated").unwrap();
        for limits in [
            rrrah_cache::CacheLimits {
                max_bytes: 1024 * 1024,
                max_entries: Some(2),
                ttl: None,
            },
            rrrah_cache::CacheLimits {
                max_bytes: 80,
                max_entries: None,
                ttl: None,
            },
        ] {
            let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let mut cache = RasterDisplayCache::new(limits);
            let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/data");
            let mut selected = DecodeRequest::new(base.join("apng-16bit-precision.png"));
            selected.memory_budget = Some(root.clone());
            let (visible, _) = load_cached_raster_with(&selected, None, &mut cache, || {
                load_raster_for_display_typed(&selected, None)
            })
            .unwrap();
            drop(visible);
            let mut bad = DecodeRequest::new(&bad_path);
            bad.memory_budget = Some(root.clone());
            assert!(
                load_cached_raster_mode(&bad, None, &mut cache, false, || load_raster_for_display_typed(
                    &bad, None
                ))
                .is_err()
            );
            assert!(retain_prefetched_raster(&bad, None, false, &mut cache).is_none());
            assert_eq!((cache.len(), root.used()), (1, 16));
            let mut nearest = DecodeRequest::new(base.join("apng-2bit-packed.png"));
            nearest.memory_budget = Some(root.clone());
            let (frame, assumed) = load_cached_raster_mode(&nearest, None, &mut cache, false, || {
                load_raster_for_display_typed(&nearest, None)
            })
            .unwrap();
            let protected = retain_prefetched_raster(&nearest, None, assumed, &mut cache).unwrap();
            drop(frame);
            let mut farther = DecodeRequest::new(base.join("apng-4bit-packed.png"));
            farther.memory_budget = Some(root.clone());
            let (frame, _) = load_cached_raster_mode(&farther, None, &mut cache, false, || {
                load_raster_for_display_typed(&farther, None)
            })
            .unwrap();
            drop(frame);
            let (hit, _) = load_cached_raster_mode(&nearest, None, &mut cache, false, || {
                panic!("farther preload evicted protected nearest")
            })
            .unwrap();
            drop(hit);
            assert_eq!(cache.len(), 2);
            drop(protected);
            let (frame, _) = load_cached_raster_mode(&farther, None, &mut cache, false, || {
                load_raster_for_display_typed(&farther, None)
            })
            .unwrap();
            drop(frame);
            assert!(retain_prefetched_raster(&nearest, None, assumed, &mut cache).is_none());
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn apng_selected_frames_expire_and_prefetch_from_swap_without_decode() {
        qualify_apng_selected_frame_ttl(None);
    }

    #[test]
    #[ignore = "manual actual Metal APNG nonzero TTL and decoder-blocked prefetch qualification"]
    fn apng_selected_frame_ttl_prefetch_preserves_metal_sdr_hdr() {
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("APNG viewer TTL adapter: {}", gpu.adapter_name());
        qualify_apng_selected_frame_ttl(Some(&gpu));
        eprintln!(
            "APNG viewer TTL: four distinct frames; nonzero expiry; reverse prefetch under blocked decoder; SDR/HDR exact; final=0"
        );
    }

    #[test]
    fn tiff_selected_pages_loader_cache_and_blocked_prefetch() {
        qualify_tiff_page_loader(None);
    }

    #[test]
    #[ignore = "actual Metal TIFF viewer selected-page cache/TTL/prefetch qualification"]
    fn tiff_selected_pages_loader_cache_and_blocked_prefetch_metal() {
        let gpu = crate::navigation_metal_readback::GpuReadback::new().expect("actual Metal required");
        eprintln!("TIFF viewer pages adapter: {}", gpu.adapter_name());
        qualify_tiff_page_loader(Some(&gpu));
    }

    fn qualify_tiff_page_loader(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        qualify_selected_container_loader(gpu, "tiff-distinct-page-profiles.tif");
    }

    #[test]
    fn ico_cur_selected_images_loader_cache_and_blocked_prefetch() {
        for name in [
            "ico-selected-images.ico",
            "cur-selected-images.cur",
            "cur-selected-dib.cur",
        ] {
            qualify_selected_container_loader(None, name);
        }
    }

    #[test]
    #[ignore = "actual Metal ICO/CUR production loader cache and blocked prefetch"]
    fn ico_cur_selected_images_loader_cache_and_blocked_prefetch_metal() {
        let gpu = crate::navigation_metal_readback::GpuReadback::new().expect("actual Metal required");
        eprintln!("ICO/CUR viewer adapter: {}", gpu.adapter_name());
        for name in [
            "ico-selected-images.ico",
            "cur-selected-images.cur",
            "cur-selected-dib.cur",
        ] {
            qualify_selected_container_loader(Some(&gpu), name);
        }
    }

    #[test]
    #[ignore = "manual 64MiB selected-page swap cancellation after admission and Metal retry"]
    fn selected_page_prefetch_cancel_after_restore_admission_metal() {
        let gpu = crate::navigation_metal_readback::GpuReadback::new().expect("actual Metal required");
        eprintln!(
            "Selected-page admitted cancellation adapter: {}",
            gpu.adapter_name()
        );
        let bytes = 2048u64 * 2048 * 16;
        let root = rrrah_cache::MemoryBudget::new(bytes * 2);
        let dir = tempfile::tempdir().unwrap();
        let mut cache = raster_cache_with_swap(
            Some(dir.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: bytes,
                max_entries: Some(0),
                ttl: None,
            },
            Some(rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits {
                    max_bytes: bytes * 3,
                    max_entries: Some(2),
                    ttl: None,
                },
                queue_bytes: bytes,
                queue_count: 1,
                restore_bytes: bytes,
            }),
            Some(&root),
        );
        let generation = Arc::new(AtomicU64::new(1));
        let mut request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/raster/ico-selected-images.ico"),
        );
        // The source provides a stable key only; these authored transport payloads
        // deliberately avoid decoder work in the blocked foreground-gate scenario.
        request.memory_budget = Some(root.clone());
        for index in [1, 2] {
            request.image_index = index;
            let values = if index == 1 {
                [4., -0.5, 0.25, 1.]
            } else {
                [-0.25, 0.5, 4., 1.]
            };
            let frame = rrrah_core::DecodedRaster::new(
                2048,
                2048,
                rrrah_core::RasterPixels::Rgba32Float(Arc::new(values.repeat(2048 * 2048)).into()),
                rrrah_core::RasterColorSpace::LinearSrgb,
            )
            .unwrap()
            .with_image_selection(index, 3)
            .unwrap()
            .try_manage_pixels(&root)
            .unwrap();
            cache
                .swap()
                .unwrap()
                .enqueue(raster_display_key(&request, None).unwrap(), frame);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), 0);
        }
        let gate = Arc::new(DecodeGate::new());
        let ticket = gate.request_foreground();
        let (stop, stopped) = std::sync::mpsc::channel();
        let watchdog_generation = generation.clone();
        let watchdog = thread::spawn(move || {
            if stopped.recv_timeout(Duration::from_secs(30)).is_err() {
                watchdog_generation.store(3, Ordering::Release);
            }
        });
        request.image_index = 1;
        request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
        let worker_request = request.clone();
        let worker_gate = gate.clone();
        let worker = thread::spawn(move || {
            let result = preload_raster_with_lease(&worker_request, None, &mut cache, &worker_gate);
            (cache, result)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while root.used() < bytes && !worker.is_finished() {
            assert!(
                Instant::now() < deadline,
                "selected-page restore admission not observed"
            );
            thread::yield_now();
        }
        let admitted = root.used() >= bytes;
        generation.store(2, Ordering::Release);
        let (mut cache, result) = worker.join().unwrap();
        assert!(admitted, "must cancel an actually admitted restore");
        assert!(
            result.is_err(),
            "obsolete restored page must not publish a frame or lease"
        );
        assert_eq!(root.used(), 0);
        assert!(cache.is_empty());
        assert_eq!(cache.swap().unwrap().stats().reads, 0);
        request.image_index = 2;
        request.cancellation = Some(GenerationToken::new(generation, 2));
        let (frame, _, lease) = preload_raster_with_lease(&request, None, &mut cache, &gate).unwrap();
        assert!(lease.is_none());
        assert_eq!((frame.image_index(), frame.image_count()), (2, 3));
        let rrrah_core::RasterPixels::Rgba32Float(samples) = frame.pixels() else {
            panic!()
        };
        for pixel in samples.chunks_exact(4) {
            assert_eq!(pixel, &[-0.25, 0.5, 4., 1.]);
        }
        let view = rrrah_gpu::ViewParameters {
            viewport: [128., 96.],
            ..Default::default()
        };
        let reference = rrrah_core::DecodedRaster::new(
            2,
            2,
            rrrah_core::RasterPixels::Rgba32Float(Arc::new([-0.25, 0.5, 4., 1.].repeat(4)).into()),
            rrrah_core::RasterColorSpace::LinearSrgb,
        )
        .unwrap();
        assert_eq!(
            gpu.render_raster(&frame, view, [128, 96]).pixels,
            gpu.render_raster(&reference, view, [128, 96]).pixels
        );
        assert_eq!(
            gpu.render_raster_half(&frame, view, [128, 96]),
            gpu.render_raster_half(&reference, view, [128, 96])
        );
        assert_eq!(
            (
                cache.swap().unwrap().stats().writes,
                cache.swap().unwrap().stats().reads,
                cache.swap().unwrap().stats().errors
            ),
            (2, 1, 0)
        );
        drop(frame);
        drop(ticket);
        drop(cache);
        let _ = stop.send(());
        watchdog.join().unwrap();
        assert_eq!(root.used(), 0);
        eprintln!(
            "Selected-page admitted cancellation: bytes={bytes}; obsolete page1 unpublished; RAM=0; page2 retry payload/SDR/HDR exact; blocked decoder bypassed; final=0"
        );
    }

    fn qualify_selected_container_loader(
        gpu: Option<&crate::navigation_metal_readback::GpuReadback>,
        name: &str,
    ) {
        let tiff = name.starts_with("tiff");
        let max_bytes = if tiff { 96 } else { 192 };
        let queue_bytes = if tiff { 128 } else { 256 };
        let dir = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(64 * 1024);
        let mut cache = raster_cache_with_swap(
            Some(dir.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes,
                max_entries: Some(3),
                ttl: Some(Duration::from_secs(1)),
            },
            Some(rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits {
                    max_bytes: 65536,
                    max_entries: Some(3),
                    ttl: None,
                },
                queue_bytes,
                queue_count: 3,
                restore_bytes: queue_bytes,
            }),
            Some(&root),
        );
        let mut request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/raster")
                .join(name),
        );
        request.memory_budget = Some(root.clone());
        let params = rrrah_gpu::ViewParameters {
            viewport: [128., 96.],
            ..Default::default()
        };
        let mut expected = Vec::new();
        for index in 0..3 {
            request.image_index = index;
            let (frame, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                load_raster_for_display_typed(&request, None)
            })
            .unwrap();
            assert_eq!((frame.image_index(), frame.image_count()), (index, 3));
            let mut payload = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&frame, &mut payload).unwrap();
            expected.push((
                payload,
                gpu.map(|gpu| gpu.render_raster(&frame, params, [128, 96]).pixels),
                gpu.map(|gpu| gpu.render_raster_half(&frame, params, [128, 96])),
            ));
        }
        assert_eq!(cache.len(), 3);
        if gpu.is_some() && tiff {
            assert_eq!(expected[0].1, expected[2].1);
            assert_ne!(expected[0].1, expected[1].1);
        }
        let pressure = root.try_reserve(root.available_bytes()).unwrap();
        for index in [1usize, 2, 0] {
            request.image_index = index;
            let (hit, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                panic!("selected TIFF RAM hit decoded again")
            })
            .unwrap();
            assert_eq!((hit.image_index(), hit.image_count()), (index, 3));
            let mut payload = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&hit, &mut payload).unwrap();
            assert_eq!(payload, expected[index].0);
        }
        drop(pressure);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cache.is_empty() {
            cache.spill_expired();
            assert!(Instant::now() < deadline, "TIFF selected page TTL did not expire");
            thread::sleep(Duration::from_millis(10));
        }
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(root.used(), 0);
        assert!(cache.set_limits_and_spill(rrrah_cache::CacheLimits {
            max_bytes,
            max_entries: Some(0),
            ttl: None
        }));
        let gate = Arc::new(DecodeGate::new());
        let ticket = gate.request_foreground();
        let generation = Arc::new(AtomicU64::new(1));
        request.cancellation = Some(GenerationToken::new(generation.clone(), 0));
        let (stop, stopped) = std::sync::mpsc::channel();
        let watchdog_generation = generation.clone();
        let watchdog = thread::spawn(move || {
            if stopped.recv_timeout(Duration::from_secs(5)).is_err() {
                watchdog_generation.store(2, Ordering::Release);
            }
        });
        let window = gallery::PrefetchWindow { behind: 0, ahead: 2 };
        let mut planned = gallery::neighbour_prefetch_indices(3, 2, gallery::NavDirection::Backward, window);
        planned.extend(gallery::neighbour_prefetch_indices(
            3,
            1,
            gallery::NavDirection::Forward,
            gallery::PrefetchWindow { behind: 0, ahead: 1 },
        ));
        assert_eq!(planned, [1, 0, 2]);
        for &index in &planned {
            request.image_index = index;
            assert!(
                preload_raster_with_lease(&request, None, &mut cache, &gate).is_err(),
                "obsolete selected-page prefetch must refuse before swap or decode"
            );
            assert_eq!(cache.swap().unwrap().stats().reads, 0);
            assert_eq!(root.used(), 0);
            assert!(cache.is_empty());
        }
        request.cancellation = Some(GenerationToken::new(generation, 1));
        eprintln!(
            "Selected container stale prefetch {name}: three obsolete indices refused; swap reads=0; RAM entries=0; shared credit=0; fresh generation retry follows"
        );
        for index in planned {
            request.image_index = index;
            let (frame, _) = preload_raster(&request, None, &mut cache, &gate)
                .expect("TIFF selected-page swap hit must bypass blocked decoder");
            assert_eq!((frame.image_index(), frame.image_count()), (index, 3));
            let mut payload = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&frame, &mut payload).unwrap();
            assert_eq!(payload, expected[index].0);
            if let Some(gpu) = gpu {
                assert_eq!(
                    gpu.render_raster(&frame, params, [128, 96]).pixels,
                    *expected[index].1.as_ref().unwrap()
                );
                assert_eq!(
                    gpu.render_raster_half(&frame, params, [128, 96]),
                    *expected[index].2.as_ref().unwrap()
                );
            }
            drop(frame);
            assert_eq!(root.used(), 0);
        }
        let _ = stop.send(());
        watchdog.join().unwrap();
        drop(ticket);
        eprintln!(
            "Selected container planned prefetch {name}: backward2 -> [1,0]; forward1 -> [2]; swap bypasses blocked decoder; final=0"
        );
        assert_eq!(
            (
                cache.swap().unwrap().stats().writes,
                cache.swap().unwrap().stats().reads,
                cache.swap().unwrap().stats().errors
            ),
            (3, 3, 0)
        );
        drop(cache);
        assert_eq!(root.used(), 0);
        if !tiff && gpu.is_none() {
            eprintln!(
                "ICO/CUR viewer CPU {name}: selected keys; pressure RAM hits; TTL; blocked decoder reverse prefetch; payload exact; final=0"
            );
        } else if !tiff {
            eprintln!(
                "ICO/CUR viewer {name}: selected keys; pressure RAM hits; TTL; blocked decoder reverse prefetch; payload/hotspot/SDR/HDR exact; final=0"
            );
        } else if gpu.is_some() {
            eprintln!(
                "TIFF viewer pages: three independent selected keys; full-pressure RAM hits; nonzero TTL; blocked decoder reverse prefetch; payload and SDR/HDR exact; final=0"
            );
        } else {
            eprintln!(
                "TIFF viewer pages CPU: three selected keys; full-pressure RAM hits; nonzero TTL; blocked decoder reverse prefetch; payload exact; final=0"
            );
        }
    }

    fn qualify_apng_selected_frame_ttl(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        for name in ["apng-16bit-precision.png", "apng-2bit-packed.png"] {
            let dir = tempfile::tempdir().unwrap();
            let root = rrrah_cache::MemoryBudget::new(64 * 1024);
            let mut cache = raster_cache_with_swap(
                Some(dir.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: 128,
                    max_entries: Some(2),
                    ttl: Some(Duration::from_secs(1)),
                },
                Some(rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits {
                        max_bytes: 65536,
                        max_entries: Some(2),
                        ttl: None,
                    },
                    queue_bytes: 128,
                    queue_count: 2,
                    restore_bytes: 128,
                }),
                Some(&root),
            );
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/data")
                    .join(name),
            );
            request.memory_budget = Some(root.clone());
            let params = rrrah_gpu::ViewParameters {
                viewport: [128., 96.],
                ..Default::default()
            };
            let mut expected = Vec::new();
            for index in 0..2 {
                request.image_index = index;
                let (frame, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                    load_raster_for_display_typed(&request, None)
                })
                .unwrap();
                assert_eq!((frame.image_index(), frame.image_count()), (index, 2));
                let mut payload = Vec::new();
                rrrah_cache::SwapPayload::write_payload(&frame, &mut payload).unwrap();
                let sdr = gpu.map(|gpu| gpu.render_raster(&frame, params, [128, 96]).pixels);
                let hdr = gpu.map(|gpu| gpu.render_raster_half(&frame, params, [128, 96]));
                expected.push((payload, sdr, hdr));
            }
            assert_ne!(expected[0].0, expected[1].0);
            assert_eq!(cache.len(), 2);
            assert_eq!(cache.spill_expired(), 0);
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut expired = 0;
            while !cache.is_empty() {
                expired += cache.spill_expired();
                assert!(
                    Instant::now() < deadline,
                    "nonzero TTL did not expire selected frames"
                );
                thread::sleep(Duration::from_millis(10));
            }
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(expired, 2);
            assert_eq!(root.used(), 0);
            assert!(cache.set_limits_and_spill(rrrah_cache::CacheLimits {
                max_bytes: 128,
                max_entries: Some(0),
                ttl: None,
            }));
            let gate = Arc::new(DecodeGate::new());
            let ticket = gate.request_foreground();
            let generation = Arc::new(AtomicU64::new(0));
            request.cancellation = Some(GenerationToken::new(generation.clone(), 0));
            let (stop, stopped) = std::sync::mpsc::channel();
            let watchdog = thread::spawn(move || {
                if stopped.recv_timeout(Duration::from_secs(5)).is_err() {
                    generation.store(1, Ordering::Release);
                }
            });
            for index in [1usize, 0] {
                request.image_index = index;
                let (frame, _) = preload_raster(&request, None, &mut cache, &gate)
                    .expect("APNG swap preload must bypass blocked decoder");
                let mut payload = Vec::new();
                rrrah_cache::SwapPayload::write_payload(&frame, &mut payload).unwrap();
                assert_eq!(payload, expected[index].0);
                if let Some(gpu) = gpu {
                    assert_eq!(
                        gpu.render_raster(&frame, params, [128, 96]).pixels,
                        *expected[index].1.as_ref().unwrap()
                    );
                    assert_eq!(
                        gpu.render_raster_half(&frame, params, [128, 96]),
                        *expected[index].2.as_ref().unwrap()
                    );
                }
                drop(frame);
                assert_eq!(root.used(), 0);
            }
            let _ = stop.send(());
            watchdog.join().unwrap();
            drop(ticket);
            assert_eq!(
                (
                    cache.swap().unwrap().stats().writes,
                    cache.swap().unwrap().stats().reads,
                    cache.swap().unwrap().stats().errors
                ),
                (2, 2, 0)
            );
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    #[ignore = "requires external SD10 source"]
    fn real_x3f_display_ram_hit_and_swap_restore_exact() {
        let source = std::env::var_os("RRRAH_X3F_SOURCE").expect("X3F source");
        let dimensions =
            std::env::var("RRRAH_X3F_EXPECTED_DIMENSIONS").unwrap_or_else(|_| "2267x1513".into());
        let (width, height) = dimensions.split_once('x').unwrap();
        let dimensions = (width.parse::<u32>().unwrap(), height.parse::<u32>().unwrap());
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let cli = Cli::try_parse_from([
            "rrrah",
            "--swap-mb",
            "128",
            "--swap-count",
            "4",
            "--swap-ttl-secs",
            "60",
            "--swap-queue-mb",
            "128",
            "--swap-restore-mb",
            "128",
        ])
        .unwrap();
        let mut cache = raster_cache_with_swap(
            Some(parent.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: root.limit(),
                max_entries: Some(1),
                ttl: None,
            },
            cli.swap_config(),
            Some(&root),
        );
        let mut request = DecodeRequest::new(PathBuf::from(source));
        request.memory_budget = Some(root.clone());
        assert_eq!(
            rrrah_decode::image_source_kind(&request).unwrap(),
            rrrah_decode::ImageSourceKind::Raster
        );
        let (original, assumed) = load_cached_raster_mode(&request, None, &mut cache, false, || {
            load_raster_for_display_typed(&request, None)
        })
        .unwrap();
        assert!(!assumed);
        assert_eq!((original.width(), original.height()), dimensions);
        let mut expected = Vec::new();
        rrrah_cache::SwapPayload::write_payload(&original, &mut expected).unwrap();
        drop(original);
        let (hit, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
            panic!("RAM hit must not decode")
        })
        .unwrap();
        drop(hit);
        assert!(cache.set_limits_and_spill(rrrah_cache::CacheLimits {
            max_bytes: root.limit(),
            max_entries: Some(0),
            ttl: None
        }));
        cache.swap().unwrap().wait_idle().unwrap();
        assert!(cache.is_empty());
        assert_eq!(root.used(), 0);
        assert_eq!(cache.swap().unwrap().stats().writes, 1);
        let (restored, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
            panic!("swap restore must not decode")
        })
        .unwrap();
        let mut actual = Vec::new();
        rrrah_cache::SwapPayload::write_payload(&restored, &mut actual).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(cache.swap().unwrap().stats().reads, 1);
        drop(restored);
        drop(cache);
        assert_eq!(root.used(), 0);
        eprintln!(
            "X3F {dimensions:?} application RAM hit and count-pressure swap roundtrip exact; all leases released"
        );
    }

    #[test]
    fn swap_color_assumptions_cannot_satisfy_strict_request() {
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let cli = cli();
        let mut cache = raster_cache_with_swap(
            Some(parent.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: root.limit(),
                max_entries: Some(1),
                ttl: Some(Duration::ZERO),
            },
            cli.swap_config(),
            Some(&root),
        );
        let mut request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster/pattern.tif"),
        );
        request.memory_budget = Some(root.clone());
        request.assume_untagged_srgb = true;
        let (original, assumed) = load_cached_raster_mode(&request, None, &mut cache, false, || {
            load_raster_for_display_typed(&request, None)
        })
        .unwrap();
        assert!(assumed);
        let mut expected = Vec::new();
        rrrah_cache::SwapPayload::write_payload(&original, &mut expected).unwrap();
        drop(original);
        assert_eq!(cache.spill_expired(), 1);
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(root.used(), 0);
        let mut strict = request.clone();
        strict.assume_untagged_srgb = false;
        let mut loads = 0;
        assert!(
            load_cached_raster_mode(&strict, None, &mut cache, false, || {
                loads += 1;
                load_raster_for_display_typed(&strict, None)
            })
            .is_err()
        );
        assert_eq!(loads, 1);
        assert!(cache.is_empty());
        assert_eq!(root.used(), 0);
        assert_eq!(cache.swap().unwrap().stats().reads, 0);
        let (restored, assumed) = load_cached_raster_mode(&request, None, &mut cache, false, || {
            panic!("strict miss must preserve the other color policy's swap entry")
        })
        .unwrap();
        assert!(assumed);
        let mut actual = Vec::new();
        rrrah_cache::SwapPayload::write_payload(&restored, &mut actual).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(cache.swap().unwrap().stats().reads, 1);
        drop(restored);
        drop(cache);
        assert_eq!(root.used(), 0);
    }

    #[test]
    fn repeated_hdr_ttl_spill_and_restore_preserves_payload_without_decode() {
        qualify_hdr_ttl_viewer_restore(None);
    }

    #[test]
    #[ignore = "requires actual Metal for viewer TTL swap and prefetch readback"]
    fn repeated_hdr_ttl_viewer_prefetch_restore_preserves_metal_frames() {
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual GPU required");
        eprintln!("viewer HDR TTL adapter: {}", gpu.adapter_name());
        qualify_hdr_ttl_viewer_restore(Some(&gpu));
        eprintln!(
            "viewer HDR TTL: 128 restores without decoder fallback plus 2 real preloads under blocked decoder; all Metal frames exact; final=0"
        );
        eprintln!("viewer HDR TTL binary16: 130 finite HDR frames exact; above-one oracle retained");
    }

    fn qualify_hdr_ttl_viewer_restore(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(64 * 1024);
        let cli = cli();
        let mut cache = raster_cache_with_swap(
            Some(parent.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: 4096,
                max_entries: Some(1),
                ttl: Some(Duration::ZERO),
            },
            cli.swap_config(),
            Some(&root),
        );
        for name in ["float-none-rec709-declared.exr", "rle-hdr-rec709-declared.hdr"] {
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/raster")
                    .join(name),
            );
            request.memory_budget = Some(root.clone());
            let (frame, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                load_raster_for_display_typed(&request, None)
            })
            .unwrap();
            let rrrah_core::RasterPixels::Rgba32Float(samples) = frame.pixels() else {
                panic!()
            };
            assert!(samples.iter().any(|v| *v > 1.0));
            let mut expected = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&frame, &mut expected).unwrap();
            let params = rrrah_gpu::ViewParameters {
                viewport: [128.0, 96.0],
                ..Default::default()
            };
            let expected_frame = gpu.map(|gpu| gpu.render_raster(&frame, params, [128, 96]).pixels);
            let expected_hdr = gpu.map(|gpu| {
                let hdr = gpu.render_raster_half(&frame, params, [128, 96]);
                assert!(hdr.iter().all(|v| v & 0x7c00 != 0x7c00));
                assert!(
                    hdr.chunks_exact(4)
                        .any(|p| { p[..3].iter().any(|v| v & 0x8000 == 0 && *v > 0x3c00) })
                );
                hdr
            });
            drop(frame);
            if let Some(gpu) = gpu {
                assert_eq!(cache.spill_expired(), 1);
                cache.swap().unwrap().wait_idle().unwrap();
                let gate = Arc::new(DecodeGate::new());
                let ticket = gate.request_foreground();
                let generation = Arc::new(AtomicU64::new(0));
                request.cancellation = Some(GenerationToken::new(generation.clone(), 0));
                let (stop, stopped) = std::sync::mpsc::channel();
                let watchdog = thread::spawn(move || {
                    if stopped.recv_timeout(Duration::from_secs(5)).is_err() {
                        generation.store(1, Ordering::Release);
                    }
                });
                let result = preload_raster(&request, None, &mut cache, &gate);
                let _ = stop.send(());
                watchdog.join().unwrap();
                let (prefetched, _) = result.expect("swap preload must bypass blocked decoder gate");
                drop(ticket);
                request.cancellation = None;
                assert_eq!(
                    gpu.render_raster(&prefetched, params, [128, 96]).pixels,
                    *expected_frame.as_ref().unwrap()
                );
                assert_eq!(
                    gpu.render_raster_half(&prefetched, params, [128, 96]),
                    *expected_hdr.as_ref().unwrap()
                );
                drop(prefetched);
            }
            for _ in 0..64 {
                assert_eq!(cache.spill_expired(), 1);
                cache.swap().unwrap().wait_idle().unwrap();
                assert!(cache.is_empty());
                assert_eq!(root.used(), 0);
                let (restored, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                    panic!("expired HDR frame decoded instead of restored")
                })
                .unwrap();
                let mut actual = Vec::new();
                rrrah_cache::SwapPayload::write_payload(&restored, &mut actual).unwrap();
                assert_eq!(actual, expected);
                if let Some(gpu) = gpu {
                    assert_eq!(
                        gpu.render_raster(&restored, params, [128, 96]).pixels,
                        *expected_frame.as_ref().unwrap()
                    );
                    assert_eq!(
                        gpu.render_raster_half(&restored, params, [128, 96]),
                        *expected_hdr.as_ref().unwrap()
                    );
                }
                assert_eq!(cache.len(), 1);
                assert!(cache.resident_bytes() <= 4096);
                drop(restored);
            }
            assert_eq!(cache.spill_expired(), 1);
            cache.swap().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), 0);
        }
        assert_eq!(
            cache.swap().unwrap().stats().reads,
            if gpu.is_some() { 130 } else { 128 }
        );
        drop(cache);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn idle_timer_spills_profiled_raster_and_restores_exact_payload() {
        for prepared in [false, true] {
            let parent = tempfile::tempdir().unwrap();
            let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let cli = cli();
            let mut cache = raster_cache_with_swap(
                Some(parent.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: root.limit(),
                    max_entries: Some(1),
                    ttl: Some(Duration::from_millis(100)),
                },
                cli.swap_config(),
                Some(&root),
            );
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/raster/pattern.profiled.png"),
            );
            request.memory_budget = Some(root.clone());
            let source = rrrah_decode::decode_raster(&request).unwrap();
            assert!(matches!(
                source.color_space(),
                rrrah_core::RasterColorSpace::Icc(_)
            ));
            let raster = if prepared {
                load_raster_for_display_typed(&request, None).unwrap().0
            } else {
                source.clone()
            };
            drop(source);
            let (original, _) =
                load_cached_raster_mode(&request, None, &mut cache, false, || Ok((raster.clone(), false)))
                    .unwrap();
            let mut expected = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&original, &mut expected).unwrap();
            drop(original);
            drop(raster);
            let (tx, rx) = bounded(1);
            assert_eq!(
                cache.spill_expired(),
                0,
                "unexpired entry must survive maintenance"
            );
            assert!(root.used() > 0);
            let deadline = Instant::now() + Duration::from_secs(3);
            receive_with_maintenance(&rx, Some(Duration::from_millis(1)), || {
                assert!(
                    Instant::now() < deadline,
                    "idle TTL must expire without navigation"
                );
                if cache.spill_expired() == 1 {
                    tx.try_send(()).unwrap();
                }
            })
            .unwrap();
            cache.swap().unwrap().wait_idle().unwrap();
            assert!(cache.is_empty());
            assert_eq!(root.used(), 0);
            assert_eq!(cache.swap().unwrap().stats().writes, 1);
            let (restored, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                panic!("idle spill must restore without decode or color preparation")
            })
            .unwrap();
            let mut actual = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&restored, &mut actual).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(cache.swap().unwrap().stats().reads, 1);
            drop(restored);
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }

    fn cli() -> Cli {
        Cli::try_parse_from([
            "rrrah",
            "--swap-mb",
            "2",
            "--swap-count",
            "4",
            "--swap-ttl-secs",
            "60",
            "--swap-queue-mb",
            "1",
            "--swap-restore-mb",
            "1",
            "--ram-cache-count",
            "1",
        ])
        .unwrap()
    }
    fn request(root: &rrrah_cache::MemoryBudget, index: usize) -> DecodeRequest {
        let mut request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/raster/gif-animation-disposal-3.gif"),
        );
        request.memory_budget = Some(root.clone());
        request.image_index = index;
        request
    }
    #[test]
    fn raster_swap_cli_limits_and_disabled_modes_are_independent() {
        assert!(Cli::try_parse_from(["rrrah"]).unwrap().swap_config().is_none());
        let cli = cli();
        let config = cli.swap_config().unwrap();
        assert_eq!(config.limits.max_bytes, 2 * 1024 * 1024);
        assert_eq!(config.limits.max_entries, Some(4));
        assert_eq!(config.limits.ttl, Some(Duration::from_secs(60)));
        assert_eq!(config.queue_bytes, 1024 * 1024);
        assert_eq!(config.queue_count, 4);
        let tuned = Cli::try_parse_from(["rrrah", "--swap-mb", "2", "--swap-queue-count", "2"]).unwrap();
        assert_eq!(tuned.swap_config().unwrap().queue_count, 2);
        assert!(Cli::try_parse_from(["rrrah", "--swap-queue-count", "1024"]).is_ok());
        assert!(Cli::try_parse_from(["rrrah", "--swap-queue-count", "1025"]).is_err());
        assert!(Cli::try_parse_from(["rrrah", "--swap-queue-count", &usize::MAX.to_string()]).is_err());
        assert_eq!(config.restore_bytes, 1024 * 1024);
        for args in [
            vec!["rrrah", "--swap-mb", "2", "--no-cache"],
            vec!["rrrah", "--swap-mb", "2", "--swap-count", "0"],
        ] {
            assert!(Cli::try_parse_from(args).unwrap().swap_config().is_none());
        }
        for flag in [
            "--raster-swap-mb",
            "--model-swap-mb",
            "--raster-cache-mb",
            "--model-cache-mb",
        ] {
            assert!(Cli::try_parse_from(["rrrah", flag, "2"]).is_err(), "{flag}");
        }
        let parent = tempfile::tempdir().unwrap();
        let disabled = raster_cache_with_swap(
            Some(parent.path()),
            true,
            cli.ram_cache_limits(),
            Some(config),
            None,
        );
        assert!(disabled.swap().is_none());
        let missing_parent = raster_cache_with_swap(None, false, cli.ram_cache_limits(), Some(config), None);
        assert!(missing_parent.swap().is_none());
        let zero_restore =
            Cli::try_parse_from(["rrrah", "--swap-mb", "2", "--swap-restore-mb", "0"]).unwrap();
        assert_eq!(zero_restore.swap_config().unwrap().restore_bytes, 0);
    }
    #[test]
    fn mng_single_play_stops_and_retains_timing_on_swap_restore() {
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut cache = raster_cache_with_swap(
            Some(parent.path()),
            false,
            rrrah_cache::CacheLimits {
                max_bytes: 8192,
                max_entries: Some(1),
                ttl: None,
            },
            Some(rrrah_cache::ImageSwapConfig {
                limits: rrrah_cache::CacheLimits {
                    max_bytes: 65536,
                    max_entries: Some(8),
                    ttl: None,
                },
                queue_bytes: 8192,
                queue_count: 4,
                restore_bytes: 8192,
            }),
            Some(&root),
        );
        let mut request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/mng/rgb8-two-frames.mng"),
        );
        request.assume_untagged_srgb = true;
        request.memory_budget = Some(root.clone());
        let mut clock = raster_playback::Playback::default();
        let now = Instant::now();
        for index in 0..2 {
            request.image_index = index;
            let (frame, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let timing = frame.animation_timing().unwrap();
            assert_eq!(timing.num_plays(), 1);
            assert_eq!(timing.delay(), Duration::from_millis(100));
            clock.ready(index as u64 + 1, index, frame.image_count(), Some(timing));
            clock.presented(index as u64 + 1, now);
            let next = clock.take_next(index as u64 + 1, now + Duration::from_millis(100));
            if index == 0 {
                assert_eq!(next, Some(1));
                clock.submitted(2);
            } else {
                assert_eq!(next, None);
            }
            drop(frame);
            cache.swap().unwrap().wait_idle().unwrap();
        }
        request.image_index = 0;
        let (restored, _) = load_cached_raster_with(&request, None, &mut cache, || {
            panic!("MNG first frame must restore without decode")
        })
        .unwrap();
        assert_eq!(restored.animation_timing().unwrap().num_plays(), 1);
        assert_eq!(cache.swap().unwrap().stats().reads, 1);
        drop(restored);
        cache.swap().unwrap().shutdown();
        drop(cache);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn aseprite_non_square_frames_restore_aspect_without_repeat_decode() {
        qualify_aseprite_aspect_swap(None);
    }
    #[test]
    #[ignore = "requires actual Metal for Aseprite non-square pixel swap rendering"]
    fn aseprite_non_square_swap_preserves_metal_output() {
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual Metal required");
        eprintln!("ASE_ASPECT_METAL adapter={}", gpu.adapter_name());
        qualify_aseprite_aspect_swap(Some(&gpu));
    }
    fn qualify_aseprite_aspect_swap(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/raster/ase-32-0-2019-1.aseprite");
        let original = std::fs::read(fixture).unwrap();
        let mut outputs = Vec::new();
        for (width, height) in [
            (2u8, 1u8),
            (1, 2),
            (255, 1),
            (1, 255),
            (7, 3),
            (0, 255),
            (255, 0),
            (0, 0),
            (3, 3),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("aspect.aseprite");
            let mut bytes = original.clone();
            bytes[34] = width;
            bytes[35] = height;
            std::fs::write(&path, bytes).unwrap();
            let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let mut cache = raster_cache_with_swap(
                Some(dir.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: 8192,
                    max_entries: Some(1),
                    ttl: None,
                },
                Some(rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(65536),
                    queue_bytes: 8192,
                    queue_count: 4,
                    restore_bytes: 8192,
                }),
                Some(&root),
            );
            let mut request = DecodeRequest::new(path);
            request.memory_budget = Some(root.clone());
            let (first, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            let expected = if width == 0 || height == 0 || width == height {
                None
            } else {
                Some(f32::from(width) / f32::from(height))
            };
            assert_eq!(first.pixel_aspect(), expected);
            let params = rrrah_gpu::ViewParameters {
                viewport: [128., 96.],
                ..Default::default()
            };
            let rendered = gpu.map(|gpu| {
                (
                    gpu.render_raster(&first, params, [128, 96]).pixels,
                    gpu.render_raster_half(&first, params, [128, 96]),
                )
            });
            request.image_index = 1;
            drop(load_cached_raster_for_display(&request, None, &mut cache).unwrap());
            cache.swap().unwrap().wait_idle().unwrap();
            request.image_index = 0;
            let (restored, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("Aseprite swap restore must not decode again")
            })
            .unwrap();
            assert_eq!(restored.pixel_aspect(), expected);
            if let Some(gpu) = gpu {
                assert_eq!(
                    Some((
                        gpu.render_raster(&restored, params, [128, 96]).pixels,
                        gpu.render_raster_half(&restored, params, [128, 96])
                    )),
                    rendered
                );
            }
            if let Some(output) = rendered {
                outputs.push(output);
            }
            let mut before = Vec::new();
            let mut after = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&first, &mut before).unwrap();
            rrrah_cache::SwapPayload::write_payload(&restored, &mut after).unwrap();
            assert_eq!(before, after);
            assert_eq!(cache.swap().unwrap().stats().reads, 1);
            drop(first);
            drop(restored);
            cache.swap().unwrap().shutdown();
            drop(cache);
            assert_eq!(root.used(), 0);
        }
        if gpu.is_some() {
            assert_eq!(outputs.len(), 9);
            assert_ne!(
                outputs[0].0, outputs[1].0,
                "SDR must reflect wide versus tall pixels"
            );
            assert_ne!(
                outputs[0].1, outputs[1].1,
                "float output must reflect wide versus tall pixels"
            );
            for index in 6..9 {
                assert_eq!(
                    outputs[5], outputs[index],
                    "zero/default square aspect must render identically"
                );
            }
        }
        if gpu.is_some() {
            eprintln!("ASE_ASPECT_METAL cases=9 readbacks=36 swap_reads=9 final=0");
        }
    }

    #[test]
    fn looping_animation_prefetch_warms_wrapped_first_frame_under_full_memory_pressure() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        for name in [
            "gif-animation-disposal-3.gif",
            "apng-compose-0-0.apng",
            "webp-animation-0.webp",
        ] {
            let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let mut request = DecodeRequest::new(fixtures.join(name));
            request.image_index = 3;
            request.memory_budget = Some(root.clone());
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
                max_bytes: 8192,
                max_entries: Some(4),
                ttl: None,
            });
            let (selected, _) = load_cached_raster_for_display(&request, None, &mut cache).unwrap();
            assert_ne!(selected.animation_timing().unwrap().num_plays(), 1);
            let window = gallery::PrefetchWindow { ahead: 2, behind: 1 };
            let direction = gallery::container_prefetch_direction(selected.image_count(), 3, Some(2), true);
            let plan =
                gallery::cyclic_neighbour_prefetch_indices(selected.image_count(), 3, direction, window);
            assert_eq!(plan, [0, 1, 2]);
            let gate = Arc::new(DecodeGate::new());
            for index in plan {
                let mut next = request.clone();
                next.image_index = index;
                drop(preload_raster(&next, None, &mut cache, &gate).unwrap());
            }
            let pressure = root.try_reserve(root.available_bytes()).unwrap();
            request.image_index = 0;
            let (wrapped, _) = load_cached_raster_with(&request, None, &mut cache, || {
                panic!("wrapped first frame must already be prefetched")
            })
            .unwrap();
            assert_eq!((wrapped.image_index(), wrapped.image_count()), (0, 4));
            assert_eq!(
                wrapped.animation_timing().unwrap().num_plays(),
                selected.animation_timing().unwrap().num_plays()
            );
            drop(pressure);
            drop(wrapped);
            drop(selected);
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn playback_clock_drives_real_animation_cache_and_swap_without_repeat_decode() {
        qualify_animation_clock_swap(None);
    }
    #[test]
    #[ignore = "requires actual Metal for animation playback clock and swap readback"]
    fn playback_clock_animation_swap_preserves_metal_sdr_and_float_output() {
        let gpu = crate::navigation_metal_readback::qualification_gpu().expect("actual Metal required");
        eprintln!("ANIMATION_CLOCK_METAL adapter={}", gpu.adapter_name());
        qualify_animation_clock_swap(Some(&gpu));
    }
    fn qualify_animation_clock_swap(gpu: Option<&crate::navigation_metal_readback::GpuReadback>) {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/raster");
        let mut states = 0;
        for (name, plays) in [
            ("gif-animation-disposal-3.gif", 3),
            ("apng-compose-0-0.apng", 0),
            ("webp-animation-0.webp", 0),
        ] {
            let parent = tempfile::tempdir().unwrap();
            let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
            let mut cache = raster_cache_with_swap(
                Some(parent.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: 8192,
                    max_entries: Some(1),
                    ttl: None,
                },
                Some(rrrah_cache::ImageSwapConfig {
                    limits: rrrah_cache::CacheLimits {
                        max_bytes: 65536,
                        max_entries: Some(8),
                        ttl: None,
                    },
                    queue_bytes: 8192,
                    queue_count: 4,
                    restore_bytes: 8192,
                }),
                Some(&root),
            );
            let mut request = DecodeRequest::new(fixtures.join(name));
            request.memory_budget = Some(root.clone());
            let mut clock = raster_playback::Playback::default();
            let mut generation = 1;
            let mut now = Instant::now();
            let mut decodes = 0;
            let mut expected = Vec::new();
            let params = rrrah_gpu::ViewParameters {
                viewport: [64., 48.],
                ..Default::default()
            };
            for step in 0..12 {
                let (frame, _) = load_cached_raster_with(&request, None, &mut cache, || {
                    decodes += 1;
                    load_raster_for_display_typed(&request, None)
                })
                .unwrap();
                assert_eq!((frame.image_index(), frame.image_count()), (step % 4, 4));
                if let Some(gpu) = gpu {
                    let output = (
                        gpu.render_raster(&frame, params, [64, 48]).pixels,
                        gpu.render_raster_half(&frame, params, [64, 48]),
                    );
                    if step < 4 {
                        expected.push(output);
                    } else {
                        assert_eq!(
                            output,
                            expected[step % 4],
                            "swap playback pixels changed: {name} step={step}"
                        );
                    }
                }
                let timing = frame.animation_timing().unwrap();
                assert_eq!(timing.num_plays(), plays);
                clock.ready(generation, frame.image_index(), frame.image_count(), Some(timing));
                assert!(clock.deadline(generation).is_none());
                clock.presented(generation, now);
                let deadline = clock.deadline(generation).unwrap();
                let next = clock.take_next(generation, deadline);
                if plays != 0 && step == 11 {
                    assert_eq!(next, None);
                } else {
                    assert_eq!(next, Some((step + 1) % 4));
                    request.image_index = next.unwrap();
                    generation += 1;
                    clock.submitted(generation);
                }
                now = deadline + Duration::from_secs(1);
                drop(frame);
                cache.swap().unwrap().wait_idle().unwrap();
                states += 1;
            }
            if gpu.is_some() {
                assert_eq!(expected.len(), 4);
                assert!(
                    expected.windows(2).any(|pair| pair[0].0 != pair[1].0),
                    "SDR readback must distinguish animation frames: {name}"
                );
                assert!(
                    expected.windows(2).any(|pair| pair[0].1 != pair[1].1),
                    "float readback must distinguish animation frames: {name}"
                );
            }
            assert_eq!(decodes, 4, "each unique selected frame decodes once");
            assert_eq!(cache.swap().unwrap().stats().reads, 8);
            clock.reset();
            cache.swap().unwrap().shutdown();
            drop(cache);
            assert_eq!(root.used(), 0);
        }
        assert_eq!(states, 36);
        if gpu.is_some() {
            eprintln!("ANIMATION_CLOCK_METAL states=36 decodes=12 swap_reads=24 readbacks=72 final=0");
        }
    }
    #[test]
    fn real_animation_restores_prepared_pixels_without_decode_and_preserves_background_pin() {
        let cli = cli();
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut cache = raster_cache_with_swap(
            Some(parent.path()),
            false,
            cli.ram_cache_limits(),
            cli.swap_config(),
            Some(&root),
        );
        let first_request = request(&root, 0);
        let (first, first_assumed) =
            load_cached_raster_for_display(&first_request, None, &mut cache).unwrap();
        load_cached_raster_for_display(&request(&root, 1), None, &mut cache).unwrap();
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(cache.swap().unwrap().stats().writes, 1);
        let (background, assumed) = load_cached_raster_mode(&first_request, None, &mut cache, false, || {
            panic!("swap hit must bypass decode and color preparation")
        })
        .unwrap();
        assert_eq!(first_assumed, assumed);
        assert!(
            !cache.release_lru_unpinned(),
            "background restore must retain the visible pin"
        );
        let (restored, assumed) = load_cached_raster_with(&first_request, None, &mut cache, || {
            panic!("foreground swap hit must bypass decode and color preparation")
        })
        .unwrap();
        assert_eq!(first_assumed, assumed);
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (first.pixels(), restored.pixels())
        else {
            panic!()
        };
        assert!(b.is_managed());
        assert_eq!(
            a.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            b.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert_eq!(first.color_space(), restored.color_space());
        assert_eq!(first.image_index(), restored.image_index());
        assert_eq!(first.image_count(), restored.image_count());
        assert!(first.animation_timing().is_some());
        assert_eq!(first.animation_timing(), restored.animation_timing());
        assert_eq!(first.animation_timing(), background.animation_timing());
        cache.swap().unwrap().wait_idle().unwrap();
        assert_eq!(cache.swap().unwrap().stats().reads, 2);
        drop(first);
        drop(background);
        drop(restored);
        drop(cache);
        assert_eq!(root.used(), 0);
    }
    #[test]
    fn prepared_hdr_swap_hit_preserves_values_and_cancelled_generation_skips_restore() {
        let cli = cli();
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut cache = raster_cache_with_swap(
            Some(parent.path()),
            false,
            cli.ram_cache_limits(),
            cli.swap_config(),
            Some(&root),
        );
        let fixture = |name: &str| {
            let mut r = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/raster")
                    .join(name),
            );
            r.memory_budget = Some(root.clone());
            r
        };
        let first_request = fixture("float-none.exr");
        // Synthetic, already color-qualified display output exercises the cache
        // boundary. These EXR sources have unqualified primaries and the real
        // display-preparation path must continue refusing them.
        assert!(load_raster_for_display_typed(&first_request, None).is_err());
        let prepared = || {
            let pixels = root.try_buffer(4, 0.0f32).unwrap();
            let mut pixels = pixels;
            pixels.copy_from_slice(&[8.0, -0.0, 2.0, 1.0]);
            rrrah_core::DecodedRaster::new(
                1,
                1,
                rrrah_core::RasterPixels::Rgba32Float(pixels.freeze().into()),
                rrrah_core::RasterColorSpace::LinearSrgb,
            )
            .unwrap()
        };
        let (first, _) =
            load_cached_raster_with(&first_request, None, &mut cache, || Ok((prepared(), false))).unwrap();
        load_cached_raster_with(&fixture("float-zip.exr"), None, &mut cache, || {
            Ok((prepared(), false))
        })
        .unwrap();
        cache.swap().unwrap().wait_idle().unwrap();
        let mut cancelled = first_request.clone();
        cancelled.cancellation = Some(rrrah_decode::GenerationToken::new(Arc::new(AtomicU64::new(2)), 1));
        assert!(
            load_cached_raster_with(&cancelled, None, &mut cache, || panic!("cancelled load decoded"))
                .is_err()
        );
        assert_eq!(cache.swap().unwrap().stats().reads, 0);
        let (restored, _) = load_cached_raster_with(&first_request, None, &mut cache, || {
            panic!("HDR swap hit decoded")
        })
        .unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (first.pixels(), restored.pixels())
        else {
            panic!()
        };
        assert!(a.iter().any(|v| *v > 1.0));
        assert_eq!(
            a.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            b.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert_eq!(first.color_space(), restored.color_space());
        cache.swap().unwrap().wait_idle().unwrap();
        drop(first);
        drop(restored);
        drop(cache);
        assert_eq!(root.used(), 0);
    }
}

#[cfg(test)]
mod raw_ram_preload_tests {
    use super::*;
    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn idle_timer_spills_real_raw_and_restores_sensor_values() {
        let parent = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(128 * 1024 * 1024);
        let mut request =
            DecodeRequest::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3"));
        request.memory_budget = Some(root.clone());
        let mosaic = NativeRawDecoder.decode(&request).unwrap().mosaic;
        let metadata = mosaic.metadata.clone();
        let expected: Vec<u16> = mosaic.pixels.iter().copied().collect();
        let recipe = NativeRawDecoder.mosaic_recipe(&request).unwrap();
        let fingerprint = SourceFingerprint::from_path(&request.path).unwrap();
        let key = CacheKey::for_mosaic_recipe(&fingerprint, 0, recipe);
        let mut ram = MosaicRamCache::with_limits(rrrah_cache::CacheLimits {
            max_bytes: root.limit(),
            max_entries: Some(1),
            ttl: Some(Duration::from_millis(100)),
        });
        ram.enable_swap(
            rrrah_cache::MosaicSwapCache::new_with_budgets(
                parent.path(),
                rrrah_cache::MosaicSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(128 * 1024 * 1024),
                    queue_bytes: root.limit(),
                    queue_count: 1,
                    restore_bytes: root.limit(),
                },
                retained_queue_budget(root.limit()),
                root.child(root.limit()),
            )
            .unwrap(),
        );
        assert!(ram.insert(key, mosaic));
        let (tx, rx) = bounded(1);
        assert_eq!(ram.spill_expired(), 0, "unexpired entry must survive maintenance");
        assert!(root.used() > 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        receive_with_maintenance(&rx, Some(Duration::from_millis(1)), || {
            assert!(
                Instant::now() < deadline,
                "idle TTL must expire without navigation"
            );
            if ram.spill_expired() == 1 {
                tx.try_send(()).unwrap();
            }
        })
        .unwrap();
        ram.swap().unwrap().wait_idle().unwrap();
        assert!(ram.is_empty());
        assert_eq!(root.used(), 0);
        assert_eq!(ram.swap().unwrap().stats().writes, 1);
        let blocker = root.try_reserve(root.limit()).unwrap();
        assert!(ram.get(&key).is_none(), "RAM pressure must refuse restore");
        assert!(ram.is_empty());
        assert_eq!(root.used(), root.limit());
        assert_eq!(ram.swap().unwrap().stats().reads, 0);
        drop(blocker);
        assert_eq!(root.used(), 0);
        assert!(ram.get_with_cancel(&key, || true).is_none());
        assert_eq!(root.used(), 0);
        let restored = ram.get(&key).expect("RAW must restore from idle spill");
        assert!(restored.pixels.is_managed());
        assert_eq!(&*restored.pixels, expected.as_slice());
        assert_eq!(restored.metadata, metadata);
        assert_eq!(ram.swap().unwrap().stats().reads, 1);
        drop(restored);
        drop(ram);
        assert_eq!(root.used(), 0);
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn native_raw_preload_hits_ram_and_disk_without_transferring_visible_pin() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskMosaicCache::with_max_bytes(dir.path().to_path_buf(), 512 * 1024 * 1024);
        let root = rrrah_cache::MemoryBudget::new(512 * 1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(root.clone());
        let recipe = NativeRawDecoder.mosaic_recipe(&request).unwrap();
        let fingerprint = SourceFingerprint::from_path(&request.path).unwrap();
        let key = CacheKey::for_mosaic_recipe(&fingerprint, 0, recipe);
        let gate = Arc::new(DecodeGate::new());
        let mut ram = MosaicRamCache::new(128 * 1024 * 1024);
        let blocker = root.try_reserve(root.limit()).unwrap();
        assert!(!preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        assert_eq!(root.used(), root.limit());
        drop(blocker);
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        assert_eq!(ram.visible(), None);
        let first = ram.get(&key).unwrap();
        let blocker = root.try_reserve(root.available_bytes()).unwrap();
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        drop(blocker);
        let hit = ram.get(&key).unwrap();
        assert!(first.pixels.ptr_eq(&hit.pixels));
        assert!(first.pixels.is_managed());
        disk.store(key, &first).unwrap();
        drop(hit);
        drop(ram);
        let mut ram = MosaicRamCache::new(128 * 1024 * 1024);
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        assert_eq!(ram.visible(), None);
        let restored = ram.get(&key).unwrap();
        assert_eq!(first.metadata, restored.metadata);
        assert_eq!(&*first.pixels, &*restored.pixels);
        ram.mark_visible(&key);
        let generation = Arc::new(AtomicU64::new(2));
        request.cancellation = Some(GenerationToken::new(generation, 1));
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).is_err());
        assert_eq!(ram.visible(), Some(key));
        drop(first);
        drop(restored);
        drop(ram);
        assert_eq!(root.used(), 0);
    }
}

#[cfg(test)]
mod speculative_pressure_tests {
    use super::*;
    #[test]
    fn raster_preload_refuses_pressure_without_discarding_warmed_neighbour() {
        let root = rrrah_cache::MemoryBudget::new(32);
        let mut request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/raster/gif-animation-disposal-3.gif"),
        );
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(32));
        let prepared = || -> Result<(rrrah_core::DecodedRaster, bool), RasterLoadError> {
            let pixels = root.try_buffer(4, 1.0f32).map_err(|e| {
                RasterLoadError::Color(rrrah_decode::RasterColorError::Frame(
                    rrrah_core::RasterError::Memory(e),
                ))
            })?;
            Ok((
                rrrah_core::DecodedRaster::new(
                    1,
                    1,
                    rrrah_core::RasterPixels::Rgba32Float(pixels.freeze().into()),
                    rrrah_core::RasterColorSpace::LinearSrgb,
                )
                .unwrap(),
                false,
            ))
        };
        load_cached_raster_mode(&request, None, &mut cache, true, prepared).unwrap();
        request.image_index = 1;
        load_cached_raster_mode(&request, None, &mut cache, false, prepared).unwrap();
        request.image_index = 2;
        let mut attempts = 0;
        assert!(
            load_cached_raster_mode(&request, None, &mut cache, false, || {
                attempts += 1;
                prepared()
            })
            .is_err()
        );
        assert_eq!(attempts, 1);
        assert_eq!(cache.len(), 2);
        assert_eq!(root.used(), 32);
        request.image_index = 1;
        load_cached_raster_mode(&request, None, &mut cache, false, || {
            panic!("pressure lost warmed neighbour")
        })
        .unwrap();
        request.image_index = 2;
        let mut attempts = 0;
        load_cached_raster_mode(&request, None, &mut cache, true, || {
            attempts += 1;
            prepared()
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(root.used(), 32);
        drop(cache);
        assert_eq!(root.used(), 0);
    }
}

#[cfg(test)]
mod gpu_backend_cli_tests {
    use super::*;
    #[test]
    fn backend_selection_is_explicit_and_cuda_is_not_a_wgpu_backend() {
        assert_eq!(
            Cli::try_parse_from(["rrrah"]).unwrap().gpu_backend,
            rrrah_gpu::GpuBackend::Auto
        );
        for name in ["auto", "metal", "vulkan", "dx12", "gl"] {
            assert_eq!(
                Cli::try_parse_from(["rrrah", "--gpu-backend", name])
                    .unwrap()
                    .gpu_backend,
                name.parse::<rrrah_gpu::GpuBackend>().unwrap()
            );
        }
        assert!(Cli::try_parse_from(["rrrah", "--gpu-backend", "cuda"]).is_err());
    }
}

#[cfg(test)]
mod gpu_vendor_cli_tests {
    use super::*;
    #[test]
    fn nvidia_vendor_request_is_distinct_from_api_selection() {
        assert_eq!(
            Cli::try_parse_from(["rrrah"]).unwrap().gpu_vendor,
            rrrah_gpu::GpuVendor::Any
        );
        let cli =
            Cli::try_parse_from(["rrrah", "--gpu-backend", "vulkan", "--gpu-vendor", "nvidia"]).unwrap();
        assert_eq!(cli.gpu_vendor, rrrah_gpu::GpuVendor::Nvidia);
        assert_eq!(cli.gpu_backend, rrrah_gpu::GpuBackend::Vulkan);
        assert!(Cli::try_parse_from(["rrrah", "--gpu-vendor", "cuda"]).is_err());
    }
}

#[cfg(test)]
mod dicom_viewer_tests {
    use super::*;
    #[test]
    fn native_dicom_selected_frames_prepare_cache_and_release_managed_pixels() {
        let root = rrrah_cache::MemoryBudget::new(1024 * 1024);
        let mut request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/raster/dicom-signed12-rescale.dcm"),
        );
        request.memory_budget = Some(root.clone());
        let window = rrrah_decode::ScalarWindow::new(-5096., 3094.).unwrap();
        let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits::bytes(1024 * 1024));
        assert!(load_cached_raster_for_display(&request, None, &mut cache).is_err());
        let (first, assumed) = load_cached_raster_for_display(&request, Some(window), &mut cache).unwrap();
        assert!(!assumed);
        let (hit, _) = load_cached_raster_with(&request, Some(window), &mut cache, || {
            panic!("DICOM cache hit decoded")
        })
        .unwrap();
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (first.pixels(), hit.pixels())
        else {
            panic!()
        };
        assert!(a.ptr_eq(b));
        assert!(a.is_managed());
        assert_eq!(first.image_count(), 2);
        request.image_index = 1;
        let (second, _) = load_cached_raster_for_display(&request, Some(window), &mut cache).unwrap();
        assert_eq!(second.image_index(), 1);
        assert_eq!(cache.len(), 2);
        let (other, _) = load_cached_raster_for_display(
            &request,
            Some(rrrah_decode::ScalarWindow::new(0., 4096.).unwrap()),
            &mut cache,
        )
        .unwrap();
        assert_eq!(cache.len(), 3);
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (second.pixels(), other.pixels())
        else {
            panic!()
        };
        assert_ne!(a.as_slice(), b.as_slice());
        drop(cache);
        assert!(root.used() > 0);
        drop(first);
        drop(hit);
        drop(second);
        drop(other);
        assert_eq!(root.used(), 0);
    }
}

#[cfg(test)]
mod model_swap_viewer_tests {
    use super::*;
    #[test]
    fn expired_models_spill_and_restore_without_redecoding() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            let parent = tempfile::tempdir().unwrap();
            let root = rrrah_cache::MemoryBudget::new(128 * 1024);
            let cli = Cli::try_parse_from(["rrrah", "--swap-mb", "1"]).unwrap();
            let mut cache = model_cache_with_swap(
                Some(parent.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: root.limit(),
                    max_entries: Some(2),
                    ttl: Some(Duration::ZERO),
                },
                cli.swap_config(),
                Some(&root),
            );
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/models")
                    .join(name),
            );
            request.memory_budget = Some(root.clone());
            let original = cache
                .load(&request, false, || {
                    rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
                })
                .unwrap();
            let mut expected = Vec::new();
            rrrah_cache::SwapPayload::write_payload(
                &model_swap::ModelPayload::from_model(original.clone()).unwrap(),
                &mut expected,
            )
            .unwrap();
            drop(original);
            let (tx, rx) = bounded(1);
            let mut ticks = 0;
            assert_eq!(
                receive_with_maintenance(&rx, Some(Duration::from_millis(1)), || {
                    ticks += 1;
                    cache.spill_expired();
                    tx.try_send(()).unwrap();
                })
                .unwrap(),
                ()
            );
            assert_eq!(ticks, 1);
            cache.swap.as_ref().unwrap().wait_idle().unwrap();
            assert_eq!(root.used(), 0);
            assert!(cache.entries.is_empty());
            assert_eq!(cache.swap.as_ref().unwrap().stats().writes, 1);
            let restored = cache
                .load(&request, false, || panic!("expired model must restore: {name}"))
                .unwrap();
            let mut actual = Vec::new();
            rrrah_cache::SwapPayload::write_payload(
                &model_swap::ModelPayload::from_model(restored.clone()).unwrap(),
                &mut actual,
            )
            .unwrap();
            assert_eq!(actual, expected, "{name}");
            drop(restored);
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }

    #[test]
    fn model_consumer_leases_block_background_eviction_then_allow_exact_swap() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "obj-shared-metadata.obj",
            "ply-64-le.ply",
        ] {
            let parent = tempfile::tempdir().unwrap();
            let root = rrrah_cache::MemoryBudget::new(128 * 1024);
            let cli = Cli::try_parse_from(["rrrah", "--swap-mb", "1"]).unwrap();
            let mut cache = model_cache_with_swap(
                Some(parent.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: root.limit(),
                    max_entries: Some(2),
                    ttl: None,
                },
                cli.swap_config(),
                Some(&root),
            );
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/models")
                    .join(name),
            );
            request.memory_budget = Some(root.clone());
            let model = cache
                .load(&request, true, || {
                    rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
                })
                .unwrap();
            let lease = cache.visible_lease_for(&model).unwrap();
            let second_lease = lease.clone();
            let mut expected = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&model_swap::ModelPayload(model), &mut expected).unwrap();
            let mut other = request.clone();
            other.path = parent.path().join(format!("other-{name}"));
            std::fs::copy(&request.path, &other.path).unwrap();
            let other_model = cache
                .load(&other, true, || {
                    rrrah_decode::decode_model(&other).map_err(ModelLoadError::Decode)
                })
                .unwrap();
            assert!(cache.visible_lease_for(&second_lease).is_none());
            drop(other_model);
            let mut third = request.clone();
            third.path = parent.path().join(format!("third-{name}"));
            std::fs::copy(&request.path, &third.path).unwrap();
            drop(
                cache
                    .load(&third, false, || {
                        rrrah_decode::decode_model(&third).map_err(ModelLoadError::Decode)
                    })
                    .unwrap(),
            );
            assert_eq!(cache.entries.len(), 2);
            assert_eq!(cache.swap.as_ref().unwrap().stats().writes, 0);
            assert!(!cache.release_lru_unpinned());
            drop(lease);
            assert!(!cache.release_lru_unpinned());
            drop(second_lease);
            drop(
                cache
                    .load(&third, false, || {
                        rrrah_decode::decode_model(&third).map_err(ModelLoadError::Decode)
                    })
                    .unwrap(),
            );
            cache.swap.as_ref().unwrap().wait_idle().unwrap();
            assert_eq!(cache.swap.as_ref().unwrap().stats().writes, 1);
            let restored = cache
                .load(&request, false, || panic!("lease eviction swap miss: {name}"))
                .unwrap();
            let mut actual = Vec::new();
            rrrah_cache::SwapPayload::write_payload(&model_swap::ModelPayload(restored), &mut actual)
                .unwrap();
            assert_eq!(actual, expected, "geometry or attributes changed: {name}");
            cache.swap.as_ref().unwrap().wait_idle().unwrap();
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn native_model_eviction_restores_before_decoder_and_preserves_managed_credit() {
        for name in [
            "triangle.stl",
            "off-attributes-binary.off",
            "off-concave-u.off",
            "obj-negative-quad.obj",
            "obj-concave-u.obj",
            "obj-shared-metadata.obj",
            "ply-32-ascii.ply",
            "ply-64-le.ply",
            "ply-offset64-be.ply",
            "ply-u64-ascii.ply",
        ] {
            let parent = tempfile::tempdir().unwrap();
            let cli = Cli::try_parse_from(["rrrah", "--swap-mb", "1", "--swap-count", "2"]).unwrap();
            let root = rrrah_cache::MemoryBudget::new(64 * 1024);
            let mut cache = model_cache_with_swap(
                Some(parent.path()),
                false,
                rrrah_cache::CacheLimits {
                    max_bytes: 64 * 1024,
                    max_entries: Some(1),
                    ttl: None,
                },
                cli.swap_config(),
                Some(&root),
            );
            let mut request = DecodeRequest::new(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/models")
                    .join(name),
            );
            request.memory_budget = Some(root.clone());
            let first = cache
                .load(&request, true, || {
                    rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
                })
                .unwrap();
            assert_eq!(cache.entries.len(), 1, "first admission: {name}");
            let expected = first.bounds();
            let mut expected_payload = Vec::new();
            rrrah_cache::SwapPayload::write_payload(
                &model_swap::ModelPayload::from_model(first.clone()).unwrap(),
                &mut expected_payload,
            )
            .unwrap();
            let second_path = parent.path().join(format!("second-{name}"));
            std::fs::copy(&request.path, &second_path).unwrap();
            let mut second_request = DecodeRequest::new(second_path);
            second_request.memory_budget = Some(root.clone());
            let second = cache
                .load(&second_request, true, || {
                    rrrah_decode::decode_model(&second_request).map_err(ModelLoadError::Decode)
                })
                .unwrap();
            drop(first);
            drop(second);
            cache.swap.as_ref().unwrap().wait_idle().unwrap();
            assert_eq!(cache.swap.as_ref().unwrap().stats().writes, 1, "spill: {name}");
            let visible = cache.visible.clone();
            let pressure = root.try_reserve(root.available_bytes()).unwrap();
            assert!(
                cache
                    .load(&request, false, || rrrah_decode::decode_model(&request)
                        .map_err(ModelLoadError::Decode))
                    .is_err()
            );
            assert_eq!(cache.visible, visible);
            assert_eq!(cache.swap.as_ref().unwrap().stats().errors, 0);
            drop(pressure);
            let background = cache
                .load(&request, false, || panic!("background swap hit invoked decoder"))
                .unwrap();
            assert_eq!(background.bounds(), expected);
            assert_eq!(cache.visible, visible);
            assert_eq!(cache.entries.len(), 1);
            drop(background);
            let restored = cache
                .load(&request, true, || panic!("swap hit invoked decoder"))
                .unwrap();
            assert_eq!(restored.bounds(), expected);
            match &restored {
                rrrah_decode::DecodedModel::Stl(mesh) => assert!(mesh.is_managed()),
                rrrah_decode::DecodedModel::Off(mesh) => assert!(mesh.is_managed()),
                rrrah_decode::DecodedModel::Obj(mesh) => assert!(mesh.is_managed()),
                rrrah_decode::DecodedModel::Ply(mesh) => assert!(mesh.is_managed()),
            }
            let mut restored_payload = Vec::new();
            rrrah_cache::SwapPayload::write_payload(
                &model_swap::ModelPayload::from_model(restored.clone()).unwrap(),
                &mut restored_payload,
            )
            .unwrap();
            assert_eq!(restored_payload, expected_payload);
            assert_eq!(cache.swap.as_ref().unwrap().stats().reads, 2);
            assert!(cache.visible.is_some());
            drop(restored);
            cache.swap.as_ref().unwrap().wait_idle().unwrap();
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn impossible_restore_limit_does_not_evict_unpinned_models() {
        let parent = tempfile::tempdir().unwrap();
        let cli = Cli::try_parse_from(["rrrah", "--swap-mb", "1", "--swap-restore-mb", "0"]).unwrap();
        let mut cache = model_cache_with_swap(
            Some(parent.path()),
            false,
            rrrah_cache::CacheLimits::bytes(4096),
            cli.swap_config(),
            None,
        );
        let request = DecodeRequest::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/models/triangle.stl"),
        );
        let model = cache
            .load(&request, true, || {
                rrrah_decode::decode_model(&request).map_err(ModelLoadError::Decode)
            })
            .unwrap();
        let key = cache.visible.take().unwrap();
        cache
            .swap
            .as_ref()
            .unwrap()
            .enqueue(key.clone(), model_swap::ModelPayload::from_model(model).unwrap());
        cache.entries.remove(&key);
        cache.swap.as_ref().unwrap().wait_idle().unwrap();
        let other = parent.path().join("other.stl");
        std::fs::copy(&request.path, &other).unwrap();
        let other_request = DecodeRequest::new(other);
        drop(
            cache
                .load(&other_request, false, || {
                    rrrah_decode::decode_model(&other_request).map_err(ModelLoadError::Decode)
                })
                .unwrap(),
        );
        let weight = cache.entries.resident_weight();
        assert!(weight > 0);
        assert!(
            cache
                .load(&request, true, || Err(ModelLoadError::Message(
                    "decoder deliberately unavailable".into()
                )))
                .is_err()
        );
        assert_eq!(cache.entries.resident_weight(), weight);
        assert_eq!(cache.entries.len(), 1);
    }
    #[test]
    fn model_swap_cli_is_independent_and_no_cache_disables_it() {
        let cli = Cli::try_parse_from([
            "rrrah",
            "--swap-mb",
            "7",
            "--swap-count",
            "3",
            "--swap-ttl-secs",
            "9",
            "--swap-queue-count",
            "2",
            "--swap-restore-mb",
            "0",
        ])
        .unwrap();
        let config = cli.swap_config().unwrap();
        assert_eq!(config.limits.max_bytes, 7 * 1024 * 1024);
        assert_eq!(config.limits.max_entries, Some(3));
        assert_eq!(config.limits.ttl, Some(Duration::from_secs(9)));
        assert_eq!(config.queue_count, 2);
        assert_eq!(config.restore_bytes, 0);
        for args in [
            vec!["rrrah"],
            vec!["rrrah", "--swap-mb", "7", "--no-cache"],
            vec!["rrrah", "--swap-mb", "7", "--swap-count", "0"],
        ] {
            assert!(Cli::try_parse_from(args).unwrap().swap_config().is_none());
        }
        assert!(Cli::try_parse_from(["rrrah", "--swap-queue-count", "1025"]).is_err());
    }
}

#[cfg(test)]
mod thumbnail_retry_tests {
    use super::*;
    #[test]
    #[ignore = "requires actual Metal device"]
    fn thumbnail_budget_callbacks_progress_without_surface_redraw() {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::METAL;
        let instance = wgpu::Instance::new(descriptor);
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).unwrap();
        assert_eq!(adapter.get_info().backend, wgpu::Backend::Metal);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        eprintln!("Thumbnail completion adapter: {:?}", adapter.get_info());
        let budget = rrrah_core::MemoryBudget::new(256);
        let textures = rrrah_core::MemoryBudget::new(8);
        let (started, observed) = bounded(1);
        let (release, gate) = bounded(1);
        let inspector = drop_inspection::DropInspector::with_inspector(move |_| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(15)).unwrap();
            Ok(drop_inspection::DropKind::File)
        });
        inspector.submit("blocked-metadata.png".into());
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        for _ in 0..2 {
            let mut strip = rrrah_gpu::FilmstripRenderer::new(
                &device,
                wgpu::TextureFormat::Rgba8UnormSrgb,
                [640.0, 480.0],
            )
            .with_texture_budget(textures.clone())
            .with_upload_queue_budget(budget.clone());
            strip.try_upload_tile(&device, &queue, 1, 1, &[255; 4]).unwrap();
            assert_eq!((textures.used(), budget.used()), (4, 256));
            assert!(strip.try_upload_tile(&device, &queue, 1, 1, &[0; 4]).is_err());
            assert_eq!((textures.used(), budget.used()), (4, 256));
            let completions = UploadCompletions::default();
            completions.track_submitted(&queue);
            drop(strip);
            // Dropping the renderer cannot retire an in-flight texture.
            assert_eq!((textures.used(), budget.used()), (4, 256));
            let deadline = Instant::now() + Duration::from_secs(10);
            while completions.poll(&device).unwrap() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!((textures.used(), budget.used()), (0, 0));
            assert!(
                inspector.try_recv().unwrap().is_none(),
                "GPU completion must not wait for metadata"
            );
        }
        eprintln!(
            "thumbnail upload completion: rounds=2; pressure_refused=2; metadata_blocked=true; root=0; queue=0"
        );
        release.send(()).unwrap();
    }

    #[test]
    fn retry_keeps_managed_pixels_and_rejects_expired_or_changed_source() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("cover.png");
        std::fs::write(&cover, [1u8; 32]).unwrap();
        let budget = rrrah_core::MemoryBudget::new(4);
        let pixels = budget.try_buffer(4, 255u8).unwrap().freeze();
        let now = Instant::now();
        let mut retry = DeferredThumbnail {
            validation: None,
            ready: gallery::ThumbnailReady {
                source_stamp: gallery::SourceStamp::read(&cover),
                index: 0,
                width: 1,
                height: 1,
                pixels: pixels.into(),
            },
            folder: dir.path().to_path_buf(),
            cover: cover.clone(),
            retry_at: now + Duration::from_millis(25),
            expires_at: now + Duration::from_secs(2),
        };
        let tile = gallery::FolderTile {
            folder: dir.path().to_path_buf(),
            cover,
        };
        assert!(retry.matches_tile(std::slice::from_ref(&tile)));
        assert!(!retry.matches_tile(&[]));
        assert!(!retry.due(now));
        assert!(retry.due(now + Duration::from_millis(25)));
        assert!(!retry.expired(now + Duration::from_secs(1)));
        assert!(retry.expired(now + Duration::from_secs(2)));
        assert_eq!(budget.used(), 4);
        std::fs::write(&tile.cover, [2u8; 64]).unwrap();
        let validator = source_validation::SourceValidator::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(valid) = retry.poll_source(&validator) {
                assert!(!valid);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        drop(retry);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod hdr_surface_policy_tests {
    use super::*;
    #[test]
    fn hdr_requires_matching_format_color_space_and_never_silently_falls_back() {
        let mut caps = wgpu::SurfaceCapabilities {
            formats: vec![wgpu::TextureFormat::Bgra8UnormSrgb],
            format_capabilities: vec![],
            present_modes: vec![wgpu::PresentMode::Fifo],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
        };
        assert!(select_viewer_surface(&caps, true).is_err());
        assert_eq!(
            select_viewer_surface(&caps, false).unwrap(),
            (wgpu::TextureFormat::Bgra8UnormSrgb, wgpu::SurfaceColorSpace::Auto)
        );
        caps.format_capabilities.push(wgpu::SurfaceFormatCapabilities {
            format: wgpu::TextureFormat::Rgba16Float,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB,
        });
        assert!(select_viewer_surface(&caps, true).is_err());
        caps.format_capabilities[0].color_spaces = wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR;
        assert_eq!(
            select_viewer_surface(&caps, true).unwrap(),
            (
                wgpu::TextureFormat::Rgba16Float,
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear
            )
        );
        caps.formats.clear();
        assert!(select_viewer_surface(&caps, false).is_err());
        assert!(select_viewer_surface(&caps, true).is_ok());
    }
}

#[cfg(test)]
mod gpr_preload_tests {
    use super::*;
    #[test]
    fn prepared_cr3_invalid_source_releases_encoded_credit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("invalid.CR3");
        let bytes = b"invalid bounded CR3 source";
        std::fs::write(&path, bytes).unwrap();
        let root = rrrah_core::MemoryBudget::new(1024);
        let mut request = DecodeRequest::new(&path);
        request.memory_budget = Some(root.clone());
        assert!(matches!(
            rrrah_decode::NativeCr3Decoder.prepare(&request),
            Err(rrrah_decode::DecodeError::NativeCr3(_))
        ));
        assert_eq!(root.used(), 0);
        assert_eq!(root.peak(), bytes.len() as u64);
        let empty = rrrah_core::MemoryBudget::new(0);
        request.memory_budget = Some(empty.clone());
        assert!(matches!(
            rrrah_decode::NativeCr3Decoder.prepare(&request),
            Err(rrrah_decode::DecodeError::Memory(_))
        ));
        assert_eq!(empty.peak(), 0);
    }

    #[test]
    #[ignore = "requires original local CR3; prepared snapshot ownership and bit oracle"]
    fn prepared_cr3_source_reuses_snapshot_and_releases_cancelled_owner() {
        let original = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let reference = rrrah_decode::NativeCr3Decoder
            .decode(&DecodeRequest::new(&original))
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let copy = directory.path().join("owned.CR3");
        std::fs::copy(&original, &copy).unwrap();
        let source_bytes = std::fs::metadata(&copy).unwrap().len();
        let pixel_bytes = reference.mosaic.pixels.len() as u64 * 2;
        let root = rrrah_core::MemoryBudget::new(source_bytes + pixel_bytes);
        let mut request = DecodeRequest::new(&copy);
        request.memory_budget = Some(root.clone());
        let prepared = rrrah_decode::NativeCr3Decoder.prepare(&request).unwrap();
        assert_eq!(prepared.minimum_pixel_bytes(), pixel_bytes);
        assert_eq!(prepared.source_bytes() as u64, source_bytes);
        assert_eq!(root.used(), source_bytes, "preparation allocated sensor pixels");
        std::fs::remove_file(&copy).unwrap(); // owned temporary copy only
        let decoded = prepared.decode().unwrap();
        assert_eq!(decoded.mosaic.pixels, reference.mosaic.pixels);
        assert_eq!(decoded.mosaic.metadata, reference.mosaic.metadata);
        assert_eq!(
            root.peak(),
            source_bytes + pixel_bytes,
            "encoded source was copied during decode"
        );
        drop(decoded);
        assert_eq!(root.used(), 0);
        std::fs::copy(&original, &copy).unwrap();
        let epoch = Arc::new(AtomicU64::new(1));
        request.cancellation = Some(GenerationToken::new(epoch.clone(), 1));
        let prepared = rrrah_decode::NativeCr3Decoder.prepare(&request).unwrap();
        epoch.store(2, Ordering::Release);
        assert!(matches!(
            prepared.decode(),
            Err(rrrah_decode::DecodeError::Cancelled)
        ));
        assert_eq!(root.used(), 0);
        request.cancellation = None;
        drop(rrrah_decode::NativeCr3Decoder.prepare(&request).unwrap());
        assert_eq!(root.used(), 0);
        eprintln!(
            "PREPARED_CR3 snapshot survives temporary source removal; all sensor bits/metadata exact; source+sensor peak exact; cancel/drop final=0"
        );
    }

    #[test]
    #[ignore = "manual original CR3 foreground prefetch priority qualification"]
    fn real_cr3_prefetch_leases_keep_nearest_in_both_directions() {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..5)
            .map(|i| {
                let path = dir.path().join(format!("{i}.CR3"));
                std::fs::copy(&source, &path).unwrap();
                std::fs::File::open(&path)
                    .unwrap()
                    .set_times(
                        std::fs::FileTimes::new()
                            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i)),
                    )
                    .unwrap();
                path
            })
            .collect();
        let root = rrrah_cache::MemoryBudget::new(512 * 1024 * 1024);
        let disk = DiskMosaicCache::with_max_bytes(dir.path().join("cache"), 512 * 1024 * 1024);
        let gate = Arc::new(DecodeGate::new());
        let request_for = |path: PathBuf| {
            let mut r = DecodeRequest::new(path);
            r.memory_budget = Some(root.clone());
            r
        };
        let key_for = |r: &DecodeRequest| {
            CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(&r.path).unwrap(),
                0,
                NativeRawDecoder.mosaic_recipe(r).unwrap(),
            )
        };
        let selected = request_for(paths[2].clone());
        let key = key_for(&selected);
        let visible = NativeRawDecoder.decode(&selected).unwrap().mosaic;
        let weight = visible.pixels.capacity_bytes();
        for direction in [gallery::NavDirection::Forward, gallery::NavDirection::Backward] {
            for limits in [
                rrrah_cache::CacheLimits {
                    max_bytes: 512 * 1024 * 1024,
                    max_entries: Some(2),
                    ttl: None,
                },
                rrrah_cache::CacheLimits {
                    max_bytes: weight * 2,
                    max_entries: None,
                    ttl: None,
                },
                rrrah_cache::CacheLimits {
                    max_bytes: weight * 2 + weight / 2,
                    max_entries: None,
                    ttl: None,
                },
            ] {
                let mut ram = MosaicRamCache::with_limits(limits);
                assert!(ram.insert_visible(key, visible.clone()));
                let bad = dir.path().join("corrupt.CR3");
                std::fs::write(&bad, b"truncated").unwrap();
                assert!(preload_raw_with_lease(&request_for(bad), &disk, &mut ram, None, 1, &gate).is_err());
                assert_eq!(ram.len(), 1);
                let planned = gallery::neighbour_prefetch_paths(
                    &paths,
                    2,
                    direction,
                    gallery::PrefetchWindow { behind: 1, ahead: 2 },
                );
                assert_eq!(planned.len(), 3);
                let nearest = request_for(planned[0].clone());
                let near_key = key_for(&nearest);
                assert_ne!(key, near_key);
                let (admitted, lease) =
                    preload_raw_with_lease(&nearest, &disk, &mut ram, None, 1, &gate).unwrap();
                assert!(admitted);
                let lease = lease.unwrap();
                assert_eq!(
                    &*lease.pixels, &*visible.pixels,
                    "prepared CR3 changed sensor samples"
                );
                assert_eq!(lease.metadata, visible.metadata);
                let before_far_peak = root.peak();
                for path in &planned[1..] {
                    let (admitted, extra) =
                        preload_raw_with_lease(&request_for(path.clone()), &disk, &mut ram, None, 1, &gate)
                            .unwrap();
                    assert!(!admitted);
                    assert!(extra.is_none());
                }
                assert_eq!(
                    root.peak(),
                    before_far_peak,
                    "protected count/byte budget allocated another RAW sensor"
                );
                let pressure = root.try_reserve(root.available_bytes()).unwrap();
                let (admitted, hit) =
                    preload_raw_with_lease(&nearest, &disk, &mut ram, None, 1, &gate).unwrap();
                assert!(admitted);
                let hit = hit.unwrap();
                assert!(hit.pixels.ptr_eq(&lease.pixels));
                assert_eq!(ram.visible(), Some(key));
                assert_eq!(ram.len(), 2);
                drop(hit);
                drop(pressure);
                drop(lease);
                let last = request_for(planned[2].clone());
                let (admitted, last_lease) =
                    preload_raw_with_lease(&last, &disk, &mut ram, None, 1, &gate).unwrap();
                assert!(admitted);
                drop(last_lease);
                assert!(ram.get_resident(&near_key).is_none());
                drop(ram);
                assert_eq!(root.used(), weight);
            }
        }
        drop(visible);
        assert_eq!(root.used(), 0);
        eprintln!(
            "RAW scoped prefetch: original CR3; both directions; count/bytes; failed neighbor; nearest retained; release admits farther; final=0"
        );
    }

    #[test]
    #[ignore = "requires local EOS R8 original for retained swap-pressure recovery"]
    fn real_cr3_retained_swap_reclaims_old_neighbor_under_root_pressure() {
        qualify_real_cr3_retained_pressure(RawPressureCase::Swap, None);
    }

    #[test]
    #[ignore = "requires local EOS R8 original for persistent-cache pressure recovery"]
    fn real_cr3_retained_disk_reclaims_old_neighbor_under_root_pressure() {
        qualify_real_cr3_retained_pressure(RawPressureCase::Persistent, None);
    }

    #[test]
    #[ignore = "requires local EOS R8 original for cold-source pressure recovery"]
    fn real_cr3_retained_cold_reclaims_old_neighbor_under_root_pressure() {
        qualify_real_cr3_retained_pressure(RawPressureCase::ColdSensor, None);
    }

    #[test]
    #[ignore = "requires local EOS R8 original for compressed-source pressure recovery"]
    fn real_cr3_retained_cold_source_reclaims_two_old_neighbors() {
        qualify_real_cr3_retained_pressure(RawPressureCase::ColdSource, None);
    }

    #[derive(Clone, Copy, Debug)]
    enum RawPressureCase {
        Swap,
        Persistent,
        ColdSensor,
        ColdSource,
    }

    #[test]
    #[ignore = "requires original EOS R8 CR3 and actual Metal SDR/HDR readback"]
    fn real_cr3_retained_pressure_metal_sdr_hdr() {
        let gpu = navigation_metal_readback::qualification_gpu().expect("required actual Metal");
        eprintln!("RAW retained-pressure adapter: {}", gpu.adapter_name());
        for case in [
            RawPressureCase::Swap,
            RawPressureCase::Persistent,
            RawPressureCase::ColdSensor,
            RawPressureCase::ColdSource,
        ] {
            qualify_real_cr3_retained_pressure(case, Some(&gpu));
        }
    }

    fn qualify_real_cr3_retained_pressure(
        case: RawPressureCase,
        gpu: Option<&navigation_metal_readback::GpuReadback>,
    ) {
        let persistent = matches!(case, RawPressureCase::Persistent);
        let cold = matches!(case, RawPressureCase::ColdSensor | RawPressureCase::ColdSource);
        let source_starved = matches!(case, RawPressureCase::ColdSource);
        let candidate: usize = if source_starved { 3 } else { 2 };

        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let directory = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(512 * 1024 * 1024);
        let requests: Vec<_> =
            (0..=candidate)
                .map(|i| {
                    let path = directory.path().join(format!("{i}.CR3"));
                    std::fs::copy(&source, &path).unwrap();
                    std::fs::File::open(&path)
                        .unwrap()
                        .set_times(std::fs::FileTimes::new().set_modified(
                            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i as u64),
                        ))
                        .unwrap();
                    let mut request = DecodeRequest::new(path);
                    request.memory_budget = Some(root.clone());
                    request
                })
                .collect();
        let keys: Vec<_> = requests
            .iter()
            .map(|request| {
                CacheKey::for_mosaic_recipe(
                    &SourceFingerprint::from_path(&request.path).unwrap(),
                    0,
                    NativeRawDecoder.mosaic_recipe(request).unwrap(),
                )
            })
            .collect();
        assert_ne!(keys[0], keys[1]);
        assert_ne!(keys[1], keys[2]);
        let baseline = NativeRawDecoder.decode(&requests[0]).unwrap().mosaic;
        let expected = gpu.map(|gpu| {
            (
                gpu.render(&baseline, [64, 64]).pixels,
                gpu.render_raw_half(&baseline, [63, 65]),
            )
        });
        let weight = baseline.pixels.capacity_bytes();
        let mut ram = MosaicRamCache::with_limits(rrrah_cache::CacheLimits {
            max_bytes: (candidate as u64 + 1) * weight,
            max_entries: Some(candidate + 1),
            ttl: None,
        });
        ram.enable_swap(
            rrrah_cache::MosaicSwapCache::new_with_budgets(
                directory.path(),
                rrrah_cache::MosaicSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(4 * weight),
                    queue_bytes: (candidate as u64 + 1) * weight,
                    queue_count: 4,
                    restore_bytes: candidate as u64 * weight,
                },
                retained_queue_budget((candidate as u64 + 1) * weight),
                root.child(candidate as u64 * weight),
            )
            .unwrap(),
        );
        let disk = DiskMosaicCache::with_max_bytes(directory.path().join("disk"), root.limit());
        for (index, key) in keys.iter().enumerate() {
            if cold && index == candidate {
                continue;
            }
            if persistent {
                disk.store(*key, &baseline).unwrap();
            } else {
                ram.swap().unwrap().enqueue(*key, baseline.clone());
            }
        }
        ram.swap().unwrap().wait_idle().unwrap();
        let gate = Arc::new(DecodeGate::new());
        let (_, selected) = preload_raw_with_lease(&requests[0], &disk, &mut ram, None, 1, &gate).unwrap();
        let selected = selected.unwrap();
        ram.mark_visible(&keys[0]);
        let (_, old) = preload_raw_with_lease(&requests[1], &disk, &mut ram, None, 1, &gate).unwrap();
        let old = old.unwrap();
        let extra = if source_starved {
            preload_raw_with_lease(&requests[2], &disk, &mut ram, None, 1, &gate)
                .unwrap()
                .1
        } else {
            None
        };
        assert_eq!(root.used(), (candidate as u64 + 1) * weight);
        let source_headroom = if matches!(case, RawPressureCase::ColdSensor) {
            std::fs::metadata(&source).unwrap().len()
        } else {
            0
        };
        let pressure = root
            .try_reserve(root.available_bytes() - source_headroom)
            .unwrap();
        let (admitted, lease) =
            preload_raw_with_lease(&requests[candidate], &disk, &mut ram, None, 1, &gate).unwrap();
        assert!(!admitted && lease.is_none());
        assert_eq!(
            ram.swap().unwrap().stats().reads,
            if persistent { 0 } else { candidate as u64 }
        );
        drop((old, extra));
        let (admitted, next) =
            preload_raw_with_lease(&requests[candidate], &disk, &mut ram, None, 1, &gate).unwrap();
        assert!(admitted);
        let next = next.unwrap();
        assert_eq!(&*next.pixels, &*baseline.pixels);
        assert_eq!(next.metadata, baseline.metadata);
        if let (Some(gpu), Some((sdr, hdr))) = (gpu, expected.as_ref()) {
            assert_eq!(&gpu.render(&next, [64, 64]).pixels, sdr);
            assert_eq!(&gpu.render_raw_half(&next, [63, 65]), hdr);
            assert_eq!(&gpu.render(&selected, [64, 64]).pixels, sdr);
            assert_eq!(&gpu.render_raw_half(&selected, [63, 65]), hdr);
            eprintln!("RAW {case:?}: recovered and selected Metal SDR64x64/HDR63x65 exact");
        }
        assert_eq!(
            ram.swap().unwrap().stats().reads,
            if persistent {
                0
            } else if cold {
                candidate as u64
            } else {
                candidate as u64 + 1
            }
        );
        assert_eq!(ram.visible(), Some(keys[0]));
        assert!(ram.get_lease(&keys[0]).unwrap().pixels.ptr_eq(&selected.pixels));
        assert_eq!(
            root.used(),
            root.limit() - source_headroom - if source_starved { weight } else { 0 }
        );
        ram.swap().unwrap().wait_idle().unwrap();
        ram.swap().unwrap().shutdown();
        drop((next, selected, ram, baseline, pressure));
        assert_eq!(root.used(), 0);
        eprintln!(
            "RAW retained {case:?}: original CR3; controlled root pressure and bounded restore pool; protected refusal then released neighbor replaced; swap-read counters checked; exact sensor/metadata; selected resident; final=0"
        );
    }

    #[test]
    #[ignore = "requires local EOS R8 original for retained warm RAW handoff"]
    fn real_cr3_prefetch_returns_first_ram_lease_under_pressure_and_ttl() {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let root = rrrah_cache::MemoryBudget::new(512 * 1024 * 1024);
        let mut request = DecodeRequest::new(source);
        request.memory_budget = Some(root.clone());
        let baseline = NativeRawDecoder.decode(&request).unwrap().mosaic;
        let recipe = NativeRawDecoder.mosaic_recipe(&request).unwrap();
        let key =
            CacheKey::for_mosaic_recipe(&SourceFingerprint::from_path(&request.path).unwrap(), 0, recipe);
        let weight = baseline.pixels.capacity_bytes();
        let directory = tempfile::tempdir().unwrap();
        let disk = DiskMosaicCache::with_max_bytes(directory.path().join("disk"), root.limit());
        let mut ram = MosaicRamCache::with_limits(rrrah_cache::CacheLimits {
            max_bytes: weight,
            max_entries: Some(1),
            ttl: Some(Duration::from_secs(1)),
        });
        assert!(ram.insert(key, baseline.clone()));
        let gate = Arc::new(DecodeGate::new());
        let ticket = gate.request_foreground();
        let permit = ticket.acquire_decode(|| false).unwrap();
        let pressure = root.try_reserve(root.available_bytes()).unwrap();
        let received = std::thread::scope(|scope| {
            let (done, completed) = std::sync::mpsc::channel();
            let request_ref = &request;
            let disk_ref = &disk;
            let ram_ref = &mut ram;
            let gate_ref = &gate;
            scope.spawn(move || {
                let _ = done.send(preload_raw_with_lease(
                    request_ref,
                    disk_ref,
                    ram_ref,
                    None,
                    1,
                    gate_ref,
                ));
            });
            let result = completed.recv_timeout(Duration::from_secs(5));
            // Unblock a broken cold fallback before joining, even on a timeout.
            drop(pressure);
            drop(permit);
            drop(ticket);
            result
        })
        .expect("warm RAW must not enter the blocked decode gate")
        .unwrap();
        assert!(received.0);
        let lease = received.1.expect("the initial RAM hit must retain its lease");
        assert!(lease.pixels.ptr_eq(&baseline.pixels));
        assert_eq!(lease.metadata, baseline.metadata);
        assert_eq!(&*lease.pixels, &*baseline.pixels);
        std::thread::sleep(Duration::from_millis(1100));
        assert!(ram.get_lease(&key).is_none(), "TTL still rejects new consumers");
        assert_eq!(ram.visible(), None);
        assert_eq!(root.used(), weight);
        let other =
            CacheKey::for_mosaic_recipe(&SourceFingerprint::from_path(&request.path).unwrap(), 1, recipe);
        assert!(!ram.can_admit_key_by_count(&other));
        drop(lease);
        assert!(ram.can_admit_key_by_count(&other));
        drop((ram, baseline));
        assert_eq!(root.used(), 0);
        eprintln!(
            "RAW warm handoff: original CR3, blocked decoder and exhausted root bypassed; same sensor allocation and metadata; TTL new consumers refused; held lease protects; final=0"
        );
    }

    #[test]
    #[ignore = "requires local EOS R8 tests/IMG_9043.CR3 fixture"]
    fn real_cr3_partial_protected_budget_skips_swap_until_lease_release() {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/IMG_9043.CR3");
        let directory = tempfile::tempdir().unwrap();
        let root = rrrah_cache::MemoryBudget::new(512 * 1024 * 1024);
        let requests: Vec<_> = (0..3)
            .map(|i| {
                let path = directory.path().join(format!("{i}.CR3"));
                std::fs::copy(&source, &path).unwrap();
                std::fs::File::open(&path)
                    .unwrap()
                    .set_times(
                        std::fs::FileTimes::new()
                            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i)),
                    )
                    .unwrap();
                let mut request = DecodeRequest::new(path);
                request.memory_budget = Some(root.clone());
                request
            })
            .collect();
        let keys: Vec<_> = requests
            .iter()
            .map(|request| {
                CacheKey::for_mosaic_recipe(
                    &SourceFingerprint::from_path(&request.path).unwrap(),
                    0,
                    NativeRawDecoder.mosaic_recipe(request).unwrap(),
                )
            })
            .collect();
        assert_ne!(keys[0], keys[1]);
        assert_ne!(keys[1], keys[2]);
        let selected = NativeRawDecoder.decode(&requests[0]).unwrap().mosaic;
        let nearest = NativeRawDecoder.decode(&requests[1]).unwrap().mosaic;
        let weight = selected.pixels.capacity_bytes();
        let mut ram = MosaicRamCache::with_limits(rrrah_cache::CacheLimits::bytes(weight * 2 + weight / 2));
        ram.enable_swap(
            rrrah_cache::MosaicSwapCache::new_with_budgets(
                directory.path(),
                rrrah_cache::MosaicSwapConfig {
                    limits: rrrah_cache::CacheLimits::bytes(root.limit()),
                    queue_bytes: root.limit(),
                    queue_count: 4,
                    restore_bytes: root.limit(),
                },
                retained_queue_budget(root.limit()),
                root.child(root.limit()),
            )
            .unwrap(),
        );
        assert!(ram.insert_visible(keys[0], selected.clone()));
        assert!(ram.insert(keys[1], nearest));
        let lease = ram.get_lease(&keys[1]).unwrap();
        ram.swap().unwrap().enqueue(keys[2], selected.clone());
        ram.swap().unwrap().wait_idle().unwrap();
        assert_eq!(ram.swap().unwrap().minimum_restore_weight(&keys[2]), Some(weight));
        assert!(ram.can_admit_key_by_minimum_weight(&keys[2], 2));
        assert!(!ram.can_admit_key_by_minimum_weight(&keys[2], weight));
        let disk = DiskMosaicCache::with_max_bytes(directory.path().join("persistent"), root.limit());
        let gate = Arc::new(DecodeGate::new());
        let before = (root.used(), root.peak());
        let (admitted, far) = preload_raw_with_lease(&requests[2], &disk, &mut ram, None, 1, &gate).unwrap();
        assert!(!admitted);
        assert!(far.is_none());
        assert_eq!(ram.swap().unwrap().stats().reads, 0);
        assert_eq!((root.used(), root.peak()), before);
        let pressure = root.try_reserve(root.available_bytes()).unwrap();
        let (admitted, warm) = preload_raw_with_lease(&requests[1], &disk, &mut ram, None, 1, &gate).unwrap();
        assert!(admitted);
        assert!(warm.as_ref().unwrap().pixels.ptr_eq(&lease.pixels));
        drop((warm, pressure, lease));
        let (admitted, far) = preload_raw_with_lease(&requests[2], &disk, &mut ram, None, 1, &gate).unwrap();
        assert!(admitted);
        let far = far.unwrap();
        assert_eq!(&*far.pixels, &*selected.pixels);
        assert_eq!(far.metadata, selected.metadata);
        assert_eq!(ram.swap().unwrap().stats().reads, 1);
        assert_eq!(ram.visible(), Some(keys[0]));
        assert!(
            ram.get_resident(&keys[0])
                .unwrap()
                .pixels
                .ptr_eq(&selected.pixels)
        );
        ram.swap().unwrap().wait_idle().unwrap();
        ram.swap().unwrap().shutdown();
        drop((far, ram, selected));
        assert_eq!(root.used(), 0);
        eprintln!(
            "RAW_PARTIAL_SWAP protected=2W capacity=2.5W refused_reads=0 retry_reads=1 sensor_metadata=exact warm_under_pressure=hit final=0"
        );
    }

    #[test]
    #[ignore = "requires pinned HERO9 GPR"]
    fn gpr_preload_hits_ram_and_disk_and_cancels_stale_generation() {
        let path = PathBuf::from(std::env::var("RRRAH_GPR_SOURCE").expect("RRRAH_GPR_SOURCE"));
        assert!(rrrah_decode::is_supported_raw_path(&path));
        assert!(rrrah_decode::is_supported_image_path(&path));
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskMosaicCache::with_max_bytes(dir.path().to_path_buf(), 512 * 1024 * 1024);
        let root = rrrah_cache::MemoryBudget::new(512 * 1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(root.clone());
        let recipe = NativeRawDecoder.mosaic_recipe(&request).unwrap();
        let fingerprint = SourceFingerprint::from_path(&request.path).unwrap();
        let key = CacheKey::for_mosaic_recipe(&fingerprint, 0, recipe);
        let gate = Arc::new(DecodeGate::new());
        let mut ram = MosaicRamCache::new(128 * 1024 * 1024);
        let blocker = root.try_reserve(root.limit()).unwrap();
        assert!(!preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        assert_eq!(root.used(), root.limit());
        drop(blocker);
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        assert_eq!(ram.visible(), None);
        let first = ram.get(&key).unwrap();
        let blocker = root.try_reserve(root.available_bytes()).unwrap();
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        drop(blocker);
        let hit = ram.get(&key).unwrap();
        assert!(first.pixels.ptr_eq(&hit.pixels));
        assert!(first.pixels.is_managed());
        disk.store(key, &first).unwrap();
        drop(hit);
        drop(ram);
        let mut ram = MosaicRamCache::new(128 * 1024 * 1024);
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
        assert_eq!(ram.visible(), None);
        let restored = ram.get(&key).unwrap();
        assert_eq!(first.metadata, restored.metadata);
        assert_eq!(&*first.pixels, &*restored.pixels);
        ram.mark_visible(&key);
        let generation = Arc::new(AtomicU64::new(2));
        request.cancellation = Some(GenerationToken::new(generation, 1));
        assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).is_err());
        assert_eq!(ram.visible(), Some(key));
        drop(first);
        drop(restored);
        drop(ram);
        assert_eq!(root.used(), 0);
    }

    #[test]
    #[ignore = "requires pinned HERO9 GPR"]
    fn gpr_neighbour_windows_preserve_visible_and_bound_count_and_bytes() {
        let source = std::env::var("RRRAH_GPR_SOURCE").expect("RRRAH_GPR_SOURCE");
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..5)
            .map(|i| {
                let path = dir.path().join(format!("{i}.GPR"));
                std::fs::copy(&source, &path).unwrap();
                std::fs::File::open(&path)
                    .unwrap()
                    .set_times(
                        std::fs::FileTimes::new()
                            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i)),
                    )
                    .unwrap();
                path
            })
            .collect();
        let root = rrrah_cache::MemoryBudget::new(256 * 1024 * 1024);
        let disk = DiskMosaicCache::with_max_bytes(dir.path().join("cache"), 256 * 1024 * 1024);
        let gate = Arc::new(DecodeGate::new());
        let request_for = |path: PathBuf| {
            let mut request = DecodeRequest::new(path);
            request.memory_budget = Some(root.clone());
            request
        };
        let key_for = |request: &DecodeRequest| {
            CacheKey::for_mosaic_recipe(
                &SourceFingerprint::from_path(&request.path).unwrap(),
                0,
                NativeRawDecoder.mosaic_recipe(request).unwrap(),
            )
        };
        let visible_request = request_for(paths[2].clone());
        let visible_key = key_for(&visible_request);
        let visible = NativeRawDecoder.decode(&visible_request).unwrap().mosaic;
        let sensor_bytes = visible.pixels.capacity_bytes();
        let mut ram = MosaicRamCache::with_limits(rrrah_cache::CacheLimits {
            max_bytes: 2 * sensor_bytes,
            max_entries: Some(2),
            ttl: None,
        });
        assert!(ram.insert_visible(visible_key, visible.clone()));
        for direction in [gallery::NavDirection::Forward, gallery::NavDirection::Backward] {
            let planned = gallery::neighbour_prefetch_paths(
                &paths,
                2,
                direction,
                gallery::PrefetchWindow { behind: 1, ahead: 2 },
            );
            assert_eq!(planned.len(), 3);
            assert_eq!(
                planned[0],
                paths[if direction == gallery::NavDirection::Forward {
                    3
                } else {
                    1
                }]
            );
            for path in planned {
                assert!(rrrah_decode::is_supported_raw_path(&path));
                let request = request_for(path);
                let key = key_for(&request);
                assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
                let warmed = ram.get(&key).unwrap();
                let blocker = root.try_reserve(root.available_bytes()).unwrap();
                assert!(preload_raw(&request, &disk, &mut ram, None, 1, &gate).unwrap());
                let hit = ram.get(&key).unwrap();
                assert!(hit.pixels.ptr_eq(&warmed.pixels));
                drop(blocker);
                assert_eq!(ram.len(), 2);
                assert_eq!(ram.visible(), Some(visible_key));
                assert!(ram.get(&visible_key).unwrap().pixels.ptr_eq(&visible.pixels));
                drop(hit);
                drop(warmed);
                assert_eq!(root.used(), 2 * sensor_bytes);
            }
        }
        drop(visible);
        drop(ram);
        assert_eq!(root.used(), 0);
    }
}

#[cfg(test)]
mod gpr_development_tests {
    use super::*;
    #[test]
    #[ignore = "requires pinned HERO9 GPR"]
    fn gpr_opcodes_trigger_default_quality_development() {
        let budget = rrrah_core::MemoryBudget::new(1024 * 1024 * 1024);
        let mut request = DecodeRequest::new(std::env::var("RRRAH_GPR_SOURCE").unwrap());
        request.memory_budget = Some(budget.clone());
        let mosaic = NativeRawDecoder.decode(&request).unwrap().mosaic;
        let (raster, _) = prepare_quality_raw(&mosaic, &request, None)
            .unwrap()
            .expect("GPR corrections must trigger development");
        assert_eq!((raster.width(), raster.height()), (5568, 4176));
        assert!(budget.peak() <= budget.limit());
        drop(raster);
        drop(mosaic);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    #[ignore = "requires pinned HERO9 GPR"]
    fn navigation_cancels_gpr_quality_development_after_float_admission() {
        let budget = rrrah_core::MemoryBudget::new(1024 * 1024 * 1024);
        let generation = Arc::new(AtomicU64::new(1));
        let mut request = DecodeRequest::new(std::env::var("RRRAH_GPR_SOURCE").unwrap());
        request.memory_budget = Some(budget.clone());
        let mosaic = NativeRawDecoder.decode(&request).unwrap().mosaic;
        request.cancellation = Some(GenerationToken::new(generation.clone(), 1));
        let worker = std::thread::spawn(move || prepare_quality_raw(&mosaic, &request, None));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        // The decoded sensor and compressed source peak are below this bound.
        // Observe live retained bytes, proving float development admission.
        while budget.used() <= 256 * 1024 * 1024 && !worker.is_finished() {
            assert!(std::time::Instant::now() < deadline, "float admission timed out");
            std::thread::yield_now();
        }
        assert!(budget.used() > 256 * 1024 * 1024);
        generation.store(2, Ordering::Release);
        let error = worker.join().unwrap().unwrap_err();
        assert!(error.to_lowercase().contains("cancel"), "{error}");
        assert_eq!(budget.used(), 0);
        let small = rrrah_core::MemoryBudget::new(128 * 1024 * 1024);
        let mut retry = DecodeRequest::new(std::env::var("RRRAH_GPR_SOURCE").unwrap());
        retry.memory_budget = Some(small.clone());
        let retained = NativeRawDecoder.decode(&retry).unwrap().mosaic;
        let sensor_bytes = retained.pixels.capacity_bytes();
        assert!(prepare_quality_raw(&retained, &retry, None).is_err());
        assert_eq!(small.used(), sensor_bytes);
        assert_eq!(retained.pixels.len(), 23_251_968);
        drop(retained);
        assert_eq!(small.used(), 0);
    }
}

#[cfg(test)]
mod fusion_warp_tests {
    use super::*;
    #[test]
    #[ignore = "requires pinned official Fusion GPR"]
    fn fusion_warp_triggers_quality_and_changes_corrected_channels() {
        let path = PathBuf::from(std::env::var("RRRAH_GPR_CORPUS").unwrap()).join("Fusion-back.GPR");
        let budget = rrrah_core::MemoryBudget::new(512 * 1024 * 1024);
        let mut request = DecodeRequest::new(path);
        request.memory_budget = Some(budget.clone());
        let mosaic = NativeRawDecoder.decode(&request).unwrap().mosaic;
        let lists = rrrah_decode::raw_development_opcodes(&request).unwrap();
        assert_eq!(lists.list3.len(), 1);
        let (corrected, _) = prepare_quality_raw(&mosaic, &request, None)
            .unwrap()
            .expect("warp must trigger quality");
        let plain = rrrah_core::develop::develop_raw(
            &mosaic,
            &Default::default(),
            &Default::default(),
            Some(&budget),
            &|| false,
        )
        .unwrap();
        assert_eq!((corrected.width(), corrected.height()), (3104, 3000));
        let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
            (corrected.pixels(), plain.pixels())
        else {
            panic!()
        };
        assert!(a.iter().zip(b.iter()).any(|(x, y)| x.to_bits() != y.to_bits()));
        drop(corrected);
        drop(plain);
        drop(mosaic);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod eps_preload_tests {
    use super::*;
    const EPS: &[u8] = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 4 4\n%%EndComments\n1 0 0 setrgbcolor 0 0 moveto 4 0 lineto 4 4 lineto 0 4 lineto closepath fill\n";
    #[test]
    fn expired_eps_preload_redecodes_without_invalidating_external_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("expired.eps");
        std::fs::write(&path, EPS).unwrap();
        for (max_bytes, max_entries) in [(256, None), (4096, Some(1))] {
            let root = rrrah_core::MemoryBudget::new(32 * 1024 * 1024);
            let mut request = DecodeRequest::new(&path);
            request.memory_budget = Some(root.clone());
            let mut cache = RasterDisplayCache::new(rrrah_cache::CacheLimits {
                max_bytes,
                max_entries,
                ttl: Some(std::time::Duration::ZERO),
            });
            let gate = Arc::new(DecodeGate::new());
            let (warmed, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
            let mut loads = 0;
            let (fresh, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                loads += 1;
                load_raster_for_display_typed(&request, None)
            })
            .unwrap();
            assert_eq!(loads, 1, "expired preload must not produce a cache hit");
            let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                (warmed.pixels(), fresh.pixels())
            else {
                panic!()
            };
            assert!(!a.ptr_eq(b));
            assert_eq!(&a[..], &b[..]);
            drop(cache);
            assert_eq!(root.used(), 512, "both external frames retain their own credit");
            drop(fresh);
            assert_eq!(root.used(), 256);
            drop(warmed);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn eps_neighbour_windows_reuse_preload_preserve_visible_and_cancel_stale() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..5)
            .map(|i| {
                let path = dir.path().join(format!("{i}.eps"));
                std::fs::write(&path, EPS).unwrap();
                path
            })
            .collect();
        for limits in [
            rrrah_cache::CacheLimits {
                max_bytes: 512,
                max_entries: None,
                ttl: None,
            },
            rrrah_cache::CacheLimits {
                max_bytes: 4096,
                max_entries: Some(2),
                ttl: None,
            },
        ] {
            let root = rrrah_core::MemoryBudget::new(32 * 1024 * 1024);
            let request_for = |path: PathBuf| {
                let mut request = DecodeRequest::new(path);
                request.memory_budget = Some(root.clone());
                request
            };
            let mut cache = RasterDisplayCache::new(limits);
            let gate = Arc::new(DecodeGate::new());
            let visible = request_for(paths[2].clone());
            let (frame, _) = load_cached_raster_for_display(&visible, None, &mut cache).unwrap();
            for direction in [gallery::NavDirection::Forward, gallery::NavDirection::Backward] {
                let planned = gallery::neighbour_prefetch_paths(
                    &paths,
                    2,
                    direction,
                    gallery::PrefetchWindow { behind: 1, ahead: 2 },
                );
                assert_eq!(planned.len(), 3);
                assert_eq!(
                    planned[0],
                    paths[if direction == gallery::NavDirection::Forward {
                        3
                    } else {
                        1
                    }]
                );
                for path in planned {
                    assert!(foreground_neighbour_supported(&path));
                    let request = request_for(path);
                    let (warmed, _) = preload_raster(&request, None, &mut cache, &gate).unwrap();
                    let (hit, _) = load_cached_raster_mode(&request, None, &mut cache, false, || {
                        panic!("EPS preload decoded again")
                    })
                    .unwrap();
                    let (rrrah_core::RasterPixels::Rgba32Float(a), rrrah_core::RasterPixels::Rgba32Float(b)) =
                        (warmed.pixels(), hit.pixels())
                    else {
                        panic!()
                    };
                    assert!(a.ptr_eq(b));
                    assert_eq!(cache.len(), 2);
                    assert_eq!(cache.resident_bytes(), 512);
                    drop(hit);
                    drop(warmed);
                    drop(
                        load_cached_raster_with(&visible, None, &mut cache, || {
                            panic!("visible EPS displaced")
                        })
                        .unwrap(),
                    );
                }
            }
            let generation = Arc::new(std::sync::atomic::AtomicU64::new(1));
            let mut stale = request_for(paths[0].clone());
            stale.cancellation = Some(rrrah_decode::GenerationToken::new(generation.clone(), 1));
            generation.store(2, std::sync::atomic::Ordering::Release);
            let used = root.used();
            assert!(preload_raster(&stale, None, &mut cache, &gate).is_err());
            assert_eq!(root.used(), used);
            drop(frame);
            drop(cache);
            assert_eq!(root.used(), 0);
        }
    }
    #[test]
    fn eps_source_vm_and_graphics_admission_errors_are_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pressure.eps");
        std::fs::write(&path, EPS).unwrap();
        for limit in [1, 1024, 65536, 1024 * 1024] {
            let root = rrrah_core::MemoryBudget::new(32 * 1024 * 1024);
            let held = root.try_reserve(root.limit() - limit).unwrap();
            let mut request = DecodeRequest::new(&path);
            request.memory_budget = Some(root.clone());
            let error = load_raster_for_display_typed(&request, None).unwrap_err();
            assert!(error.retryable_memory_pressure(), "available {limit}: {error}");
            drop(held);
            assert_eq!(root.used(), 0);
        }
    }
}
