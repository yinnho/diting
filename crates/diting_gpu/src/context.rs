//! Lazy `wgpu` device/queue/pipeline initialization, `DITING_GPU` runtime knob
//! parsing, and dynamic GPU buffer management.

use std::sync::{Mutex, Once, OnceLock};

use crate::canvas2d::GpuCanvasPool;
use crate::shaders::{BLUR_WGSL, DOWNSAMPLE_WGSL, PRESENT_BLIT_WGSL, QUAD_WGSL, TEXTURED_WGSL};
use crate::surface::GpuSurfacePool;
use crate::target::{RenderTargetPool, TARGET_FORMAT};
use crate::tex_cache::GpuTextureCache;
use crate::types::{
    BlurUniform, DownsampleUniform, GpuGradientStop, QuadInstance, TexturedUniform, ViewportUniform,
};
use crate::vk_dmabuf_export::VkDmaBufPool;
use crate::webgl::WebGlPool;

/// Minimum dynamic uniform buffer offset alignment guaranteed by WebGPU / GLES 3.1.
pub(crate) const UNIFORM_ALIGN: usize = 256;

const INITIAL_QUAD_CAP: usize = 256;
const INITIAL_STOP_CAP: usize = 256;
const INITIAL_TEX_U_CAP: usize = 64;
const INITIAL_BLUR_U_CAP: usize = 16;
const INITIAL_DOWNSAMPLE_U_CAP: usize = 16;

pub(crate) fn build_required_limits(
    adapter_limits: &wgpu::Limits,
    adapter_name: &str,
) -> Result<wgpu::Limits, String> {
    if adapter_limits.max_storage_buffers_per_shader_stage < 2
        || adapter_limits.max_storage_buffers_in_vertex_stage < 1
        || adapter_limits.max_storage_buffers_in_fragment_stage < 2
    {
        return Err(format!(
            "adapter '{}' lacks fragment/vertex storage buffers (per_stage={}, vertex={}, fragment={})",
            adapter_name,
            adapter_limits.max_storage_buffers_per_shader_stage,
            adapter_limits.max_storage_buffers_in_vertex_stage,
            adapter_limits.max_storage_buffers_in_fragment_stage,
        ));
    }

    let mut required_limits =
        wgpu::Limits::downlevel_defaults().using_resolution(adapter_limits.clone());
    required_limits.max_storage_buffers_per_shader_stage = adapter_limits
        .max_storage_buffers_per_shader_stage
        .clamp(2, 4);
    required_limits.max_storage_buffers_in_vertex_stage = adapter_limits
        .max_storage_buffers_in_vertex_stage
        .clamp(1, required_limits.max_storage_buffers_per_shader_stage);
    required_limits.max_storage_buffers_in_fragment_stage = adapter_limits
        .max_storage_buffers_in_fragment_stage
        .clamp(2, required_limits.max_storage_buffers_per_shader_stage);
    required_limits.max_vertex_buffers = adapter_limits.max_vertex_buffers.min(16);
    required_limits.max_vertex_attributes = adapter_limits.max_vertex_attributes.min(16);
    Ok(required_limits)
}

