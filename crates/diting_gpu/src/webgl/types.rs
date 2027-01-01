//! Public WebGL2 command & state types shared across the `diting_gpu` boundary.

use rustc_hash::FxHashMap;

pub use super::glsl_reflect::WebGlActiveInfo;

/// Result returned synchronously by `webgl_link_program`.
#[derive(Clone, Debug)]
pub struct WebGlLinkResult {
    pub ok: bool,
    pub info_log: String,
    pub active_attribs: Vec<WebGlActiveInfo>,
    pub attrib_locations: Vec<(String, i32)>,
    pub active_uniforms: Vec<WebGlActiveInfo>,
    pub uniform_locations: Vec<(String, u32)>,
}

/// Shader & pipeline cache telemetry for tests and diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebGlCacheStats {
    pub shader_hits: u64,
    pub shader_misses: u64,
    pub pipeline_hits: u64,
    pub pipeline_misses: u64,
}

/// One vertex attribute slot snapshot at draw time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WebGlAttribState {
    pub enabled: bool,
    pub buf_id: u32,
    pub size: u8,
    pub gl_type: u32,
    pub normalized: bool,
    pub integer: bool,
    pub stride: u32,
    pub offset: u32,
    pub divisor: u32,
    pub fallback_val: [f32; 4],
}

