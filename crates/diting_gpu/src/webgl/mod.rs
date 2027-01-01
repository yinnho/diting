//! Hardware-accelerated WebGL2 3D backend built on `diting_gpu`'s shared
//! `wgpu` `Device`/`Queue` (Metal on macOS, Vulkan on Linux / Android Pixel 5).
//!
//! Features:
//! - GLSL ES 1.00 & 3.00 → Vulkan GLSL 460 preprocessor, rewriter, and `naga`
//!   compiler with exact std140 uniform & attribute reflection;
//! - Shader module cache (`(vs_hash, fs_hash, attribs_hash)`) + `RenderPipeline`
//!   cache (`PipelineKey`) + `Sampler` cache;
//! - Dynamic-offset UBO arena + render-pass coalescing;
//! - Zero-copy VRAM texture exposure (`get_bind_group`) to `diting_gpu`'s page
//!   compositor (`encoder/mod.rs`) alongside `canvas2d_targets`.

pub(crate) mod cache;
pub(crate) mod executor;
pub(crate) mod glsl_parse;
pub(crate) mod glsl_preproc;
pub(crate) mod glsl_reflect;
pub(crate) mod glsl_rewrite;
pub(crate) mod resources;
pub mod types;

#[cfg(test)]
mod tests;

use rustc_hash::FxHashMap;

use cache::WebGlCaches;
use resources::{GpuProgram, WebGlContextGpu};
pub use types::{
    BoundAttribsMap, WebGlActiveInfo, WebGlAttribState, WebGlCacheStats, WebGlCmd, WebGlDrawState,
    WebGlLinkResult, WebGlUniformValue, WebGlUnpackParams,
};

/// Dynamic uniform buffer slice window bound at Group 0 bindings 0 & 1.
pub(crate) const UBO_BINDING_SIZE: u64 = 16_384;
const INITIAL_UBO_ARENA_BYTES: u64 = 64 * 1024 + UBO_BINDING_SIZE;

pub(crate) struct WebGlPool {
    pub caches: WebGlCaches,
    pub contexts: FxHashMap<u64, WebGlContextGpu>,
    pub ubo_bgl: wgpu::BindGroupLayout,
    pub ubo_buf: wgpu::Buffer,
    pub ubo_cap: u64,
    pub ubo_bg: wgpu::BindGroup,
    pub _dummy_2d: wgpu::Texture,
    pub dummy_2d_view: wgpu::TextureView,
    pub _dummy_cube: wgpu::Texture,
    pub dummy_cube_view: wgpu::TextureView,
    pub _dummy_depth: wgpu::Texture,
    pub dummy_depth_view: wgpu::TextureView,
}

impl WebGlPool {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let ubo_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diting_webgl.ubo_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let ubo_cap = INITIAL_UBO_ARENA_BYTES;
        let ubo_buf = create_ubo_arena_buf(device, ubo_cap);
        let ubo_bg = create_ubo_arena_bg(device, &ubo_bgl, &ubo_buf);

        // 1x1 opaque black RGBA8 dummy texture for unbound 2D samplers
        let dummy_2d = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("diting_webgl.dummy_2d"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_2d,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[0u8, 0, 0, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_2d_view = dummy_2d.create_view(&wgpu::TextureViewDescriptor::default());

        // 1x1x6 opaque black cubemap dummy
        let dummy_cube = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("diting_webgl.dummy_cube"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 6,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::Cube),
        });
        let dummy_cube_view = dummy_cube.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::Cube),
            ..Default::default()
        });

        // 1x1 depth dummy texture for unbound shadow samplers
        let dummy_depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("diting_webgl.dummy_depth"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let dummy_depth_view = dummy_depth.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            caches: WebGlCaches::new(),
            contexts: FxHashMap::default(),
            ubo_bgl,
            ubo_buf,
            ubo_cap,
            ubo_bg,
            _dummy_2d: dummy_2d,
            dummy_2d_view,
            _dummy_cube: dummy_cube,
            dummy_cube_view,
            _dummy_depth: dummy_depth,
            dummy_depth_view,
        }
    }

    pub(crate) fn ensure_ubo_arena(&mut self, device: &wgpu::Device, need_bytes: u64) {
        if need_bytes <= self.ubo_cap {
            return;
        }
        let max_buf = device.limits().max_buffer_size;
        let grown = need_bytes.next_power_of_two().min(max_buf).max(need_bytes);
        self.ubo_buf = create_ubo_arena_buf(device, grown);
        self.ubo_cap = grown;
        self.ubo_bg = create_ubo_arena_bg(device, &self.ubo_bgl, &self.ubo_buf);
    }

    /// Zero-copy VRAM texture BindGroup for `diting_gpu`'s page compositor.
    pub(crate) fn get_bind_group(&self, ctx_id: u64) -> Option<wgpu::BindGroup> {
        let ctx = self.contexts.get(&ctx_id)?;
        if !ctx.initialized {
            return None;
        }
        ctx.color_bg.clone()
    }

    pub(crate) fn remove(&mut self, ctx_id: u64) {
        self.contexts.remove(&ctx_id);
    }

    pub(crate) fn link_program(
        &mut self,
        device: &wgpu::Device,
        ctx_id: u64,
        prog_id: u32,
        vs_src: &str,
        fs_src: &str,
        bound_attribs: &BoundAttribsMap,
    ) -> WebGlLinkResult {
        match self.caches.get_or_compile_shader(
            device,
            &self.ubo_bgl,
            vs_src,
            fs_src,
            bound_attribs,
        ) {
            Ok(shader) => {
                let refl = &shader.reflection;
                let active_attribs = refl.active_attribs.clone();
                let mut attrib_locations: Vec<(String, i32)> = refl
                    .attrib_locations
                    .iter()
                    .map(|(k, &v)| (k.clone(), v))
                    .collect();
                attrib_locations.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
                let active_uniforms = refl.active_uniforms.clone();
                let uniform_locations: Vec<(String, u32)> = refl
                    .uniform_lookup
                    .iter()
                    .map(|(k, &v)| (k.clone(), v))
                    .collect();

                let ctx = self
                    .contexts
                    .entry(ctx_id)
                    .or_insert_with(WebGlContextGpu::new);
                ctx.programs.insert(prog_id, GpuProgram::new(shader));

                WebGlLinkResult {
                    ok: true,
                    info_log: String::new(),
                    active_attribs,
                    attrib_locations,
                    active_uniforms,
                    uniform_locations,
                }
            }
            Err(err) => {
                tracing::warn!(prog_id, error = %err, "diting_webgl: shader link failed");
                WebGlLinkResult {
                    ok: false,
                    info_log: err,
                    active_attribs: Vec::new(),
                    attrib_locations: Vec::new(),
                    active_uniforms: Vec::new(),
                    uniform_locations: Vec::new(),
                }
            }
        }
    }
}

fn create_ubo_arena_buf(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("diting_webgl.ubo_arena"),
        size: size.max(UBO_BINDING_SIZE),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_ubo_arena_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    let sz = wgpu::BufferSize::new(UBO_BINDING_SIZE);
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("diting_webgl.ubo_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: buf,
                    offset: 0,
                    size: sz,
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: buf,
                    offset: 0,
                    size: sz,
                }),
            },
        ],
    })
}
