//! A minimal 2D renderer for the library window: colored and text quads plus
//! one sampled texture per thumbnail.
//!
//! It deliberately reuses the viewer's HUD vertex format, bitmap text helper
//! and shader so text looks identical in both windows. There is no depth
//! buffer, no mip chain and no scissor state: the scene builder emits only
//! what is on screen, in back-to-front order.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::default_trait_access,
    clippy::too_many_lines
)]

use std::{collections::HashMap, mem::size_of};

use bytemuck::{Pod, Zeroable};
use rrrah_gpu::{HUD_SHADER, HudVertex, push_hud_text, push_quad};

use crate::layout::Rect;

const TEXTURE_SHADER: &str = r"
struct ViewportUniforms {
    viewport: vec2<f32>,
    _padding: vec2<f32>,
};

@group(0) @binding(0) var<uniform> uniforms: ViewportUniforms;
@group(1) @binding(0) var tile_texture: texture_2d<f32>;
@group(1) @binding(1) var tile_sampler: sampler;

struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(input: VertexInput) -> VertexOutput {
    var output: VertexOutput;
    let x = input.position.x / uniforms.viewport.x * 2.0 - 1.0;
    let y = 1.0 - input.position.y / uniforms.viewport.y * 2.0;
    output.position = vec4<f32>(x, y, 0.0, 1.0);
    output.uv = input.uv;
    return output;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(tile_texture, tile_sampler, input.uv);
}
";

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct TexVertex {
    position: [f32; 2],
    uv: [f32; 2],
}

