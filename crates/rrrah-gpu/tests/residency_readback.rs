//! Headless GPU readback oracle tests for paged RAW tile residency and
//! persistent staging ring operating strictly below the full-frame atlas cap.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

mod common;

use common::{GpuReadback, READBACK_FORMAT, pattern_mosaic};
use rrrah_core::MemoryBudget;
use rrrah_gpu::{GpuError, RawRenderer, ResidencyError, TileCoord, TilingOverrides, ViewParameters};

const FRAME: [u32; 2] = [256, 256];
const WHITE: f32 = 65_535.0;

fn gpu() -> Option<GpuReadback> {
    let gpu = GpuReadback::new();
    if gpu.is_none() {
        eprintln!("residency_readback: no GPU adapter available; skipping test");
    }
    gpu
}

fn tile_with_halo_host(
    pixels: &[u16],
    width: u32,
    height: u32,
    tile_x: u32,
    tile_y: u32,
    tile_size: u32,
    halo: u32,
) -> Vec<u16> {
    let extent = (tile_size + 2 * halo) as usize;
    let mut out = vec![0_u16; extent * extent];
    let w = width as usize;
    let h = height as usize;
    let origin_x = (tile_x * tile_size) as isize - halo as isize;
    let origin_y = (tile_y * tile_size) as isize - halo as isize;
    for ly in 0..extent {
        let sy = (origin_y + ly as isize).clamp(0, h as isize - 1) as usize;
        for lx in 0..extent {
            let sx = (origin_x + lx as isize).clamp(0, w as isize - 1) as usize;
            out[ly * extent + lx] = pixels[sy * w + sx];
        }
    }
    out
}

#[test]
fn paged_residency_renders_below_full_frame_budget_and_matches_eager_oracle() {
    let Some(gpu) = gpu() else { return };
    let mosaic = pattern_mosaic(1024, 1024, WHITE, |x, y| {
        ((x.wrapping_mul(37).wrapping_add(y.wrapping_mul(17))) % 32_768) as u16
    });
    let tiling = TilingOverrides {
        tile_size: Some(256),
        tile_halo: Some(2),
    };

    // Full-frame eager atlas is 16 * 260 * 260 * 2 = 2,163,200 bytes.
    // A 1,536,000-byte budget must reject the eager path while fitting 4 paged
    // physical slots + page table + 3-segment staging ring (1,139,904 bytes).
    let budget_cap = 1_536_000_u64;
    let budget = MemoryBudget::new(budget_cap);
    let mut renderer = RawRenderer::new_with_budget(&gpu.device, READBACK_FORMAT, budget.clone());
    assert!(
        matches!(
            renderer.upload_mosaic_with_tiling(&gpu.device, &gpu.queue, &mosaic, tiling),
            Err(GpuError::AtlasTooLarge { .. } | GpuError::Memory(_))
        ),
        "eager upload must not fit below full-frame budget"
    );
    assert_eq!(budget.used(), 0);

    let plan = renderer
        .begin_paged_mosaic(&gpu.device, &gpu.queue, &mosaic.metadata, tiling, 4, 3)
        .unwrap();
    let total_paged = plan.resident_pool_bytes + plan.page_table_bytes + plan.staging_ring_bytes;
    assert!(
        total_paged < plan.full_frame_atlas_bytes,
        "paged bytes {total_paged} must be strictly below full-frame {}",
        plan.full_frame_atlas_bytes
    );
    assert_eq!(plan.slot_capacity, 4);
    assert_eq!(plan.staging_segments, 3);
    assert!(budget.peak() <= budget_cap);

    let mut oracle = RawRenderer::new(&gpu.device, READBACK_FORMAT);
    oracle
        .upload_mosaic_with_tiling(&gpu.device, &gpu.queue, &mosaic, tiling)
        .unwrap();

    for (generation, pan) in [(1_u64, [0.0_f32, 0.0]), (2_u64, [320.0_f32, 260.0])] {
        let view = ViewParameters {
            viewport: [FRAME[0] as f32, FRAME[1] as f32],
            pan,
            zoom: 4.0,
            exposure_stops: 0.0,
        };
        let step = renderer
            .upload_visible_tiles_from_mosaic(&gpu.device, &gpu.queue, &mosaic, view, generation, || false)
            .unwrap();
        assert!(
            step.visible_tiles <= 4,
            "got {} visible tiles",
            step.visible_tiles
        );
        oracle.update_view(&gpu.queue, view);
        let paged_frame = gpu.render_existing_raw(&renderer, FRAME);
        let eager_frame = gpu.render_existing_raw(&oracle, FRAME);
        assert_eq!(
            paged_frame.pixels, eager_frame.pixels,
            "paged residency frame must match eager oracle bit-for-bit at gen={generation} pan={pan:?}"
        );
    }

    let snap = renderer.residency_snapshot().unwrap();
    assert!(snap.evictions > 0, "panning across tiles must trigger eviction");
    assert!(budget.peak() <= budget_cap);

    renderer.clear_image();
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(budget.used(), 0);
}

