//! Zero-`wgpu` host bridge and per-context WebGL2 GPU command queue for
//! `WebGLRenderingContext` / `WebGL2RenderingContext`.
//!
//! Mirrors `canvas2d_gpu.rs`: `diting_webidl` carries zero `wgpu`/`naga`
//! dependencies. Instead, `diting_js` registers [`WebGlGpuHost`] at startup
//! when compiled with `--features gpu`. Canvases `>= MIN_GPU_WEBGL_PIXELS`
//! execute real GLSL ES 3.00/1.00 shaders on hardware GPU VRAM textures and
//! composite zero-copy into `diting_gpu`'s page compositor (`op_canvas_gpu_store`)
//! without per-frame CPU `readPixels`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use v8::Local;

use super::webgl_ext::PRIV_GL_CANVAS;
use super::webgl_fb::{context_has_alpha, read_clear_color, read_color_mask};
use crate::webidl::core::v8_util::{as_obj, priv_get_val, priv_get_val_obj, priv_set, prop_i32};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::get_prop;

/// Minimum canvas pixel area to enable hardware GPU WebGL2 execution.
/// Keeps tiny 16×16 / 32×32 legacy software-heuristic unit tests on CPU while
/// activating real GPU 3D rendering for 64×64+, 300×150, 1280×620, 2340×1080.
const MIN_GPU_WEBGL_PIXELS: usize = 2_048;

/// High ID base so WebGL GPU canvas IDs never collide with Canvas2D GPU IDs
/// (while remaining exact integers in IEEE-754 `f64`).
const WEBGL_GPU_ID_BASE: u64 = 1_000_000_000;

/// Cap queued commands per frame before eager flush to keep memory bounded.
const MAX_PENDING_CMDS: usize = 4_096;

pub(crate) const PRIV_GL_GPU_CTX_ID: &[u8] = b"diting#gl_gpu_ctx_id";
pub(crate) const PRIV_GL_RES_ID: &[u8] = b"diting#gl_res_id";
pub(crate) const PRIV_GL_UNI_ID: &[u8] = b"diting#gl_uni_id";

// ---------------------------------------------------------------------------
// Zero-wgpu Public Bridge Types (mirrored to `diting_gpu::webgl::types`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebGlActiveInfo {
    pub name: String,
    pub size: i32,
    pub gl_type: u32,
}

#[derive(Clone, Debug)]
pub struct WebGlLinkResult {
    pub ok: bool,
    pub info_log: String,
    pub active_attribs: Vec<WebGlActiveInfo>,
    pub attrib_locations: Vec<(String, i32)>,
    pub active_uniforms: Vec<WebGlActiveInfo>,
    pub uniform_locations: Vec<(String, u32)>,
}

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
            gl_type: 0x1406,
            normalized: false,
            integer: false,
            stride: 0,
            offset: 0,
            divisor: 0,
            fallback_val: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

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

#[derive(Clone, Debug)]
pub enum WebGlGpuCmd {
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

pub type WebGlLinkFn = fn(
    ctx_id: u64,
    prog_id: u32,
    vs_src: &str,
    fs_src: &str,
    bound_attribs: &[(String, u32)],
) -> Option<WebGlLinkResult>;

pub type WebGlExecFn =
    fn(ctx_id: u64, width: u32, height: u32, has_alpha: bool, cmds: &[WebGlGpuCmd]) -> bool;

pub type WebGlReadbackFn = fn(ctx_id: u64) -> Option<(u32, u32, Vec<u8>)>;
pub type WebGlReadPixelsFn = fn(ctx_id: u64, fbo_id: u32) -> Option<(u32, u32, Vec<u8>)>;

/// Process-static GPU WebGL2 backend registered by `diting_js` when compiled
/// with `--features gpu`.
#[derive(Clone, Copy)]
pub struct WebGlGpuHost {
    pub is_available: fn() -> bool,
    pub link_program: WebGlLinkFn,
    pub execute: WebGlExecFn,
    pub readback: WebGlReadbackFn,
    pub read_pixels: WebGlReadPixelsFn,
    pub destroy: fn(ctx_id: u64),
}

static WEBGL_GPU_HOST: OnceLock<WebGlGpuHost> = OnceLock::new();
static NEXT_WEBGL_GPU_ID: AtomicU64 = AtomicU64::new(WEBGL_GPU_ID_BASE);
static NEXT_GL_RES_ID: AtomicU32 = AtomicU32::new(1);

pub fn register_webgl_gpu_host(host: WebGlGpuHost) {
    let _ = WEBGL_GPU_HOST.set(host);
}

#[inline]
pub(crate) fn webgl_gpu_host() -> Option<&'static WebGlGpuHost> {
    let host = WEBGL_GPU_HOST.get()?;
    (host.is_available)().then_some(host)
}