pub(crate) fn checked_grow_capacity(
    need: usize,
    elem_size: usize,
    max_bytes: u64,
) -> Option<(usize, u64)> {
    let elem_u64 = u64::try_from(elem_size).ok()?;
    if elem_u64 == 0 {
        return None;
    }
    let min_bytes = u64::try_from(need).ok()?.checked_mul(elem_u64)?;
    if min_bytes > max_bytes {
        return None;
    }
    let max_elems = usize::try_from(max_bytes / elem_u64).unwrap_or(usize::MAX);
    let grown = need
        .checked_next_power_of_two()
        .map_or(max_elems, |p| p.min(max_elems))
        .max(need);
    let bytes = u64::try_from(grown).ok()?.checked_mul(elem_u64)?;
    (bytes <= max_bytes).then_some((grown, bytes))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GpuMode {
    Auto,
    Force,
    Disabled,
    Metal,
    Vulkan,
    Gles,
    Dx12,
    Software,
}

impl GpuMode {
    pub(crate) fn from_env() -> Self {
        let Ok(raw) = std::env::var("DITING_GPU") else {
            return Self::Auto;
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "1" | "true" | "auto" | "on" => Self::Auto,
            "force" | "always" => Self::Force,
            "0" | "false" | "off" | "cpu" | "none" | "disable" | "disabled" => Self::Disabled,
            "metal" => Self::Metal,
            "vulkan" | "vk" | "turnip" => Self::Vulkan,
            "gles" | "gl" | "opengl" | "panfrost" => Self::Gles,
            "dx12" | "d3d12" => Self::Dx12,
            "software" | "fallback" | "sw" => Self::Software,
            _ => Self::Auto,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Force => "force",
            Self::Disabled => "disabled",
            Self::Metal => "metal",
            Self::Vulkan => "vulkan",
            Self::Gles => "gles",
            Self::Dx12 => "dx12",
            Self::Software => "software",
        }
    }

    fn probe_order(self) -> &'static [wgpu::Backends] {
        match self {
            Self::Disabled => &[],
            Self::Metal => &[wgpu::Backends::METAL],
            Self::Vulkan => &[wgpu::Backends::VULKAN],
            Self::Dx12 => &[wgpu::Backends::DX12],
            #[cfg(target_os = "android")]
            Self::Gles => &[],
            #[cfg(not(target_os = "android"))]
            Self::Gles => &[wgpu::Backends::GL],
            #[cfg(target_os = "android")]
            Self::Auto | Self::Force | Self::Software => &[wgpu::Backends::VULKAN],
            #[cfg(target_os = "linux")]
            Self::Auto | Self::Force | Self::Software => {
                // Probe Vulkan in its own Instance first so `libEGL.so` is never
                // touched when a hardware Vulkan driver (Adreno/Turnip/RADV/ANV)
                // is available, while still falling back to GLES (Panfrost/Mali).
                &[wgpu::Backends::VULKAN, wgpu::Backends::GL]
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            Self::Auto | Self::Force | Self::Software => &[const {
                wgpu::Backends::METAL
                    .union(wgpu::Backends::VULKAN)
                    .union(wgpu::Backends::DX12)
                    .union(wgpu::Backends::GL)
            }],
        }
    }
}

/// Snapshot of the runtime GPU backend status (surfaced by `diting doctor`).
#[derive(Clone, Debug)]
pub struct GpuInfo {
    pub available: bool,
    pub mode: String,
    pub backend: String,
    pub adapter_name: String,
    pub device_type: String,
    pub reason: Option<String>,
    pub dmabuf: Option<crate::vk_dmabuf::VulkanDmaBufCaps>,
}

pub(crate) struct GpuRenderer {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: GpuInfo,

    pub quad_pipeline: wgpu::RenderPipeline,
    pub quad_replace_pipeline: wgpu::RenderPipeline,
    pub quad_bgl: wgpu::BindGroupLayout,
    pub textured_pipeline: wgpu::RenderPipeline,
    pub tex_u_bgl: wgpu::BindGroupLayout,
    pub tex_sample_bgl: wgpu::BindGroupLayout,
    pub blur_h_pipeline: wgpu::RenderPipeline,
    pub blur_v_pipeline: wgpu::RenderPipeline,
    pub blur_u_bgl: wgpu::BindGroupLayout,
    pub downsample_pipeline: wgpu::RenderPipeline,
    pub downsample_u_bgl: wgpu::BindGroupLayout,
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    pub bgra_blit_pipeline: wgpu::RenderPipeline,

    pub nearest_sampler: wgpu::Sampler,
    pub linear_sampler: wgpu::Sampler,

    pub vp_buf: wgpu::Buffer,
    pub quad_buf: wgpu::Buffer,
    pub quad_cap: usize,
    pub stop_buf: wgpu::Buffer,
    pub stop_cap: usize,
    pub quad_bg: wgpu::BindGroup,

    pub tex_u_buf: wgpu::Buffer,
    pub tex_u_cap: usize,
    pub tex_u_bg: wgpu::BindGroup,

    pub blur_u_buf: wgpu::Buffer,
    pub blur_u_cap: usize,
    pub blur_u_bg: wgpu::BindGroup,

    pub downsample_u_buf: wgpu::Buffer,
    pub downsample_u_cap: usize,
    pub downsample_u_bg: wgpu::BindGroup,

    pub targets: RenderTargetPool,
    pub surfaces: GpuSurfacePool,
    pub canvases: GpuCanvasPool,
    pub webgl: WebGlPool,
    pub tex_cache: GpuTextureCache,
    pub vk_dmabufs: VkDmaBufPool,
    pub scratch_u8: Vec<u8>,
}

impl GpuRenderer {
    fn try_init(mode: GpuMode) -> Result<Self, String> {
        if mode == GpuMode::Disabled {
            return Err("disabled by DITING_GPU".to_string());
        }
        let probe_order = mode.probe_order();
        if probe_order.is_empty() {
            return Err(format!(
                "backend '{}' is not compiled into this target",
                mode.as_str()
            ));
        }

        let mut selected: Option<(wgpu::Adapter, wgpu::AdapterInfo)> = None;
        let mut last_err = String::from("no GPU adapter");
        for &backends in probe_order {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: mode == GpuMode::Software,
                apply_limit_buckets: false,
            })) {
                Ok(adapter) => {
                    let ainfo = adapter.get_info();
                    if mode != GpuMode::Software && ainfo.device_type == wgpu::DeviceType::Cpu {
                        last_err = format!(
                            "rejecting software adapter '{}' ({:?}); using multi-core CPU rasterizer",
                            ainfo.name, ainfo.backend
                        );
                        continue;
                    }
                    selected = Some((adapter, ainfo));
                    break;
                }
                Err(e) => {
                    last_err = format!("no GPU adapter: {e}");
                }
            }
        }
        let (adapter, ainfo) = selected.ok_or(last_err)?;

        let adapter_limits = adapter.limits();
        let required_limits = build_required_limits(&adapter_limits, &ainfo.name)?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("diting_gpu.device"),
            required_features: wgpu::Features::empty(),
            required_limits,
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            ..Default::default()
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let dmabuf = crate::vk_dmabuf::probe_vulkan_dmabuf_caps(&device);
        let info = GpuInfo {
            available: true,
            mode: mode.as_str().to_string(),
            backend: format!("{:?}", ainfo.backend),
            adapter_name: ainfo.name.clone(),
            device_type: format!("{:?}", ainfo.device_type),
            reason: None,
            dmabuf,
        };
        if let Some(ref caps) = info.dmabuf {
            tracing::info!(
                backend = %info.backend,
                adapter = %info.adapter_name,
                device_type = %info.device_type,
                dmabuf = %caps.summary(),
                "diting_gpu: hardware 2D renderer ready"
            );
        } else {
            tracing::info!(
                backend = %info.backend,
                adapter = %info.adapter_name,
                device_type = %info.device_type,
                "diting_gpu: hardware 2D renderer ready"
            );
        }

        let quad_shader = compile_wgsl(&device, "diting_gpu.quad_wgsl", QUAD_WGSL)?;
        let tex_shader = compile_wgsl(&device, "diting_gpu.textured_wgsl", TEXTURED_WGSL)?;
        let blur_shader = compile_wgsl(&device, "diting_gpu.blur_wgsl", BLUR_WGSL)?;
        let downsample_shader =
            compile_wgsl(&device, "diting_gpu.downsample_wgsl", DOWNSAMPLE_WGSL)?;
        let present_blit_shader =
            compile_wgsl(&device, "diting_gpu.present_blit_wgsl", PRESENT_BLIT_WGSL)?;

        let quad_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diting_gpu.quad_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let tex_u_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diting_gpu.tex_u_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(size_of::<TexturedUniform>() as u64),
                },
                count: None,
            }],
        });

        let blur_u_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diting_gpu.blur_u_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(size_of::<BlurUniform>() as u64),
                },
                count: None,
            }],
        });

        let downsample_u_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diting_gpu.downsample_u_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(size_of::<DownsampleUniform>() as u64),
                },
                count: None,
            }],
        });

        let tex_sample_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diting_gpu.tex_sample_bgl"),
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

        let alpha_blend = Some(wgpu::BlendState::ALPHA_BLENDING);
        let replace_blend = Some(wgpu::BlendState::REPLACE);

        let quad_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("diting_gpu.quad_pl"),
            bind_group_layouts: &[Some(&quad_bgl)],
            immediate_size: 0,
        });
        let quad_pipeline = create_pipeline(
            &device,
            "diting_gpu.quad_pipe",
            &quad_pl,
            &quad_shader,
            alpha_blend,
        );
        let quad_replace_pipeline = create_pipeline(
            &device,
            "diting_gpu.quad_replace_pipe",
            &quad_pl,
            &quad_shader,
            replace_blend,
        );

        let tex_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("diting_gpu.tex_pl"),
            bind_group_layouts: &[Some(&tex_u_bgl), Some(&tex_sample_bgl)],
            immediate_size: 0,
        });
        let textured_pipeline = create_pipeline(
            &device,
            "diting_gpu.tex_pipe",
            &tex_pl,
            &tex_shader,
            alpha_blend,
        );

        let blur_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("diting_gpu.blur_pl"),
            bind_group_layouts: &[Some(&blur_u_bgl), Some(&tex_sample_bgl)],
            immediate_size: 0,
        });
        let blur_h_pipeline = create_pipeline(
            &device,
            "diting_gpu.blur_h_pipe",
            &blur_pl,
            &blur_shader,
            replace_blend,
        );
        let blur_v_pipeline = create_pipeline(
            &device,
            "diting_gpu.blur_v_pipe",
            &blur_pl,
            &blur_shader,
            replace_blend,
        );

        let downsample_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("diting_gpu.downsample_pl"),
            bind_group_layouts: &[Some(&downsample_u_bgl), Some(&tex_sample_bgl)],
            immediate_size: 0,
        });
        let downsample_pipeline = create_pipeline(
            &device,
            "diting_gpu.downsample_pipe",
            &downsample_pl,
            &downsample_shader,
            replace_blend,
        );
        let present_blit_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("diting_gpu.present_blit_pl"),
            bind_group_layouts: &[Some(&tex_sample_bgl)],
            immediate_size: 0,
        });
        let bgra_blit_pipeline = create_pipeline_with_format(
            &device,
            "diting_gpu.bgra_blit_pipe",
            &present_blit_pl,
            &present_blit_shader,
            replace_blend,
            wgpu::TextureFormat::Bgra8Unorm,
        );

        let nearest_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("diting_gpu.nearest"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("diting_gpu.linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let vp_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("diting_gpu.vp"),
            size: size_of::<ViewportUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let quad_cap = INITIAL_QUAD_CAP;
        let quad_buf = create_storage_buf(
            &device,
            "diting_gpu.quads",
            (quad_cap * size_of::<QuadInstance>()) as u64,
        );
        let stop_cap = INITIAL_STOP_CAP;
        let stop_buf = create_storage_buf(
            &device,
            "diting_gpu.stops",
            (stop_cap * size_of::<GpuGradientStop>()) as u64,
        );
        let quad_bg = create_quad_bg(&device, &quad_bgl, &vp_buf, &quad_buf, &stop_buf);

        let tex_u_cap = INITIAL_TEX_U_CAP;
        let tex_u_buf = create_dyn_uniform_buf(
            &device,
            "diting_gpu.tex_u",
            (tex_u_cap * UNIFORM_ALIGN) as u64,
        );
        let tex_u_bg = create_dyn_uniform_bg(
            &device,
            &tex_u_bgl,
            &tex_u_buf,
            size_of::<TexturedUniform>() as u64,
        );

        let blur_u_cap = INITIAL_BLUR_U_CAP;
        let blur_u_buf = create_dyn_uniform_buf(
            &device,
            "diting_gpu.blur_u",
            (blur_u_cap * UNIFORM_ALIGN) as u64,
        );
        let blur_u_bg = create_dyn_uniform_bg(
            &device,
            &blur_u_bgl,
            &blur_u_buf,
            size_of::<BlurUniform>() as u64,
        );

        let downsample_u_cap = INITIAL_DOWNSAMPLE_U_CAP;
        let downsample_u_buf = create_dyn_uniform_buf(
            &device,
            "diting_gpu.downsample_u",
            (downsample_u_cap * UNIFORM_ALIGN) as u64,
        );
        let downsample_u_bg = create_dyn_uniform_bg(
            &device,
            &downsample_u_bgl,
            &downsample_u_buf,
            size_of::<DownsampleUniform>() as u64,
        );

        let webgl = WebGlPool::new(&device, &queue);

        Ok(Self {
            device,
            queue,
            info,
            quad_pipeline,
            quad_replace_pipeline,
            quad_bgl,
            textured_pipeline,
            tex_u_bgl,
            tex_sample_bgl,
            blur_h_pipeline,
            blur_v_pipeline,
            blur_u_bgl,
            downsample_pipeline,
            downsample_u_bgl,
            bgra_blit_pipeline,
            nearest_sampler,
            linear_sampler,
            vp_buf,
            quad_buf,
            quad_cap,
            stop_buf,
            stop_cap,
            quad_bg,
            tex_u_buf,
            tex_u_cap,
            tex_u_bg,
            blur_u_buf,
            blur_u_cap,
            blur_u_bg,
            downsample_u_buf,
            downsample_u_cap,
            downsample_u_bg,
            targets: RenderTargetPool::new(),
            surfaces: GpuSurfacePool::new(),
            canvases: GpuCanvasPool::new(),
            webgl,
            tex_cache: GpuTextureCache::new(),
            vk_dmabufs: VkDmaBufPool::new(),
            scratch_u8: Vec::new(),
        })
    }

    pub(crate) fn ensure_quad_capacity(&mut self, quads: usize, stops: usize) -> bool {
        let need_q = quads.max(1);
        let need_s = stops.max(1);
        let limits = self.device.limits();
        let max_storage = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);

        let next_q = if need_q > self.quad_cap {
            let Some(grown) = checked_grow_capacity(need_q, size_of::<QuadInstance>(), max_storage)
            else {
                return false;
            };
            Some(grown)
        } else {
            None
        };
        let next_s = if need_s > self.stop_cap {
            let Some(grown) =
                checked_grow_capacity(need_s, size_of::<GpuGradientStop>(), max_storage)
            else {
                return false;
            };
            Some(grown)
        } else {
            None
        };

        let mut rebuilt = false;
        if let Some((cap, bytes)) = next_q {
            self.quad_cap = cap;
            self.quad_buf = create_storage_buf(&self.device, "diting_gpu.quads", bytes);
            rebuilt = true;
        }
        if let Some((cap, bytes)) = next_s {
            self.stop_cap = cap;
            self.stop_buf = create_storage_buf(&self.device, "diting_gpu.stops", bytes);
            rebuilt = true;
        }
        if rebuilt {
            self.quad_bg = create_quad_bg(
                &self.device,
                &self.quad_bgl,
                &self.vp_buf,
                &self.quad_buf,
                &self.stop_buf,
            );
        }
        true
    }

    pub(crate) fn ensure_tex_u_capacity(&mut self, draws: usize) -> bool {
        let need = draws.max(1);
        if need > self.tex_u_cap {
            let max_bytes = self
                .device
                .limits()
                .max_buffer_size
                .min(u64::from(u32::MAX));
            let Some((cap, bytes)) = checked_grow_capacity(need, UNIFORM_ALIGN, max_bytes) else {
                return false;
            };
            self.tex_u_cap = cap;
            self.tex_u_buf = create_dyn_uniform_buf(&self.device, "diting_gpu.tex_u", bytes);
            self.tex_u_bg = create_dyn_uniform_bg(
                &self.device,
                &self.tex_u_bgl,
                &self.tex_u_buf,
                size_of::<TexturedUniform>() as u64,
            );
        }
        true
    }

    pub(crate) fn ensure_blur_u_capacity(&mut self, draws: usize) -> bool {
        let need = draws.max(1);
        if need > self.blur_u_cap {
            let max_bytes = self
                .device
                .limits()
                .max_buffer_size
                .min(u64::from(u32::MAX));
            let Some((cap, bytes)) = checked_grow_capacity(need, UNIFORM_ALIGN, max_bytes) else {
                return false;
            };
            self.blur_u_cap = cap;
            self.blur_u_buf = create_dyn_uniform_buf(&self.device, "diting_gpu.blur_u", bytes);
            self.blur_u_bg = create_dyn_uniform_bg(
                &self.device,
                &self.blur_u_bgl,
                &self.blur_u_buf,
                size_of::<BlurUniform>() as u64,
            );
        }
        true
    }

    pub(crate) fn ensure_downsample_u_capacity(&mut self, draws: usize) -> bool {
        let need = draws.max(1);
        if need > self.downsample_u_cap {
            let max_bytes = self
                .device
                .limits()
                .max_buffer_size
                .min(u64::from(u32::MAX));
            let Some((cap, bytes)) = checked_grow_capacity(need, UNIFORM_ALIGN, max_bytes) else {
                return false;
            };
            self.downsample_u_cap = cap;
            self.downsample_u_buf =
                create_dyn_uniform_buf(&self.device, "diting_gpu.downsample_u", bytes);
            self.downsample_u_bg = create_dyn_uniform_bg(
                &self.device,
                &self.downsample_u_bgl,
                &self.downsample_u_buf,
                size_of::<DownsampleUniform>() as u64,
            );
        }
        true
    }

    pub(crate) fn shrink_transient_buffers(&mut self) {
        let mut rebuilt_quad_bg = false;
        if self.quad_cap > INITIAL_QUAD_CAP {
            self.quad_cap = INITIAL_QUAD_CAP;
            self.quad_buf = create_storage_buf(
                &self.device,
                "diting_gpu.quads",
                (self.quad_cap * size_of::<QuadInstance>()) as u64,
            );
            rebuilt_quad_bg = true;
        }
        if self.stop_cap > INITIAL_STOP_CAP {
            self.stop_cap = INITIAL_STOP_CAP;
            self.stop_buf = create_storage_buf(
                &self.device,
                "diting_gpu.stops",
                (self.stop_cap * size_of::<GpuGradientStop>()) as u64,
            );
            rebuilt_quad_bg = true;
        }
        if rebuilt_quad_bg {
            self.quad_bg = create_quad_bg(
                &self.device,
                &self.quad_bgl,
                &self.vp_buf,
                &self.quad_buf,
                &self.stop_buf,
            );
        }
        if self.tex_u_cap > INITIAL_TEX_U_CAP {
            self.tex_u_cap = INITIAL_TEX_U_CAP;
            self.tex_u_buf = create_dyn_uniform_buf(
                &self.device,
                "diting_gpu.tex_u",
                (self.tex_u_cap * UNIFORM_ALIGN) as u64,
            );
            self.tex_u_bg = create_dyn_uniform_bg(
                &self.device,
                &self.tex_u_bgl,
                &self.tex_u_buf,
                size_of::<TexturedUniform>() as u64,
            );
        }
        if self.blur_u_cap > INITIAL_BLUR_U_CAP {
            self.blur_u_cap = INITIAL_BLUR_U_CAP;
            self.blur_u_buf = create_dyn_uniform_buf(
                &self.device,
                "diting_gpu.blur_u",
                (self.blur_u_cap * UNIFORM_ALIGN) as u64,
            );
            self.blur_u_bg = create_dyn_uniform_bg(
                &self.device,
                &self.blur_u_bgl,
                &self.blur_u_buf,
                size_of::<BlurUniform>() as u64,
            );
        }
        if self.downsample_u_cap > INITIAL_DOWNSAMPLE_U_CAP {
            self.downsample_u_cap = INITIAL_DOWNSAMPLE_U_CAP;
            self.downsample_u_buf = create_dyn_uniform_buf(
                &self.device,
                "diting_gpu.downsample_u",
                (self.downsample_u_cap * UNIFORM_ALIGN) as u64,
            );
            self.downsample_u_bg = create_dyn_uniform_bg(
                &self.device,
                &self.downsample_u_bgl,
                &self.downsample_u_buf,
                size_of::<DownsampleUniform>() as u64,
            );
        }
        self.scratch_u8.clear();
        self.scratch_u8.shrink_to_fit();
    }
}

