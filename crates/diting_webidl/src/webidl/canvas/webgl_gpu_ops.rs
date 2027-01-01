//! V8 WebGL1/WebGL2 method callbacks backing GPU-accelerated 3D rendering:
//! textures, framebuffers, renderbuffers, depth/blend/cull state, instancing,
//! matrix/typed-array uniforms, and `WebGLActiveInfo` reflection.

use v8::Local;

use super::canvas2d_draw::c2d_state;
use super::webgl_fb::{PRIV_GL_UNI_PROG, op_set_uniform};
use super::webgl_gpu::{
    PRIV_GL_UNI_ID, WebGlGpuCmd, WebGlUniformValue, ensure_gpu_ctx, existing_gpu_ctx_id,
    flush_pending_cmds, push_cmd, res_id_of, with_ctx, with_ctx_mut,
};
use crate::webidl::core::v8_util::{
    as_obj, priv_get_val, priv_get_val_obj, prop_i32, prop_obj, prop_u32,
};
use crate::webidl::core::value_families::object_create;
use crate::webidl::fetch::blob_form::get_prop;

const MAX_TEX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

/// Additional WebGL1/WebGL2 methods wired into `cb_gl_method` (`op = 40..=83`).
pub(super) const GPU_GL_METHODS_SHARED: &[(&str, i32, i32)] = &[
    ("depthFunc", 40, 1),
    ("depthMask", 41, 1),
    ("clearDepth", 42, 1),
    ("clearStencil", 43, 1),
    ("cullFace", 44, 1),
    ("frontFace", 45, 1),
    ("blendFunc", 46, 2),
    ("blendFuncSeparate", 47, 4),
    ("blendEquation", 48, 1),
    ("blendEquationSeparate", 49, 2),
    ("blendColor", 50, 4),
    ("polygonOffset", 51, 2),
    ("texImage2D", 52, 6),
    ("texSubImage2D", 53, 7),
    ("texParameteri", 55, 3),
    ("texParameterf", 55, 3),
    ("generateMipmap", 56, 1),
    ("framebufferTexture2D", 57, 5),
    ("renderbufferStorage", 58, 4),
    ("framebufferRenderbuffer", 59, 4),
    ("uniformMatrix2fv", 61, 3),
    ("uniformMatrix3fv", 62, 3),
    ("uniformMatrix4fv", 63, 3),
    ("vertexAttrib1f", 66, 2),
    ("vertexAttrib2f", 66, 3),
    ("vertexAttrib3f", 66, 4),
    ("vertexAttrib4f", 66, 5),
    ("vertexAttrib1fv", 66, 2),
    ("vertexAttrib2fv", 66, 2),
    ("vertexAttrib3fv", 66, 2),
    ("vertexAttrib4fv", 66, 2),
    ("bindAttribLocation", 67, 3),
    ("getActiveAttrib", 68, 2),
    ("getActiveUniform", 69, 2),
    ("getProgramInfoLog", 70, 1),
    ("finish", 71, 0),
    ("flush", 71, 0),
    ("uniform1f", 72, 2),
    ("uniform1fv", 72, 2),
    ("uniform2f", 73, 3),
    ("uniform2fv", 73, 2),
    ("uniform3f", 74, 4),
    ("uniform3fv", 74, 2),
    ("uniform4f", 75, 5),
    ("uniform4fv", 75, 2),
    ("uniform1i", 76, 2),
    ("uniform1iv", 76, 2),
    ("uniform2i", 77, 3),
    ("uniform2iv", 77, 2),
    ("uniform3i", 78, 4),
    ("uniform3iv", 78, 2),
    ("uniform4i", 79, 5),
    ("uniform4iv", 79, 2),
];

pub(super) const GPU_GL_METHODS_GL2_EXTRA: &[(&str, i32, i32)] = &[
    ("texStorage2D", 54, 5),
    ("renderbufferStorageMultisample", 58, 5),
    ("drawBuffers", 60, 1),
    ("vertexAttribDivisor", 64, 2),
    ("vertexAttribIPointer", 65, 5),
    ("uniform1ui", 80, 2),
    ("uniform1uiv", 80, 2),
    ("uniform2ui", 81, 3),
    ("uniform2uiv", 81, 2),
    ("uniform3ui", 82, 4),
    ("uniform3uiv", 82, 2),
    ("uniform4ui", 83, 5),
    ("uniform4uiv", 83, 2),
];

