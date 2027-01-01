//! Pure-Rust software RGBA framebuffer & basic draw-call rasterizer for
//! `WebGLRenderingContext` / `WebGL2RenderingContext`.
//!
//! Backs `clearColor` / `clear` / `bufferData` / `vertexAttribPointer` /
//! `drawArrays` / `drawElements` / `readPixels` and `HTMLCanvasElement.toDataURL`
//! / `toBlob` / screenshot bitmap flush so WebGL canvases produce real rendered
//! pixels rather than all-zero transparent buffers.

use v8::Local;

use super::webgl_ext::{
    PRIV_GL_ATTRS, PRIV_GL_CANVAS, PRIV_GL_SH_SRC, PRIV_GL_SH_TYPE, gl_base, gl_x_state,
};
pub(crate) use super::webgl_raster::{
    op_draw_arrays, op_draw_arrays_instanced, op_draw_elements, op_draw_elements_instanced,
    op_read_pixels,
};
use crate::webidl::core::v8_util::{
    as_obj, idx_bool, idx_f64, idx_i32, idx_obj, priv_get_val, priv_get_val_obj, priv_has_val,
    priv_set, prop_arr, prop_bool, prop_i32, prop_obj, prop_u32, set_prop_bool, set_prop_i32,
    set_prop_str,
};
use crate::webidl::core::value_families::object_create;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

const MAX_GL_FB_BYTES: usize = 64 * 1024 * 1024;
const MAX_GL_BUFFER_BYTES: usize = 32 * 1024 * 1024;

pub(super) const PRIV_GL_BUF_DATA: &[u8] = b"diting#gl_buf_data";
pub(super) const PRIV_GL_PROG_VS: &[u8] = b"diting#gl_prog_vs";
pub(super) const PRIV_GL_PROG_FS: &[u8] = b"diting#gl_prog_fs";
pub(super) const PRIV_GL_PROG_COLOR: &[u8] = b"diting#gl_prog_color";
pub(super) const PRIV_GL_PROG_GRAD: &[u8] = b"diting#gl_prog_grad";
pub(super) const PRIV_GL_PROG_HAS_LIT: &[u8] = b"diting#gl_prog_has_lit";
pub(super) const PRIV_GL_PROG_UNIS: &[u8] = b"diting#gl_prog_unis";
const PRIV_GL_PROG_ATTRS: &[u8] = b"diting#gl_prog_attrs";
pub(super) const PRIV_GL_PROG_ATTR_NAMES: &[u8] = b"diting#gl_prog_attr_names";
const PRIV_GL_UNI_NAME: &[u8] = b"diting#gl_uni_name";
pub(super) const PRIV_GL_UNI_PROG: &[u8] = b"diting#gl_uni_prog";
const PRIV_GL_FBO_FB: &[u8] = b"diting#gl_fbo_fb";
const PRIV_GL_VAO_VA: &[u8] = b"diting#gl_vao_va";
const PRIV_GL_VAO_EBO: &[u8] = b"diting#gl_vao_ebo";

pub(super) fn is_color_uniform_name(name: &str) -> bool {
    let lo = name.to_ascii_lowercase();
    lo.contains("col")
        || lo.contains("clr")
        || lo.contains("tint")
        || lo.contains("rgb")
        || lo.contains("frag")
}

fn canvas_dims(scope: &mut v8::PinScope<'_, '_>, base: Local<'_, v8::Value>) -> (i32, i32) {
    if let Some(c) = priv_get_val_obj(scope, base, PRIV_GL_CANVAS) {
        let w = prop_i32(scope, c, "width").unwrap_or(300).clamp(0, 4096);
        let h = prop_i32(scope, c, "height").unwrap_or(150).clamp(0, 4096);
        return (w, h);
    }
    (300, 150)
}

pub(crate) fn context_has_alpha(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
) -> bool {
    let Some(attrs) = priv_get_val_obj(scope, base, PRIV_GL_ATTRS) else {
        return true;
    };
    let Some(v) = get_prop(scope, attrs, "alpha") else {
        return true;
    };
    !(v.is_boolean() && !v.boolean_value(scope))
}

fn ensure_fb_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    w: i32,
    h: i32,
    has_alpha: bool,
) -> Option<(i32, i32, Local<'s, v8::ArrayBuffer>)> {
    let w = w.clamp(0, 4096);
    let h = h.clamp(0, 4096);
    let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if byte_len > MAX_GL_FB_BYTES {
        return None;
    }
    let cur_w = prop_i32_defined(scope, holder, "_fbW").unwrap_or(-1);
    let cur_h = prop_i32_defined(scope, holder, "_fbH").unwrap_or(-1);
    if cur_w == w
        && cur_h == h
        && let Some(ab) = get_prop(scope, holder, "_fbAb")
            .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
        && ab.byte_length() == byte_len
    {
        return Some((w, h, ab));
    }
    let ab = v8::ArrayBuffer::new(scope, byte_len);
    if !has_alpha {
        let store = ab.get_backing_store();
        for px in store.as_chunks::<4>().0 {
            px[3].set(255);
        }
    }
    set_prop_i32(scope, holder, "_fbW", w);
    set_prop_i32(scope, holder, "_fbH", h);
    set_prop(scope, holder, "_fbAb", ab.into());
    Some((w, h, ab))
}

fn active_fb_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    slot_key: &str,
) -> Option<(i32, i32, Local<'s, v8::ArrayBuffer>)> {
    let (w, h) = canvas_dims(scope, base);
    let has_alpha = context_has_alpha(scope, base);
    if let Some(fbo) = prop_obj(scope, xst, slot_key) {
        let holder = match priv_get_val_obj(scope, fbo.into(), PRIV_GL_FBO_FB) {
            Some(o) => o,
            None => {
                let o = v8::Object::new(scope);
                priv_set(scope, fbo, PRIV_GL_FBO_FB, o.into());
                o
            }
        };
        return ensure_fb_on(scope, holder, w, h, true);
    }
    ensure_fb_on(scope, xst, w, h, has_alpha)
}