fn compile_wgsl(
    device: &wgpu::Device,
    label: &str,
    src: &str,
) -> Result<wgpu::ShaderModule, String> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(src.into()),
    });
    if let Some(err) = pollster::block_on(scope.pop()) {
        let info = pollster::block_on(module.get_compilation_info());
        let msgs: Vec<String> = info
            .messages
            .iter()
            .map(|m| {
                let loc = m
                    .location
                    .map(|l| format!("L{}:C{}", l.line_number, l.line_position))
                    .unwrap_or_default();
                format!("{loc} {}", m.message)
            })
            .collect();
        return Err(format!("{label}: {err}; {}", msgs.join(" | ")));
    }
    Ok(module)
}

fn create_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    create_pipeline_with_format(device, label, layout, shader, blend, TARGET_FORMAT)
}

fn create_pipeline_with_format(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    blend: Option<wgpu::BlendState>,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn create_storage_buf(device: &wgpu::Device, label: &str, bytes: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: bytes.max(64),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_dyn_uniform_buf(device: &wgpu::Device, label: &str, bytes: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: bytes.max(UNIFORM_ALIGN as u64),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_quad_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    vp_buf: &wgpu::Buffer,
    quad_buf: &wgpu::Buffer,
    stop_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("diting_gpu.quad_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: vp_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: quad_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: stop_buf.as_entire_binding(),
            },
        ],
    })
}

