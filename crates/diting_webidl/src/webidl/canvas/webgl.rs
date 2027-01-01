//! Native WebIDL WebGL1/WebGL2 prototypes, parameters, and accessors.
//! Replaces `crates/diting_js/js/webgl.js` (together with `webgl_tables_d1n.rs` and `webgl_ext_d1n.rs`).

use super::webgl_ext::{
    PRIV_GL_ATTRS, PRIV_GL_CANVAS, PRIV_GL_CS, PRIV_GL_SH_COMP, PRIV_GL_SH_SRC, PRIV_GL_SH_TYPE,
    PRIV_GL_XR, gl_base, gl_x_state, install_webgl_ext_and_event,
};
use super::webgl_fb;
use super::webgl_gpu::{self, WebGlGpuCmd};
use super::webgl_gpu_ops;
use super::webgl_tables::{
    GL_CONSTS_SHARED, GL_CONSTS1_EXTRA, GL_CONSTS2_EXTRA, GL_EXTS1, GL_EXTS2, GL_METHODS1,
    GL_METHODS2,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::priv_call;
use crate::webidl::core::value_families::{
    build_iface, call_method, is_instance_of_global, object_create, seal_iface,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute};

const PRIV_GL_SPF_DATA: &[u8] = b"diting#gl_spf_data";
const PRIV_GL_DELETED: &[u8] = b"diting#gl_deleted";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_gl_method, cb_gl_ret, cb_gl_handle_creator, cb_gl_canvas_get, cb_gl_buf_width_get,
    cb_gl_buf_height_get, cb_gl_buf_format_get, cb_gl_cs_get, cb_gl_cs_set, cb_gl_make_xr,
    cb_gl_tex_elem_sub, cb_gl_spf_get, cb_flush_canvas_bitmaps_webgl_wrap,
);

webidl_cb!(fn cb_flush_canvas_bitmaps_webgl_wrap(scope, global, _args, mut rv) {
    let guard = webgl_gpu::CompositorFlushGuard::enter();
    let orig = priv_call(scope, global, b"diting#g:flush_canvas_bitmaps_c2d", &[])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let gpu_gl = guard.take_count();
    drop(guard);
    rv.set_int32(orig.saturating_add(gpu_gl));
});

fn new_typed_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
    vals: &[f64],
) -> Option<Local<'s, v8::Value>> {
    let ctor = prop_fn(scope, global, ctor_name)?;
    let arr = v8::Array::new(scope, vals.len() as i32);
    for (i, &x) in vals.iter().enumerate() {
        let nv = v8::Number::new(scope, x);
        arr.set_index(scope, i as u32, nv.into());
    }
    ctor.new_instance(scope, &[arr.into()]).map(Into::into)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MobileGpuKind {
    Desktop,
    Adreno6xx,
    Adreno7xx,
    Mali,
}