// ---------------------------------------------------------------------------
// Per-Context State Machine (Thread-Local on V8 Isolate Thread)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
pub(crate) struct VaoState {
    pub attribs: [WebGlAttribState; 16],
    pub ebo_id: u32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProgReflectState {
    pub linked: bool,
    pub ok: bool,
    pub info_log: String,
    pub active_attribs: Vec<WebGlActiveInfo>,
    pub attrib_locations: HashMap<String, i32>,
    pub active_uniforms: Vec<WebGlActiveInfo>,
    pub uniform_locations: HashMap<String, u32>,
    pub bound_attribs: HashMap<String, u32>,
}

pub(crate) struct WebGlCtxState {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub dirty_gen: u64,
    pub flushed_gen: u64,
    pub gpu_initialized: bool,
    pub gpu_ever_drawn: bool,
    pub cur_prog_id: u32,
    pub draw_fbo_id: u32,
    pub read_fbo_id: u32,
    pub bound_arr_buf_id: u32,
    pub bound_vao_id: u32,
    pub bound_rb_id: u32,
    pub active_tex_unit: usize,
    pub tex_units_2d: [u32; 16],
    pub tex_units_cube: [u32; 16],
    pub vaos: HashMap<u32, VaoState>,
    pub fallback_attribs: [[f32; 4]; 16],
    pub viewport: [i32; 4],
    pub scissor_enabled: bool,
    pub scissor: [i32; 4],
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: u32,
    pub color_mask: [bool; 4],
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
    pub polygon_offset_fill: bool,
    pub polygon_offset_factor: f32,
    pub polygon_offset_units: f32,
    pub unpack: WebGlUnpackParams,
    pub programs: HashMap<u32, ProgReflectState>,
    pub cmds: Vec<WebGlGpuCmd>,
}

impl WebGlCtxState {
    fn new(w: u32, h: u32, has_alpha: bool) -> Self {
        let mut vaos = HashMap::new();
        vaos.insert(0, VaoState::default());
        Self {
            width: w,
            height: h,
            has_alpha,
            dirty_gen: 0,
            flushed_gen: 0,
            gpu_initialized: false,
            gpu_ever_drawn: false,
            cur_prog_id: 0,
            draw_fbo_id: 0,
            read_fbo_id: 0,
            bound_arr_buf_id: 0,
            bound_vao_id: 0,
            bound_rb_id: 0,
            active_tex_unit: 0,
            tex_units_2d: [0; 16],
            tex_units_cube: [0; 16],
            vaos,
            fallback_attribs: [[0.0, 0.0, 0.0, 1.0]; 16],
            viewport: [0, 0, w as i32, h as i32],
            scissor_enabled: false,
            scissor: [0, 0, w as i32, h as i32],
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            clear_stencil: 0,
            color_mask: [true; 4],
            depth_test: false,
            depth_mask: true,
            depth_func: 0x0201,
            cull_enabled: false,
            cull_face: 0x0405,
            front_face: 0x0901,
            blend_enabled: false,
            blend_src_rgb: 1,
            blend_dst_rgb: 0,
            blend_src_alpha: 1,
            blend_dst_alpha: 0,
            blend_eq_rgb: 0x8006,
            blend_eq_alpha: 0x8006,
            blend_color: [0.0; 4],
            polygon_offset_fill: false,
            polygon_offset_factor: 0.0,
            polygon_offset_units: 0.0,
            unpack: WebGlUnpackParams::default(),
            programs: HashMap::new(),
            cmds: Vec::new(),
        }
    }

    pub(crate) fn active_vao_mut(&mut self) -> &mut VaoState {
        self.vaos.entry(self.bound_vao_id).or_default()
    }