fn create_dyn_uniform_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buf: &wgpu::Buffer,
    binding_size: u64,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("diting_gpu.dyn_u_bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: buf,
                offset: 0,
                size: wgpu::BufferSize::new(binding_size),
            }),
        }],
    })
}

struct GlobalGpu {
    renderer: Option<GpuRenderer>,
    fallback_info: GpuInfo,
}

static GLOBAL_GPU: OnceLock<Mutex<GlobalGpu>> = OnceLock::new();
static WARMUP_ONCE: Once = Once::new();

pub(crate) fn warmup_gpu_async() {
    if GpuMode::from_env() == GpuMode::Disabled || GLOBAL_GPU.get().is_some() {
        return;
    }
    WARMUP_ONCE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("diting-gpu-init".to_string())
            .spawn(|| {
                let _ = global_slot();
            });
    });
}

pub(crate) fn gpu_is_initialized() -> bool {
    GLOBAL_GPU.get().is_some()
}

pub(crate) fn gpu_enabled_nonblocking() -> bool {
    if GpuMode::from_env() == GpuMode::Disabled {
        return false;
    }
    if let Some(slot) = GLOBAL_GPU.get() {
        return match slot.try_lock() {
            Ok(guard) => guard.renderer.is_some(),
            // Mutex is currently held by active GPU rendering (adapter exists).
            Err(_) => true,
        };
    }
    warmup_gpu_async();
    true
}