/// Fast-read `TypedArray` or JS `Array` of floats with optional WebGL2 `srcOffset`/`srcLength`.
fn read_f32_array(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    src_off: usize,
    src_len: usize,
) -> Vec<f32> {
    if let Ok(view) = Local::<v8::Float32Array>::try_from(val) {
        let total_elems = view.byte_length() / 4;
        if src_off >= total_elems {
            return Vec::new();
        }
        let avail = total_elems - src_off;
        let count = if src_len > 0 {
            src_len.min(avail)
        } else {
            avail
        };
        if let Some(ab) = view.buffer(scope) {
            let store = ab.get_backing_store();
            let byte_base = view.byte_offset() + src_off * 4;
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let p = byte_base + i * 4;
                if p + 4 <= store.len() {
                    out.push(f32::from_le_bytes([
                        store[p].get(),
                        store[p + 1].get(),
                        store[p + 2].get(),
                        store[p + 3].get(),
                    ]));
                }
            }
            return out;
        }
    }
    if let Some(arr) = as_obj(val) {
        let total = prop_u32(scope, arr, "length").unwrap_or(0) as usize;
        if src_off >= total {
            return Vec::new();
        }
        let avail = total - src_off;
        let count = if src_len > 0 {
            src_len.min(avail)
        } else {
            avail
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let v = arr
                .get_index(scope, (src_off + i) as u32)
                .and_then(|x| x.number_value(scope))
                .unwrap_or(0.0) as f32;
            out.push(v);
        }
        return out;
    }
    Vec::new()
}

fn read_i32_array(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    src_off: usize,
    src_len: usize,
) -> Vec<i32> {
    if let Ok(view) = Local::<v8::Int32Array>::try_from(val) {
        let total_elems = view.byte_length() / 4;
        if src_off >= total_elems {
            return Vec::new();
        }
        let avail = total_elems - src_off;
        let count = if src_len > 0 {
            src_len.min(avail)
        } else {
            avail
        };
        if let Some(ab) = view.buffer(scope) {
            let store = ab.get_backing_store();
            let byte_base = view.byte_offset() + src_off * 4;
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let p = byte_base + i * 4;
                if p + 4 <= store.len() {
                    out.push(i32::from_le_bytes([
                        store[p].get(),
                        store[p + 1].get(),
                        store[p + 2].get(),
                        store[p + 3].get(),
                    ]));
                }
            }
            return out;
        }
    }
    if let Some(arr) = as_obj(val) {
        let total = prop_u32(scope, arr, "length").unwrap_or(0) as usize;
        if src_off >= total {
            return Vec::new();
        }
        let avail = total - src_off;
        let count = if src_len > 0 {
            src_len.min(avail)
        } else {
            avail
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let v = arr
                .get_index(scope, (src_off + i) as u32)
                .and_then(|x| x.int32_value(scope))
                .unwrap_or(0);
            out.push(v);
        }
        return out;
    }
    Vec::new()
}

fn read_u32_array(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    src_off: usize,
    src_len: usize,
) -> Vec<u32> {
    if let Some(arr) = as_obj(val) {
        let total = prop_u32(scope, arr, "length").unwrap_or(0) as usize;
        if src_off >= total {
            return Vec::new();
        }
        let avail = total - src_off;
        let count = if src_len > 0 {
            src_len.min(avail)
        } else {
            avail
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let v = arr
                .get_index(scope, (src_off + i) as u32)
                .and_then(|x| x.uint32_value(scope))
                .unwrap_or(0);
            out.push(v);
        }
        return out;
    }
    Vec::new()
}

fn copy_view_bytes_with_offset(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<'_, v8::Value>,
    elem_offset: usize,
) -> Option<Vec<u8>> {
    let view = Local::<v8::ArrayBufferView>::try_from(src).ok()?;
    let bpe = as_obj(src)
        .and_then(|o| prop_u32(scope, o, "BYTES_PER_ELEMENT"))
        .unwrap_or(1)
        .max(1) as usize;
    let byte_skip = elem_offset.saturating_mul(bpe);
    let total = view.byte_length();
    if byte_skip >= total {
        return Some(Vec::new());
    }
    let avail = (total - byte_skip).min(MAX_TEX_UPLOAD_BYTES);
    let ab = view.buffer(scope)?;
    let store = ab.get_backing_store();
    let base = view.byte_offset().saturating_add(byte_skip);
    let end = base.saturating_add(avail).min(store.len());
    let mut out = Vec::with_capacity(end.saturating_sub(base));
    for c in &store[base..end] {
        out.push(c.get());
    }
    Some(out)
}