impl TexVertex {
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: size_of::<Self>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: size_of::<[f32; 2]>() as u64,
                shader_location: 1,
            },
        ],
    };
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ViewportUniforms {
    viewport: [f32; 2],
    _padding: [f32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureId(usize);

#[derive(Debug)]
struct TextureSlot {
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

#[derive(Debug)]
struct TextureDraw {
    id: TextureId,
    first_vertex: u32,
    vertex_count: u32,
}

/// The whole 2D frame: solid quads, bitmap text and thumbnails.
#[derive(Debug)]
pub struct GridRenderer {
    color_pipeline: wgpu::RenderPipeline,
    texture_pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    texture_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    colors: Vec<HudVertex>,
    overlay_colors: Vec<HudVertex>,
    in_overlay: bool,
    texs: Vec<TexVertex>,
    draws: Vec<TextureDraw>,
    color_buffer: wgpu::Buffer,
    color_capacity: u64,
    color_count: u32,
    overlay_buffer: wgpu::Buffer,
    overlay_capacity: u64,
    overlay_count: u32,
    tex_buffer: wgpu::Buffer,
    tex_capacity: u64,
    textures: HashMap<TextureId, TextureSlot>,
    next_texture: usize,
    viewport: [f32; 2],
    clear: [f64; 4],
    text_scale: f32,
}

impl GridRenderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        viewport: [f32; 2],
    ) -> Self {
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Library uniform layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let uniforms = ViewportUniforms {
            viewport: [viewport[0].max(1.0), viewport[1].max(1.0)],
            _padding: [0.0; 2],
        };
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Library uniforms"),
            size: size_of::<ViewportUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Library uniform bind group"),
            layout: &uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Library texture layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let color_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Library color shader"),
            source: wgpu::ShaderSource::Wgsl(HUD_SHADER.into()),
        });
        let texture_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Library texture shader"),
            source: wgpu::ShaderSource::Wgsl(TEXTURE_SHADER.into()),
        });
        let color_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Library color pipeline layout"),
            bind_group_layouts: &[Some(&uniform_layout)],
            immediate_size: 0,
        });
        let texture_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Library texture pipeline layout"),
            bind_group_layouts: &[Some(&uniform_layout), Some(&texture_layout)],
            immediate_size: 0,
        });
        let color_pipeline = build_pipeline(
            device,
            "Library color pipeline",
            &color_module,
            &color_layout,
            &[Some(hud_vertex_layout())],
            format,
        );
        let texture_pipeline = build_pipeline(
            device,
            "Library texture pipeline",
            &texture_module,
            &texture_pipeline_layout,
            &[Some(TexVertex::LAYOUT)],
            format,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Library tile sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let color_capacity = 1 << 16;
        let tex_capacity = 1 << 16;
        Self {
            color_pipeline,
            texture_pipeline,
            uniform_buffer,
            uniform_bind_group,
            texture_layout,
            sampler,
            colors: Vec::new(),
            overlay_colors: Vec::new(),
            in_overlay: false,
            texs: Vec::new(),
            draws: Vec::new(),
            color_buffer: vertex_buffer(device, "Library color vertices", color_capacity),
            color_capacity,
            color_count: 0,
            overlay_buffer: vertex_buffer(device, "Library overlay vertices", color_capacity),
            overlay_capacity: color_capacity,
            overlay_count: 0,
            tex_buffer: vertex_buffer(device, "Library texture vertices", tex_capacity),
            tex_capacity,
            textures: HashMap::new(),
            next_texture: 0,
            viewport,
            clear: [0.055, 0.06, 0.07, 1.0],
            text_scale: 1.0,
        }
    }

    pub fn resize(&mut self, queue: &wgpu::Queue, viewport: [f32; 2]) {
        self.viewport = [viewport[0].max(1.0), viewport[1].max(1.0)];
        let uniforms = ViewportUniforms {
            viewport: self.viewport,
            _padding: [0.0; 2],
        };
        queue.write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
    }

    pub fn set_clear(&mut self, clear: [f64; 4]) {
        self.clear = clear;
    }

    pub fn set_text_scale(&mut self, scale: f32) {
        self.text_scale = scale.clamp(0.5, 2.0);
    }

    #[must_use]
    pub fn text_scale(&self) -> f32 {
        self.text_scale
    }

    /// Starts a new frame; all geometry from the previous frame is dropped.
    pub fn begin(&mut self) {
        self.colors.clear();
        self.overlay_colors.clear();
        self.texs.clear();
        self.draws.clear();
        self.in_overlay = false;
    }

    /// Afterwards colored geometry is drawn *after* the thumbnails, so panels
    /// and text are never overpainted by image quads.
    pub fn begin_overlay(&mut self) {
        self.in_overlay = true;
    }

    /// Temporarily routes colored quads and text to the post-image overlay
    /// pass so badge chips render on top of thumbnails and previews.
    pub fn with_overlay(&mut self, draw: impl FnOnce(&mut Self)) {
        let prev = self.in_overlay;
        self.in_overlay = true;
        draw(self);
        self.in_overlay = prev;
    }

    fn color_target(&mut self) -> &mut Vec<HudVertex> {
        if self.in_overlay {
            &mut self.overlay_colors
        } else {
            &mut self.colors
        }
    }

    pub fn quad(&mut self, rect: Rect, color: [f32; 4]) {
        let vertices = self.color_target();
        push_quad(vertices, rect.x, rect.y, rect.width, rect.height, color);
    }

    pub fn outline(&mut self, rect: Rect, thickness: f32, color: [f32; 4]) {
        let thickness = thickness.max(0.5);
        self.quad(Rect::new(rect.x, rect.y, rect.width, thickness), color);
        self.quad(
            Rect::new(rect.x, rect.bottom() - thickness, rect.width, thickness),
            color,
        );
        self.quad(Rect::new(rect.x, rect.y, thickness, rect.height), color);
        self.quad(
            Rect::new(rect.right() - thickness, rect.y, thickness, rect.height),
            color,
        );
    }

    pub fn text(&mut self, text: &str, x: f32, y: f32, scale: f32, color: [f32; 4]) {
        let eff_scale = scale * self.text_scale;
        let vertices = self.color_target();
        push_hud_text(vertices, text, x, y, eff_scale, color);
    }

    /// Number of characters that fit in `width` at `scale`.
    #[must_use]
    pub fn text_capacity(width: f32, scale: f32) -> usize {
        ((width / (6.0 * scale)).floor() as usize).max(1)
    }

    /// Draws `text` clipped to `width` characters, never producing glyphs
    /// outside the intended column.
    pub fn text_clipped(&mut self, text: &str, x: f32, y: f32, width: f32, scale: f32, color: [f32; 4]) {
        let limit = Self::text_capacity(width, scale * self.text_scale);
        let end = text.char_indices().nth(limit).map_or(text.len(), |(idx, _)| idx);
        self.text(&text[..end], x, y, scale, color);
    }

    pub fn image(&mut self, id: TextureId, rect: Rect) {
        self.push_textured_rect(id, rect, 0.0, 0.0, 1.0, 1.0);
    }

    pub fn image_cover(&mut self, id: TextureId, rect: Rect) {
        let Some(slot) = self.textures.get(&id) else {
            return;
        };
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        let (u0, v0, u1, v1) = cover_uv(slot.width, slot.height, rect);
        self.push_textured_rect_known(id, rect, u0, v0, u1, v1);
    }

    pub fn image_contain(&mut self, id: TextureId, rect: Rect) {
        let Some(slot) = self.textures.get(&id) else {
            return;
        };
        if rect.width <= 0.0 || rect.height <= 0.0 || slot.height == 0 {
            return;
        }
        let aspect = slot.width as f32 / slot.height as f32;
        let fitted = crate::layout::fit_rect(rect, aspect);
        self.push_textured_rect_known(id, fitted, 0.0, 0.0, 1.0, 1.0);
    }

    fn push_textured_rect(&mut self, id: TextureId, rect: Rect, u0: f32, v0: f32, u1: f32, v1: f32) {
        if !self.textures.contains_key(&id) {
            return;
        }
        self.push_textured_rect_known(id, rect, u0, v0, u1, v1);
    }

    fn push_textured_rect_known(&mut self, id: TextureId, rect: Rect, u0: f32, v0: f32, u1: f32, v1: f32) {
        let first_vertex = u32::try_from(self.texs.len()).unwrap_or(u32::MAX);
        let (x, y, w, h) = (rect.x, rect.y, rect.width, rect.height);
        let corners = [
            [x, y, u0, v0],
            [x + w, y, u1, v0],
            [x + w, y + h, u1, v1],
            [x, y, u0, v0],
            [x + w, y + h, u1, v1],
            [x, y + h, u0, v1],
        ];
        for [px, py, u, v] in corners {
            self.texs.push(TexVertex {
                position: [px, py],
                uv: [u, v],
            });
        }
        self.draws.push(TextureDraw {
            id,
            first_vertex,
            vertex_count: 6,
        });
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> TextureId {
        let width = width.max(1);
        let height = height.max(1);
        if rgba.len() < width as usize * height as usize * 4 {
            return self.upload(device, queue, 1, 1, &[255, 0, 255, 255]);
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Library thumbnail"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Library thumbnail bind group"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let id = TextureId(self.next_texture);
        self.next_texture += 1;
        self.textures.insert(
            id,
            TextureSlot {
                _texture: texture,
                bind_group,
                width,
                height,
            },
        );
        id
    }

    pub fn remove(&mut self, id: TextureId) {
        self.textures.remove(&id);
    }

    #[must_use]
    pub fn texture_size(&self, id: TextureId) -> Option<(u32, u32)> {
        self.textures.get(&id).map(|slot| (slot.width, slot.height))
    }

    /// Uploads the frame's vertex data and encodes one render pass that clears
    /// the target, draws colors and text, then samples each thumbnail.
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
    ) {
        self.color_count = write_growing(
            device,
            queue,
            &mut self.color_buffer,
            &mut self.color_capacity,
            "Library color vertices",
            &self.colors,
        );
        self.overlay_count = write_growing(
            device,
            queue,
            &mut self.overlay_buffer,
            &mut self.overlay_capacity,
            "Library overlay vertices",
            &self.overlay_colors,
        );
        write_growing(
            device,
            queue,
            &mut self.tex_buffer,
            &mut self.tex_capacity,
            "Library texture vertices",
            &self.texs,
        );
        if self.color_count == 0 && self.texs.is_empty() && self.overlay_count == 0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Library"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: self.clear[0],
                        g: self.clear[1],
                        b: self.clear[2],
                        a: self.clear[3],
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if self.color_count > 0 {
            pass.set_pipeline(&self.color_pipeline);
            pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            pass.set_vertex_buffer(0, self.color_buffer.slice(..));
            pass.draw(0..self.color_count, 0..1);
        }
        if !self.draws.is_empty() {
            pass.set_pipeline(&self.texture_pipeline);
            pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            pass.set_vertex_buffer(0, self.tex_buffer.slice(..));
            for draw in &self.draws {
                let Some(slot) = self.textures.get(&draw.id) else {
                    continue;
                };
                pass.set_bind_group(1, &slot.bind_group, &[]);
                pass.draw(draw.first_vertex..draw.first_vertex + draw.vertex_count, 0..1);
            }
        }
        if self.overlay_count > 0 {
            pass.set_pipeline(&self.color_pipeline);
            pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            pass.set_vertex_buffer(0, self.overlay_buffer.slice(..));
            pass.draw(0..self.overlay_count, 0..1);
        }
    }
}