pub(super) fn active_draw_fb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
) -> Option<(i32, i32, Local<'s, v8::ArrayBuffer>)> {
    active_fb_for(scope, base, xst, "_drawFbo")
}

pub(super) fn active_read_fb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
) -> Option<(i32, i32, Local<'s, v8::ArrayBuffer>)> {
    active_fb_for(scope, base, xst, "_readFbo")
}

fn active_va_holder<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    prop_obj(scope, xst, "_boundVao").unwrap_or(xst)
}

pub(super) fn active_va_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let holder = active_va_holder(scope, xst);
    priv_get_val(scope, holder.into(), PRIV_GL_VAO_VA)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(super) fn active_elem_buf<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let holder = active_va_holder(scope, xst);
    priv_get_val_obj(scope, holder.into(), PRIV_GL_VAO_EBO)
}

/// True when a WebGL context has never been cleared/drawn into and has default
/// transparent alpha (so blank-canvas constant fast paths still apply).
pub(crate) fn webgl_framebuffer_is_blank<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    gl_ctx: Local<'s, v8::Object>,
) -> bool {
    let base = gl_base(scope, gl_ctx.into());
    if !priv_has_val(scope, base, PRIV_GL_CANVAS) {
        return true;
    }
    if !context_has_alpha(scope, base) {
        return false;
    }
    let Some(xst) = priv_get_val_obj(scope, base, super::webgl_ext::PRIV_GL_XST) else {
        return true;
    };
    if let Some(blank) = super::webgl_gpu::is_gpu_blank(scope, xst) {
        return blank;
    }
    !prop_bool(scope, xst, "_fbDirty")
}

/// Export the default drawing buffer (`w`, `h`, top-down RGBA8888 `ArrayBuffer`)
/// for `HTMLCanvasElement.toDataURL` / `toBlob` / screenshot canvas flushing.
pub(crate) fn webgl_framebuffer_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    gl_ctx: Local<'s, v8::Object>,
) -> Option<(i32, i32, Local<'s, v8::ArrayBuffer>)> {
    let base = gl_base(scope, gl_ctx.into());
    if !priv_has_val(scope, base, PRIV_GL_CANVAS) {
        return None;
    }
    let xst = gl_x_state(scope, global, base)?;
    if super::webgl_gpu::is_flushing_for_compositor()
        && super::webgl_gpu::try_flush_for_compositor(scope, global, base, xst)
    {
        return None;
    }
    if let Some(res) = super::webgl_gpu::try_readback_to_ab(scope, base, xst) {
        return Some(res);
    }
    let (w, h) = canvas_dims(scope, base);
    let has_alpha = context_has_alpha(scope, base);
    ensure_fb_on(scope, xst, w, h, has_alpha)
}

pub(crate) fn read_clear_color(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
) -> [f64; 4] {
    let mut out = [0.0; 4];
    if let Some(arr) = prop_arr(scope, xst, "_clearColor") {
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(n) = idx_f64(scope, arr, i as u32) {
                *slot = n;
            }
        }
    }
    out
}

pub(crate) fn read_color_mask(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
) -> [bool; 4] {
    let mut out = [true; 4];
    if let Some(arr) = prop_arr(scope, xst, "_colorMask") {
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = idx_bool(scope, arr, i as u32);
        }
    }
    out
}

pub(crate) fn read_scissor_box(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
) -> [i32; 4] {
    if let Some(arr) = prop_arr(scope, xst, "_scissor") {
        return [
            idx_i32(scope, arr, 0).unwrap_or(0),
            idx_i32(scope, arr, 1).unwrap_or(0),
            idx_i32(scope, arr, 2).unwrap_or(0),
            idx_i32(scope, arr, 3).unwrap_or(0),
        ];
    }
    let (w, h) = canvas_dims(scope, base);
    [0, 0, w, h]
}

pub(super) fn read_viewport(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
) -> [i32; 4] {
    if let Some(arr) = prop_arr(scope, xst, "vp") {
        return [
            idx_i32(scope, arr, 0).unwrap_or(0),
            idx_i32(scope, arr, 1).unwrap_or(0),
            idx_i32(scope, arr, 2).unwrap_or(300),
            idx_i32(scope, arr, 3).unwrap_or(150),
        ];
    }
    let (w, h) = canvas_dims(scope, base);
    [0, 0, w, h]
}

pub(super) fn f_to_u8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub(super) fn scissor_bounds_top_down(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    fb_w: i32,
    fb_h: i32,
) -> (i32, i32, i32, i32) {
    if !prop_bool(scope, xst, "_scissorOn") {
        return (0, 0, fb_w, fb_h);
    }
    let [sx, sy, sw, sh] = read_scissor_box(scope, base, xst);
    let x0 = sx.clamp(0, fb_w);
    let x1 = sx.saturating_add(sw.max(0)).clamp(0, fb_w);
    // Scissor y is bottom-up in WebGL; convert to top-down row range.
    let y0 = (fb_h - sy.saturating_add(sh.max(0))).clamp(0, fb_h);
    let y1 = (fb_h - sy).clamp(0, fb_h);
    (x0, y0, x1, y1)
}

pub(crate) fn op_clear_color(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let arr = v8::Array::new(scope, 4);
    let mut vals = [0.0f32; 4];
    for i in 0..4u32 {
        let v = args
            .get(i as i32)
            .number_value(scope)
            .filter(|n| n.is_finite())
            .unwrap_or(0.0) as f32;
        vals[i as usize] = v;
        let nv = v8::Number::new(scope, f64::from(v));
        arr.set_index(scope, i, nv.into());
    }
    set_prop(scope, xst, "_clearColor", arr.into());
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| st.clear_color = vals);
    }
}