    pub(crate) fn snapshot_draw_state(&self) -> WebGlDrawState {
        let vao = self.vaos.get(&self.bound_vao_id);
        let mut attribs = vao.map(|v| v.attribs).unwrap_or_default();
        for (i, a) in attribs.iter_mut().enumerate() {
            a.fallback_val = self.fallback_attribs[i];
        }
        WebGlDrawState {
            prog_id: self.cur_prog_id,
            fbo_id: self.draw_fbo_id,
            viewport: self.viewport,
            scissor_enabled: self.scissor_enabled,
            scissor: self.scissor,
            depth_test: self.depth_test,
            depth_mask: self.depth_mask,
            depth_func: self.depth_func,
            cull_enabled: self.cull_enabled,
            cull_face: self.cull_face,
            front_face: self.front_face,
            blend_enabled: self.blend_enabled,
            blend_src_rgb: self.blend_src_rgb,
            blend_dst_rgb: self.blend_dst_rgb,
            blend_src_alpha: self.blend_src_alpha,
            blend_dst_alpha: self.blend_dst_alpha,
            blend_eq_rgb: self.blend_eq_rgb,
            blend_eq_alpha: self.blend_eq_alpha,
            blend_color: self.blend_color,
            color_mask: self.color_mask,
            polygon_offset_fill: self.polygon_offset_fill,
            polygon_offset_factor: self.polygon_offset_factor,
            polygon_offset_units: self.polygon_offset_units,
            attribs,
            ebo_id: vao.map(|v| v.ebo_id).unwrap_or(0),
            tex_units_2d: self.tex_units_2d,
            tex_units_cube: self.tex_units_cube,
        }
    }
}

thread_local! {
    static WEBGL_CTXS: RefCell<HashMap<u64, WebGlCtxState>> = RefCell::new(HashMap::new());
    static WEBGL_CTXS_NONEMPTY: Cell<bool> = const { Cell::new(false) };
    static FLUSHING_FOR_COMPOSITOR: Cell<bool> = const { Cell::new(false) };
    static COMPOSITOR_FLUSH_COUNT: Cell<i32> = const { Cell::new(0) };
}

pub(crate) struct CompositorFlushGuard;

impl CompositorFlushGuard {
    pub(crate) fn enter() -> Self {
        FLUSHING_FOR_COMPOSITOR.set(true);
        COMPOSITOR_FLUSH_COUNT.set(0);
        Self
    }
    pub(crate) fn take_count(&self) -> i32 {
        COMPOSITOR_FLUSH_COUNT.replace(0)
    }
}

impl Drop for CompositorFlushGuard {
    fn drop(&mut self) {
        FLUSHING_FOR_COMPOSITOR.set(false);
    }
}

#[inline]
pub(crate) fn is_flushing_for_compositor() -> bool {
    FLUSHING_FOR_COMPOSITOR.get()
}

pub(crate) fn res_id_of(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> u32 {
    if !val.is_object() || val.is_null() {
        return 0;
    }
    if let Some(v) = priv_get_val(scope, val, PRIV_GL_RES_ID)
        && let Some(id) = v.uint32_value(scope)
        && id != 0
    {
        return id;
    }
    let Some(obj) = as_obj(val) else {
        return 0;
    };
    let id = NEXT_GL_RES_ID.fetch_add(1, Ordering::Relaxed).max(1);
    let iv = v8::Integer::new_from_unsigned(scope, id);
    priv_set(scope, obj, PRIV_GL_RES_ID, iv.into());
    id
}

pub(crate) fn existing_gpu_ctx_id(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
) -> Option<u64> {
    if !WEBGL_CTXS_NONEMPTY.get() {
        return None;
    }
    let v = priv_get_val(scope, xst.into(), PRIV_GL_GPU_CTX_ID)?;
    let n = v.number_value(scope)?;
    (n.is_finite() && n >= WEBGL_GPU_ID_BASE as f64).then_some(n as u64)
}

fn canvas_dims_of_base(scope: &mut v8::PinScope<'_, '_>, base: Local<'_, v8::Value>) -> (u32, u32) {
    if let Some(c) = priv_get_val_obj(scope, base, PRIV_GL_CANVAS) {
        let w = prop_i32(scope, c, "width").unwrap_or(300).clamp(0, 8192) as u32;
        let h = prop_i32(scope, c, "height").unwrap_or(150).clamp(0, 8192) as u32;
        return (w, h);
    }
    (300, 150)
}

/// Ensure a GPU WebGL context exists for `(base, xst)` when hardware GPU is
/// enabled and the canvas area meets [`MIN_GPU_WEBGL_PIXELS`].
pub(crate) fn ensure_gpu_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
) -> Option<u64> {
    let _host = webgl_gpu_host()?;
    let (w, h) = canvas_dims_of_base(scope, base);
    let has_alpha = context_has_alpha(scope, base);

    if let Some(cid) = existing_gpu_ctx_id(scope, xst) {
        let exists = WEBGL_CTXS.with(|m| {
            let mut map = m.borrow_mut();
            if let Some(st) = map.get_mut(&cid) {
                if w > 0 && h > 0 && (st.width != w || st.height != h) {
                    st.width = w;
                    st.height = h;
                    st.gpu_initialized = false;
                    st.dirty_gen = st.dirty_gen.wrapping_add(1);
                }
                st.has_alpha = has_alpha;
                true
            } else {
                false
            }
        });
        if exists {
            return Some(cid);
        }
    }

    if (w as usize).saturating_mul(h as usize) < MIN_GPU_WEBGL_PIXELS {
        return None;
    }

    let cid = NEXT_WEBGL_GPU_ID.fetch_add(1, Ordering::Relaxed);
    let nv = v8::Number::new(scope, cid as f64);
    priv_set(scope, xst, PRIV_GL_GPU_CTX_ID, nv.into());

    let mut st = WebGlCtxState::new(w, h, has_alpha);
    // Sync any state already set on `xst` before GPU init
    let cc = read_clear_color(scope, xst);
    st.clear_color = [cc[0] as f32, cc[1] as f32, cc[2] as f32, cc[3] as f32];
    st.color_mask = read_color_mask(scope, xst);

    let evicted: Vec<u64> = WEBGL_CTXS.with(|m| {
        let mut map = m.borrow_mut();
        let ev = if map.len() >= 32 {
            map.drain().map(|(k, _)| k).collect()
        } else {
            Vec::new()
        };
        map.insert(cid, st);
        ev
    });
    WEBGL_CTXS_NONEMPTY.set(true);
    if !evicted.is_empty()
        && let Some(host) = WEBGL_GPU_HOST.get()
    {
        for old in evicted {
            (host.destroy)(old);
        }
    }
    Some(cid)
}

pub(crate) fn with_ctx_mut<R>(ctx_id: u64, f: impl FnOnce(&mut WebGlCtxState) -> R) -> Option<R> {
    WEBGL_CTXS.with(|m| {
        let mut map = m.borrow_mut();
        map.get_mut(&ctx_id).map(f)
    })
}

pub(crate) fn with_ctx<R>(ctx_id: u64, f: impl FnOnce(&WebGlCtxState) -> R) -> Option<R> {
    WEBGL_CTXS.with(|m| {
        let map = m.borrow();
        map.get(&ctx_id).map(f)
    })
}

pub(crate) fn push_cmd(ctx_id: u64, cmd: WebGlGpuCmd, marks_default_dirty: bool) {
    let need_flush = with_ctx_mut(ctx_id, |st| {
        st.cmds.push(cmd);
        if marks_default_dirty {
            st.dirty_gen = st.dirty_gen.wrapping_add(1);
            st.gpu_ever_drawn = true;
        }
        st.cmds.len() >= MAX_PENDING_CMDS
    })
    .unwrap_or(false);
    if need_flush {
        flush_pending_cmds(ctx_id);
    }
}

pub(crate) fn flush_pending_cmds(ctx_id: u64) -> bool {
    let Some(host) = webgl_gpu_host() else {
        return false;
    };
    let job = with_ctx_mut(ctx_id, |st| {
        if st.cmds.is_empty() && st.gpu_initialized {
            return None;
        }
        let cmds = std::mem::take(&mut st.cmds);
        Some((st.width, st.height, st.has_alpha, cmds))
    })
    .flatten();
    let Some((w, h, has_alpha, cmds)) = job else {
        return true;
    };
    if w == 0 || h == 0 {
        return false;
    }
    let ok = (host.execute)(ctx_id, w, h, has_alpha, &cmds);
    if ok {
        let _ = with_ctx_mut(ctx_id, |st| {
            st.gpu_initialized = true;
        });
    }
    ok
}

pub(crate) fn link_program_gpu(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    prog_val: Local<'_, v8::Value>,
    vs_src: &str,
    fs_src: &str,
) -> Option<bool> {
    let host = webgl_gpu_host()?;
    let ctx_id = ensure_gpu_ctx(scope, base, xst)?;
    let prog_id = res_id_of(scope, prog_val);
    if prog_id == 0 {
        return None;
    }
    let bound_attribs: Vec<(String, u32)> = with_ctx(ctx_id, |st| {
        st.programs
            .get(&prog_id)
            .map(|p| {
                p.bound_attribs
                    .iter()
                    .map(|(k, &v)| (k.clone(), v))
                    .collect()
            })
            .unwrap_or_default()
    })
    .unwrap_or_default();

    let res = (host.link_program)(ctx_id, prog_id, vs_src, fs_src, &bound_attribs)?;
    let ok = res.ok;
    let _ = with_ctx_mut(ctx_id, |st| {
        let entry = st.programs.entry(prog_id).or_default();
        entry.linked = true;
        entry.ok = res.ok;
        entry.info_log = res.info_log;
        entry.active_attribs = res.active_attribs;
        entry.attrib_locations = res.attrib_locations.into_iter().collect();
        entry.active_uniforms = res.active_uniforms;
        entry.uniform_locations = res.uniform_locations.into_iter().collect();
    });
    Some(ok)
}

/// Zero-copy compositor flush for a GPU-resident WebGL canvas.
/// Returns `true` if handled zero-copy (caller skips CPU `op_canvas_store`).
pub(crate) fn try_flush_for_compositor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
) -> bool {
    let Some(ctx_id) = existing_gpu_ctx_id(scope, xst) else {
        return false;
    };
    let Some(ops) = super::canvas2d_elem::get_ops_obj(scope, global) else {
        return false;
    };
    if !get_prop(scope, ops, "op_canvas_gpu_store").is_some_and(|v| v.is_function()) {
        return false;
    }
    let Some(canvas) = priv_get_val_obj(scope, base, PRIV_GL_CANVAS) else {
        return false;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, canvas) else {
        return false;
    };
    let (w, h) = canvas_dims_of_base(scope, base);
    if w == 0 || h == 0 {
        return false;
    }
    let status = with_ctx_mut(ctx_id, |st| {
        if st.width != w || st.height != h {
            st.width = w;
            st.height = h;
            st.gpu_initialized = false;
            st.dirty_gen = st.dirty_gen.wrapping_add(1);
        }
        (
            st.dirty_gen,
            st.flushed_gen,
            st.gpu_initialized,
            !st.cmds.is_empty(),
        )
    });
    let Some((dirty_gen, flushed_gen, initialized, has_cmds)) = status else {
        return false;
    };
    if initialized && dirty_gen == flushed_gen && !has_cmds {
        return true;
    }
    if !flush_pending_cmds(ctx_id) {
        return false;
    }
    let wv = v8::Integer::new(scope, w as i32);
    let hv = v8::Integer::new(scope, h as i32);
    let gid = v8::Number::new(scope, ctx_id as f64);
    let (ok, changed) = {
        v8::tc_scope!(let tc, scope);
        match call_method(
            tc,
            ops,
            "op_canvas_gpu_store",
            &[nid, wv.into(), hv.into(), gid.into()],
        ) {
            Some(v) if !tc.has_caught() => (true, v.boolean_value(tc)),
            _ => {
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
                (false, false)
            }
        }
    };
    if ok {
        let _ = with_ctx_mut(ctx_id, |st| {
            st.flushed_gen = dirty_gen;
        });
        if changed {
            COMPOSITOR_FLUSH_COUNT.set(COMPOSITOR_FLUSH_COUNT.get() + 1);
        }
        return true;
    }
    false
}