/// Extract `(width, height, rgba8_bytes)` from a DOM image source passed to
/// `texImage2D` / `texSubImage2D` (`HTMLCanvasElement`, `OffscreenCanvas`,
/// `ImageData`, or `ImageBitmap`).
fn read_dom_image_source(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    src: Local<'_, v8::Value>,
) -> Option<(u32, u32, Vec<u8>)> {
    let obj = as_obj(src)?;
    // 1. HTMLCanvasElement / OffscreenCanvas with 2D context (`baguaTex`, `glowTex`!)
    if let Some(ctx) = prop_obj(scope, obj, "_ctx")
        && let Some(st) = c2d_state(scope, global, ctx)
    {
        // Flush any GPU-resident Canvas2D commands into `st.ab` before sampling!
        super::canvas2d_gpu::ensure_cpu_synced(scope, st);
        let w = prop_i32(scope, st, "w").unwrap_or(0).max(0) as u32;
        let h = prop_i32(scope, st, "h").unwrap_or(0).max(0) as u32;
        let ab =
            get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())?;
        let store = ab.get_backing_store();
        let need = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if need > 0 && need <= store.len() && need <= MAX_TEX_UPLOAD_BYTES {
            let bytes: Vec<u8> = store[..need].iter().map(std::cell::Cell::get).collect();
            return Some((w, h, bytes));
        }
    }
    // 2. HTMLCanvasElement with WebGL context
    if let Some(gl_ctx) = prop_obj(scope, obj, "_glCtx")
        && let Some((w, h, ab)) = super::webgl_fb::webgl_framebuffer_bytes(scope, global, gl_ctx)
        && w > 0
        && h > 0
    {
        let store = ab.get_backing_store();
        let need = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if need <= store.len() && need <= MAX_TEX_UPLOAD_BYTES {
            let bytes: Vec<u8> = store[..need].iter().map(std::cell::Cell::get).collect();
            return Some((w as u32, h as u32, bytes));
        }
    }
    // 3. ImageData (`{ width, height, data: Uint8ClampedArray }`)
    if let (Some(w), Some(h), Some(data_v)) = (
        prop_u32(scope, obj, "width"),
        prop_u32(scope, obj, "height"),
        get_prop(scope, obj, "data"),
    ) && w > 0
        && h > 0
        && data_v.is_array_buffer_view()
        && let Some(bytes) = copy_view_bytes_with_offset(scope, data_v, 0)
    {
        return Some((w, h, bytes));
    }
    // 4. ImageBitmap (`priv diting#ib_rgba`)
    if let Some(ib_data) = priv_get_val(scope, src, b"diting#ib_rgba")
        && let (Some(w), Some(h)) = (
            prop_u32(scope, obj, "width"),
            prop_u32(scope, obj, "height"),
        )
        && w > 0
        && h > 0
        && let Some(bytes) = copy_view_bytes_with_offset(scope, ib_data, 0)
    {
        return Some((w, h, bytes));
    }
    None
}