fn clear_draw_fb_rgba(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    cc: [f64; 4],
) {
    let Some((fb_w, fb_h, ab)) = active_draw_fb(scope, base, xst) else {
        return;
    };
    if fb_w <= 0 || fb_h <= 0 {
        return;
    }
    let cm = read_color_mask(scope, xst);
    let draw_fbo_bound = prop_obj(scope, xst, "_drawFbo").is_some();
    let has_alpha = draw_fbo_bound || context_has_alpha(scope, base);
    let rgba = [
        f_to_u8(cc[0]),
        f_to_u8(cc[1]),
        f_to_u8(cc[2]),
        if has_alpha { f_to_u8(cc[3]) } else { 255 },
    ];
    let (x0, y0, x1, y1) = scissor_bounds_top_down(scope, base, xst, fb_w, fb_h);
    let store = ab.get_backing_store();
    let stride = fb_w as usize;
    for y in y0..y1 {
        let row = (y as usize) * stride;
        for x in x0..x1 {
            let idx = (row + x as usize) * 4;
            if idx + 3 < store.len() {
                if cm[0] {
                    store[idx].set(rgba[0]);
                }
                if cm[1] {
                    store[idx + 1].set(rgba[1]);
                }
                if cm[2] {
                    store[idx + 2].set(rgba[2]);
                }
                if cm[3] {
                    store[idx + 3].set(rgba[3]);
                }
            }
        }
    }
    if !draw_fbo_bound {
        set_prop_bool(scope, xst, "_fbDirty", true);
    }
}

pub(crate) fn op_clear(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    mask: u32,
) {
    if let Some(default_fb) = super::webgl_gpu::try_gpu_clear(scope, base, xst, mask) {
        if default_fb {
            set_prop_bool(scope, xst, "_fbDirty", true);
        }
        return;
    }
    if (mask & 0x4000) == 0 {
        return;
    }
    let cc = read_clear_color(scope, xst);
    clear_draw_fb_rgba(scope, base, xst, cc);
}

pub(crate) fn op_clear_bufferfv(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let buffer = args.get(0).uint32_value(scope).unwrap_or(0);
    let drawbuffer = args.get(1).int32_value(scope).unwrap_or(-1);
    if buffer != 0x1800 || drawbuffer != 0 {
        return;
    }
    let Some(arr_obj) = as_obj(args.get(2)) else {
        return;
    };
    let src_offset = if args.length() >= 4 {
        args.get(3).uint32_value(scope).unwrap_or(0)
    } else {
        0
    };
    let mut vals = [0.0f64; 4];
    for (i, slot) in vals.iter_mut().enumerate() {
        if let Some(n) = arr_obj
            .get_index(scope, src_offset.saturating_add(i as u32))
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
        {
            *slot = n;
        }
    }
    if let Some(default_fb) = super::webgl_gpu::try_gpu_clear_bufferfv(scope, base, xst, vals) {
        if default_fb {
            set_prop_bool(scope, xst, "_fbDirty", true);
        }
        return;
    }
    clear_draw_fb_rgba(scope, base, xst, vals);
}

pub(crate) fn op_bind_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    target: u32,
    buf_val: Local<'_, v8::Value>,
) {
    let val: Local<v8::Value> = if buf_val.is_object() {
        buf_val
    } else {
        v8::null(scope).into()
    };
    match target {
        0x8892 => set_prop(scope, xst, "_arrBuf", val),
        0x8893 => {
            let holder = active_va_holder(scope, xst);
            priv_set(scope, holder, PRIV_GL_VAO_EBO, val);
        }
        0x8A11 => set_prop(scope, xst, "_ubo", val),
        0x8F36 => set_prop(scope, xst, "_copyReadBuf", val),
        0x8F37 => set_prop(scope, xst, "_copyWriteBuf", val),
        0x88EB => set_prop(scope, xst, "_packBuf", val),
        0x88EC => set_prop(scope, xst, "_unpackBuf", val),
        0x8C8E => set_prop(scope, xst, "_tfBuf", val),
        _ => {}
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let bid = super::webgl_gpu::res_id_of(scope, buf_val);
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| match target {
            0x8892 => st.bound_arr_buf_id = bid,
            0x8893 => st.active_vao_mut().ebo_id = bid,
            _ => {}
        });
    }
}

pub(crate) fn op_bind_framebuffer(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    target: u32,
    fbo_val: Local<'_, v8::Value>,
) {
    let val: Local<v8::Value> = if fbo_val.is_object() {
        fbo_val
    } else {
        v8::null(scope).into()
    };
    match target {
        0x8D40 => {
            set_prop(scope, xst, "_drawFbo", val);
            set_prop(scope, xst, "_readFbo", val);
        }
        0x8CA9 => set_prop(scope, xst, "_drawFbo", val),
        0x8CA8 => set_prop(scope, xst, "_readFbo", val),
        _ => {}
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let fid = super::webgl_gpu::res_id_of(scope, fbo_val);
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| match target {
            0x8D40 => {
                st.draw_fbo_id = fid;
                st.read_fbo_id = fid;
            }
            0x8CA9 => st.draw_fbo_id = fid,
            0x8CA8 => st.read_fbo_id = fid,
            _ => {}
        });
    }
}

pub(crate) fn op_bind_texture(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    target: u32,
    tex_val: Local<'_, v8::Value>,
) {
    let val: Local<v8::Value> = if tex_val.is_object() {
        tex_val
    } else {
        v8::null(scope).into()
    };
    match target {
        0x0DE1 => set_prop(scope, xst, "_tex2d", val),
        0x8513 => set_prop(scope, xst, "_texCube", val),
        0x806F => set_prop(scope, xst, "_tex3d", val),
        0x8C1A => set_prop(scope, xst, "_tex2dArr", val),
        _ => {}
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let tid = super::webgl_gpu::res_id_of(scope, tex_val);
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| {
            let u = st.active_tex_unit.min(15);
            match target {
                0x0DE1 => st.tex_units_2d[u] = tid,
                0x8513 => st.tex_units_cube[u] = tid,
                _ => {}
            }
        });
    }
}

pub(crate) fn op_bind_renderbuffer(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    target: u32,
    rb_val: Local<'_, v8::Value>,
) {
    if target != 0x8D41 {
        return;
    }
    let val: Local<v8::Value> = if rb_val.is_object() {
        rb_val
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, xst, "_rb", val);
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let rid = super::webgl_gpu::res_id_of(scope, rb_val);
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| st.bound_rb_id = rid);
    }
}

