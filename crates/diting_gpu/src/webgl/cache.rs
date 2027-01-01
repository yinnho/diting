//! Shader module cache, render pipeline cache, and sampler cache for WebGL2.
//!
//! Ensures steady-state 3D frames perform zero GLSL recompilation and zero
//! `wgpu::Device::create_render_pipeline` calls.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHasher};

use super::glsl_reflect::{ProgramReflection, SamplerDim, SamplerScalar};
use super::glsl_rewrite::compile_webgl_program;
use super::types::{BoundAttribsMap, WebGlCacheStats};

const MAX_CACHED_SHADERS: usize = 256;
const MAX_CACHED_PIPELINES: usize = 1024;

pub(crate) struct CompiledShaderEntry {
    pub shader_uid: u64,
    pub vs_module: wgpu::ShaderModule,
    pub fs_module: wgpu::ShaderModule,
    pub reflection: ProgramReflection,
    pub tex_bgl: Option<wgpu::BindGroupLayout>,
    pub pipeline_layout: wgpu::PipelineLayout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ShaderCacheKey {
    pub vs_hash: u64,
    pub fs_hash: u64,
    pub attribs_hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BlendKey {
    pub color_src: wgpu::BlendFactor,
    pub color_dst: wgpu::BlendFactor,
    pub color_op: wgpu::BlendOperation,
    pub alpha_src: wgpu::BlendFactor,
    pub alpha_dst: wgpu::BlendFactor,
    pub alpha_op: wgpu::BlendOperation,
}

impl BlendKey {
    pub(crate) fn to_wgpu(self) -> wgpu::BlendState {
        wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: self.color_src,
                dst_factor: self.color_dst,
                operation: self.color_op,
            },
            alpha: wgpu::BlendComponent {
                src_factor: self.alpha_src,
                dst_factor: self.alpha_dst,
                operation: self.alpha_op,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct VertexAttrKey {
    pub location: u32,
    pub offset: u64,
    pub format: wgpu::VertexFormat,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct VertexBufLayoutKey {
    pub array_stride: u64,
    pub step_mode: wgpu::VertexStepMode,
    pub attrs: Vec<VertexAttrKey>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PipelineKey {
    pub shader_uid: u64,
    pub color_format: Option<wgpu::TextureFormat>,
    pub depth_format: Option<wgpu::TextureFormat>,
    pub topology: wgpu::PrimitiveTopology,
    pub strip_index_format: Option<wgpu::IndexFormat>,
    pub front_face: wgpu::FrontFace,
    pub cull_mode: Option<wgpu::Face>,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_compare: wgpu::CompareFunction,
    pub bias_constant: i32,
    pub bias_slope_bits: u32,
    pub blend: Option<BlendKey>,
    pub color_write_mask: wgpu::ColorWrites,
    pub vertex_layouts: Vec<VertexBufLayoutKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SamplerKey {
    pub min_filter: wgpu::FilterMode,
    pub mag_filter: wgpu::FilterMode,
    pub mipmap_filter: wgpu::MipmapFilterMode,
    pub address_u: wgpu::AddressMode,
    pub address_v: wgpu::AddressMode,
    pub compare: Option<wgpu::CompareFunction>,
}

pub(crate) struct WebGlCaches {
    shaders: FxHashMap<ShaderCacheKey, Arc<CompiledShaderEntry>>,
    pipelines: FxHashMap<PipelineKey, Arc<wgpu::RenderPipeline>>,
    samplers: FxHashMap<SamplerKey, Arc<wgpu::Sampler>>,
    next_shader_uid: u64,
    pub stats: WebGlCacheStats,
}

impl WebGlCaches {
    pub(crate) fn new() -> Self {
        Self {
            shaders: FxHashMap::default(),
            pipelines: FxHashMap::default(),
            samplers: FxHashMap::default(),
            next_shader_uid: 1,
            stats: WebGlCacheStats::default(),
        }
    }

    pub(crate) fn clear_transient(&mut self) {
        if self.pipelines.len() > MAX_CACHED_PIPELINES / 2 {
            self.pipelines.clear();
        }
    }

    pub(crate) fn get_or_compile_shader(
        &mut self,
        device: &wgpu::Device,
        ubo_bgl: &wgpu::BindGroupLayout,
        vs_src: &str,
        fs_src: &str,
        bound_attribs: &BoundAttribsMap,
    ) -> Result<Arc<CompiledShaderEntry>, String> {
        let key = ShaderCacheKey {
            vs_hash: hash_str(vs_src),
            fs_hash: hash_str(fs_src),
            attribs_hash: hash_bound_attribs(bound_attribs),
        };
        if let Some(hit) = self.shaders.get(&key) {
            self.stats.shader_hits += 1;
            return Ok(Arc::clone(hit));
        }
        self.stats.shader_misses += 1;

        let compiled = compile_webgl_program(vs_src, fs_src, bound_attribs)?;

        let vs_module = create_naga_shader_module(device, "diting_webgl.vs", compiled.vs_module)
            .map_err(|e| format!("VS wgpu shader error: {e}"))?;
        let fs_module = create_naga_shader_module(device, "diting_webgl.fs", compiled.fs_module)
            .map_err(|e| format!("FS wgpu shader error: {e}"))?;

        let tex_bgl = if compiled.reflection.samplers.is_empty() {
            None
        } else {
            let mut entries = Vec::with_capacity(compiled.reflection.samplers.len() * 2);
            for s in &compiled.reflection.samplers {
                let filterable = s.samp_binding.is_some();
                let sample_type = if s.shadow {
                    wgpu::TextureSampleType::Depth
                } else {
                    match s.scalar {
                        SamplerScalar::Float => wgpu::TextureSampleType::Float { filterable },
                        SamplerScalar::Sint => wgpu::TextureSampleType::Sint,
                        SamplerScalar::Uint => wgpu::TextureSampleType::Uint,
                    }
                };
                let view_dimension = match s.dim {
                    SamplerDim::D2 => wgpu::TextureViewDimension::D2,
                    SamplerDim::Cube => wgpu::TextureViewDimension::Cube,
                    SamplerDim::D3 => wgpu::TextureViewDimension::D3,
                    SamplerDim::D2Array => wgpu::TextureViewDimension::D2Array,
                };
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: s.tex_binding,
                    visibility: s.stages,
                    ty: wgpu::BindingType::Texture {
                        sample_type,
                        view_dimension,
                        multisampled: false,
                    },
                    count: None,
                });
                if let Some(sb) = s.samp_binding {
                    let s_ty = if s.shadow {
                        wgpu::SamplerBindingType::Comparison
                    } else if filterable {
                        wgpu::SamplerBindingType::Filtering
                    } else {
                        wgpu::SamplerBindingType::NonFiltering
                    };
                    entries.push(wgpu::BindGroupLayoutEntry {
                        binding: sb,
                        visibility: s.stages,
                        ty: wgpu::BindingType::Sampler(s_ty),
                        count: None,
                    });
                }
            }
            Some(
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("diting_webgl.tex_bgl"),
                    entries: &entries,
                }),
            )
        };

        let pipeline_layout = if let Some(ref tbgl) = tex_bgl {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("diting_webgl.pl"),
                bind_group_layouts: &[Some(ubo_bgl), Some(tbgl)],
                immediate_size: 0,
            })
        } else {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("diting_webgl.pl_notex"),
                bind_group_layouts: &[Some(ubo_bgl)],
                immediate_size: 0,
            })
        };