/// On-demand GPU→CPU readback for `toDataURL`, `toBlob`, `drawImage`, etc.
pub(crate) fn try_readback_to_ab<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
) -> Option<(i32, i32, Local<'s, v8::ArrayBuffer>)> {
    let ctx_id = existing_gpu_ctx_id(scope, xst)?;
    let host = webgl_gpu_host()?;
    let (w, h) = canvas_dims_of_base(scope, base);
    let _ = with_ctx_mut(ctx_id, |st| {
        if w > 0 && h > 0 && (st.width != w || st.height != h) {
            st.width = w;
            st.height = h;
            st.gpu_initialized = false;
        }
    });
    if !flush_pending_cmds(ctx_id) {
        return None;
    }
    let (rw, rh, rgba) = (host.readback)(ctx_id)?;
    let ab = v8::ArrayBuffer::new(scope, rgba.len());
    let store = ab.get_backing_store();
    let n = rgba.len().min(store.len());
    for (dst, &b) in store[..n].iter().zip(rgba[..n].iter()) {
        dst.set(b);
    }
    Some((rw as i32, rh as i32, ab))
}

/// On-demand GPU→CPU readback for `gl.readPixels` from the currently bound
/// `READ_FRAMEBUFFER` (returns `(width, height, is_default_fb, rgba)`).
pub(crate) fn try_read_pixels_gpu(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
) -> Option<(u32, u32, bool, Vec<u8>)> {
    let ctx_id = existing_gpu_ctx_id(scope, xst)?;
    let host = webgl_gpu_host()?;
    let read_fbo = with_ctx(ctx_id, |st| st.read_fbo_id)?;
    if !flush_pending_cmds(ctx_id) {
        return None;
    }
    let (w, h, rgba) = (host.read_pixels)(ctx_id, read_fbo)?;
    Some((w, h, read_fbo == 0, rgba))
}