pub(crate) fn op_active_texture(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    unit: u32,
) {
    if (0x84C0..=0x84DF).contains(&unit) {
        set_prop_i32(scope, xst, "_activeTex", unit as i32);
        if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
            let idx = (unit - 0x84C0) as usize;
            let _ = super::webgl_gpu::with_ctx_mut(cid, |st| st.active_tex_unit = idx.min(15));
        }
    }
}

pub(crate) fn op_bind_vertex_array(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    vao_val: Local<'_, v8::Value>,
) {
    let val: Local<v8::Value> = if vao_val.is_object() {
        vao_val
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, xst, "_boundVao", val);
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let vid = super::webgl_gpu::res_id_of(scope, vao_val);
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| st.bound_vao_id = vid);
    }
}

fn bound_buffer_for_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'s, v8::Object>,
    target: u32,
) -> Option<Local<'s, v8::Object>> {
    match target {
        0x8892 => prop_obj(scope, xst, "_arrBuf"),
        0x8893 => active_elem_buf(scope, xst),
        0x8A11 => prop_obj(scope, xst, "_ubo"),
        0x8F36 => prop_obj(scope, xst, "_copyReadBuf"),
        0x8F37 => prop_obj(scope, xst, "_copyWriteBuf"),
        0x88EB => prop_obj(scope, xst, "_packBuf"),
        0x88EC => prop_obj(scope, xst, "_unpackBuf"),
        0x8C8E => prop_obj(scope, xst, "_tfBuf"),
        _ => None,
    }
}

fn copy_view_or_ab_bytes_range(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<'_, v8::Value>,
    src_elem_off: usize,
    src_elem_len: usize,
) -> Option<Vec<u8>> {
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(src) {
        let bpe = as_obj(src)
            .and_then(|o| prop_u32(scope, o, "BYTES_PER_ELEMENT"))
            .unwrap_or(1)
            .max(1) as usize;
        let total = view.byte_length();
        let skip = src_elem_off.saturating_mul(bpe);
        if skip >= total {
            return Some(Vec::new());
        }
        let avail = total - skip;
        let want = if src_elem_len > 0 {
            src_elem_len.saturating_mul(bpe).min(avail)
        } else {
            avail
        }
        .min(MAX_GL_BUFFER_BYTES);
        if let Some(ab) = view.buffer(scope) {
            let store = ab.get_backing_store();
            let base = view.byte_offset().saturating_add(skip);
            let end = base.saturating_add(want).min(store.len());
            let mut out = Vec::with_capacity(end.saturating_sub(base));
            for c in &store[base..end] {
                out.push(c.get());
            }
            return Some(out);
        }
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(src) {
        let len = ab.byte_length().min(MAX_GL_BUFFER_BYTES);
        let store = ab.get_backing_store();
        let mut out = Vec::with_capacity(len);
        for c in &store[..len.min(store.len())] {
            out.push(c.get());
        }
        return Some(out);
    }
    None
}

pub(crate) fn op_buffer_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    target: u32,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let data_or_size = args.get(1);
    let src_off = if args.length() >= 4 {
        args.get(3).uint32_value(scope).unwrap_or(0) as usize
    } else {
        0
    };
    let src_len = if args.length() >= 5 {
        args.get(4).uint32_value(scope).unwrap_or(0) as usize
    } else {
        0
    };
    let Some(buf_obj) = bound_buffer_for_target(scope, xst, target) else {
        return;
    };
    let bytes_opt =
        if let Some(bytes) = copy_view_or_ab_bytes_range(scope, data_or_size, src_off, src_len) {
            Some(bytes)
        } else if data_or_size.is_number() {
            let sz = data_or_size
                .number_value(scope)
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| (n as usize).min(MAX_GL_BUFFER_BYTES))
                .unwrap_or(0);
            Some(vec![0u8; sz])
        } else {
            None
        };
    let Some(bytes) = bytes_opt else {
        return;
    };
    let Some(bytes) =
        super::webgl_gpu::try_gpu_buffer_data(scope, base, xst, buf_obj, target, bytes)
    else {
        return;
    };
    let ab = v8::ArrayBuffer::new(scope, bytes.len());
    let store = ab.get_backing_store();
    for (dst, &b) in store.iter().zip(bytes.iter()) {
        dst.set(b);
    }
    priv_set(scope, buf_obj, PRIV_GL_BUF_DATA, ab.into());
}

pub(crate) fn op_buffer_sub_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    target: u32,
    offset: usize,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let data = args.get(2);
    let src_off = if args.length() >= 4 {
        args.get(3).uint32_value(scope).unwrap_or(0) as usize
    } else {
        0
    };
    let src_len = if args.length() >= 5 {
        args.get(4).uint32_value(scope).unwrap_or(0) as usize
    } else {
        0
    };
    let Some(buf_obj) = bound_buffer_for_target(scope, xst, target) else {
        return;
    };
    let Some(bytes) = copy_view_or_ab_bytes_range(scope, data, src_off, src_len) else {
        return;
    };
    let Some(bytes) =
        super::webgl_gpu::try_gpu_buffer_sub_data(scope, base, xst, buf_obj, offset, bytes)
    else {
        return;
    };
    let Some(ab) = priv_get_val(scope, buf_obj.into(), PRIV_GL_BUF_DATA)
        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
    else {
        return;
    };
    let store = ab.get_backing_store();
    if offset >= store.len() {
        return;
    }
    for (dst, &b) in store[offset..].iter().zip(bytes.iter()) {
        dst.set(b);
    }
}