        let shader_uid = self.next_shader_uid;
        self.next_shader_uid = self.next_shader_uid.wrapping_add(1).max(1);

        let entry = Arc::new(CompiledShaderEntry {
            shader_uid,
            vs_module,
            fs_module,
            reflection: compiled.reflection,
            tex_bgl,
            pipeline_layout,
        });

        if self.shaders.len() >= MAX_CACHED_SHADERS {
            self.shaders.clear();
        }
        self.shaders.insert(key, Arc::clone(&entry));
        Ok(entry)
    }

    pub(crate) fn get_or_create_pipeline(
        &mut self,
        device: &wgpu::Device,
        shader: &CompiledShaderEntry,
        key: PipelineKey,
    ) -> Option<Arc<wgpu::RenderPipeline>> {
        if let Some(hit) = self.pipelines.get(&key) {
            self.stats.pipeline_hits += 1;
            return Some(Arc::clone(hit));
        }
        self.stats.pipeline_misses += 1;

        let attr_storage: Vec<Vec<wgpu::VertexAttribute>> = key
            .vertex_layouts
            .iter()
            .map(|vl| {
                vl.attrs
                    .iter()
                    .map(|a| wgpu::VertexAttribute {
                        format: a.format,
                        offset: a.offset,
                        shader_location: a.location,
                    })
                    .collect()
            })
            .collect();
        let vbufs: Vec<Option<wgpu::VertexBufferLayout<'_>>> = key
            .vertex_layouts
            .iter()
            .zip(attr_storage.iter())
            .map(|(vl, attrs)| {
                Some(wgpu::VertexBufferLayout {
                    array_stride: vl.array_stride,
                    step_mode: vl.step_mode,
                    attributes: attrs,
                })
            })
            .collect();

        let color_targets = key.color_format.map(|format| {
            [Some(wgpu::ColorTargetState {
                format,
                blend: key.blend.map(BlendKey::to_wgpu),
                write_mask: key.color_write_mask,
            })]
        });

        let depth_stencil = key.depth_format.map(|format| wgpu::DepthStencilState {
            format,
            depth_write_enabled: Some(key.depth_test && key.depth_write),
            depth_compare: Some(if key.depth_test {
                key.depth_compare
            } else {
                wgpu::CompareFunction::Always
            }),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState {
                constant: key.bias_constant,
                slope_scale: f32::from_bits(key.bias_slope_bits),
                clamp: 0.0,
            },
        });

        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("diting_webgl.pipe"),
            layout: Some(&shader.pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader.vs_module,
                entry_point: Some("main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &vbufs,
            },
            primitive: wgpu::PrimitiveState {
                topology: key.topology,
                strip_index_format: key.strip_index_format,
                front_face: key.front_face,
                cull_mode: key.cull_mode,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader.fs_module,
                entry_point: Some("main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: match &color_targets {
                    Some(t) => t,
                    None => &[],
                },
            }),
            multiview_mask: None,
            cache: None,
        });
        if let Some(err) = pollster::block_on(scope.pop()) {
            tracing::warn!(error = %err, "diting_webgl: create_render_pipeline validation error");
            return None;
        }

        let arc = Arc::new(pipeline);
        if self.pipelines.len() >= MAX_CACHED_PIPELINES {
            self.pipelines.clear();
        }
        self.pipelines.insert(key, Arc::clone(&arc));
        Some(arc)
    }

    pub(crate) fn get_or_create_sampler(
        &mut self,
        device: &wgpu::Device,
        key: SamplerKey,
    ) -> Arc<wgpu::Sampler> {
        if let Some(s) = self.samplers.get(&key) {
            return Arc::clone(s);
        }
        let samp = Arc::new(device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("diting_webgl.sampler"),
            address_mode_u: key.address_u,
            address_mode_v: key.address_v,
            address_mode_w: key.address_u,
            mag_filter: key.mag_filter,
            min_filter: key.min_filter,
            mipmap_filter: key.mipmap_filter,
            compare: key.compare,
            ..Default::default()
        }));
        self.samplers.insert(key, Arc::clone(&samp));
        samp
    }
}

