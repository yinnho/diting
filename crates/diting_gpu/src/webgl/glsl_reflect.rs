//! Reflection structures and `naga::Module` std140 layout extraction for
//! compiled WebGL2 GLSL programs.

use rustc_hash::FxHashMap;

/// WebGL `WebGLActiveInfo` descriptor returned by `getActiveAttrib` / `getActiveUniform`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebGlActiveInfo {
    pub name: String,
    pub size: i32,
    pub gl_type: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttribScalarKind {
    Float,
    Sint,
    Uint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AttribSlotInfo {
    pub location: u32,
    pub scalar: AttribScalarKind,
    pub components: u8,
    pub location_size: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SamplerDim {
    D2,
    Cube,
    D3,
    D2Array,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SamplerScalar {
    Float,
    Sint,
    Uint,
}

#[derive(Clone, Debug)]
pub(crate) struct SamplerBindingSpec {
    #[cfg_attr(not(test), allow(dead_code))]
    pub name: String,
    pub tex_binding: u32,
    pub samp_binding: Option<u32>,
    pub dim: SamplerDim,
    pub scalar: SamplerScalar,
    pub shadow: bool,
    pub stages: wgpu::ShaderStages,
}

#[derive(Clone, Debug)]
pub(crate) enum UniformTarget {
    /// Writes into the VS and/or FS std140 uniform buffer(s).
    Ubo {
        vs_offset: Option<u32>,
        fs_offset: Option<u32>,
        #[allow(dead_code)]
        gl_type: u32,
        /// Number of array elements (1 for non-array).
        array_len: u32,
        /// Byte stride between array elements (0 for non-array).
        array_stride: u32,
        /// Column stride in bytes for matrices (16 in std140).
        matrix_stride: u32,
        /// True when the original GLSL type was `bool` or `bvecN` (packed as `uint`/`uvecN`).
        is_bool: bool,
    },
    /// Sets texture unit indices on one or more sampler slots in `samplers`.
    Sampler {
        sampler_indices: Vec<usize>,
        #[allow(dead_code)]
        gl_type: u32,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct ProgramReflection {
    pub active_attribs: Vec<WebGlActiveInfo>,
    pub attrib_locations: FxHashMap<String, i32>,
    pub attrib_slots: Vec<AttribSlotInfo>,
    pub active_uniforms: Vec<WebGlActiveInfo>,
    pub uniform_slots: Vec<UniformTarget>,
    pub uniform_lookup: FxHashMap<String, u32>,
    pub samplers: Vec<SamplerBindingSpec>,
    pub vs_ubo_size: u32,
    pub fs_ubo_size: u32,
}

pub(crate) fn gl_type_from_glsl(ty: &str) -> u32 {
    match ty {
        "float" => 0x1406,
        "vec2" => 0x8B50,
        "vec3" => 0x8B51,
        "vec4" => 0x8B52,
        "int" => 0x1404,
        "ivec2" => 0x8B53,
        "ivec3" => 0x8B54,
        "ivec4" => 0x8B55,
        "uint" => 0x1405,
        "uvec2" => 0x8DC6,
        "uvec3" => 0x8DC7,
        "uvec4" => 0x8DC8,
        "bool" => 0x8B56,
        "bvec2" => 0x8B57,
        "bvec3" => 0x8B58,
        "bvec4" => 0x8B59,
        "mat2" => 0x8B5A,
        "mat3" => 0x8B5B,
        "mat4" => 0x8B5C,
        "mat2x3" => 0x8B65,
        "mat2x4" => 0x8B66,
        "mat3x2" => 0x8B67,
        "mat3x4" => 0x8B68,
        "mat4x2" => 0x8B69,
        "mat4x3" => 0x8B6A,
        "sampler2D" => 0x8B5E,
        "sampler3D" => 0x8B5F,
        "samplerCube" => 0x8B60,
        "sampler2DShadow" => 0x8B62,
        "sampler2DArray" => 0x8DC1,
        "sampler2DArrayShadow" => 0x8DC4,
        "samplerCubeShadow" => 0x8DC5,
        "isampler2D" => 0x8DCA,
        "isampler3D" => 0x8DCB,
        "isamplerCube" => 0x8DCC,
        "isampler2DArray" => 0x8DCF,
        "usampler2D" => 0x8DD2,
        "usampler3D" => 0x8DD3,
        "usamplerCube" => 0x8DD4,
        "usampler2DArray" => 0x8DD7,
        _ => 0x1406,
    }
}

pub(crate) fn attrib_location_size(ty: &str) -> u32 {
    match ty {
        "mat2" | "mat2x3" | "mat2x4" => 2,
        "mat3" | "mat3x2" | "mat3x4" => 3,
        "mat4" | "mat4x2" | "mat4x3" => 4,
        _ => 1,
    }
}

pub(crate) fn attrib_scalar_and_comps(ty: &str) -> (AttribScalarKind, u8) {
    match ty {
        "float" => (AttribScalarKind::Float, 1),
        "vec2" | "mat2" | "mat3x2" | "mat4x2" => (AttribScalarKind::Float, 2),
        "vec3" | "mat2x3" | "mat3" | "mat4x3" => (AttribScalarKind::Float, 3),
        "vec4" | "mat2x4" | "mat3x4" | "mat4" => (AttribScalarKind::Float, 4),
        "int" => (AttribScalarKind::Sint, 1),
        "ivec2" => (AttribScalarKind::Sint, 2),
        "ivec3" => (AttribScalarKind::Sint, 3),
        "ivec4" => (AttribScalarKind::Sint, 4),
        "uint" => (AttribScalarKind::Uint, 1),
        "uvec2" => (AttribScalarKind::Uint, 2),
        "uvec3" => (AttribScalarKind::Uint, 3),
        "uvec4" => (AttribScalarKind::Uint, 4),
        _ => (AttribScalarKind::Float, 4),
    }
}

/// Extracted leaf uniform entry from a single compiled `naga::Module`'s `_u` UBO.
#[derive(Clone, Debug)]
pub(crate) struct ReflectedUboLeaf {
    /// Active uniform name per OpenGL ES 3.00 rules (arrays end in `[0]`).
    pub active_name: String,
    /// Lookup aliases (e.g. `("foo", off, len)`, `("foo[0]", off, len)`, `("foo[1]", off+stride, len-1)`).
    pub aliases: Vec<(String, u32, u32)>,
    #[allow(dead_code)]
    pub offset: u32,
    pub gl_type: u32,
    pub array_len: u32,
    pub array_stride: u32,
    pub matrix_stride: u32,
    pub is_bool: bool,
}

fn naga_leaf_gl_type(inner: &naga::TypeInner, is_bool: bool) -> Option<(u32, u32)> {
    use naga::{ScalarKind, TypeInner, VectorSize};
    match *inner {
        TypeInner::Scalar(sc) => {
            let gt = if is_bool {
                0x8B56 // BOOL
            } else {
                match sc.kind {
                    ScalarKind::Float => 0x1406,
                    ScalarKind::Sint => 0x1404,
                    ScalarKind::Uint => 0x1405,
                    ScalarKind::Bool => 0x8B56,
                    _ => 0x1406,
                }
            };
            Some((gt, 0))
        }
        TypeInner::Vector { size, scalar } => {
            let gt = if is_bool {
                match size {
                    VectorSize::Bi => 0x8B57,
                    VectorSize::Tri => 0x8B58,
                    VectorSize::Quad => 0x8B59,
                }
            } else {
                match (scalar.kind, size) {
                    (ScalarKind::Float, VectorSize::Bi) => 0x8B50,
                    (ScalarKind::Float, VectorSize::Tri) => 0x8B51,
                    (ScalarKind::Float, VectorSize::Quad) => 0x8B52,
                    (ScalarKind::Sint, VectorSize::Bi) => 0x8B53,
                    (ScalarKind::Sint, VectorSize::Tri) => 0x8B54,
                    (ScalarKind::Sint, VectorSize::Quad) => 0x8B55,
                    (ScalarKind::Uint, VectorSize::Bi) => 0x8DC6,
                    (ScalarKind::Uint, VectorSize::Tri) => 0x8DC7,
                    (ScalarKind::Uint, VectorSize::Quad) => 0x8DC8,
                    _ => 0x8B52,
                }
            };
            Some((gt, 0))
        }
        TypeInner::Matrix { columns, rows, .. } => {
            let gt = match (columns, rows) {
                (VectorSize::Bi, VectorSize::Bi) => 0x8B5A,
                (VectorSize::Tri, VectorSize::Tri) => 0x8B5B,
                (VectorSize::Quad, VectorSize::Quad) => 0x8B5C,
                (VectorSize::Bi, VectorSize::Tri) => 0x8B65,
                (VectorSize::Bi, VectorSize::Quad) => 0x8B66,
                (VectorSize::Tri, VectorSize::Bi) => 0x8B67,
                (VectorSize::Tri, VectorSize::Quad) => 0x8B68,
                (VectorSize::Quad, VectorSize::Bi) => 0x8B69,
                (VectorSize::Quad, VectorSize::Tri) => 0x8B6A,
            };
            // In std140 every matrix column is padded to 16 bytes (vec4 alignment).
            Some((gt, 16))
        }
        _ => None,
    }
}

fn collect_naga_type(
    module: &naga::Module,
    ty_handle: naga::Handle<naga::Type>,
    prefix: &str,
    base_offset: u32,
    is_bool: bool,
    out: &mut Vec<ReflectedUboLeaf>,
) {
    let ty = &module.types[ty_handle];
    match &ty.inner {
        naga::TypeInner::Struct { members, .. } => {
            for m in members {
                let Some(mname) = m.name.as_deref() else {
                    continue;
                };
                let full = if prefix.is_empty() {
                    mname.to_string()
                } else {
                    format!("{prefix}.{mname}")
                };
                collect_naga_type(module, m.ty, &full, base_offset + m.offset, false, out);
            }
        }
        naga::TypeInner::Array {
            base,
            size: naga::ArraySize::Constant(nz),
            stride,
        } => {
            let count = nz.get();
            let elem_ty = &module.types[*base];
            if let Some((gl_type, matrix_stride)) = naga_leaf_gl_type(&elem_ty.inner, is_bool) {
                let active_name = format!("{prefix}[0]");
                let mut aliases = Vec::with_capacity(count as usize + 1);
                aliases.push((prefix.to_string(), base_offset, count));
                for idx in 0..count {
                    aliases.push((
                        format!("{prefix}[{idx}]"),
                        base_offset + idx * stride,
                        count - idx,
                    ));
                }
                out.push(ReflectedUboLeaf {
                    active_name,
                    aliases,
                    offset: base_offset,
                    gl_type,
                    array_len: count,
                    array_stride: *stride,
                    matrix_stride,
                    is_bool,
                });
            } else {
                // Array of structs (e.g. `DirectionalLight directionalLights[2]`)
                for idx in 0..count {
                    let elem_prefix = format!("{prefix}[{idx}]");
                    collect_naga_type(
                        module,
                        *base,
                        &elem_prefix,
                        base_offset + idx * stride,
                        false,
                        out,
                    );
                }
            }
        }
        inner => {
            if let Some((gl_type, matrix_stride)) = naga_leaf_gl_type(inner, is_bool) {
                out.push(ReflectedUboLeaf {
                    active_name: prefix.to_string(),
                    aliases: vec![(prefix.to_string(), base_offset, 1)],
                    offset: base_offset,
                    gl_type,
                    array_len: 1,
                    array_stride: 0,
                    matrix_stride,
                    is_bool,
                });
            }
        }
    }
}

/// Extract total UBO span (rounded up to 16 bytes) and exact std140 leaf layouts
/// from a compiled `naga::Module` containing global uniform block `_u`.
pub(crate) fn reflect_stage_ubo(
    module: &naga::Module,
    bool_uniforms: &rustc_hash::FxHashSet<String>,
) -> (u32, Vec<ReflectedUboLeaf>) {
    let mut leaves = Vec::new();
    for (_, gv) in module.global_variables.iter() {
        if gv.space != naga::AddressSpace::Uniform {
            continue;
        }
        let Some(ref binding) = gv.binding else {
            continue;
        };
        if binding.group != 0 {
            continue;
        }
        let ty = &module.types[gv.ty];
        if let naga::TypeInner::Struct { members, span } = &ty.inner {
            for m in members {
                let Some(mname) = m.name.as_deref() else {
                    continue;
                };
                if mname == "_glSysParams" {
                    continue;
                }
                let is_bool = bool_uniforms.contains(mname);
                collect_naga_type(module, m.ty, mname, m.offset, is_bool, &mut leaves);
            }
            let aligned_span = (*span).max(16).div_ceil(16) * 16;
            return (aligned_span, leaves);
        }
    }
    (16, leaves)
}