impl Default for WebGlAttribState {
    fn default() -> Self {
        Self {
            enabled: false,
            buf_id: 0,
            size: 4,
            gl_type: 0x1406, // FLOAT
            normalized: false,
            integer: false,
            stride: 0,
            offset: 0,
            divisor: 0,
            fallback_val: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Full WebGL2 pipeline + framebuffer + resource binding snapshot for a draw call.
#[derive(Clone, Debug)]
pub struct WebGlDrawState {
    pub prog_id: u32,
    pub fbo_id: u32,
    pub viewport: [i32; 4],
    pub scissor_enabled: bool,
    pub scissor: [i32; 4],
    pub depth_test: bool,
    pub depth_mask: bool,
    pub depth_func: u32,
    pub cull_enabled: bool,
    pub cull_face: u32,
    pub front_face: u32,
    pub blend_enabled: bool,
    pub blend_src_rgb: u32,
    pub blend_dst_rgb: u32,
    pub blend_src_alpha: u32,
    pub blend_dst_alpha: u32,
    pub blend_eq_rgb: u32,
    pub blend_eq_alpha: u32,
    pub blend_color: [f32; 4],
    pub color_mask: [bool; 4],
    pub polygon_offset_fill: bool,
    pub polygon_offset_factor: f32,
    pub polygon_offset_units: f32,
    pub attribs: [WebGlAttribState; 16],
    pub ebo_id: u32,
    pub tex_units_2d: [u32; 16],
    pub tex_units_cube: [u32; 16],
}

impl Default for WebGlDrawState {
    fn default() -> Self {
        Self {
            prog_id: 0,
            fbo_id: 0,
            viewport: [0, 0, 300, 150],
            scissor_enabled: false,
            scissor: [0, 0, 300, 150],
            depth_test: false,
            depth_mask: true,
            depth_func: 0x0201, // LESS
            cull_enabled: false,
            cull_face: 0x0405,  // BACK
            front_face: 0x0901, // CCW
            blend_enabled: false,
            blend_src_rgb: 1,   // ONE
            blend_dst_rgb: 0,   // ZERO
            blend_src_alpha: 1, // ONE
            blend_dst_alpha: 0, // ZERO
            blend_eq_rgb: 0x8006,
            blend_eq_alpha: 0x8006,
            blend_color: [0.0; 4],
            color_mask: [true; 4],
            polygon_offset_fill: false,
            polygon_offset_factor: 0.0,
            polygon_offset_units: 0.0,
            attribs: [WebGlAttribState::default(); 16],
            ebo_id: 0,
            tex_units_2d: [0; 16],
            tex_units_cube: [0; 16],
        }
    }
}

/// Uniform payload forwarded via `WebGlCmd::SetUniform`.
#[derive(Clone, Debug)]
pub enum WebGlUniformValue {
    Floats {
        comps: u8,
        data: Vec<f32>,
    },
    Ints {
        comps: u8,
        data: Vec<i32>,
    },
    Uints {
        comps: u8,
        data: Vec<u32>,
    },
    Matrix {
        dim: u8,
        transpose: bool,
        data: Vec<f32>,
    },
}

/// Unpack parameters snapshotted at `texImage2D` / `texSubImage2D` time.
#[derive(Clone, Copy, Debug)]
pub struct WebGlUnpackParams {
    pub flip_y: bool,
    pub premultiply_alpha: bool,
    pub alignment: u32,
    pub row_length: u32,
    pub skip_rows: u32,
    pub skip_pixels: u32,
}

impl Default for WebGlUnpackParams {
    fn default() -> Self {
        Self {
            flip_y: false,
            premultiply_alpha: false,
            alignment: 4,
            row_length: 0,
            skip_rows: 0,
            skip_pixels: 0,
        }
    }
}

/// One queued WebGL2 command executed in temporal order on the GPU.
#[derive(Clone, Debug)]
pub enum WebGlCmd {
    BufferData {
        buf_id: u32,
        target: u32,
        data: Vec<u8>,
    },
    BufferSubData {
        buf_id: u32,
        offset: u32,
        data: Vec<u8>,
    },
    DeleteBuffer {
        buf_id: u32,
    },
    TexImage2D {
        tex_id: u32,
        target: u32,
        level: u32,
        internal_format: u32,
        width: u32,
        height: u32,
        format: u32,
        gl_type: u32,
        unpack: WebGlUnpackParams,
        pixels: Option<Vec<u8>>,
    },
    TexSubImage2D {
        tex_id: u32,
        target: u32,
        level: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        format: u32,
        gl_type: u32,
        unpack: WebGlUnpackParams,
        pixels: Vec<u8>,
    },
    TexStorage2D {
        tex_id: u32,
        target: u32,
        levels: u32,
        internal_format: u32,
        width: u32,
        height: u32,
    },
    TexParameter {
        tex_id: u32,
        pname: u32,
        param: i32,
    },
    GenerateMipmap {
        tex_id: u32,
    },
    DeleteTexture {
        tex_id: u32,
    },
    RenderbufferStorage {
        rb_id: u32,
        internal_format: u32,
        width: u32,
        height: u32,
    },
    DeleteRenderbuffer {
        rb_id: u32,
    },
    FramebufferTexture2D {
        fbo_id: u32,
        attachment: u32,
        tex_id: u32,
        level: u32,
    },
    FramebufferRenderbuffer {
        fbo_id: u32,
        attachment: u32,
        rb_id: u32,
    },
    DeleteFramebuffer {
        fbo_id: u32,
    },
    SetUniform {
        prog_id: u32,
        uniform_id: u32,
        value: WebGlUniformValue,
    },
    DeleteProgram {
        prog_id: u32,
    },
    Clear {
        fbo_id: u32,
        mask: u32,
        color: [f32; 4],
        depth: f32,
        stencil: u32,
        color_mask: [bool; 4],
        depth_mask: bool,
        scissor_enabled: bool,
        scissor: [i32; 4],
    },
    DrawArrays {
        state: Box<WebGlDrawState>,
        mode: u32,
        first: u32,
        count: u32,
        instance_count: u32,
    },
    DrawElements {
        state: Box<WebGlDrawState>,
        mode: u32,
        count: u32,
        index_type: u32,
        offset: u32,
        instance_count: u32,
    },
}

/// Optional explicit attribute bindings passed to `webgl_link_program`.
pub type BoundAttribsMap = FxHashMap<String, u32>;