pub(crate) fn is_gpu_blank(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
) -> Option<bool> {
    let ctx_id = existing_gpu_ctx_id(scope, xst)?;
    with_ctx(ctx_id, |st| !st.gpu_ever_drawn)
}

/// Queue a GPU `gl.clear(mask)` when a GPU context is active.
/// Returns `Some(cleared_default_fb)` when handled on GPU.
pub(crate) fn try_gpu_clear(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    mask: u32,
) -> Option<bool> {
    let cid = ensure_gpu_ctx(scope, base, xst)?;
    let (fbo_id, color, depth, stencil, color_mask, depth_mask, scissor_enabled, scissor) =
        with_ctx(cid, |st| {
            (
                st.draw_fbo_id,
                st.clear_color,
                st.clear_depth,
                st.clear_stencil,
                st.color_mask,
                st.depth_mask,
                st.scissor_enabled,
                st.scissor,
            )
        })?;
    push_cmd(
        cid,
        WebGlGpuCmd::Clear {
            fbo_id,
            mask,
            color,
            depth,
            stencil,
            color_mask,
            depth_mask,
            scissor_enabled,
            scissor,
        },
        fbo_id == 0,
    );
    Some(fbo_id == 0)
}

/// Queue a GPU `gl.clearBufferfv(COLOR, 0, vals)` when a GPU context is active.
/// Returns `Some(cleared_default_fb)` when handled on GPU.
pub(crate) fn try_gpu_clear_bufferfv(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    vals: [f64; 4],
) -> Option<bool> {
    let cid = ensure_gpu_ctx(scope, base, xst)?;
    let (fbo_id, color_mask, scissor_enabled, scissor) = with_ctx(cid, |st| {
        (
            st.draw_fbo_id,
            st.color_mask,
            st.scissor_enabled,
            st.scissor,
        )
    })?;
    push_cmd(
        cid,
        WebGlGpuCmd::Clear {
            fbo_id,
            mask: 0x4000,
            color: [
                vals[0] as f32,
                vals[1] as f32,
                vals[2] as f32,
                vals[3] as f32,
            ],
            depth: 1.0,
            stencil: 0,
            color_mask,
            depth_mask: false,
            scissor_enabled,
            scissor,
        },
        fbo_id == 0,
    );
    Some(fbo_id == 0)
}