fn hud_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: size_of::<HudVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x4,
                offset: size_of::<[f32; 2]>() as u64,
                shader_location: 1,
            },
        ],
    }
}

fn build_pipeline(
    device: &wgpu::Device,
    label: &str,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            buffers,
            compilation_options: Default::default(),
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn vertex_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn write_growing<T: Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    buffer: &mut wgpu::Buffer,
    capacity: &mut u64,
    label: &str,
    vertices: &[T],
) -> u32 {
    if vertices.is_empty() {
        return 0;
    }
    let bytes = bytemuck::cast_slice::<T, u8>(vertices);
    if bytes.len() as u64 > *capacity {
        *capacity = (bytes.len() as u64).next_power_of_two();
        *buffer = vertex_buffer(device, label, *capacity);
    }
    queue.write_buffer(buffer, 0, bytes);
    u32::try_from(vertices.len()).unwrap_or(u32::MAX)
}

fn cover_uv(img_w: u32, img_h: u32, rect: Rect) -> (f32, f32, f32, f32) {
    let img_aspect = img_w.max(1) as f32 / img_h.max(1) as f32;
    let box_aspect = rect.width / rect.height.max(1.0);
    if img_aspect > box_aspect {
        let keep_u = (box_aspect / img_aspect).clamp(0.0, 1.0);
        let u0 = (1.0 - keep_u) * 0.5;
        (u0, 0.0, 1.0 - u0, 1.0)
    } else {
        let keep_v = (img_aspect / box_aspect).clamp(0.0, 1.0);
        let v0 = (1.0 - keep_v) * 0.5;
        (0.0, v0, 1.0, 1.0 - v0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_uv_crops_center_without_distortion() {
        let rect = Rect::new(0.0, 0.0, 400.0, 300.0);
        assert_eq!(cover_uv(800, 600, rect), (0.0, 0.0, 1.0, 1.0));

        let (u0, v0, u1, v1) = cover_uv(1600, 600, rect);
        assert_eq!((v0, v1), (0.0, 1.0));
        assert!((u0 - 0.25).abs() < 1e-5 && (u1 - 0.75).abs() < 1e-5);

        let (u0, v0, u1, v1) = cover_uv(400, 600, rect);
        assert_eq!((u0, u1), (0.0, 1.0));
        assert!((v0 - 0.25).abs() < 1e-5 && (v1 - 0.75).abs() < 1e-5);
    }
}