pub(crate) fn op_attach_shader(
    scope: &mut v8::PinScope<'_, '_>,
    prog_val: Local<'_, v8::Value>,
    shader_val: Local<'_, v8::Value>,
) {
    let Some(prog) = as_obj(prog_val) else {
        return;
    };
    if !shader_val.is_object() {
        return;
    }
    let sh_type = priv_get_val(scope, shader_val, PRIV_GL_SH_TYPE)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0x8B31);
    let slot = if sh_type == 0x8B30 {
        PRIV_GL_PROG_FS
    } else {
        PRIV_GL_PROG_VS
    };
    priv_set(scope, prog, slot, shader_val);
}

fn parse_glsl_vec4_literal(src: &str) -> Option<[f32; 4]> {
    let mut search = src;
    while let Some(pos) = search.find("vec4(") {
        let rest = &search[pos + 5..];
        let Some(end) = rest.find(')') else {
            break;
        };
        let inside = &rest[..end];
        let parts: Vec<&str> = inside.split(',').map(str::trim).collect();
        if parts.len() == 4 {
            let mut nums = [0.0f32; 4];
            let mut ok = true;
            for (i, p) in parts.iter().enumerate() {
                if let Ok(v) = p.trim_end_matches(['f', 'F']).parse::<f32>() {
                    if v.is_finite() {
                        nums[i] = v.clamp(0.0, 1.0);
                    } else {
                        ok = false;
                        break;
                    }
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                return Some(nums);
            }
        }
        search = &rest[end + 1..];
    }
    None
}

fn hash_shader_color(vs: &str, fs: &str) -> [f32; 4] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in vs.bytes().chain(std::iter::once(0xff)).chain(fs.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let r = 0.25 + ((h & 0xff) as f32 / 255.0) * 0.65;
    let g = 0.25 + (((h >> 8) & 0xff) as f32 / 255.0) * 0.65;
    let b = 0.25 + (((h >> 16) & 0xff) as f32 / 255.0) * 0.65;
    [r, g, b, 1.0]
}

pub(crate) fn op_link_program(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    prog_val: Local<'_, v8::Value>,
) {
    let Some(prog) = as_obj(prog_val) else {
        return;
    };
    let vs_src = priv_get_val(scope, prog_val, PRIV_GL_PROG_VS)
        .and_then(|s| priv_get_val(scope, s, PRIV_GL_SH_SRC))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let fs_src = priv_get_val(scope, prog_val, PRIV_GL_PROG_FS)
        .and_then(|s| priv_get_val(scope, s, PRIV_GL_SH_SRC))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if super::webgl_gpu::link_program_gpu(scope, base, xst, prog_val, &vs_src, &fs_src).is_some() {
        return;
    }
    let lit = parse_glsl_vec4_literal(&fs_src);
    let has_lit = lit.is_some();
    let color = lit.unwrap_or_else(|| hash_shader_color(&vs_src, &fs_src));
    let has_grad =
        fs_src.contains("gl_FragCoord") || fs_src.contains("varying") || fs_src.contains("in vec");
    let arr = v8::Array::new(scope, 4);
    for (i, &c) in color.iter().enumerate() {
        let nv = v8::Number::new(scope, f64::from(c));
        arr.set_index(scope, i as u32, nv.into());
    }
    priv_set(scope, prog, PRIV_GL_PROG_COLOR, arr.into());
    let gv = v8::Boolean::new(scope, has_grad);
    priv_set(scope, prog, PRIV_GL_PROG_GRAD, gv.into());
    let lv = v8::Boolean::new(scope, has_lit);
    priv_set(scope, prog, PRIV_GL_PROG_HAS_LIT, lv.into());
}

pub(crate) fn op_use_program(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    prog_val: Local<'_, v8::Value>,
) {
    let val: Local<v8::Value> = if prog_val.is_object() {
        prog_val
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, xst, "_curProg", val);
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let pid = super::webgl_gpu::res_id_of(scope, prog_val);
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| st.cur_prog_id = pid);
    }
}

pub(crate) fn op_get_attrib_location(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
    prog_val: Local<'_, v8::Value>,
    name: &str,
) -> i32 {
    let Some(prog) = as_obj(prog_val) else {
        return -1;
    };
    if let Some(cid) = super::webgl_gpu::existing_gpu_ctx_id(scope, xst) {
        let pid = super::webgl_gpu::res_id_of(scope, prog_val);
        let gpu_loc = super::webgl_gpu::with_ctx(cid, |st| {
            st.programs
                .get(&pid)
                .filter(|p| p.linked)
                .map(|p| p.attrib_locations.get(name).copied().unwrap_or(-1))
        })
        .flatten();
        if let Some(loc) = gpu_loc {
            return loc;
        }
    }
    let map = match priv_get_val_obj(scope, prog_val, PRIV_GL_PROG_ATTRS) {
        Some(m) => m,
        None => {
            let m = v8::Object::new(scope);
            set_prop_i32(scope, m, "__next", 0);
            priv_set(scope, prog, PRIV_GL_PROG_ATTRS, m.into());
            m
        }
    };
    if let Some(existing) = prop_i32_defined(scope, map, name) {
        return existing;
    }
    let next = prop_i32(scope, map, "__next").unwrap_or(0).min(15);
    set_prop_i32(scope, map, name, next);
    set_prop_i32(scope, map, "__next", next + 1);
    let names = match priv_get_val(scope, prog_val, PRIV_GL_PROG_ATTR_NAMES)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 16);
            priv_set(scope, prog, PRIV_GL_PROG_ATTR_NAMES, a.into());
            a
        }
    };
    let ns = v8_str(scope, name);
    names.set_index(scope, next as u32, ns.into());
    next
}