/// Queue a GPU `gl.bufferData` upload when a GPU context is active.
/// Returns `None` if handled on GPU, or `Some(bytes)` to fall back to CPU.
pub(crate) fn try_gpu_buffer_data(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    buf_obj: Local<'_, v8::Object>,
    target: u32,
    bytes: Vec<u8>,
) -> Option<Vec<u8>> {
    let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
        return Some(bytes);
    };
    let buf_id = res_id_of(scope, buf_obj.into());
    if buf_id == 0 {
        return Some(bytes);
    }
    push_cmd(
        cid,
        WebGlGpuCmd::BufferData {
            buf_id,
            target,
            data: bytes,
        },
        false,
    );
    None
}

/// Queue a GPU `gl.bufferSubData` upload when a GPU context is active.
/// Returns `None` if handled on GPU, or `Some(bytes)` to fall back to CPU.
pub(crate) fn try_gpu_buffer_sub_data(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    buf_obj: Local<'_, v8::Object>,
    offset: usize,
    bytes: Vec<u8>,
) -> Option<Vec<u8>> {
    let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
        return Some(bytes);
    };
    let buf_id = res_id_of(scope, buf_obj.into());
    if buf_id == 0 {
        return Some(bytes);
    }
    push_cmd(
        cid,
        WebGlGpuCmd::BufferSubData {
            buf_id,
            offset: offset as u32,
            data: bytes,
        },
        false,
    );
    None
}