fn active_mobile_gpu(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> MobileGpuKind {
    let k = v8_str(scope, "gpu");
    let gpu = call_global(scope, global, "_fp", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if gpu.contains("Adreno") {
        if gpu.contains("730") || gpu.contains("740") || gpu.contains("750") {
            MobileGpuKind::Adreno7xx
        } else {
            MobileGpuKind::Adreno6xx
        }
    } else if gpu.contains("Mali") {
        MobileGpuKind::Mali
    } else {
        MobileGpuKind::Desktop
    }
}

fn gl_param<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pname: u32,
    is_gl2: bool,
) -> Local<'s, v8::Value> {
    let mob_gpu = match pname {
        0x0D3A | 0x846D | 0x0D33 | 0x0D38 | 0x84E8 | 0x851C | 0x8DFB | 0x8DFC | 0x8B4B => {
            active_mobile_gpu(scope, global)
        }
        _ => MobileGpuKind::Desktop,
    };
    let max_tex: i32 = match mob_gpu {
        MobileGpuKind::Desktop | MobileGpuKind::Adreno7xx => 16384,
        MobileGpuKind::Adreno6xx | MobileGpuKind::Mali => 8192,
    };
    match pname {
        0x9245 => {
            let k = v8_str(scope, "gpuVendor");
            call_global(scope, global, "_fp", &[k.into()])
                .unwrap_or_else(|| v8_str(scope, "").into())
        }
        0x9246 => {
            let k = v8_str(scope, "gpu");
            call_global(scope, global, "_fp", &[k.into()])
                .unwrap_or_else(|| v8_str(scope, "").into())
        }
        0x1F00 => v8_str(scope, "WebKit").into(),
        0x1F01 => v8_str(scope, "WebKit WebGL").into(),
        0x1F02 => v8_str(
            scope,
            if is_gl2 {
                "WebGL 2.0 (OpenGL ES 3.0 Chromium)"
            } else {
                "WebGL 1.0 (OpenGL ES 2.0 Chromium)"
            },
        )
        .into(),
        0x8B8C => v8_str(
            scope,
            if is_gl2 {
                "WebGL GLSL ES 3.00 (OpenGL ES 3.0 Chromium)"
            } else {
                "WebGL GLSL ES 1.0 (OpenGL ES GLSL ES 1.0 Chromium)"
            },
        )
        .into(),
        0x0D3A => new_typed_array(
            scope,
            global,
            "Int32Array",
            &[max_tex as f64, max_tex as f64],
        )
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x846E => new_typed_array(scope, global, "Float32Array", &[1.0, 1.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x846D => {
            let max_pt = match mob_gpu {
                MobileGpuKind::Adreno6xx | MobileGpuKind::Adreno7xx => 1023.0,
                MobileGpuKind::Desktop | MobileGpuKind::Mali => 1024.0,
            };
            new_typed_array(scope, global, "Float32Array", &[1.0, max_pt])
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into())
        }
        0x0B70 => new_typed_array(scope, global, "Float32Array", &[0.0, 1.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x0C22 | 0x8005 => new_typed_array(scope, global, "Float32Array", &[0.0, 0.0, 0.0, 0.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x86A3 => new_typed_array(scope, global, "Uint32Array", &[])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x0D33 | 0x0D38 | 0x84E8 | 0x851C => v8::Integer::new(scope, max_tex).into(),
        0x8869 | 0x8872 | 0x8B4C | 0x84FF => v8::Integer::new(scope, 16).into(),
        0x8B4D => v8::Integer::new(scope, 32).into(),
        0x8DFB => {
            let v = match mob_gpu {
                MobileGpuKind::Desktop => 4096,
                MobileGpuKind::Adreno6xx | MobileGpuKind::Adreno7xx | MobileGpuKind::Mali => 1024,
            };
            v8::Integer::new(scope, v).into()
        }
        0x8DFD => v8::Integer::new(scope, 1024).into(),
        0x8DFC => {
            let v = match mob_gpu {
                MobileGpuKind::Desktop => 30,
                MobileGpuKind::Adreno6xx | MobileGpuKind::Adreno7xx => 31,
                MobileGpuKind::Mali => 15,
            };
            v8::Integer::new(scope, v).into()
        }
        0x8513 | 0x0D50 => v8::Integer::new(scope, 4).into(),
        0x80A8 => v8::Integer::new(scope, 1).into(),
        0x80A9 => v8::Integer::new(scope, 4).into(),
        0x0D52..=0x0D55 => v8::Integer::new(scope, 8).into(),
        0x0D56 => v8::Integer::new(scope, 24).into(),
        0x0B21 | 0x0B73 | 0x80AA => v8::Number::new(scope, 1.0).into(),
        0x0B72 => v8::Boolean::new(scope, true).into(),
        0x0B74 => v8::Integer::new(scope, 0x0201).into(), // LESS
        0x0B45 => v8::Integer::new(scope, 0x0405).into(), // BACK
        0x0B46 => v8::Integer::new(scope, 0x0901).into(), // CCW
        0x84E0 => v8::Integer::new(scope, 0x84C0).into(), // TEXTURE0
        0x8B9A => v8::Integer::new(scope, 0x1401).into(), // UNSIGNED_BYTE
        0x8B9B => v8::Integer::new(scope, 0x1908).into(), // RGBA
        0x8009 | 0x883D => v8::Integer::new(scope, 0x8006).into(), // BLEND_EQUATION(_RGB/_ALPHA) -> FUNC_ADD
        0x80C9 | 0x80CB => v8::Integer::new(scope, 1).into(),      // BLEND_SRC_RGB/ALPHA -> ONE
        0x8192 => v8::Integer::new(scope, 0x1100).into(), // GENERATE_MIPMAP_HINT -> DONT_CARE
        0x8B8B if is_gl2 => v8::Integer::new(scope, 0x1100).into(), // FRAGMENT_SHADER_DERIVATIVE_HINT -> DONT_CARE
        0x0B92 | 0x8800 => v8::Integer::new(scope, 0x0207).into(),  // STENCIL_(BACK_)FUNC -> ALWAYS
        0x0B94..=0x0B96 | 0x8801..=0x8803 => v8::Integer::new(scope, 0x1E00).into(), // STENCIL_*FAIL/*PASS* -> KEEP
        0x0B93 | 0x0B98 | 0x8CA4 | 0x8CA5 => v8::Integer::new(scope, 0x7FFF_FFFF).into(), // STENCIL_*MASK
        0x9243 => v8::Integer::new(scope, 0x9244).into(), // UNPACK_COLORSPACE_CONVERSION_WEBGL -> BROWSER_DEFAULT_WEBGL
        0x8037 | 0x809E | 0x80A0 | 0x80AB | 0x0B90 | 0x9240 | 0x9241 => {
            v8::Boolean::new(scope, false).into()
        }
        0x8C89 | 0x8E23 | 0x8E24 if is_gl2 => v8::Boolean::new(scope, false).into(),
        // WebGL2 standard capability limits (desktop Chromium / ANGLE values)
        0x8073 | 0x88FF if is_gl2 => v8::Integer::new(scope, 2048).into(), // MAX_3D_TEXTURE_SIZE, MAX_ARRAY_TEXTURE_LAYERS
        0x8824 | 0x8CDF if is_gl2 => v8::Integer::new(scope, 8).into(), // MAX_DRAW_BUFFERS, MAX_COLOR_ATTACHMENTS
        0x8D57 if is_gl2 => v8::Integer::new(scope, 4).into(),          // MAX_SAMPLES
        0x84FD if is_gl2 => v8::Number::new(scope, 2.0).into(),         // MAX_TEXTURE_LOD_BIAS
        0x80E8 | 0x80E9 if is_gl2 => v8::Integer::new(scope, 1_048_576).into(), // MAX_ELEMENTS_VERTICES / INDICES
        0x8B49 | 0x8B4A if is_gl2 => v8::Integer::new(scope, 4096).into(), // MAX_FRAGMENT/VERTEX_UNIFORM_COMPONENTS
        0x8B4B if is_gl2 => {
            let v = match mob_gpu {
                MobileGpuKind::Desktop => 120,
                MobileGpuKind::Adreno6xx | MobileGpuKind::Adreno7xx => 124,
                MobileGpuKind::Mali => 60,
            };
            v8::Integer::new(scope, v).into()
        } // MAX_VARYING_COMPONENTS
        0x8A2B | 0x8A2D if is_gl2 => v8::Integer::new(scope, 12).into(), // MAX_VERTEX/FRAGMENT_UNIFORM_BLOCKS
        0x8A2E | 0x8A2F if is_gl2 => v8::Integer::new(scope, 24).into(), // MAX_COMBINED_UNIFORM_BLOCKS / MAX_UNIFORM_BUFFER_BINDINGS
        0x8A30 if is_gl2 => v8::Integer::new(scope, 65536).into(),       // MAX_UNIFORM_BLOCK_SIZE
        0x8A31 | 0x8A33 if is_gl2 => v8::Integer::new(scope, 200_704).into(), // MAX_COMBINED_VERTEX/FRAGMENT_UNIFORM_COMPONENTS
        0x8A34 if is_gl2 => v8::Integer::new(scope, 256).into(), // UNIFORM_BUFFER_OFFSET_ALIGNMENT
        0x8904 if is_gl2 => v8::Integer::new(scope, -8).into(),  // MIN_PROGRAM_TEXEL_OFFSET
        0x8905 if is_gl2 => v8::Integer::new(scope, 7).into(),   // MAX_PROGRAM_TEXEL_OFFSET
        0x8C80 | 0x8C8B if is_gl2 => v8::Integer::new(scope, 4).into(), // MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS / ATTRIBS
        0x8C8A | 0x9122 | 0x9125 if is_gl2 => v8::Integer::new(scope, 64).into(), // MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS / MAX_VERTEX_OUTPUT / MAX_FRAGMENT_INPUT_COMPONENTS
        0x8D6B if is_gl2 => v8::Integer::new(scope, 0x7FFF_FFFF).into(), // MAX_ELEMENT_INDEX
        0x9247 | 0x9111 if is_gl2 => v8::Integer::new(scope, 0).into(), // MAX_CLIENT/SERVER_WAIT_TIMEOUT
        _ => v8::Integer::new(scope, 0).into(),
    }
}

fn gl_handle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cls: &str,
) -> Local<'s, v8::Object> {
    if let Some(c) = prop_obj(scope, global, cls)
        && let Some(p) = prop_obj(scope, c, "prototype")
        && let Some(o) = object_create(scope, p)
    {
        return o;
    }
    v8::Object::new(scope)
}

fn set_has_str(
    scope: &mut v8::PinScope<'_, '_>,
    set_obj: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let k = v8_str(scope, name);
    call_method(scope, set_obj, "has", &[k.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

// cb_gl_method data: ((is_gl2 as i32) << 8) | op
// op:
// 0: getParameter, 1: getExtension, 2: getSupportedExtensions, 3: getShaderPrecisionFormat,
// 4: readPixels, 5: shaderSource, 6: compileShader, 7: viewport,
// 8..=38: framebuffer, buffer, shader/program, uniform, attribute, texture/VAO, and draw calls (`webgl_fb`)
webidl_cb!(fn cb_gl_method(scope, global, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 {
        return None;
    }
    let is_gl2 = (packed >> 8) != 0;
    let op = packed & 0xFF;

    match op {
        0 => {
            // getParameter(pname)
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                rv.set_null();
                return None;
            }
            let p_val = args.get(0);
            let pname = p_val.uint32_value(scope).unwrap_or(0);
            if p_val.is_number() {
                let xp_hit = match pname {
                    34047 => Some(("EXT_texture_filter_anisotropic", 0)),
                    37724 => Some(("EXT_clip_control", 1)),
                    37725 => Some(("EXT_clip_control", 2)),
                    2880 => Some(("WEBGL_polygon_mode", 3)),
                    36431 => Some(("WEBGL_provoking_vertex", 4)),
                    36795 => Some(("", 5)),
                    _ => None,
                };
                if let Some((ext_name, kind)) = xp_hit {
                    let en = prop_obj(scope, xst, "en");
                    let on = if let Some(en_set) = en {
                        if ext_name.is_empty() {
                            set_has_str(scope, en_set, "EXT_disjoint_timer_query")
                                || set_has_str(scope, en_set, "EXT_disjoint_timer_query_webgl2")
                        } else {
                            set_has_str(scope, en_set, ext_name)
                        }
                    } else {
                        false
                    };
                    if !on {
                        rv.set_null();
                        return None;
                    }
                    let out: Local<v8::Value> = match kind {
                        0 => v8::Integer::new(scope, 16).into(),
                        1 => get_prop(scope, xst, "clipO")
                            .unwrap_or_else(|| v8::Integer::new(scope, 36001).into()),
                        2 => get_prop(scope, xst, "clipD")
                            .unwrap_or_else(|| v8::Integer::new(scope, 37726).into()),
                        3 => get_prop(scope, xst, "polyMode")
                            .unwrap_or_else(|| v8::Integer::new(scope, 6913).into()),
                        4 => get_prop(scope, xst, "provoking")
                            .unwrap_or_else(|| v8::Integer::new(scope, 36429).into()),
                        _ => v8::Boolean::new(scope, false).into(),
                    };
                    rv.set(out);
                    return None;
                }
            }
            if pname == 0x0BA2 {
                // GL_VIEWPORT (2978): return a fresh Int32Array copy of context-local viewport.
                let mut vals = [0.0, 0.0, 300.0, 150.0];
                if let Some(vp) = prop_arr(scope, xst, "vp") {
                    for (i, slot_v) in vals.iter_mut().enumerate() {
                        *slot_v = idx_i32(scope, vp, i as u32).unwrap_or(0) as f64;
                    }
                }
                if let Some(ta) = new_typed_array(scope, global, "Int32Array", &vals) {
                    rv.set(ta);
                    return None;
                }
            }
            if let Some(ov) = webgl_fb::fb_param_override(scope, global, b, xst, pname, is_gl2) {
                rv.set(ov);
                return None;
            }
            if !is_gl2 && matches!(pname, 0x8824 | 0x8CDF) {
                let has_db = prop_obj(scope, xst, "en")
                    .is_some_and(|en_set| set_has_str(scope, en_set, "WEBGL_draw_buffers"));
                if has_db {
                    rv.set_int32(8);
                    return None;
                }
            }
            let val = gl_param(scope, global, pname, is_gl2);
            rv.set(val);
        }
        1 => {
            // getExtension(name)
            let iface_name = if is_gl2 {
                "WebGL2RenderingContext"
            } else {
                "WebGLRenderingContext"
            };
            if args.length() < 1 {
                let msg = format!(
                    "Failed to execute 'getExtension' on '{iface_name}': 1 argument required, but only 0 present."
                );
                throw_type_error(scope, &msg);
                return None;
            }
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            let want = args.get(0).to_rust_string_lossy(scope).to_ascii_lowercase();
            let exts = if is_gl2 { GL_EXTS2 } else { GL_EXTS1 };
            let mut hit: Option<&str> = None;
            for &e in exts {
                if e.eq_ignore_ascii_case(&want) {
                    hit = Some(e);
                    break;
                }
            }
            let Some(hit_name) = hit else {
                rv.set_null();
                return None;
            };
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                rv.set_null();
                return None;
            }
            if let Some(en) = prop_obj(scope, xst, "en") {
                let hk = v8_str(scope, hit_name);
                let _ = call_method(scope, en, "add", &[hk.into()]);
            }
            let hk = v8_str(scope, hit_name);
            rv_opt(&mut rv, priv_call(scope, global, b"diting#g:glExt", &[hk.into(), b]));
        }
        2 => {
            // getSupportedExtensions()
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                rv.set(v8::Array::new(scope, 0).into());
                return None;
            }
            let exts = if is_gl2 { GL_EXTS2 } else { GL_EXTS1 };
            let arr = v8::Array::new(scope, exts.len() as i32);
            for (i, &e) in exts.iter().enumerate() {
                let s = v8_str(scope, e);
                arr.set_index(scope, i as u32, s.into());
            }
            rv.set(arr.into());
        }
        3 => {
            // getShaderPrecisionFormat(shaderType, precisionType)
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                rv.set_null();
                return None;
            }
            let shader_type = args.get(0).uint32_value(scope).unwrap_or(0);
            let prec_type = args.get(1).uint32_value(scope).unwrap_or(0);
            if !matches!(shader_type, 0x8B30 | 0x8B31) || !matches!(prec_type, 0x8DF0..=0x8DF5) {
                if prop_i32(scope, xst, "err").unwrap_or(0) == 0 {
                    set_prop_i32(scope, xst, "err", 1280);
                }
                rv.set_null();
                return None;
            }
            let (rmin, rmax, prec) = if active_mobile_gpu(scope, global) != MobileGpuKind::Desktop {
                match prec_type {
                    0x8DF2 => (127, 127, 23), // HIGH_FLOAT
                    0x8DF1 | 0x8DF0 => (15, 15, 10), // MEDIUM_FLOAT / LOW_FLOAT
                    0x8DF5 => (31, 30, 0),    // HIGH_INT
                    0x8DF4 => (15, 14, 0),    // MEDIUM_INT
                    0x8DF3 => (7, 6, 0),      // LOW_INT
                    _ => (0, 0, 0),
                }
            } else if prec_type <= 0x8DF2 {
                (127, 127, 23)
            } else {
                (31, 30, 0)
            };
            let o = gl_handle(scope, global, "WebGLShaderPrecisionFormat");
            let arr = v8::Array::new(scope, 3);
            let v0 = v8::Integer::new(scope, rmin);
            let v1 = v8::Integer::new(scope, rmax);
            let v2 = v8::Integer::new(scope, prec);
            arr.set_index(scope, 0, v0.into());
            arr.set_index(scope, 1, v1.into());
            arr.set_index(scope, 2, v2.into());
            priv_set(scope, o, PRIV_GL_SPF_DATA, arr.into());
            rv.set(o.into());
        }
        4 => {
            // readPixels(x, y, w, h, format, type, dst)
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                return None;
            }
            webgl_fb::op_read_pixels(scope, b, xst, &args);
        }
        5 => {
            // shaderSource(shader, source)
            let shader = args.get(0);
            let src = args.get(1).to_rust_string_lossy(scope);
            let sv = v8_str(scope, &src);
            priv_set_val(scope, shader, PRIV_GL_SH_SRC, sv.into());
        }
        6 => {
            // compileShader(shader)
            let shader = args.get(0);
            let tv = v8::Boolean::new(scope, true);
            priv_set_val(scope, shader, PRIV_GL_SH_COMP, tv.into());
        }
        7 => {
            // viewport(x, y, width, height)
            let iface_name = if is_gl2 {
                "WebGL2RenderingContext"
            } else {
                "WebGLRenderingContext"
            };
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            if args.length() < 4 {
                let msg = format!(
                    "Failed to execute 'viewport' on '{iface_name}': 4 arguments required, but only {} present.",
                    args.length()
                );
                throw_type_error(scope, &msg);
                return None;
            }
            let mut iv = [0i32; 4];
            for (i, out) in iv.iter_mut().enumerate() {
                let n = (args.get(i as i32).to_int32(scope))?;
                *out = n.value();
            }
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                return None;
            }
            if iv[2] < 0 || iv[3] < 0 {
                let cur_err = prop_i32(scope, xst, "err").unwrap_or(0);
                if cur_err == 0 {
                    set_prop_i32(scope, xst, "err", 1281);
                }
                return None;
            }
            let w = iv[2].min(16384);
            let h = iv[3].min(16384);
            let vp_arr = v8::Array::new(scope, 4);
            let vx = v8::Integer::new(scope, iv[0]);
            let vy = v8::Integer::new(scope, iv[1]);
            let vw = v8::Integer::new(scope, w);
            let vh = v8::Integer::new(scope, h);
            vp_arr.set_index(scope, 0, vx.into());
            vp_arr.set_index(scope, 1, vy.into());
            vp_arr.set_index(scope, 2, vw.into());
            vp_arr.set_index(scope, 3, vh.into());
            set_prop(scope, xst, "vp", vp_arr.into());
            if let Some(cid) = webgl_gpu::ensure_gpu_ctx(scope, b, xst) {
                let _ = webgl_gpu::with_ctx_mut(cid, |st| st.viewport = [iv[0], iv[1], w, h]);
            }
        }
        8..=38 => {
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                if op == 16 {
                    rv.set_int32(-1);
                } else if op == 20 {
                    rv.set_null();
                } else if op == 27 {
                    rv.set_bool(false);
                } else if op == 31 {
                    rv.set_null();
                }
                return None;
            }
            match op {
                8 => webgl_fb::op_clear_color(scope, b, xst, &args),
                9 => {
                    let mask = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_clear(scope, b, xst, mask);
                }
                10 => {
                    let target = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_bind_buffer(scope, b, xst, target, args.get(1));
                }
                11 => {
                    let target = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_buffer_data(scope, b, xst, target, &args);
                }
                12 => {
                    let target = args.get(0).uint32_value(scope).unwrap_or(0);
                    let off = args.get(1).int32_value(scope).unwrap_or(0).max(0) as usize;
                    webgl_fb::op_buffer_sub_data(scope, b, xst, target, off, &args);
                }
                13 => webgl_fb::op_attach_shader(scope, args.get(0), args.get(1)),
                14 => webgl_fb::op_link_program(scope, b, xst, args.get(0)),
                15 => webgl_fb::op_use_program(scope, b, xst, args.get(0)),
                16 => {
                    let name = args.get(1).to_rust_string_lossy(scope);
                    rv.set_int32(webgl_fb::op_get_attrib_location(
                        scope,
                        xst,
                        args.get(0),
                        &name,
                    ));
                }
                17 => webgl_fb::op_vertex_attrib_pointer(scope, b, xst, &args),
                18 => {
                    let idx = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_toggle_va(scope, b, xst, idx, true);
                }
                19 => {
                    let idx = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_toggle_va(scope, b, xst, idx, false);
                }
                20 => {
                    let name = args.get(1).to_rust_string_lossy(scope);
                    let u =
                        webgl_fb::op_get_uniform_location(scope, global, xst, args.get(0), &name);
                    rv.set(u);
                }
                21 => webgl_fb::op_set_uniform(scope, xst, &args),
                22 => {
                    let mode = args.get(0).uint32_value(scope).unwrap_or(4);
                    let first = args.get(1).int32_value(scope).unwrap_or(0);
                    let count = args.get(2).int32_value(scope).unwrap_or(0);
                    webgl_fb::op_draw_arrays(scope, b, xst, mode, first, count);
                }
                23 => {
                    let mode = args.get(0).uint32_value(scope).unwrap_or(4);
                    let count = args.get(1).int32_value(scope).unwrap_or(0);
                    let ty = args.get(2).uint32_value(scope).unwrap_or(0x1403);
                    let off = args.get(3).int32_value(scope).unwrap_or(0);
                    webgl_fb::op_draw_elements(scope, b, xst, mode, count, ty, off);
                }
                24 => webgl_fb::op_scissor(scope, b, xst, &args),
                25 => {
                    let cap = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_set_cap(scope, b, xst, cap, true);
                }
                26 => {
                    let cap = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_set_cap(scope, b, xst, cap, false);
                }
                27 => {
                    let cap = args.get(0).uint32_value(scope).unwrap_or(0);
                    rv.set_bool(webgl_fb::op_is_enabled(scope, xst, cap));
                }
                28 => webgl_fb::op_color_mask(scope, b, xst, &args),
                29 => {
                    let pname = args.get(0).uint32_value(scope).unwrap_or(0);
                    let param = args.get(1).int32_value(scope).unwrap_or(0);
                    webgl_fb::op_pixel_storei(scope, b, xst, pname, param);
                }
                30 => {
                    let target = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_bind_framebuffer(scope, b, xst, target, args.get(1));
                }
                31 => {
                    let s = webgl_fb::op_get_shader_source(scope, args.get(0));
                    rv.set(s);
                }
                32 => {
                    let target = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_bind_texture(scope, b, xst, target, args.get(1));
                }
                33 => {
                    let target = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_bind_renderbuffer(scope, b, xst, target, args.get(1));
                }
                34 => {
                    let unit = args.get(0).uint32_value(scope).unwrap_or(0);
                    webgl_fb::op_active_texture(scope, b, xst, unit);
                }
                35 => webgl_fb::op_bind_vertex_array(scope, b, xst, args.get(0)),
                36 => webgl_fb::op_clear_bufferfv(scope, b, xst, &args),
                37 => {
                    let mode = args.get(0).uint32_value(scope).unwrap_or(4);
                    let first = args.get(1).int32_value(scope).unwrap_or(0);
                    let count = args.get(2).int32_value(scope).unwrap_or(0);
                    let inst = args.get(3).int32_value(scope).unwrap_or(0);
                    webgl_fb::op_draw_arrays_instanced(scope, b, xst, mode, first, count, inst);
                }
                38 => {
                    let mode = args.get(0).uint32_value(scope).unwrap_or(4);
                    let count = args.get(1).int32_value(scope).unwrap_or(0);
                    let ty = args.get(2).uint32_value(scope).unwrap_or(0x1403);
                    let off = args.get(3).int32_value(scope).unwrap_or(0);
                    let inst = args.get(4).int32_value(scope).unwrap_or(0);
                    webgl_fb::op_draw_elements_instanced(scope, b, xst, mode, count, ty, off, inst);
                }
                _ => {}
            }
        }
        40..=83 => {
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return None;
            }
            let xst = gl_x_state(scope, global, b)?;
            if prop_bool(scope, xst, "lost") {
                if matches!(op, 68..=70) {
                    rv.set_null();
                }
                return None;
            }
            webgl_gpu_ops::dispatch_gl_gpu_op(scope, global, b, xst, op, &args, &mut rv);
        }
        _ => {}
    }
});