fn make_active_info<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    size: i32,
    gl_type: u32,
) -> Local<'s, v8::Object> {
    let obj = prop_obj(scope, global, "WebGLActiveInfo")
        .and_then(|c| prop_obj(scope, c, "prototype"))
        .and_then(|p| object_create(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    // Define own data properties to shadow any read-only getters on WebGLActiveInfo.prototype.
    let kn = crate::webidl::fetch::blob_form::v8_str(scope, "name");
    let vn = crate::webidl::fetch::blob_form::v8_str(scope, name);
    let _ = obj.define_own_property(
        scope,
        kn.into(),
        vn.into(),
        v8::PropertyAttribute::READ_ONLY,
    );
    let ks = crate::webidl::fetch::blob_form::v8_str(scope, "size");
    let vs = v8::Integer::new(scope, size);
    let _ = obj.define_own_property(
        scope,
        ks.into(),
        vs.into(),
        v8::PropertyAttribute::READ_ONLY,
    );
    let kt = crate::webidl::fetch::blob_form::v8_str(scope, "type");
    let vt = v8::Integer::new_from_unsigned(scope, gl_type);
    let _ = obj.define_own_property(
        scope,
        kt.into(),
        vt.into(),
        v8::PropertyAttribute::READ_ONLY,
    );
    obj
}

fn bound_tex_id(ctx_id: u64, target: u32) -> u32 {
    with_ctx(ctx_id, |st| {
        let u = st.active_tex_unit.min(15);
        if target == 0x8513 || (0x8515..=0x851A).contains(&target) {
            st.tex_units_cube[u]
        } else {
            st.tex_units_2d[u]
        }
    })
    .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_gl_gpu_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    base: Local<'_, v8::Value>,
    xst: Local<'_, v8::Object>,
    op: i32,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'s, v8::Value>,
) {
    match op {
        40 => {
            // depthFunc(func)
            let func = args.get(0).uint32_value(scope).unwrap_or(0x0201);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| st.depth_func = func);
            }
        }
        41 => {
            // depthMask(flag)
            let flag = args.get(0).boolean_value(scope);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| st.depth_mask = flag);
            }
        }
        42 => {
            // clearDepth(depth)
            let d = args
                .get(0)
                .number_value(scope)
                .filter(|v| v.is_finite())
                .unwrap_or(1.0)
                .clamp(0.0, 1.0) as f32;
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| st.clear_depth = d);
            }
        }
        43 => {
            // clearStencil(s)
            let s = args.get(0).uint32_value(scope).unwrap_or(0);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| st.clear_stencil = s);
            }
        }
        44 => {
            // cullFace(mode)
            let mode = args.get(0).uint32_value(scope).unwrap_or(0x0405);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| st.cull_face = mode);
            }
        }
        45 => {
            // frontFace(mode)
            let mode = args.get(0).uint32_value(scope).unwrap_or(0x0901);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| st.front_face = mode);
            }
        }
        46 => {
            // blendFunc(sfactor, dfactor)
            let s = args.get(0).uint32_value(scope).unwrap_or(1);
            let d = args.get(1).uint32_value(scope).unwrap_or(0);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| {
                    st.blend_src_rgb = s;
                    st.blend_dst_rgb = d;
                    st.blend_src_alpha = s;
                    st.blend_dst_alpha = d;
                });
            }
        }
        47 => {
            // blendFuncSeparate(srcRGB, dstRGB, srcAlpha, dstAlpha)
            let sr = args.get(0).uint32_value(scope).unwrap_or(1);
            let dr = args.get(1).uint32_value(scope).unwrap_or(0);
            let sa = args.get(2).uint32_value(scope).unwrap_or(1);
            let da = args.get(3).uint32_value(scope).unwrap_or(0);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| {
                    st.blend_src_rgb = sr;
                    st.blend_dst_rgb = dr;
                    st.blend_src_alpha = sa;
                    st.blend_dst_alpha = da;
                });
            }
        }
        48 => {
            // blendEquation(mode)
            let mode = args.get(0).uint32_value(scope).unwrap_or(0x8006);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| {
                    st.blend_eq_rgb = mode;
                    st.blend_eq_alpha = mode;
                });
            }
        }
        49 => {
            // blendEquationSeparate(modeRGB, modeAlpha)
            let mr = args.get(0).uint32_value(scope).unwrap_or(0x8006);
            let ma = args.get(1).uint32_value(scope).unwrap_or(0x8006);
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| {
                    st.blend_eq_rgb = mr;
                    st.blend_eq_alpha = ma;
                });
            }
        }
        50 => {
            // blendColor(r, g, b, a)
            let r = args.get(0).number_value(scope).unwrap_or(0.0) as f32;
            let g = args.get(1).number_value(scope).unwrap_or(0.0) as f32;
            let b = args.get(2).number_value(scope).unwrap_or(0.0) as f32;
            let a = args.get(3).number_value(scope).unwrap_or(0.0) as f32;
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| st.blend_color = [r, g, b, a]);
            }
        }
        51 => {
            // polygonOffset(factor, units)
            let factor = args.get(0).number_value(scope).unwrap_or(0.0) as f32;
            let units = args.get(1).number_value(scope).unwrap_or(0.0) as f32;
            if let Some(cid) = ensure_gpu_ctx(scope, base, xst) {
                let _ = with_ctx_mut(cid, |st| {
                    st.polygon_offset_factor = factor;
                    st.polygon_offset_units = units;
                });
            }
        }
        52 => {
            // texImage2D: 6-arg (DOM source) or 9/10-arg (width, height, border, format, type, pixels, srcOffset?)
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let target = args.get(0).uint32_value(scope).unwrap_or(0x0DE1);
            let tex_id = bound_tex_id(cid, target);
            if tex_id == 0 {
                return;
            }
            let level = args.get(1).uint32_value(scope).unwrap_or(0);
            let internal_format = args.get(2).uint32_value(scope).unwrap_or(0x1908);
            let unpack = with_ctx(cid, |st| st.unpack).unwrap_or_default();

            if args.length() >= 9 {
                let width = args.get(3).int32_value(scope).unwrap_or(0).max(0) as u32;
                let height = args.get(4).int32_value(scope).unwrap_or(0).max(0) as u32;
                let format = args.get(6).uint32_value(scope).unwrap_or(0x1908);
                let gl_type = args.get(7).uint32_value(scope).unwrap_or(0x1401);
                let src = args.get(8);
                let src_off = if args.length() >= 10 {
                    args.get(9).uint32_value(scope).unwrap_or(0) as usize
                } else {
                    0
                };
                let pixels = if src.is_null_or_undefined() {
                    None
                } else if src.is_array_buffer_view() {
                    copy_view_bytes_with_offset(scope, src, src_off)
                } else {
                    read_dom_image_source(scope, global, src).map(|(_, _, b)| b)
                };
                push_cmd(
                    cid,
                    WebGlGpuCmd::TexImage2D {
                        tex_id,
                        target,
                        level,
                        internal_format,
                        width,
                        height,
                        format,
                        gl_type,
                        unpack,
                        pixels,
                    },
                    false,
                );
            } else if args.length() >= 6 {
                let src = args.get(5);
                if let Some((w, h, bytes)) = read_dom_image_source(scope, global, src) {
                    push_cmd(
                        cid,
                        WebGlGpuCmd::TexImage2D {
                            tex_id,
                            target,
                            level,
                            internal_format,
                            width: w,
                            height: h,
                            format: 0x1908,  // RGBA
                            gl_type: 0x1401, // UNSIGNED_BYTE
                            unpack,
                            pixels: Some(bytes),
                        },
                        false,
                    );
                }
            }
        }
        53 => {
            // texSubImage2D: 7-arg (DOM source) or 9/10-arg (TypedArray)
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let target = args.get(0).uint32_value(scope).unwrap_or(0x0DE1);
            let tex_id = bound_tex_id(cid, target);
            if tex_id == 0 {
                return;
            }
            let level = args.get(1).uint32_value(scope).unwrap_or(0);
            let x = args.get(2).int32_value(scope).unwrap_or(0).max(0) as u32;
            let y = args.get(3).int32_value(scope).unwrap_or(0).max(0) as u32;
            let unpack = with_ctx(cid, |st| st.unpack).unwrap_or_default();

            if args.length() >= 9 {
                let width = args.get(4).int32_value(scope).unwrap_or(0).max(0) as u32;
                let height = args.get(5).int32_value(scope).unwrap_or(0).max(0) as u32;
                let format = args.get(6).uint32_value(scope).unwrap_or(0x1908);
                let gl_type = args.get(7).uint32_value(scope).unwrap_or(0x1401);
                let src = args.get(8);
                let src_off = if args.length() >= 10 {
                    args.get(9).uint32_value(scope).unwrap_or(0) as usize
                } else {
                    0
                };
                let pixels = if src.is_array_buffer_view() {
                    copy_view_bytes_with_offset(scope, src, src_off)
                } else {
                    read_dom_image_source(scope, global, src).map(|(_, _, b)| b)
                };
                if let Some(px) = pixels {
                    push_cmd(
                        cid,
                        WebGlGpuCmd::TexSubImage2D {
                            tex_id,
                            target,
                            level,
                            x,
                            y,
                            width,
                            height,
                            format,
                            gl_type,
                            unpack,
                            pixels: px,
                        },
                        false,
                    );
                }
            } else if args.length() >= 7 {
                let src = args.get(6);
                if let Some((w, h, bytes)) = read_dom_image_source(scope, global, src) {
                    push_cmd(
                        cid,
                        WebGlGpuCmd::TexSubImage2D {
                            tex_id,
                            target,
                            level,
                            x,
                            y,
                            width: w,
                            height: h,
                            format: 0x1908,
                            gl_type: 0x1401,
                            unpack,
                            pixels: bytes,
                        },
                        false,
                    );
                }
            }
        }
        54 => {
            // texStorage2D(target, levels, internalformat, width, height)
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let target = args.get(0).uint32_value(scope).unwrap_or(0x0DE1);
            let tex_id = bound_tex_id(cid, target);
            if tex_id == 0 {
                return;
            }
            let levels = args.get(1).uint32_value(scope).unwrap_or(1).max(1);
            let internal_format = args.get(2).uint32_value(scope).unwrap_or(0x8058);
            let width = args.get(3).int32_value(scope).unwrap_or(0).max(0) as u32;
            let height = args.get(4).int32_value(scope).unwrap_or(0).max(0) as u32;
            push_cmd(
                cid,
                WebGlGpuCmd::TexStorage2D {
                    tex_id,
                    target,
                    levels,
                    internal_format,
                    width,
                    height,
                },
                false,
            );
        }
        55 => {
            // texParameteri / texParameterf
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let target = args.get(0).uint32_value(scope).unwrap_or(0x0DE1);
            let tex_id = bound_tex_id(cid, target);
            if tex_id == 0 {
                return;
            }
            let pname = args.get(1).uint32_value(scope).unwrap_or(0);
            let param = args.get(2).int32_value(scope).unwrap_or(0);
            push_cmd(
                cid,
                WebGlGpuCmd::TexParameter {
                    tex_id,
                    pname,
                    param,
                },
                false,
            );
        }
        56 => {
            // generateMipmap(target)
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let target = args.get(0).uint32_value(scope).unwrap_or(0x0DE1);
            let tex_id = bound_tex_id(cid, target);
            if tex_id != 0 {
                push_cmd(cid, WebGlGpuCmd::GenerateMipmap { tex_id }, false);
            }
        }
        57 => {
            // framebufferTexture2D(target, attachment, textarget, texture, level)
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let target = args.get(0).uint32_value(scope).unwrap_or(0x8D40);
            let fbo_id = with_ctx(cid, |st| {
                if target == 0x8CA8 {
                    st.read_fbo_id
                } else {
                    st.draw_fbo_id
                }
            })
            .unwrap_or(0);
            if fbo_id == 0 {
                return;
            }
            let attachment = args.get(1).uint32_value(scope).unwrap_or(0x8CE0);
            let tex_id = res_id_of(scope, args.get(3));
            let level = args.get(4).uint32_value(scope).unwrap_or(0);
            push_cmd(
                cid,
                WebGlGpuCmd::FramebufferTexture2D {
                    fbo_id,
                    attachment,
                    tex_id,
                    level,
                },
                false,
            );
        }
        58 => {
            // renderbufferStorage(target, internalformat, width, height)
            // OR renderbufferStorageMultisample(target, samples, internalformat, width, height)
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let rb_id = with_ctx(cid, |st| st.bound_rb_id).unwrap_or(0);
            if rb_id == 0 {
                return;
            }
            let (internal_format, width, height) = if args.length() >= 5 {
                (
                    args.get(2).uint32_value(scope).unwrap_or(0x81A5),
                    args.get(3).int32_value(scope).unwrap_or(0).max(0) as u32,
                    args.get(4).int32_value(scope).unwrap_or(0).max(0) as u32,
                )
            } else {
                (
                    args.get(1).uint32_value(scope).unwrap_or(0x81A5),
                    args.get(2).int32_value(scope).unwrap_or(0).max(0) as u32,
                    args.get(3).int32_value(scope).unwrap_or(0).max(0) as u32,
                )
            };
            push_cmd(
                cid,
                WebGlGpuCmd::RenderbufferStorage {
                    rb_id,
                    internal_format,
                    width,
                    height,
                },
                false,
            );
        }
        59 => {
            // framebufferRenderbuffer(target, attachment, renderbuffertarget, renderbuffer)
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let target = args.get(0).uint32_value(scope).unwrap_or(0x8D40);
            let fbo_id = with_ctx(cid, |st| {
                if target == 0x8CA8 {
                    st.read_fbo_id
                } else {
                    st.draw_fbo_id
                }
            })
            .unwrap_or(0);
            if fbo_id == 0 {
                return;
            }
            let attachment = args.get(1).uint32_value(scope).unwrap_or(0x8D00);
            let rb_id = res_id_of(scope, args.get(3));
            push_cmd(
                cid,
                WebGlGpuCmd::FramebufferRenderbuffer {
                    fbo_id,
                    attachment,
                    rb_id,
                },
                false,
            );
        }
        60 => {
            // drawBuffers(buffers) — accepted cleanly (single COLOR_ATTACHMENT0 supported)
        }
        61..=63 => {
            // uniformMatrix2fv / uniformMatrix3fv / uniformMatrix4fv
            let loc = args.get(0);
            if !loc.is_object() || loc.is_null() {
                return;
            }
            let Some(cid) = existing_gpu_ctx_id(scope, xst) else {
                return;
            };
            let Some(uni_id) =
                priv_get_val(scope, loc, PRIV_GL_UNI_ID).and_then(|v| v.uint32_value(scope))
            else {
                return;
            };
            let prog_id = priv_get_val_obj(scope, loc, PRIV_GL_UNI_PROG)
                .map(|p| res_id_of(scope, p.into()))
                .filter(|&id| id != 0)
                .or_else(|| with_ctx(cid, |st| st.cur_prog_id))
                .unwrap_or(0);
            if prog_id == 0 {
                return;
            }
            let transpose = args.get(1).boolean_value(scope);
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
            let data = read_f32_array(scope, args.get(2), src_off, src_len);
            if data.is_empty() {
                return;
            }
            let dim = (op - 59) as u8; // 61->2, 62->3, 63->4
            push_cmd(
                cid,
                WebGlGpuCmd::SetUniform {
                    prog_id,
                    uniform_id: uni_id,
                    value: WebGlUniformValue::Matrix {
                        dim,
                        transpose,
                        data,
                    },
                },
                false,
            );
        }
        64 => {
            // vertexAttribDivisor(index, divisor)
            let idx = args.get(0).uint32_value(scope).unwrap_or(16) as usize;
            let div = args.get(1).uint32_value(scope).unwrap_or(0);
            if idx < 16
                && let Some(cid) = ensure_gpu_ctx(scope, base, xst)
            {
                let _ = with_ctx_mut(cid, |st| {
                    st.active_vao_mut().attribs[idx].divisor = div;
                });
            }
        }
        65 => {
            // vertexAttribIPointer(index, size, type, stride, offset)
            let idx = args.get(0).uint32_value(scope).unwrap_or(16) as usize;
            let size = args.get(1).int32_value(scope).unwrap_or(4).clamp(1, 4) as u8;
            let gl_type = args.get(2).uint32_value(scope).unwrap_or(0x1404);
            let stride = args.get(3).int32_value(scope).unwrap_or(0).max(0) as u32;
            let offset = args.get(4).int32_value(scope).unwrap_or(0).max(0) as u32;
            if idx < 16
                && let Some(cid) = ensure_gpu_ctx(scope, base, xst)
            {
                let _ = with_ctx_mut(cid, |st| {
                    let buf_id = st.bound_arr_buf_id;
                    let a = &mut st.active_vao_mut().attribs[idx];
                    a.buf_id = buf_id;
                    a.size = size;
                    a.gl_type = gl_type;
                    a.normalized = false;
                    a.integer = true;
                    a.stride = stride;
                    a.offset = offset;
                });
            }
        }
        66 => {
            // vertexAttrib1f/2f/3f/4f/1fv/2fv/3fv/4fv
            let idx = args.get(0).uint32_value(scope).unwrap_or(16) as usize;
            if idx >= 16 {
                return;
            }
            let Some(cid) = ensure_gpu_ctx(scope, base, xst) else {
                return;
            };
            let mut val = [0.0f32, 0.0, 0.0, 1.0];
            let a1 = args.get(1);
            if a1.is_object() {
                let arr = read_f32_array(scope, a1, 0, 4);
                for (i, &v) in arr.iter().take(4).enumerate() {
                    val[i] = v;
                }
            } else {
                let n = (args.length() - 1).clamp(0, 4) as usize;
                for (i, slot) in val.iter_mut().take(n).enumerate() {
                    *slot = args.get((i + 1) as i32).number_value(scope).unwrap_or(0.0) as f32;
                }
            }
            let _ = with_ctx_mut(cid, |st| {
                st.fallback_attribs[idx] = val;
            });
        }
        67 => {
            // bindAttribLocation(program, index, name)
            let prog_id = res_id_of(scope, args.get(0));
            let index = args.get(1).uint32_value(scope).unwrap_or(0).min(15);
            let name = args.get(2).to_rust_string_lossy(scope);
            if prog_id != 0
                && let Some(cid) = ensure_gpu_ctx(scope, base, xst)
            {
                let _ = with_ctx_mut(cid, |st| {
                    st.programs
                        .entry(prog_id)
                        .or_default()
                        .bound_attribs
                        .insert(name, index);
                });
            }
        }
        68 => {
            // getActiveAttrib(program, index)
            let prog_id = res_id_of(scope, args.get(0));
            let index = args.get(1).uint32_value(scope).unwrap_or(u32::MAX) as usize;
            let info_opt = existing_gpu_ctx_id(scope, xst).and_then(|cid| {
                with_ctx(cid, |st| {
                    st.programs
                        .get(&prog_id)
                        .and_then(|p| p.active_attribs.get(index))
                        .cloned()
                })
                .flatten()
            });
            if let Some(info) = info_opt {
                let obj = make_active_info(scope, global, &info.name, info.size, info.gl_type);
                rv.set(obj.into());
            } else {
                rv.set_null();
            }
        }
        69 => {
            // getActiveUniform(program, index)
            let prog_id = res_id_of(scope, args.get(0));
            let index = args.get(1).uint32_value(scope).unwrap_or(u32::MAX) as usize;
            let info_opt = existing_gpu_ctx_id(scope, xst).and_then(|cid| {
                with_ctx(cid, |st| {
                    st.programs
                        .get(&prog_id)
                        .and_then(|p| p.active_uniforms.get(index))
                        .cloned()
                })
                .flatten()
            });
            if let Some(info) = info_opt {
                let obj = make_active_info(scope, global, &info.name, info.size, info.gl_type);
                rv.set(obj.into());
            } else {
                rv.set_null();
            }
        }
        70 => {
            // getProgramInfoLog(program)
            let prog_id = res_id_of(scope, args.get(0));
            let log = existing_gpu_ctx_id(scope, xst)
                .and_then(|cid| {
                    with_ctx(cid, |st| {
                        st.programs.get(&prog_id).map(|p| p.info_log.clone())
                    })
                    .flatten()
                })
                .unwrap_or_default();
            let s = crate::webidl::fetch::blob_form::v8_str(scope, &log);
            rv.set(s.into());
        }
        71 => {
            // finish() / flush()
            if let Some(cid) = existing_gpu_ctx_id(scope, xst) {
                let _ = flush_pending_cmds(cid);
            }
        }
        72..=83 => {
            // uniform{1..4}{f,fv,i,iv,ui,uiv}
            let loc = args.get(0);
            if !loc.is_object() || loc.is_null() {
                return;
            }
            // If GPU context is active and location carries a reflected uniform ID, forward to GPU.
            if let Some(cid) = existing_gpu_ctx_id(scope, xst)
                && let Some(uni_id) =
                    priv_get_val(scope, loc, PRIV_GL_UNI_ID).and_then(|v| v.uint32_value(scope))
            {
                let prog_id = priv_get_val_obj(scope, loc, PRIV_GL_UNI_PROG)
                    .map(|p| res_id_of(scope, p.into()))
                    .filter(|&id| id != 0)
                    .or_else(|| with_ctx(cid, |st| st.cur_prog_id))
                    .unwrap_or(0);
                if prog_id == 0 {
                    return;
                }
                let kind = (op - 72) / 4; // 0 = float, 1 = int, 2 = uint
                let comps = ((op - 72) % 4 + 1) as u8;
                let a1 = args.get(1);
                let src_off = if a1.is_object() && args.length() >= 3 {
                    args.get(2).uint32_value(scope).unwrap_or(0) as usize
                } else {
                    0
                };
                let src_len = if a1.is_object() && args.length() >= 4 {
                    args.get(3).uint32_value(scope).unwrap_or(0) as usize
                } else {
                    0
                };
                let value = match kind {
                    0 => {
                        let data = if a1.is_object() {
                            read_f32_array(scope, a1, src_off, src_len)
                        } else {
                            let mut v = Vec::with_capacity(comps as usize);
                            for k in 0..comps as i32 {
                                v.push(args.get(k + 1).number_value(scope).unwrap_or(0.0) as f32);
                            }
                            v
                        };
                        WebGlUniformValue::Floats { comps, data }
                    }
                    1 => {
                        let data = if a1.is_object() {
                            read_i32_array(scope, a1, src_off, src_len)
                        } else {
                            let mut v = Vec::with_capacity(comps as usize);
                            for k in 0..comps as i32 {
                                v.push(args.get(k + 1).int32_value(scope).unwrap_or(0));
                            }
                            v
                        };
                        WebGlUniformValue::Ints { comps, data }
                    }
                    _ => {
                        let data = if a1.is_object() {
                            read_u32_array(scope, a1, src_off, src_len)
                        } else {
                            let mut v = Vec::with_capacity(comps as usize);
                            for k in 0..comps as i32 {
                                v.push(args.get(k + 1).uint32_value(scope).unwrap_or(0));
                            }
                            v
                        };
                        WebGlUniformValue::Uints { comps, data }
                    }
                };
                push_cmd(
                    cid,
                    WebGlGpuCmd::SetUniform {
                        prog_id,
                        uniform_id: uni_id,
                        value,
                    },
                    false,
                );
                return;
            }
            // Software fallback for tiny non-GPU canvases.
            op_set_uniform(scope, xst, args);
        }
        _ => {}
    }
}