fn global_slot() -> &'static Mutex<GlobalGpu> {
    GLOBAL_GPU.get_or_init(|| {
        let mode = GpuMode::from_env();
        match GpuRenderer::try_init(mode) {
            Ok(renderer) => {
                let info = renderer.info.clone();
                Mutex::new(GlobalGpu {
                    renderer: Some(renderer),
                    fallback_info: info,
                })
            }
            Err(reason) => {
                tracing::debug!(mode = mode.as_str(), reason = %reason, "diting_gpu: using CPU fallback");
                Mutex::new(GlobalGpu {
                    renderer: None,
                    fallback_info: GpuInfo {
                        available: false,
                        mode: mode.as_str().to_string(),
                        backend: "none".to_string(),
                        adapter_name: String::new(),
                        device_type: "Cpu".to_string(),
                        reason: Some(reason),
                        dmabuf: None,
                    },
                })
            }
        }
    })
}

#[inline]
fn with_lock_if_initialized<R>(
    lock: &OnceLock<Mutex<GlobalGpu>>,
    f: impl FnOnce(&mut GpuRenderer) -> R,
) -> Option<R> {
    let slot = lock.get()?;
    let mut guard = slot.lock().ok()?;
    let renderer = guard.renderer.as_mut()?;
    Some(f(renderer))
}