pub(crate) fn op_get_uniform_location<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    xst: Local<'_, v8::Object>,
    prog_val: Local<'_, v8::Value>,
    name: &str,
) -> Local<'s, v8::Value> {
    let mut gpu_uni_id: Option<u32> = None;
    if let Some(cid) = super::webgl_gpu::existing_gpu_ctx_id(scope, xst) {
        let pid = super::webgl_gpu::res_id_of(scope, prog_val);
        let lookup = super::webgl_gpu::with_ctx(cid, |st| {
            st.programs
                .get(&pid)
                .filter(|p| p.linked)
                .map(|p| p.uniform_locations.get(name).copied())
        })
        .flatten();
        if let Some(found) = lookup {
            match found {
                Some(uid) => gpu_uni_id = Some(uid),
                None => return v8::null(scope).into(),
            }
        }
    }
    let obj = prop_obj(scope, global, "WebGLUniformLocation")
        .and_then(|c| prop_obj(scope, c, "prototype"))
        .and_then(|p| object_create(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    let ns = v8_str(scope, name);
    priv_set(scope, obj, PRIV_GL_UNI_NAME, ns.into());
    if prog_val.is_object() {
        priv_set(scope, obj, PRIV_GL_UNI_PROG, prog_val);
    }
    if let Some(uid) = gpu_uni_id {
        let uv = v8::Integer::new_from_unsigned(scope, uid);
        priv_set(scope, obj, super::webgl_gpu::PRIV_GL_UNI_ID, uv.into());
    }
    obj.into()
}

pub(crate) fn op_set_uniform(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let loc = args.get(0);
    if !loc.is_object() {
        return;
    }
    let Some(name) =
        priv_get_val(scope, loc, PRIV_GL_UNI_NAME).map(|v| v.to_rust_string_lossy(scope))
    else {
        return;
    };
    let prog =
        priv_get_val_obj(scope, loc, PRIV_GL_UNI_PROG).or_else(|| prop_obj(scope, xst, "_curProg"));
    let Some(prog) = prog else {
        return;
    };
    let mut vals = [0.0f64; 4];
    let mut count = 0usize;
    let a1 = args.get(1);
    if a1.is_object() {
        if let Some(arr) = as_obj(a1) {
            let len = prop_u32(scope, arr, "length").unwrap_or(0).min(4) as usize;
            for (i, slot) in vals.iter_mut().take(len).enumerate() {
                if let Some(n) = arr
                    .get_index(scope, i as u32)
                    .and_then(|v| v.number_value(scope))
                {
                    *slot = n;
                }
            }
            count = len;
        }
    } else {
        let n = (args.length() - 1).clamp(0, 4) as usize;
        for (i, slot) in vals.iter_mut().take(n).enumerate() {
            if let Some(v) = args.get((i + 1) as i32).number_value(scope) {
                *slot = v;
            }
        }
        count = n;
    }
    if count == 0 {
        return;
    }
    let unis = match priv_get_val_obj(scope, prog.into(), PRIV_GL_PROG_UNIS) {
        Some(u) => u,
        None => {
            let u = v8::Object::new(scope);
            priv_set(scope, prog, PRIV_GL_PROG_UNIS, u.into());
            u
        }
    };
    let out = v8::Array::new(scope, count as i32);
    for (i, &v) in vals.iter().take(count).enumerate() {
        let nv = v8::Number::new(scope, v);
        out.set_index(scope, i as u32, nv.into());
    }
    set_prop(scope, unis, &name, out.into());
    if count >= 3 {
        set_prop_str(scope, unis, "__lastColorName", &name);
        if is_color_uniform_name(&name) {
            set_prop_str(scope, unis, "__lastColorHintName", &name);
        }
    }
}

fn ensure_va_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'s, v8::Object>,
    index: u32,
) -> Option<Local<'s, v8::Object>> {
    if index >= 16 {
        return None;
    }
    let holder = active_va_holder(scope, xst);
    let va = match priv_get_val(scope, holder.into(), PRIV_GL_VAO_VA)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 16);
            priv_set(scope, holder, PRIV_GL_VAO_VA, a.into());
            a
        }
    };
    if let Some(slot) = idx_obj(scope, va, index) {
        return Some(slot);
    }
    let slot = v8::Object::new(scope);
    set_prop_bool(scope, slot, "enabled", false);
    set_prop_i32(scope, slot, "size", 4);
    set_prop_i32(scope, slot, "type", 0x1406);
    set_prop_i32(scope, slot, "stride", 0);
    set_prop_i32(scope, slot, "offset", 0);
    va.set_index(scope, index, slot.into());
    Some(slot)
}

pub(crate) fn op_vertex_attrib_pointer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let idx = args.get(0).uint32_value(scope).unwrap_or(0);
    let size = args.get(1).int32_value(scope).unwrap_or(4).clamp(1, 4);
    let ty = args.get(2).int32_value(scope).unwrap_or(0x1406);
    let norm = args.get(3).boolean_value(scope);
    let stride = args.get(4).int32_value(scope).unwrap_or(0).max(0);
    let offset = args.get(5).int32_value(scope).unwrap_or(0).max(0);
    if (idx as usize) < 16
        && let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst)
    {
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| {
            let buf_id = st.bound_arr_buf_id;
            let a = &mut st.active_vao_mut().attribs[idx as usize];
            a.buf_id = buf_id;
            a.size = size as u8;
            a.gl_type = ty as u32;
            a.normalized = norm;
            a.integer = false;
            a.stride = stride as u32;
            a.offset = offset as u32;
        });
    }
    let Some(slot) = ensure_va_slot(scope, xst, idx) else {
        return;
    };
    if let Some(buf) = prop_obj(scope, xst, "_arrBuf") {
        set_prop(scope, slot, "buf", buf.into());
    }
    set_prop_i32(scope, slot, "size", size);
    set_prop_i32(scope, slot, "type", ty);
    set_prop_bool(scope, slot, "norm", norm);
    set_prop_i32(scope, slot, "stride", stride);
    set_prop_i32(scope, slot, "offset", offset);
}

pub(crate) fn op_toggle_va<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    index: u32,
    enabled: bool,
) {
    if (index as usize) < 16
        && let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst)
    {
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| {
            st.active_vao_mut().attribs[index as usize].enabled = enabled;
        });
    }
    if let Some(slot) = ensure_va_slot(scope, xst, index) {
        set_prop_bool(scope, slot, "enabled", enabled);
    }
}