// cb_gl_handle_creator data: class name string
webidl_cb!(fn cb_gl_handle_creator(scope, global, args, mut rv) {
    let cls = args.data().to_rust_string_lossy(scope);
    let o = gl_handle(scope, global, &cls);
    rv.set(o.into());
});

// cb_gl_ret data: kind_int
// 0: true
// 1: 0
// 2: null
// 3: []
// 4: ""
// 5: 0x8CD5
// 6: false
// 7: getError
// 8: isContextLost
// 9: getContextAttributes
webidl_cb!(fn cb_gl_ret(scope, global, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    match kind {
        0 => rv.set_bool(true),
        1 => rv.set_int32(0),
        2 => rv.set_null(),
        3 => rv.set(v8::Array::new(scope, 0).into()),
        4 => rv.set(v8_str(scope, "").into()),
        5 => rv.set_int32(0x8CD5),
        6 => rv.set_bool(false),
        7 => {
            // getError
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let Some(xst) = gl_x_state(scope, global, b) else {
                return;
            };
            if prop_bool(scope, xst, "lost") {
                rv.set_int32(37442);
                return;
            }
            let e = prop_i32(scope, xst, "err").unwrap_or(0);
            set_prop_i32(scope, xst, "err", 0);
            rv.set_int32(e);
        }
        8 => {
            // isContextLost
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let Some(xst) = gl_x_state(scope, global, b) else {
                return;
            };
            let lost = prop_bool(scope, xst, "lost");
            rv.set_bool(lost);
        }
        9 => {
            // getContextAttributes
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let a = priv_get_val_obj(scope, b, PRIV_GL_ATTRS);
            let not_false = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> bool {
                if let Some(obj) = a
                    && let Some(v) = get_prop(sc, obj, k) {
                        return !(v.is_boolean() && !v.boolean_value(sc));
                    }
                true
            };
            let truthy = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> bool {
                if let Some(obj) = a
                    && let Some(v) = get_prop(sc, obj, k) {
                        return v.boolean_value(sc);
                    }
                false
            };
            let pp = a
                .and_then(|obj| get_prop(scope, obj, "powerPreference"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "default").into());
            let out = v8::Object::new(scope);
            let b_alpha = not_false(scope, "alpha");
            let b_aa = not_false(scope, "antialias");
            let b_depth = not_false(scope, "depth");
            let b_desync = truthy(scope, "desynchronized");
            let b_caveat = truthy(scope, "failIfMajorPerformanceCaveat");
            let b_pma = not_false(scope, "premultipliedAlpha");
            let b_pdb = truthy(scope, "preserveDrawingBuffer");
            let b_stencil = truthy(scope, "stencil");
            let b_xr = truthy(scope, "xrCompatible");
            let v_alpha = v8::Boolean::new(scope, b_alpha);
            let v_aa = v8::Boolean::new(scope, b_aa);
            let v_depth = v8::Boolean::new(scope, b_depth);
            let v_desync = v8::Boolean::new(scope, b_desync);
            let v_caveat = v8::Boolean::new(scope, b_caveat);
            let v_pma = v8::Boolean::new(scope, b_pma);
            let v_pdb = v8::Boolean::new(scope, b_pdb);
            let v_stencil = v8::Boolean::new(scope, b_stencil);
            let v_xr = v8::Boolean::new(scope, b_xr);
            set_prop(scope, out, "alpha", v_alpha.into());
            set_prop(scope, out, "antialias", v_aa.into());
            set_prop(scope, out, "depth", v_depth.into());
            set_prop(scope, out, "desynchronized", v_desync.into());
            set_prop(scope, out, "failIfMajorPerformanceCaveat", v_caveat.into());
            set_prop(scope, out, "powerPreference", pp);
            set_prop(scope, out, "premultipliedAlpha", v_pma.into());
            set_prop(scope, out, "preserveDrawingBuffer", v_pdb.into());
            set_prop(scope, out, "stencil", v_stencil.into());
            set_prop(scope, out, "xrCompatible", v_xr.into());
            rv.set(out.into());
        }
        10 => {
            // createShader(type)
            let o = gl_handle(scope, global, "WebGLShader");
            let ty = args.get(0).uint32_value(scope).unwrap_or(0x8B31);
            let tv = v8::Integer::new_from_unsigned(scope, ty);
            priv_set(scope, o, PRIV_GL_SH_TYPE, tv.into());
            rv.set(o.into());
        }
        11 => {
            // getProgramParameter(program, pname)
            let prog = args.get(0);
            let pname = args.get(1).uint32_value(scope).unwrap_or(0);
            let b = gl_base(scope, args.this().into());
            let gpu_meta = gl_x_state(scope, global, b)
                .and_then(|xst| webgl_gpu::existing_gpu_ctx_id(scope, xst))
                .and_then(|cid| {
                    let pid = webgl_gpu::res_id_of(scope, prog);
                    webgl_gpu::with_ctx(cid, |st| {
                        st.programs.get(&pid).filter(|p| p.linked).map(|p| {
                            (
                                p.ok,
                                p.active_uniforms.len() as i32,
                                p.active_attribs.len() as i32,
                            )
                        })
                    })
                    .flatten()
                });
            let out: Local<v8::Value> = match pname {
                0x8B80 => {
                    let del = priv_has_val(scope, prog, PRIV_GL_DELETED);
                    v8::Boolean::new(scope, del).into()
                }
                0x8B82 => v8::Boolean::new(scope, gpu_meta.is_none_or(|m| m.0)).into(),
                0x8B83 | 0x91B1 => v8::Boolean::new(scope, true).into(),
                0x8B85 => {
                    let vs_ok = priv_get_val(scope, prog, webgl_fb::PRIV_GL_PROG_VS)
                        .is_some_and(|v| !v.is_null_or_undefined());
                    let fs_ok = priv_get_val(scope, prog, webgl_fb::PRIV_GL_PROG_FS)
                        .is_some_and(|v| !v.is_null_or_undefined());
                    v8::Integer::new(scope, i32::from(vs_ok) + i32::from(fs_ok)).into()
                }
                0x8B86 => v8::Integer::new(scope, gpu_meta.map_or(0, |m| m.1)).into(),
                0x8B89 => v8::Integer::new(scope, gpu_meta.map_or(0, |m| m.2)).into(),
                0x8A36 | 0x8C83 => v8::Integer::new(scope, 0).into(),
                0x8C7F => v8::Integer::new(scope, 0x8C8D).into(),
                _ => v8::null(scope).into(),
            };
            rv.set(out);
        }
        12 => {
            // getShaderParameter(shader, pname)
            let shader = args.get(0);
            let pname = args.get(1).uint32_value(scope).unwrap_or(0);
            let out: Local<v8::Value> = match pname {
                0x8B80 => {
                    let del = priv_has_val(scope, shader, PRIV_GL_DELETED);
                    v8::Boolean::new(scope, del).into()
                }
                0x8B81 | 0x91B1 => v8::Boolean::new(scope, true).into(),
                0x8B4F => {
                    let recorded = priv_get_val(scope, shader, PRIV_GL_SH_TYPE)
                        .filter(|v| v.is_number());
                    recorded.unwrap_or_else(|| v8::Integer::new(scope, 0x8B31).into())
                }
                _ => v8::null(scope).into(),
            };
            rv.set(out);
        }
        13..=19 => {
            // isBuffer / isFramebuffer / isProgram / isRenderbuffer / isShader / isTexture / isVertexArray
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            if let Some(xst) = gl_x_state(scope, global, b)
                && prop_bool(scope, xst, "lost")
            {
                rv.set_bool(false);
                return;
            }
            let cls = match kind {
                13 => "WebGLBuffer",
                14 => "WebGLFramebuffer",
                15 => "WebGLProgram",
                16 => "WebGLRenderbuffer",
                17 => "WebGLShader",
                18 => "WebGLTexture",
                _ => "WebGLVertexArrayObject",
            };
            let obj = args.get(0);
            let ok = obj.is_object()
                && !obj.is_null()
                && is_instance_of_global(scope, global, obj, cls)
                && !priv_has_val(scope, obj, PRIV_GL_DELETED);
            rv.set_bool(ok);
        }
        20..=26 => {
            // deleteBuffer / deleteFramebuffer / deleteProgram / deleteRenderbuffer /
            // deleteShader / deleteTexture / deleteVertexArray
            let b = gl_base(scope, args.this().into());
            if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let cls = match kind {
                20 => "WebGLBuffer",
                21 => "WebGLFramebuffer",
                22 => "WebGLProgram",
                23 => "WebGLRenderbuffer",
                24 => "WebGLShader",
                25 => "WebGLTexture",
                _ => "WebGLVertexArrayObject",
            };
            let obj = args.get(0);
            if obj.is_object()
                && !obj.is_null()
                && is_instance_of_global(scope, global, obj, cls)
            {
                let tv = v8::Boolean::new(scope, true);
                priv_set_val(scope, obj, PRIV_GL_DELETED, tv.into());
                if let Some(xst) = gl_x_state(scope, global, b)
                    && let Some(cid) = webgl_gpu::existing_gpu_ctx_id(scope, xst)
                {
                    let rid = webgl_gpu::res_id_of(scope, obj);
                    if rid != 0 {
                        match kind {
                            20 => webgl_gpu::push_cmd(
                                cid,
                                WebGlGpuCmd::DeleteBuffer { buf_id: rid },
                                false,
                            ),
                            21 => webgl_gpu::push_cmd(
                                cid,
                                WebGlGpuCmd::DeleteFramebuffer { fbo_id: rid },
                                false,
                            ),
                            22 => {
                                webgl_gpu::push_cmd(
                                    cid,
                                    WebGlGpuCmd::DeleteProgram { prog_id: rid },
                                    false,
                                );
                                let _ = webgl_gpu::with_ctx_mut(cid, |st| {
                                    st.programs.remove(&rid);
                                });
                            }
                            23 => webgl_gpu::push_cmd(
                                cid,
                                WebGlGpuCmd::DeleteRenderbuffer { rb_id: rid },
                                false,
                            ),
                            25 => webgl_gpu::push_cmd(
                                cid,
                                WebGlGpuCmd::DeleteTexture { tex_id: rid },
                                false,
                            ),
                            26 => {
                                let _ = webgl_gpu::with_ctx_mut(cid, |st| {
                                    st.vaos.remove(&rid);
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        _ => {}
    }
});

webidl_cb!(fn cb_gl_spf_get(scope, args, mut rv) {
    let Some(idx) = args.data().uint32_value(scope) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let this_val: Local<v8::Value> = args.this().into();
    let Some(arr) = priv_get_val(scope, this_val, PRIV_GL_SPF_DATA)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv_opt(&mut rv, arr.get_index(scope, idx));
});

webidl_cb!(fn cb_gl_canvas_get(scope, args, mut rv) {
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(c) = priv_get_val(scope, b, PRIV_GL_CANVAS) {
        rv.set(c);
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_gl_buf_width_get(scope, args, mut rv) {
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(c) = priv_get_val_obj(scope, b, PRIV_GL_CANVAS)
        && let Some(w) = get_prop(scope, c, "width") {
            rv.set(w);
            return;
        }
    rv.set_int32(300);
});

webidl_cb!(fn cb_gl_buf_height_get(scope, args, mut rv) {
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(c) = priv_get_val_obj(scope, b, PRIV_GL_CANVAS)
        && let Some(h) = get_prop(scope, c, "height") {
            rv.set(h);
            return;
        }
    rv.set_int32(150);
});

webidl_cb!(fn cb_gl_buf_format_get(scope, args, mut rv) {
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    rv.set_int32(0x8058);
});

// data: prop_name string
webidl_cb!(fn cb_gl_cs_get(scope, args, mut rv) {
    let name = args.data().to_rust_string_lossy(scope);
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(cs_obj) = priv_get_val_obj(scope, b, PRIV_GL_CS)
        && let Some(v) = get_prop(scope, cs_obj, &name)
            && v.boolean_value(scope) {
                rv.set(v);
                return;
            }
    rv.set(v8_str(scope, "srgb").into());
});

webidl_cb!(fn cb_gl_cs_set(scope, args) {
    let name = args.data().to_rust_string_lossy(scope);
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let sv = args.get(0).to_rust_string_lossy(scope);
    if sv != "srgb" && sv != "display-p3" {
        return;
    }
    let cs_obj = match priv_get_val_obj(scope, b, PRIV_GL_CS) {
        Some(o) => o,
        None => {
            let o = v8::Object::new(scope);
            priv_set_val(scope, b, PRIV_GL_CS, o.into());
            o
        }
    };
    set_prop_str(scope, cs_obj, &name, &sv);
});

// data: iface_name string
webidl_cb!(fn cb_gl_make_xr(scope, global, args, mut rv) {
    let iface = args.data().to_rust_string_lossy(scope);
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        if let Some(resolver) = v8::PromiseResolver::new(scope) {
            let msg =
                format!("Failed to execute 'makeXRCompatible' on '{iface}': Illegal invocation");
            let msg_s = v8_str(scope, &msg);
            let err = v8::Exception::type_error(scope, msg_s);
            resolver.reject(scope, err);
            rv.set(resolver.get_promise(scope).into());
        }
        return;
    }
    if let Some(pr) = priv_get_val(scope, b, PRIV_GL_XR)
        && !pr.is_null() {
            rv.set(pr);
            return;
        }
    if let Some(pr_ctor) = prop_fn(scope, global, "Promise")
        && let Some(noop) = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "", 0, None)
            && let Some(pr) = pr_ctor.new_instance(scope, &[noop.into()]) {
                priv_set_val(scope, b, PRIV_GL_XR, pr.into());
                rv.set(pr.into());
            }
});

// data: iface_name string
webidl_cb!(fn cb_gl_tex_elem_sub(scope, global, args) {
    let iface = args.data().to_rust_string_lossy(scope);
    let b = gl_base(scope, args.this().into());
    if !priv_has_val(scope, b, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if args.length() < 5 {
        let msg = format!(
            "Failed to execute 'texElementSubImage2D' on '{iface}': 5 arguments required, but only {} present.",
            args.length()
        );
        throw_type_error(scope, &msg);
        return;
    }
    for i in 0..4 {
        let v = args.get(i);
        if v.is_symbol() {
            let msg = format!(
                "Failed to execute 'texElementSubImage2D' on '{iface}': Cannot convert a Symbol value to a number"
            );
            throw_type_error(scope, &msg);
            return;
        }
        let caught_msg = {
            v8::tc_scope!(let tc, scope);
            let _ = v.to_number(tc);
            if tc.has_caught() {
                let em = tc
                    .exception()
                    .and_then(as_obj)
                    .and_then(|o| get_prop(tc, o, "message"))
                    .map(|m| m.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                diting_runtime::tc_reset_safe!(tc);
                Some(em)
            } else {
                None
            }
        };
        if let Some(em) = caught_msg {
            let msg = format!("Failed to execute 'texElementSubImage2D' on '{iface}': {em}");
            throw_type_error(scope, &msg);
            return;
        }
    }
    let elem = args.get(4);
    let elem_ctor_is_fn = get_prop(scope, global, "Element")
        .map(|v| v.is_function())
        .unwrap_or(false);
    if elem.is_null()
        || !elem.is_object()
        || !elem_ctor_is_fn
        || !is_instance_of_global(scope, global, elem, "Element")
    {
        let msg = format!(
            "Failed to execute 'texElementSubImage2D' on '{iface}': The provided value is not of type '(Element or ElementImage)'."
        );
        throw_type_error(scope, &msg);
    }
});

use crate::webidl::core::v8_util::{
    as_obj, cb_illegal_ctor_named, def_acc_prop as def_accessor, idx_i32, istr, priv_get_val,
    priv_get_val_obj, priv_has_val, priv_set, priv_set_val, prop_arr, prop_bool, prop_fn, prop_i32,
    prop_obj, set_prop_i32, set_prop_str, webidl_cb,
};

fn make_gl_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    is_gl2: bool,
    op: i32,
    name: &str,
    len: i32,
) -> Option<Local<'s, v8::Function>> {
    let data: Local<v8::Value> = v8::Integer::new(scope, ((is_gl2 as i32) << 8) | op).into();
    make_native_fn(scope, cb_gl_method, name, len, Some(data))
}

fn make_gl_ret_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    m: &str,
) -> Option<Local<'s, v8::Function>> {
    let creator_cls = match m {
        "createBuffer" => Some("WebGLBuffer"),
        "createProgram" => Some("WebGLProgram"),
        "createTexture" => Some("WebGLTexture"),
        "createFramebuffer" => Some("WebGLFramebuffer"),
        "createRenderbuffer" => Some("WebGLRenderbuffer"),
        "createQuery" => Some("WebGLQuery"),
        "createSampler" => Some("WebGLSampler"),
        "createTransformFeedback" => Some("WebGLTransformFeedback"),
        "createVertexArray" => Some("WebGLVertexArrayObject"),
        "fenceSync" => Some("WebGLSync"),
        "getUniformLocation" => Some("WebGLUniformLocation"),
        _ => None,
    };
    if let Some(cls) = creator_cls {
        let cs = v8_str(scope, cls);
        return make_native_fn(scope, cb_gl_handle_creator, m, 0, Some(cs.into()));
    }
    let kind_arity: Option<(i32, i32)> = match m {
        "createShader" => Some((10, 1)),
        "getProgramParameter" => Some((11, 2)),
        "getShaderParameter" => Some((12, 2)),
        "getAttribLocation"
        | "getFramebufferAttachmentParameter"
        | "getRenderbufferParameter"
        | "getIndexedParameter"
        | "getSyncParameter"
        | "getVertexAttrib"
        | "getVertexAttribOffset" => Some((1, 0)),
        "getActiveUniform" | "getActiveAttrib" | "getUniform" | "getTransformFeedbackVarying" => {
            Some((2, 0))
        }
        "getActiveUniforms" | "getInternalformatParameter" => Some((3, 0)),
        "getProgramInfoLog" | "getShaderInfoLog" => Some((4, 0)),
        "getFramebufferStatus" | "checkFramebufferStatus" => Some((5, 0)),
        "isQuery" | "isSampler" | "isSync" | "isTransformFeedback" | "isEnabled" => Some((6, 1)),
        "isBuffer" => Some((13, 1)),
        "isFramebuffer" => Some((14, 1)),
        "isProgram" => Some((15, 1)),
        "isRenderbuffer" => Some((16, 1)),
        "isShader" => Some((17, 1)),
        "isTexture" => Some((18, 1)),
        "isVertexArray" => Some((19, 1)),
        "deleteBuffer" => Some((20, 1)),
        "deleteFramebuffer" => Some((21, 1)),
        "deleteProgram" => Some((22, 1)),
        "deleteRenderbuffer" => Some((23, 1)),
        "deleteShader" => Some((24, 1)),
        "deleteTexture" => Some((25, 1)),
        "deleteVertexArray" => Some((26, 1)),
        "getError" => Some((7, 0)),
        "isContextLost" => Some((8, 0)),
        "getContextAttributes" => Some((9, 0)),
        _ => None,
    };
    if let Some((k, arity)) = kind_arity {
        let kv: Local<v8::Value> = v8::Integer::new(scope, k).into();
        return make_native_fn(scope, cb_gl_ret, m, arity, Some(kv));
    }
    make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, m, 0, None)
}

pub fn install_webgl(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    type GlTarget = (
        &'static str,
        bool,
        &'static [(&'static str, i64)],
        &'static [&'static str],
    );
    let targets: [GlTarget; 2] = [
        (
            "WebGLRenderingContext",
            false,
            GL_CONSTS1_EXTRA,
            GL_METHODS1,
        ),
        (
            "WebGL2RenderingContext",
            true,
            GL_CONSTS2_EXTRA,
            GL_METHODS2,
        ),
    ];

    for (iface_name, is_gl2, consts_extra, methods) in targets {
        let Some(glc) = prop_obj(scope, global, iface_name) else {
            continue;
        };
        let Some(proto) = prop_obj(scope, glc, "prototype") else {
            continue;
        };

        for &(k, val) in GL_CONSTS_SHARED.iter().chain(consts_extra) {
            let ks = v8_str(scope, k);
            let num: Local<v8::Value> = if val >= i32::MIN as i64 && val <= i32::MAX as i64 {
                v8::Integer::new(scope, val as i32).into()
            } else {
                v8::Number::new(scope, val as f64).into()
            };
            let _ = proto.define_own_property(scope, ks.into(), num, PropertyAttribute::READ_ONLY);
            let _ = glc.define_own_property(
                scope,
                ks.into(),
                num,
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
            );
        }

        if let Some(f) = make_gl_method(scope, is_gl2, 0, "getParameter", 1) {
            set_prop(scope, proto, "getParameter", f.into());
        }
        if let Some(f) = make_gl_method(scope, is_gl2, 1, "getExtension", 1) {
            set_prop(scope, proto, "getExtension", f.into());
        }
        if let Some(f) = make_gl_method(scope, is_gl2, 2, "getSupportedExtensions", 0) {
            set_prop(scope, proto, "getSupportedExtensions", f.into());
        }
        if let Some(f) = make_gl_method(scope, is_gl2, 3, "getShaderPrecisionFormat", 2) {
            set_prop(scope, proto, "getShaderPrecisionFormat", f.into());
        }
        if let Some(f) = make_gl_method(scope, is_gl2, 4, "readPixels", 7) {
            set_prop(scope, proto, "readPixels", f.into());
        }
        if let Some(f) = make_gl_method(scope, is_gl2, 7, "viewport", 4) {
            set_prop(scope, proto, "viewport", f.into());
        }
        let fb_methods: &[(&str, i32, i32)] = &[
            ("clearColor", 8, 4),
            ("clear", 9, 1),
            ("bindBuffer", 10, 2),
            ("bufferData", 11, 3),
            ("bufferSubData", 12, 3),
            ("attachShader", 13, 2),
            ("linkProgram", 14, 1),
            ("useProgram", 15, 1),
            ("getAttribLocation", 16, 2),
            ("vertexAttribPointer", 17, 6),
            ("enableVertexAttribArray", 18, 1),
            ("disableVertexAttribArray", 19, 1),
            ("getUniformLocation", 20, 2),
            ("drawArrays", 22, 3),
            ("drawElements", 23, 4),
            ("scissor", 24, 4),
            ("enable", 25, 1),
            ("disable", 26, 1),
            ("isEnabled", 27, 1),
            ("colorMask", 28, 4),
            ("pixelStorei", 29, 2),
            ("bindFramebuffer", 30, 2),
            ("getShaderSource", 31, 1),
            ("bindTexture", 32, 2),
            ("bindRenderbuffer", 33, 2),
            ("activeTexture", 34, 1),
        ];
        for &(mname, mop, mlen) in fb_methods
            .iter()
            .chain(webgl_gpu_ops::GPU_GL_METHODS_SHARED)
        {
            if let Some(f) = make_gl_method(scope, is_gl2, mop, mname, mlen) {
                set_prop(scope, proto, mname, f.into());
            }
        }
        if is_gl2 {
            let fb_methods2: &[(&str, i32, i32)] = &[
                ("bindVertexArray", 35, 1),
                ("clearBufferfv", 36, 3),
                ("drawArraysInstanced", 37, 4),
                ("drawElementsInstanced", 38, 5),
            ];
            for &(mname, mop, mlen) in fb_methods2
                .iter()
                .chain(webgl_gpu_ops::GPU_GL_METHODS_GL2_EXTRA)
            {
                if let Some(f) = make_gl_method(scope, true, mop, mname, mlen) {
                    set_prop(scope, proto, mname, f.into());
                }
            }
        }

        for &m in methods {
            let mk = v8_str(scope, m);
            if proto.has_own_property(scope, mk.into()).unwrap_or(false) {
                continue;
            }
            if let Some(f) = make_gl_ret_fn(scope, m) {
                set_prop(scope, proto, m, f.into());
            }
        }

        if let Some(gf) = make_native_fn(scope, cb_gl_canvas_get, "", 0, None) {
            def_accessor(scope, global, proto, "canvas", gf, None);
        }
        if let Some(gf) = make_native_fn(scope, cb_gl_buf_width_get, "", 0, None) {
            def_accessor(scope, global, proto, "drawingBufferWidth", gf, None);
        }
        if let Some(gf) = make_native_fn(scope, cb_gl_buf_height_get, "", 0, None) {
            def_accessor(scope, global, proto, "drawingBufferHeight", gf, None);
        }

        for cs_name in ["drawingBufferColorSpace", "unpackColorSpace"] {
            let ns: Local<v8::Value> = v8_str(scope, cs_name).into();
            let gn = format!("get {cs_name}");
            let sn = format!("set {cs_name}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_gl_cs_get, &gn, 0, Some(ns)),
                make_native_fn(scope, cb_gl_cs_set, &sn, 1, Some(ns)),
            ) {
                def_accessor(scope, global, proto, cs_name, gf, Some(sf));
            }
        }

        {
            let is: Local<v8::Value> = v8_str(scope, iface_name).into();
            if let Some(f) = make_native_fn(scope, cb_gl_make_xr, "makeXRCompatible", 0, Some(is)) {
                let k = v8_str(scope, "makeXRCompatible");
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
            if let Some(gf) = make_native_fn(scope, cb_gl_buf_format_get, "", 0, None) {
                def_accessor(scope, global, proto, "drawingBufferFormat", gf, None);
            }
            if let Some(f) = make_native_fn(
                scope,
                cb_gl_tex_elem_sub,
                "texElementSubImage2D",
                5,
                Some(is),
            ) {
                let k = v8_str(scope, "texElementSubImage2D");
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }

        if let Some(f) = make_gl_method(scope, is_gl2, 5, "shaderSource", 2) {
            let k = v8_str(scope, "shaderSource");
            let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
        if let Some(f) = make_gl_method(scope, is_gl2, 6, "compileShader", 1) {
            let k = v8_str(scope, "compileShader");
            let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }

    let spf_name: Local<v8::Value> = istr(scope, b"WebGLShaderPrecisionFormat").into();
    if let Some((ctor, spf_proto)) = build_iface(
        scope,
        global,
        "WebGLShaderPrecisionFormat",
        0,
        cb_illegal_ctor_named,
        Some(spf_name),
    ) {
        for (i, key) in ["rangeMin", "rangeMax", "precision"].iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            let gname = format!("get {key}");
            if let Some(gf) = make_native_fn(scope, cb_gl_spf_get, &gname, 0, Some(iv)) {
                def_accessor(scope, global, spf_proto, key, gf, None);
            }
        }
        seal_iface(scope, ctor, spf_proto);
    }

    if let Some(orig_flush) = priv_get_val(scope, global.into(), b"diting#g:flush_canvas_bitmaps")
        && let Some(wrap_fn) = make_native_fn(
            scope,
            cb_flush_canvas_bitmaps_webgl_wrap,
            "flush_canvas_bitmaps",
            0,
            None,
        )
    {
        priv_set(
            scope,
            global,
            b"diting#g:flush_canvas_bitmaps_c2d",
            orig_flush,
        );
        priv_set(
            scope,
            global,
            b"diting#g:flush_canvas_bitmaps",
            wrap_fn.into(),
        );
    }

    install_webgl_ext_and_event(scope, global);
}