fn create_naga_shader_module(
    device: &wgpu::Device,
    label: &str,
    module: naga::Module,
) -> Result<wgpu::ShaderModule, String> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let sm = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Naga(Cow::Owned(module)),
    });
    if let Some(err) = pollster::block_on(scope.pop()) {
        let info = pollster::block_on(sm.get_compilation_info());
        let msgs: Vec<String> = info.messages.iter().map(|m| m.message.clone()).collect();
        return Err(format!("{err}; {}", msgs.join(" | ")));
    }
    Ok(sm)
}

fn hash_str(s: &str) -> u64 {
    let mut h = FxHasher::default();
    s.hash(&mut h);
    h.finish()
}

fn hash_bound_attribs(m: &BoundAttribsMap) -> u64 {
    if m.is_empty() {
        return 0;
    }
    let mut pairs: Vec<(&str, u32)> = m.iter().map(|(k, &v)| (k.as_str(), v)).collect();
    pairs.sort_unstable();
    let mut h = FxHasher::default();
    pairs.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------------
// GL enum -> wgpu state conversions
// ---------------------------------------------------------------------------

pub(crate) fn gl_compare_func(func: u32) -> wgpu::CompareFunction {
    match func {
        0x0200 => wgpu::CompareFunction::Never,
        0x0201 => wgpu::CompareFunction::Less,
        0x0202 => wgpu::CompareFunction::Equal,
        0x0203 => wgpu::CompareFunction::LessEqual,
        0x0204 => wgpu::CompareFunction::Greater,
        0x0205 => wgpu::CompareFunction::NotEqual,
        0x0206 => wgpu::CompareFunction::GreaterEqual,
        0x0207 => wgpu::CompareFunction::Always,
        _ => wgpu::CompareFunction::Less,
    }
}

pub(crate) fn gl_blend_factor(f: u32) -> wgpu::BlendFactor {
    match f {
        0 => wgpu::BlendFactor::Zero,
        1 => wgpu::BlendFactor::One,
        0x0300 => wgpu::BlendFactor::Src,
        0x0301 => wgpu::BlendFactor::OneMinusSrc,
        0x0302 => wgpu::BlendFactor::SrcAlpha,
        0x0303 => wgpu::BlendFactor::OneMinusSrcAlpha,
        0x0304 => wgpu::BlendFactor::DstAlpha,
        0x0305 => wgpu::BlendFactor::OneMinusDstAlpha,
        0x0306 => wgpu::BlendFactor::Dst,
        0x0307 => wgpu::BlendFactor::OneMinusDst,
        0x0308 => wgpu::BlendFactor::SrcAlphaSaturated,
        0x8001 => wgpu::BlendFactor::Constant,
        0x8002 => wgpu::BlendFactor::OneMinusConstant,
        0x8003 => wgpu::BlendFactor::Constant,
        0x8004 => wgpu::BlendFactor::OneMinusConstant,
        _ => wgpu::BlendFactor::One,
    }
}

pub(crate) fn gl_blend_op(eq: u32) -> wgpu::BlendOperation {
    match eq {
        0x8006 => wgpu::BlendOperation::Add,
        0x800A => wgpu::BlendOperation::Subtract,
        0x800B => wgpu::BlendOperation::ReverseSubtract,
        0x8007 => wgpu::BlendOperation::Min,
        0x8008 => wgpu::BlendOperation::Max,
        _ => wgpu::BlendOperation::Add,
    }
}

pub(crate) fn gl_topology(mode: u32) -> Option<wgpu::PrimitiveTopology> {
    match mode {
        0 => Some(wgpu::PrimitiveTopology::PointList),
        1 => Some(wgpu::PrimitiveTopology::LineList),
        3 => Some(wgpu::PrimitiveTopology::LineStrip),
        4 => Some(wgpu::PrimitiveTopology::TriangleList),
        5 => Some(wgpu::PrimitiveTopology::TriangleStrip),
        _ => None,
    }
}

pub(crate) fn gl_address_mode(wrap: i32) -> wgpu::AddressMode {
    match wrap {
        0x2901 => wgpu::AddressMode::Repeat,
        0x8370 => wgpu::AddressMode::MirrorRepeat,
        _ => wgpu::AddressMode::ClampToEdge,
    }
}