/// Run `f` against the global [`GpuRenderer`] ONLY if one-time GPU
/// initialization has already completed. Never triggers `OnceLock::get_or_init`,
/// so cleanup/readback calls on an uninitialized GPU return `None` immediately
/// without blocking the main thread on adapter enumeration or shader compilation.
pub(crate) fn with_renderer_if_initialized<R>(f: impl FnOnce(&mut GpuRenderer) -> R) -> Option<R> {
    with_lock_if_initialized(&GLOBAL_GPU, f)
}

pub(crate) fn with_renderer<R>(f: impl FnOnce(&mut GpuRenderer) -> R) -> Option<R> {
    // Allow tests or runtime checks to observe DITING_GPU=0 cleanly before init.
    if GpuMode::from_env() == GpuMode::Disabled {
        return None;
    }
    let mut guard = global_slot().lock().ok()?;
    let renderer = guard.renderer.as_mut()?;
    Some(f(renderer))
}

pub(crate) fn current_gpu_info() -> GpuInfo {
    if GpuMode::from_env() == GpuMode::Disabled {
        return GpuInfo {
            available: false,
            mode: "disabled".to_string(),
            backend: "none".to_string(),
            adapter_name: String::new(),
            device_type: "Cpu".to_string(),
            reason: Some("disabled by DITING_GPU".to_string()),
            dmabuf: None,
        };
    }
    match global_slot().lock() {
        Ok(guard) => guard
            .renderer
            .as_ref()
            .map_or_else(|| guard.fallback_info.clone(), |r| r.info.clone()),
        Err(_) => GpuInfo {
            available: false,
            mode: GpuMode::from_env().as_str().to_string(),
            backend: "none".to_string(),
            adapter_name: String::new(),
            device_type: "Cpu".to_string(),
            reason: Some("GPU mutex poisoned".to_string()),
            dmabuf: None,
        },
    }
}