pub(crate) fn op_scissor(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let arr = v8::Array::new(scope, 4);
    let mut vals = [0i32; 4];
    for i in 0..4u32 {
        let v = args.get(i as i32).int32_value(scope).unwrap_or(0);
        vals[i as usize] = v;
        let iv = v8::Integer::new(scope, v);
        arr.set_index(scope, i, iv.into());
    }
    set_prop(scope, xst, "_scissor", arr.into());
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| st.scissor = vals);
    }
}

pub(crate) fn op_set_cap(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    cap: u32,
    enabled: bool,
) {
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| match cap {
            0x0C11 => st.scissor_enabled = enabled,
            0x0BE2 => st.blend_enabled = enabled,
            0x0B71 => st.depth_test = enabled,
            0x0B44 => st.cull_enabled = enabled,
            0x8037 => st.polygon_offset_fill = enabled,
            _ => {}
        });
    }
    let key = match cap {
        0x0C11 => "_scissorOn",
        0x0BE2 => "_blendOn",
        0x0B71 => "_depthOn",
        0x0B44 => "_cullOn",
        0x0BD0 => "_ditherOn",
        0x8037 => "_polyOffsetOn",
        _ => return,
    };
    set_prop_bool(scope, xst, key, enabled);
}

pub(crate) fn op_is_enabled(
    scope: &mut v8::PinScope<'_, '_>,
    xst: Local<'_, v8::Object>,
    cap: u32,
) -> bool {
    match cap {
        0x0C11 => prop_bool(scope, xst, "_scissorOn"),
        0x0BE2 => prop_bool(scope, xst, "_blendOn"),
        0x0B71 => prop_bool(scope, xst, "_depthOn"),
        0x0B44 => prop_bool(scope, xst, "_cullOn"),
        0x8037 => prop_bool(scope, xst, "_polyOffsetOn"),
        0x0BD0 => get_prop(scope, xst, "_ditherOn")
            .filter(|v| !v.is_undefined())
            .is_none_or(|v| v.boolean_value(scope)),
        _ => false,
    }
}

pub(crate) fn op_color_mask(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) {
    let arr = v8::Array::new(scope, 4);
    let mut vals = [true; 4];
    for i in 0..4u32 {
        let b = args.get(i as i32).boolean_value(scope);
        vals[i as usize] = b;
        let bv = v8::Boolean::new(scope, b);
        arr.set_index(scope, i, bv.into());
    }
    set_prop(scope, xst, "_colorMask", arr.into());
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| st.color_mask = vals);
    }
}

pub(crate) fn op_pixel_storei(
    scope: &mut v8::PinScope<'_, '_>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    pname: u32,
    param: i32,
) {
    match pname {
        0x0CF5 if matches!(param, 1 | 2 | 4 | 8) => set_prop_i32(scope, xst, "_unpackAlign", param),
        0x0D05 if matches!(param, 1 | 2 | 4 | 8) => set_prop_i32(scope, xst, "_packAlign", param),
        0x9240 => set_prop_bool(scope, xst, "_unpackFlipY", param != 0),
        0x9241 => set_prop_bool(scope, xst, "_unpackPremultiply", param != 0),
        0x9243 if matches!(param, 0 | 0x9244) => {
            set_prop_i32(scope, xst, "_unpackColorspace", param)
        }
        0x0D02 if param >= 0 => set_prop_i32(scope, xst, "_packRowLen", param),
        0x0D03 if param >= 0 => set_prop_i32(scope, xst, "_packSkipRows", param),
        0x0D04 if param >= 0 => set_prop_i32(scope, xst, "_packSkipPixels", param),
        _ => {}
    }
    if let Some(cid) = super::webgl_gpu::ensure_gpu_ctx(scope, base, xst) {
        let _ = super::webgl_gpu::with_ctx_mut(cid, |st| match pname {
            0x0CF5 if matches!(param, 1 | 2 | 4 | 8) => st.unpack.alignment = param as u32,
            0x9240 => st.unpack.flip_y = param != 0,
            0x9241 => st.unpack.premultiply_alpha = param != 0,
            0x0CF2 if param >= 0 => st.unpack.row_length = param as u32,
            0x0CF3 if param >= 0 => st.unpack.skip_rows = param as u32,
            0x0CF4 if param >= 0 => st.unpack.skip_pixels = param as u32,
            _ => {}
        });
    }
}

pub(crate) fn op_get_shader_source<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    shader_val: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(src) = priv_get_val(scope, shader_val, PRIV_GL_SH_SRC)
        && src.is_string()
    {
        return src;
    }
    v8_str(scope, "").into()
}

fn prop_obj_or_null<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'_, v8::Object>,
    key: &str,
) -> Option<Local<'s, v8::Value>> {
    let obj = prop_obj(scope, xst, key);
    Some(
        obj.map(Into::into)
            .unwrap_or_else(|| v8::null(scope).into()),
    )
}

pub(crate) fn prop_i32_defined(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<i32> {
    get_prop(scope, obj, key)
        .filter(|v| v.is_number())
        .and_then(|v| v.int32_value(scope))
}

fn prop_i32_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'_, v8::Object>,
    key: &str,
    def: i32,
) -> Option<Local<'s, v8::Value>> {
    let v = prop_i32_defined(scope, xst, key).unwrap_or(def);
    Some(v8::Integer::new(scope, v).into())
}

fn prop_bool_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    xst: Local<'_, v8::Object>,
    key: &str,
) -> Option<Local<'s, v8::Value>> {
    let b = prop_bool(scope, xst, key);
    Some(v8::Boolean::new(scope, b).into())
}