#[test]
fn paged_residency_accepts_direct_tile_uploads_without_full_mosaic() {
    let Some(gpu) = gpu() else { return };
    let mosaic = pattern_mosaic(1024, 1024, WHITE, |x, y| {
        ((x.wrapping_mul(19).wrapping_add(y.wrapping_mul(43))) % 16_384) as u16
    });
    let tiling = TilingOverrides {
        tile_size: Some(256),
        tile_halo: Some(2),
    };
    let mut renderer = RawRenderer::new(&gpu.device, READBACK_FORMAT);
    renderer
        .begin_paged_mosaic(&gpu.device, &gpu.queue, &mosaic.metadata, tiling, 4, 3)
        .unwrap();

    let center = TileCoord { x: 1, y: 1 };
    let tile_samples = tile_with_halo_host(&mosaic.pixels, 1024, 1024, 1, 1, 256, 2);
    let (slot, evicted) = renderer
        .upload_tile_with_halo(&gpu.device, &gpu.queue, center, &tile_samples, 1, center)
        .unwrap();
    assert_eq!(slot, 0);
    assert!(!evicted);

    // Zoom well inside tile (1, 1): pixels [256..512) x [256..512).
    let view = ViewParameters {
        viewport: [FRAME[0] as f32, FRAME[1] as f32],
        pan: [224.0, 224.0],
        zoom: 8.0,
        exposure_stops: 0.0,
    };
    renderer.update_view(&gpu.queue, view);
    let mut oracle = RawRenderer::new(&gpu.device, READBACK_FORMAT);
    oracle
        .upload_mosaic_with_tiling(&gpu.device, &gpu.queue, &mosaic, tiling)
        .unwrap();
    oracle.update_view(&gpu.queue, view);

    let paged_frame = gpu.render_existing_raw(&renderer, FRAME);
    let eager_frame = gpu.render_existing_raw(&oracle, FRAME);
    assert_eq!(paged_frame.pixels, eager_frame.pixels);

    // Rendering zoomed out with unuploaded tiles must remain safe (no crash/UB).
    renderer.update_view(
        &gpu.queue,
        ViewParameters {
            viewport: [FRAME[0] as f32, FRAME[1] as f32],
            zoom: 1.0,
            ..ViewParameters::default()
        },
    );
    let _safe_frame = gpu.render_existing_raw(&renderer, FRAME);
}

#[test]
fn paged_residency_device_loss_invalidates_slots_and_releases_budget() {
    let Some(gpu) = gpu() else { return };
    let mosaic = pattern_mosaic(1024, 1024, WHITE, |x, y| (x + y) as u16);
    let budget = MemoryBudget::new(1_536_000);
    let mut renderer = RawRenderer::new_with_budget(&gpu.device, READBACK_FORMAT, budget.clone());
    renderer
        .begin_paged_mosaic(
            &gpu.device,
            &gpu.queue,
            &mosaic.metadata,
            TilingOverrides {
                tile_size: Some(256),
                tile_halo: Some(2),
            },
            4,
            3,
        )
        .unwrap();
    assert!(budget.used() > 0);

    renderer.mark_residency_device_lost();
    assert_eq!(budget.used(), 0);
    assert!(renderer.residency_snapshot().unwrap().device_lost);
    let tile_samples = tile_with_halo_host(&mosaic.pixels, 1024, 1024, 0, 0, 256, 2);
    let err = renderer
        .upload_tile_with_halo(
            &gpu.device,
            &gpu.queue,
            TileCoord { x: 0, y: 0 },
            &tile_samples,
            1,
            TileCoord { x: 0, y: 0 },
        )
        .unwrap_err();
    assert!(matches!(err, GpuError::Residency(ResidencyError::DeviceLost)));
}