pub(crate) fn clear_caches() {
    if let Some(slot) = GLOBAL_GPU.get()
        && let Ok(mut guard) = slot.lock()
        && let Some(r) = guard.renderer.as_mut()
    {
        // Only evict stateless caches (uploaded texture cache & scratch render
        // targets) and shrink oversized transient upload buffers. Live `surfaces`
        // and `canvases` are session-owned VRAM backing stores released via
        // `destroy_gpu_surface` / `canvas2d_destroy`.
        r.tex_cache.clear();
        r.targets.clear();
        r.webgl.caches.clear_transient();
        r.shrink_transient_buffers();
    }
}

#[cfg(test)]
mod uninit_guard_tests {
    use super::*;

    #[test]
    fn with_lock_if_initialized_never_triggers_init_on_empty_lock() {
        let local_lock: OnceLock<Mutex<GlobalGpu>> = OnceLock::new();
        let mut called = false;
        let res = with_lock_if_initialized(&local_lock, |_| {
            called = true;
            42u32
        });
        assert_eq!(res, None);
        assert!(!called);
        assert!(
            local_lock.get().is_none(),
            "with_lock_if_initialized must never populate an uninitialized OnceLock"
        );
    }

    #[test]
    fn canvas2d_and_surface_cleanup_on_uninitialized_gpu_does_not_init() {
        let was_init = crate::gpu_is_initialized();
        let sid = crate::GpuSurfaceId::alloc();
        crate::canvas2d_destroy(u64::MAX);
        crate::destroy_gpu_surface(sid);
        assert!(crate::canvas2d_readback(u64::MAX).is_none());
        assert!(crate::surface_readback_full(sid).is_none());
        if !was_init {
            assert!(
                !crate::gpu_is_initialized(),
                "canvas2d_destroy / destroy_gpu_surface / readback must not cold-initialize GPU"
            );
        }
    }

    #[test]
    fn probe_order_never_mixes_gl_into_vulkan_first_probe() {
        let auto = GpuMode::Auto.probe_order();
        assert!(!auto.is_empty());
        #[cfg(target_os = "android")]
        {
            assert_eq!(auto, &[wgpu::Backends::VULKAN]);
            assert!(GpuMode::Gles.probe_order().is_empty());
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(auto, &[wgpu::Backends::VULKAN, wgpu::Backends::GL]);
        }
    }
}