pub(crate) fn fb_param_override<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    base: Local<'_, v8::Value>,
    xst: Local<'s, v8::Object>,
    pname: u32,
    is_gl2: bool,
) -> Option<Local<'s, v8::Value>> {
    match pname {
        0x0C11 | 0x0BE2 | 0x0B71 | 0x0B44 | 0x0BD0 => {
            let on = op_is_enabled(scope, xst, pname);
            Some(v8::Boolean::new(scope, on).into())
        }
        0x0C22 => {
            // COLOR_CLEAR_VALUE
            let cc = read_clear_color(scope, xst);
            let ctor = crate::webidl::core::v8_util::prop_fn(scope, global, "Float32Array")?;
            let arr = v8::Array::new(scope, 4);
            for (i, &v) in cc.iter().enumerate() {
                let nv = v8::Number::new(scope, v);
                arr.set_index(scope, i as u32, nv.into());
            }
            ctor.new_instance(scope, &[arr.into()]).map(Into::into)
        }
        0x0C23 => {
            // COLOR_WRITEMASK
            let cm = read_color_mask(scope, xst);
            let arr = v8::Array::new(scope, 4);
            for (i, &b) in cm.iter().enumerate() {
                let bv = v8::Boolean::new(scope, b);
                arr.set_index(scope, i as u32, bv.into());
            }
            Some(arr.into())
        }
        0x0C10 => {
            // SCISSOR_BOX
            let sb = read_scissor_box(scope, base, xst);
            let ctor = crate::webidl::core::v8_util::prop_fn(scope, global, "Int32Array")?;
            let arr = v8::Array::new(scope, 4);
            for (i, &v) in sb.iter().enumerate() {
                let iv = v8::Integer::new(scope, v);
                arr.set_index(scope, i as u32, iv.into());
            }
            ctor.new_instance(scope, &[arr.into()]).map(Into::into)
        }
        0x0CF5 => prop_i32_val(scope, xst, "_unpackAlign", 4),
        0x0D05 => prop_i32_val(scope, xst, "_packAlign", 4),
        0x9240 => prop_bool_val(scope, xst, "_unpackFlipY"),
        0x9241 => prop_bool_val(scope, xst, "_unpackPremultiply"),
        0x9243 => prop_i32_val(scope, xst, "_unpackColorspace", 0x9244),
        0x0D02 if is_gl2 => prop_i32_val(scope, xst, "_packRowLen", 0),
        0x0D03 if is_gl2 => prop_i32_val(scope, xst, "_packSkipRows", 0),
        0x0D04 if is_gl2 => prop_i32_val(scope, xst, "_packSkipPixels", 0),
        0x8B8D => prop_obj_or_null(scope, xst, "_curProg"),
        0x8894 => prop_obj_or_null(scope, xst, "_arrBuf"),
        0x8895 => {
            let obj = active_elem_buf(scope, xst);
            Some(
                obj.map(Into::into)
                    .unwrap_or_else(|| v8::null(scope).into()),
            )
        }
        0x8CA6 => prop_obj_or_null(scope, xst, "_drawFbo"),
        0x8069 => prop_obj_or_null(scope, xst, "_tex2d"),
        0x8514 => prop_obj_or_null(scope, xst, "_texCube"),
        0x8CA7 => prop_obj_or_null(scope, xst, "_rb"),
        0x84E0 => prop_i32_val(scope, xst, "_activeTex", 0x84C0),
        0x806A if is_gl2 => prop_obj_or_null(scope, xst, "_tex3d"),
        0x8C1D if is_gl2 => prop_obj_or_null(scope, xst, "_tex2dArr"),
        0x8CAA if is_gl2 => prop_obj_or_null(scope, xst, "_readFbo"),
        0x85B5 if is_gl2 => prop_obj_or_null(scope, xst, "_boundVao"),
        0x8A28 if is_gl2 => prop_obj_or_null(scope, xst, "_ubo"),
        0x8F36 if is_gl2 => prop_obj_or_null(scope, xst, "_copyReadBuf"),
        0x8F37 if is_gl2 => prop_obj_or_null(scope, xst, "_copyWriteBuf"),
        0x88ED if is_gl2 => prop_obj_or_null(scope, xst, "_packBuf"),
        0x88EF if is_gl2 => prop_obj_or_null(scope, xst, "_unpackBuf"),
        0x8C8F if is_gl2 => prop_obj_or_null(scope, xst, "_tfBuf"),
        0x8919 | 0x8E25 if is_gl2 => Some(v8::null(scope).into()),
        0x0C02 if is_gl2 => {
            let v = if prop_obj(scope, xst, "_readFbo").is_some() {
                0x8CE0
            } else {
                0x0405
            };
            Some(v8::Integer::new(scope, v).into())
        }
        0x8825 if is_gl2 => {
            let v = if prop_obj(scope, xst, "_drawFbo").is_some() {
                0x8CE0
            } else {
                0x0405
            };
            Some(v8::Integer::new(scope, v).into())
        }
        0x0D55 => {
            let bits = if context_has_alpha(scope, base) { 8 } else { 0 };
            Some(v8::Integer::new(scope, bits).into())
        }
        0x0D56 => {
            let has_depth = priv_get_val_obj(scope, base, PRIV_GL_ATTRS)
                .and_then(|a| get_prop(scope, a, "depth"))
                .is_none_or(|v| !(v.is_boolean() && !v.boolean_value(scope)));
            Some(v8::Integer::new(scope, if has_depth { 24 } else { 0 }).into())
        }
        0x0D57 => {
            let has_stencil = priv_get_val_obj(scope, base, PRIV_GL_ATTRS)
                .and_then(|a| get_prop(scope, a, "stencil"))
                .is_some_and(|v| v.boolean_value(scope));
            Some(v8::Integer::new(scope, if has_stencil { 8 } else { 0 }).into())
        }
        0x80A8 => {
            let aa = priv_get_val_obj(scope, base, PRIV_GL_ATTRS)
                .and_then(|a| get_prop(scope, a, "antialias"))
                .is_none_or(|v| !(v.is_boolean() && !v.boolean_value(scope)));
            Some(v8::Integer::new(scope, if aa { 1 } else { 0 }).into())
        }
        0x80A9 => {
            let aa = priv_get_val_obj(scope, base, PRIV_GL_ATTRS)
                .and_then(|a| get_prop(scope, a, "antialias"))
                .is_none_or(|v| !(v.is_boolean() && !v.boolean_value(scope)));
            Some(v8::Integer::new(scope, if aa { 4 } else { 0 }).into())
        }
        _ => None,
    }
}
