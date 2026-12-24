#![allow(
    clippy::cast_precision_loss,
    clippy::items_after_statements,
    clippy::needless_pass_by_value,
    clippy::too_many_lines
)]
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use anyhow::{Context, Result};

use crate::{
    Cli,
    app::PREVIEW_EDGE,
    duplicates::DuplicateReview,
    edit::Editor,
    gpu::{GridRenderer, TextureId},
    layout::Metrics,
    settings::{AppSettings, SettingsModal},
    state::LibraryState,
    thumbs::{self, ThumbJob},
    ui,
};

/// Offscreen render used by qualification runs and by the screenshot tool.
pub(crate) fn screenshot(
    cli: &Cli,
    state: LibraryState,
    editor: Option<Editor>,
    duplicates: Option<&DuplicateReview>,
    target: &Path,
) -> Result<()> {
    screenshot_with_settings(cli, state, editor, duplicates, None, target)
}

pub(crate) fn screenshot_with_settings(
    cli: &Cli,
    mut state: LibraryState,
    editor: Option<Editor>,
    duplicates: Option<&DuplicateReview>,
    settings_modal: Option<&SettingsModal>,
    target: &Path,
) -> Result<()> {
    let width = cli.width.max(320);
    let height = cli.height.max(200);
    let size = [width, height];
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    rrrah_gpu::GpuBackend::Auto
        .configure(&mut descriptor)
        .context("configure GPU backend")?;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .context("no GPU adapter for the offscreen render")?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .context("request offscreen device")?;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Library screenshot target"),
        size: wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut renderer = GridRenderer::new(
        &device,
        &queue,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        [size[0] as f32, size[1] as f32],
    );
    let metrics = Metrics::compute([size[0] as f32, size[1] as f32]);
    state.scroll = if state.is_lane_view() {
        metrics
            .lanes_layout(&state.lane_specs())
            .clamp_scroll(cli.scroll, metrics.grid)
    } else {
        metrics.clamp_scroll(cli.scroll, state.assets.len())
    };
    let mut textures: HashMap<String, TextureId> = HashMap::new();
    let mut failed_previews: HashSet<String> = HashSet::new();
    if let Some(review) = duplicates {
        if let Some(pair) = review.current_pair() {
            for (uuid, path) in [
                (pair.left.uuid.clone(), pair.left_path.clone()),
                (pair.right.uuid.clone(), pair.right_path.clone()),
            ] {
                let Some(path) = path else {
                    failed_previews.insert(uuid);
                    continue;
                };
                let job = ThumbJob {
                    uuid: uuid.clone(),
                    path,
                };
                if let Some(thumbnail) = thumbs::load(&job, PREVIEW_EDGE) {
                    let id = renderer.upload(
                        &device,
                        &queue,
                        thumbnail.width,
                        thumbnail.height,
                        &thumbnail.rgba,
                    );
                    textures.insert(uuid, id);
                } else {
                    failed_previews.insert(uuid);
                }
            }
        }
    } else {
        let mut visible = if state.is_lane_view() {
            metrics
                .lanes_layout(&state.lane_specs())
                .visible_indices(metrics.grid, state.scroll)
        } else {
            let mut indices = metrics
                .browse_split()
                .grid
                .visible_indices(state.scroll, state.assets.len());
            if state.selected < state.assets.len() && !indices.contains(&state.selected) {
                indices.push(state.selected);
            }
            indices
        };
        visible.sort_unstable();
        visible.dedup();
        for index in visible {
            let Some(asset) = state.assets.get(index) else {
                continue;
            };
            if textures.contains_key(&asset.uuid) {
                continue;
            }
            let Some(path) = state.asset_path(index) else {
                continue;
            };
            let job = ThumbJob {
                uuid: asset.uuid.clone(),
                path,
            };
            if let Some(thumbnail) = thumbs::load(&job, cli.edge) {
                let id = renderer.upload(
                    &device,
                    &queue,
                    thumbnail.width,
                    thumbnail.height,
                    &thumbnail.rgba,
                );
                textures.insert(asset.uuid.clone(), id);
            }
        }
    }
    let offscreen_settings = AppSettings::default();
    ui::build(
        &mut renderer,
        &ui::UiInput {
            state: &state,
            metrics: &metrics,
            textures: &textures,
            hover: None,
            hover_lane: None,
            editor: editor.as_ref(),
            duplicates,
            failed_previews: &failed_previews,
            duplicate_hover: None,
            lightbox: false,
            lane_review: None,
            preview_textures: &textures,
            settings: &offscreen_settings,
            settings_modal,
            settings_hover: None,
            header_settings_hover: false,
            catalog_label: "OFFSCREEN",
            settings_path_label: "SESSION ONLY",
        },
    );
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("Library screenshot"),
    });
    renderer.encode(&device, &queue, &mut encoder, &view);
    let row_bytes = size[0] * 4;
    let padded_row = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Library screenshot readback"),
        size: u64::from(padded_row) * u64::from(size[1]),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row),
                rows_per_image: Some(size[1]),
            },
        },
        wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let (sender, receiver) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    device.poll(wgpu::PollType::wait_indefinitely())?;
    receiver.recv().context("readback was dropped")??;
    let pixels = {
        let mapped = readback.slice(..).get_mapped_range();
        let mut pixels = Vec::with_capacity(size[0] as usize * size[1] as usize * 4);
        for row in 0..size[1] as usize {
            let start = row * padded_row as usize;
            pixels.extend_from_slice(&mapped[start..start + row_bytes as usize]);
        }
        pixels
    };
    readback.unmap();
    let file =
        std::fs::File::create(target).with_context(|| format!("create screenshot {}", target.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    use image::ImageEncoder as _;
    image::codecs::png::PngEncoder::new(&mut writer)
        .write_image(&pixels, size[0], size[1], image::ExtendedColorType::Rgba8)
        .context("encode screenshot PNG")?;
    println!(
        "{{\"screenshot\":{:?},\"assets\":{},\"thumbnails\":{},\"duplicates\":{}}}",
        target.display().to_string(),
        state.assets.len(),
        textures.len(),
        duplicates.map_or(0, super::duplicates::DuplicateReview::group_count)
    );
    Ok(())
}
