//! Native WebIDL WebGL1/WebGL2 prototypes, parameters, and accessors (Phase D1n-1).
//! Replaces `crates/diting_js/js/webgl.js` (together with `webgl_tables_d1n.rs` and `webgl_ext_d1n.rs`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{call_method, is_instance_of_global, object_create};
use super::webgl_ext_d1n::{
    alloc_webgl_state, get_state, gl_base, gl_x_state, install_webgl_ext_and_event, st_obj, wm_has,
    ws_add, ST_ATTRS, ST_BASE_OF, ST_CANVAS_MAP, ST_COLOR_SPACE, ST_SH_COMPILED, ST_SH_SRC,
    ST_SH_TYPE, ST_XR_PROMISE,
};
use super::webgl_tables_d1n::{
    GL_CONSTS1, GL_CONSTS2, GL_EXTS1, GL_EXTS2, GL_METHODS1, GL_METHODS2,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn webgl_d1n_external_refs() -> [RawCb; 12] {
    [
        cb_gl_method,
        cb_gl_ret,
        cb_gl_noop,
        cb_gl_handle_creator,
        cb_gl_canvas_get,
        cb_gl_buf_width_get,
        cb_gl_buf_height_get,
        cb_gl_buf_format_get,
        cb_gl_cs_get,
        cb_gl_cs_set,
        cb_gl_make_xr,
        cb_gl_tex_elem_sub,
    ]
}

fn new_typed_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
    vals: &[f64],
) -> Option<Local<'s, v8::Value>> {
    let ctor =
        get_prop(scope, global, ctor_name).and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let arr = v8::Array::new(scope, vals.len() as i32);
    for (i, &x) in vals.iter().enumerate() {
        let nv = v8::Number::new(scope, x);
        arr.set_index(scope, i as u32, nv.into());
    }
    ctor.new_instance(scope, &[arr.into()]).map(Into::into)
}

fn gl_param<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pname: u32,
    is_gl2: bool,
) -> Local<'s, v8::Value> {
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
        0x0D3A => new_typed_array(scope, global, "Int32Array", &[16384.0, 16384.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x846E => new_typed_array(scope, global, "Float32Array", &[1.0, 1.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x846D => new_typed_array(scope, global, "Float32Array", &[1.0, 1024.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x0B70 => new_typed_array(scope, global, "Float32Array", &[0.0, 1.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x0C22 | 0x0C2D => new_typed_array(scope, global, "Float32Array", &[0.0, 0.0, 0.0, 0.0])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x86A3 => new_typed_array(scope, global, "Uint32Array", &[])
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        0x0D33 | 0x0D38 | 0x84E8 => v8::Integer::new(scope, 16384).into(),
        0x8869 | 0x8872 | 0x8B4C | 0x84FF => v8::Integer::new(scope, 16).into(),
        0x8B4D => v8::Integer::new(scope, 32).into(),
        0x8DFB => v8::Integer::new(scope, 4096).into(),
        0x8DFD => v8::Integer::new(scope, 1024).into(),
        0x8DFC => v8::Integer::new(scope, 30).into(),
        0x8513 | 0x0D50 => v8::Integer::new(scope, 4).into(),
        0x80A9 => v8::Integer::new(scope, 1).into(),
        0x0D52..=0x0D55 => v8::Integer::new(scope, 8).into(),
        0x0D56 => v8::Integer::new(scope, 24).into(),
        _ => v8::Integer::new(scope, 0).into(),
    }
}

fn gl_handle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cls: &str,
) -> Local<'s, v8::Object> {
    if let Some(c) =
        get_prop(scope, global, cls).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) =
            get_prop(scope, c, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(o) = object_create(scope, p) {
                return o;
            }
        }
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

// cb_gl_method data: [state_slot, is_gl2_bool, op_int]
// op:
// 0: getParameter
// 1: getExtension
// 2: getSupportedExtensions
// 3: getShaderPrecisionFormat
// 4: readPixels
// 5: shaderSource
// 6: compileShader
unsafe extern "C" fn cb_gl_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let is_gl2 = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let op = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(st) = get_state(scope, slot_v) else {
        return;
    };

    match op {
        0 => {
            // getParameter(pname)
            let b = gl_base(scope, st, args.this().into());
            let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
                return;
            };
            if !wm_has(scope, cmap, b) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let Some(xst) = gl_x_state(scope, global, st, b) else {
                return;
            };
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                rv.set(v8::null(scope).into());
                return;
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
                    let en = get_prop(scope, xst, "en")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
                        rv.set(v8::null(scope).into());
                        return;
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
                    return;
                }
            }
            if pname == 0x0BA2 {
                // GL_VIEWPORT (2978): return a fresh Int32Array copy of context-local viewport.
                let mut vals = [0.0, 0.0, 300.0, 150.0];
                if let Some(vp) =
                    get_prop(scope, xst, "vp").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for (i, slot_v) in vals.iter_mut().enumerate() {
                        *slot_v = vp
                            .get_index(scope, i as u32)
                            .and_then(|v| v.int32_value(scope))
                            .unwrap_or(0) as f64;
                    }
                }
                if let Some(ta) = new_typed_array(scope, global, "Int32Array", &vals) {
                    rv.set(ta);
                    return;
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
                return;
            }
            let b = gl_base(scope, st, args.this().into());
            let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
                return;
            };
            if !wm_has(scope, cmap, b) {
                throw_type_error(scope, "Illegal invocation");
                return;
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
                rv.set(v8::null(scope).into());
                return;
            };
            let Some(xst) = gl_x_state(scope, global, st, b) else {
                return;
            };
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                rv.set(v8::null(scope).into());
                return;
            }
            if let Some(en) =
                get_prop(scope, xst, "en").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let hk = v8_str(scope, hit_name);
                let _ = call_method(scope, en, "add", &[hk.into()]);
            }
            let hk = v8_str(scope, hit_name);
            if let Some(ext_obj) = call_global(scope, global, "__diting_glExt", &[hk.into(), b]) {
                rv.set(ext_obj);
            }
        }
        2 => {
            // getSupportedExtensions()
            let b = gl_base(scope, st, args.this().into());
            let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
                return;
            };
            if !wm_has(scope, cmap, b) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let Some(xst) = gl_x_state(scope, global, st, b) else {
                return;
            };
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                rv.set(v8::Array::new(scope, 0).into());
                return;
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
            // getShaderPrecisionFormat
            let o = v8::Object::new(scope);
            let v127 = v8::Integer::new(scope, 127);
            let v23 = v8::Integer::new(scope, 23);
            set_prop(scope, o, "rangeMin", v127.into());
            set_prop(scope, o, "rangeMax", v127.into());
            set_prop(scope, o, "precision", v23.into());
            rv.set(o.into());
        }
        4 => {
            // readPixels(x,y,w,h,f,t,d)
            let rw = args.get(2).int32_value(scope).unwrap_or(0).max(0) as usize;
            let rh = args.get(3).int32_value(scope).unwrap_or(0).max(0) as usize;
            let max_elems = rw
                .saturating_mul(rh)
                .saturating_mul(4)
                .min(16 * 1024 * 1024);
            if args.get(6).is_array_buffer_view() {
                if let Ok(d) = Local::<v8::Object>::try_from(args.get(6)) {
                    let len = get_prop(scope, d, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0) as usize;
                    let zero = v8::Integer::new(scope, 0);
                    for i in 0..len.min(max_elems) {
                        d.set_index(scope, i as u32, zero.into());
                    }
                }
            }
        }
        5 => {
            // shaderSource(shader, source)
            let shader = args.get(0);
            let src = args.get(1).to_rust_string_lossy(scope);
            if let Some(src_map) = st_obj(scope, st, ST_SH_SRC) {
                let sv = v8_str(scope, &src);
                wm_set(scope, src_map, shader, sv.into());
            }
        }
        6 => {
            // compileShader(shader)
            let shader = args.get(0);
            if let Some(comp) = st_obj(scope, st, ST_SH_COMPILED) {
                ws_add(scope, comp, shader);
            }
        }
        7 => {
            // viewport(x, y, width, height)
            let iface_name = if is_gl2 {
                "WebGL2RenderingContext"
            } else {
                "WebGLRenderingContext"
            };
            let b = gl_base(scope, st, args.this().into());
            let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
                return;
            };
            if !wm_has(scope, cmap, b) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            if args.length() < 4 {
                let msg = format!(
                    "Failed to execute 'viewport' on '{iface_name}': 4 arguments required, but only {} present.",
                    args.length()
                );
                throw_type_error(scope, &msg);
                return;
            }
            let mut iv = [0i32; 4];
            for (i, out) in iv.iter_mut().enumerate() {
                let Some(n) = args.get(i as i32).to_int32(scope) else {
                    return;
                };
                *out = n.value();
            }
            let Some(xst) = gl_x_state(scope, global, st, b) else {
                return;
            };
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                return;
            }
            if iv[2] < 0 || iv[3] < 0 {
                let cur_err = get_prop(scope, xst, "err")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if cur_err == 0 {
                    let ev = v8::Integer::new(scope, 1281);
                    set_prop(scope, xst, "err", ev.into());
                }
                return;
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
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_gl_noop(_info: *const FunctionCallbackInfo) {}

// cb_gl_handle_creator data: class name string
unsafe extern "C" fn cb_gl_handle_creator(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cls = args.data().to_rust_string_lossy(scope);
    let o = gl_handle(scope, global, &cls);
    rv.set(o.into());
}

// cb_gl_ret data: [state_slot, kind_int]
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
unsafe extern "C" fn cb_gl_ret(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let kind = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        0 => rv.set(v8::Boolean::new(scope, true).into()),
        1 => rv.set(v8::Integer::new(scope, 0).into()),
        2 => rv.set(v8::null(scope).into()),
        3 => rv.set(v8::Array::new(scope, 0).into()),
        4 => rv.set(v8_str(scope, "").into()),
        5 => rv.set(v8::Integer::new(scope, 0x8CD5).into()),
        6 => rv.set(v8::Boolean::new(scope, false).into()),
        7 => {
            // getError
            let Some(st) = get_state(scope, slot_v) else {
                return;
            };
            let b = gl_base(scope, st, args.this().into());
            let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
                return;
            };
            if !wm_has(scope, cmap, b) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let Some(xst) = gl_x_state(scope, global, st, b) else {
                return;
            };
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                rv.set(v8::Integer::new(scope, 37442).into());
                return;
            }
            let e = get_prop(scope, xst, "err")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let zero = v8::Integer::new(scope, 0);
            set_prop(scope, xst, "err", zero.into());
            rv.set(v8::Integer::new(scope, e).into());
        }
        8 => {
            // isContextLost
            let Some(st) = get_state(scope, slot_v) else {
                return;
            };
            let b = gl_base(scope, st, args.this().into());
            let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
                return;
            };
            if !wm_has(scope, cmap, b) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let Some(xst) = gl_x_state(scope, global, st, b) else {
                return;
            };
            let lost = get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, lost).into());
        }
        9 => {
            // getContextAttributes
            let Some(st) = get_state(scope, slot_v) else {
                return;
            };
            let b = gl_base(scope, st, args.this().into());
            let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
                return;
            };
            if !wm_has(scope, cmap, b) {
                throw_type_error(scope, "Illegal invocation");
                return;
            }
            let a = st_obj(scope, st, ST_ATTRS)
                .and_then(|m| wm_get(scope, m, b))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let not_false = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> bool {
                if let Some(obj) = a {
                    if let Some(v) = get_prop(sc, obj, k) {
                        return !(v.is_boolean() && !v.boolean_value(sc));
                    }
                }
                true
            };
            let truthy = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> bool {
                if let Some(obj) = a {
                    if let Some(v) = get_prop(sc, obj, k) {
                        return v.boolean_value(sc);
                    }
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
            if let Some(st) = get_state(scope, slot_v) {
                if let Some(type_map) = st_obj(scope, st, ST_SH_TYPE) {
                    let ty = args.get(0).uint32_value(scope).unwrap_or(0x8B31);
                    let tv = v8::Integer::new_from_unsigned(scope, ty);
                    wm_set(scope, type_map, o.into(), tv.into());
                }
            }
            rv.set(o.into());
        }
        11 => {
            // getProgramParameter(program, pname)
            let pname = args.get(1).uint32_value(scope).unwrap_or(0);
            let out: Local<v8::Value> = match pname {
                0x8B80 => v8::Boolean::new(scope, false).into(),
                0x8B82 | 0x8B83 | 0x91B1 => v8::Boolean::new(scope, true).into(),
                0x8B85 | 0x8B86 | 0x8B89 | 0x8A36 | 0x8C83 => v8::Integer::new(scope, 0).into(),
                0x8C7F => v8::Integer::new(scope, 0x8C8D).into(),
                _ => v8::null(scope).into(),
            };
            rv.set(out);
        }
        12 => {
            // getShaderParameter(shader, pname)
            let pname = args.get(1).uint32_value(scope).unwrap_or(0);
            let out: Local<v8::Value> = match pname {
                0x8B80 => v8::Boolean::new(scope, false).into(),
                0x8B81 | 0x91B1 => v8::Boolean::new(scope, true).into(),
                0x8B4F => {
                    let recorded = get_state(scope, slot_v)
                        .and_then(|st| st_obj(scope, st, ST_SH_TYPE))
                        .and_then(|tm| wm_get(scope, tm, args.get(0)))
                        .filter(|v| v.is_number());
                    recorded.unwrap_or_else(|| v8::Integer::new(scope, 0x8B31).into())
                }
                _ => v8::null(scope).into(),
            };
            rv.set(out);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_gl_canvas_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) = get_state(scope, args.data()) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(c) = wm_get(scope, cmap, b) {
        if !c.is_undefined() {
            rv.set(c);
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_gl_buf_width_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) = get_state(scope, args.data()) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(c) = wm_get(scope, cmap, b).and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
        if let Some(w) = get_prop(scope, c, "width") {
            rv.set(w);
            return;
        }
    }
    rv.set(v8::Integer::new(scope, 300).into());
}

unsafe extern "C" fn cb_gl_buf_height_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) = get_state(scope, args.data()) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(c) = wm_get(scope, cmap, b).and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
        if let Some(h) = get_prop(scope, c, "height") {
            rv.set(h);
            return;
        }
    }
    rv.set(v8::Integer::new(scope, 150).into());
}

unsafe extern "C" fn cb_gl_buf_format_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) = get_state(scope, args.data()) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    rv.set(v8::Integer::new(scope, 0x8058).into());
}

// data: [state_slot, prop_name]
unsafe extern "C" fn cb_gl_cs_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let name = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(st) = get_state(scope, slot_v) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(cs_map) = st_obj(scope, st, ST_COLOR_SPACE) {
        if let Some(cs_obj) =
            wm_get(scope, cs_map, b).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(v) = get_prop(scope, cs_obj, &name) {
                if v.boolean_value(scope) {
                    rv.set(v);
                    return;
                }
            }
        }
    }
    rv.set(v8_str(scope, "srgb").into());
}

unsafe extern "C" fn cb_gl_cs_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let name = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(st) = get_state(scope, slot_v) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let sv = args.get(0).to_rust_string_lossy(scope);
    if sv != "srgb" && sv != "display-p3" {
        return;
    }
    let Some(cs_map) = st_obj(scope, st, ST_COLOR_SPACE) else {
        return;
    };
    let cs_obj = match wm_get(scope, cs_map, b).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(o) => o,
        None => {
            let o = v8::Object::new(scope);
            wm_set(scope, cs_map, b, o.into());
            o
        }
    };
    let sv_js = v8_str(scope, &sv);
    set_prop(scope, cs_obj, &name, sv_js.into());
}

// data: [state_slot, iface_name]
unsafe extern "C" fn cb_gl_make_xr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let iface = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(st) = get_state(scope, slot_v) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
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
    let Some(xr_map) = st_obj(scope, st, ST_XR_PROMISE) else {
        return;
    };
    if let Some(pr) = wm_get(scope, xr_map, b) {
        if !pr.is_undefined() && !pr.is_null() {
            rv.set(pr);
            return;
        }
    }
    if let Some(pr_ctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(noop) = make_native_fn(scope, cb_gl_noop, "", 0, None) {
            if let Some(pr) = pr_ctor.new_instance(scope, &[noop.into()]) {
                wm_set(scope, xr_map, b, pr.into());
                rv.set(pr.into());
            }
        }
    }
}

// data: [state_slot, iface_name]
unsafe extern "C" fn cb_gl_tex_elem_sub(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let iface = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(st) = get_state(scope, slot_v) else {
        return;
    };
    let b = gl_base(scope, st, args.this().into());
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if !wm_has(scope, cmap, b) {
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
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                    .and_then(|o| get_prop(tc, o, "message"))
                    .map(|m| m.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                tc.reset();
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
}

fn def_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    getter: Local<v8::Function>,
    setter: Option<Local<v8::Function>>,
) {
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", getter.into());
    if let Some(sf) = setter {
        set_prop(scope, desc, "set", sf.into());
    }
    set_prop(scope, desc, "enumerable", tr.into());
    set_prop(scope, desc, "configurable", tr.into());
    let k = v8_str(scope, name);
    let _ = call_method(
        scope,
        obj_ctor,
        "defineProperty",
        &[proto.into(), k.into(), desc.into()],
    );
}

fn make_gl_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: Local<'_, v8::Value>,
    is_gl2: bool,
    op: i32,
    name: &str,
    len: i32,
) -> Option<Local<'s, v8::Function>> {
    let cfg = v8::Array::new(scope, 3);
    cfg.set_index(scope, 0, slot);
    let b = v8::Boolean::new(scope, is_gl2);
    let ov = v8::Integer::new(scope, op);
    cfg.set_index(scope, 1, b.into());
    cfg.set_index(scope, 2, ov.into());
    let cslot = alloc_patch_slot(scope, global, cfg.into());
    make_native_fn(scope, cb_gl_method, name, len, Some(cslot))
}

fn make_gl_ret_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: Local<'_, v8::Value>,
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
    let kind = match m {
        "createShader" => Some(10),
        "getProgramParameter" => Some(11),
        "getShaderParameter" => Some(12),
        "getAttribLocation"
        | "getFramebufferAttachmentParameter"
        | "getRenderbufferParameter"
        | "getIndexedParameter"
        | "getSyncParameter"
        | "getVertexAttrib"
        | "getVertexAttribOffset" => Some(1),
        "getActiveUniform" | "getActiveAttrib" | "getUniform" | "getTransformFeedbackVarying" => {
            Some(2)
        }
        "getActiveUniforms" | "getInternalformatParameter" => Some(3),
        "getProgramInfoLog" | "getShaderInfoLog" => Some(4),
        "getFramebufferStatus" | "checkFramebufferStatus" => Some(5),
        "isBuffer"
        | "isFramebuffer"
        | "isProgram"
        | "isQuery"
        | "isRenderbuffer"
        | "isSampler"
        | "isShader"
        | "isSync"
        | "isTexture"
        | "isTransformFeedback"
        | "isVertexArray"
        | "isEnabled" => Some(6),
        "getError" => Some(7),
        "isContextLost" => Some(8),
        "getContextAttributes" => Some(9),
        _ => None,
    };
    if let Some(k) = kind {
        let cfg = v8::Array::new(scope, 2);
        cfg.set_index(scope, 0, slot);
        let kv = v8::Integer::new(scope, k);
        cfg.set_index(scope, 1, kv.into());
        let cslot = alloc_patch_slot(scope, global, cfg.into());
        return make_native_fn(scope, cb_gl_ret, m, 0, Some(cslot));
    }
    make_native_fn(scope, cb_gl_noop, m, 0, None)
}

pub fn install_webgl(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some((st, slot)) = alloc_webgl_state(scope, global) else {
        return;
    };

    type GlTarget = (
        &'static str,
        bool,
        &'static [(&'static str, i64)],
        &'static [&'static str],
    );
    let targets: [GlTarget; 2] = [
        ("WebGLRenderingContext", false, GL_CONSTS1, GL_METHODS1),
        ("WebGL2RenderingContext", true, GL_CONSTS2, GL_METHODS2),
    ];

    for (iface_name, is_gl2, consts, methods) in targets {
        let Some(glc) =
            get_prop(scope, global, iface_name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(proto) =
            get_prop(scope, glc, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };

        for &(k, val) in consts {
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

        if let Some(f) = make_gl_method(scope, global, slot, is_gl2, 0, "getParameter", 1) {
            set_prop(scope, proto, "getParameter", f.into());
        }
        if let Some(f) = make_gl_method(scope, global, slot, is_gl2, 1, "getExtension", 1) {
            set_prop(scope, proto, "getExtension", f.into());
        }
        if let Some(f) = make_gl_method(scope, global, slot, is_gl2, 2, "getSupportedExtensions", 0)
        {
            set_prop(scope, proto, "getSupportedExtensions", f.into());
        }
        if let Some(f) = make_gl_method(
            scope,
            global,
            slot,
            is_gl2,
            3,
            "getShaderPrecisionFormat",
            0,
        ) {
            set_prop(scope, proto, "getShaderPrecisionFormat", f.into());
        }
        if let Some(f) = make_native_fn(scope, cb_gl_noop, "bufferData", 0, None) {
            set_prop(scope, proto, "bufferData", f.into());
        }
        if let Some(f) = make_gl_method(scope, global, slot, is_gl2, 4, "readPixels", 7) {
            set_prop(scope, proto, "readPixels", f.into());
        }
        if let Some(f) = make_gl_method(scope, global, slot, is_gl2, 7, "viewport", 4) {
            set_prop(scope, proto, "viewport", f.into());
        }

        for &m in methods {
            let mk = v8_str(scope, m);
            if proto.has_own_property(scope, mk.into()).unwrap_or(false) {
                continue;
            }
            if let Some(f) = make_gl_ret_fn(scope, global, slot, m) {
                set_prop(scope, proto, m, f.into());
            }
        }

        if let Some(gf) = make_native_fn(scope, cb_gl_canvas_get, "", 0, Some(slot)) {
            def_accessor(scope, global, proto, "canvas", gf, None);
        }
        if let Some(gf) = make_native_fn(scope, cb_gl_buf_width_get, "", 0, Some(slot)) {
            def_accessor(scope, global, proto, "drawingBufferWidth", gf, None);
        }
        if let Some(gf) = make_native_fn(scope, cb_gl_buf_height_get, "", 0, Some(slot)) {
            def_accessor(scope, global, proto, "drawingBufferHeight", gf, None);
        }

        for cs_name in ["drawingBufferColorSpace", "unpackColorSpace"] {
            let cfg = v8::Array::new(scope, 2);
            cfg.set_index(scope, 0, slot);
            let ns = v8_str(scope, cs_name);
            cfg.set_index(scope, 1, ns.into());
            let cslot = alloc_patch_slot(scope, global, cfg.into());
            let gn = format!("get {cs_name}");
            let sn = format!("set {cs_name}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_gl_cs_get, &gn, 0, Some(cslot)),
                make_native_fn(scope, cb_gl_cs_set, &sn, 1, Some(cslot)),
            ) {
                def_accessor(scope, global, proto, cs_name, gf, Some(sf));
            }
        }

        {
            let cfg = v8::Array::new(scope, 2);
            cfg.set_index(scope, 0, slot);
            let is = v8_str(scope, iface_name);
            cfg.set_index(scope, 1, is.into());
            let cslot = alloc_patch_slot(scope, global, cfg.into());
            if let Some(f) =
                make_native_fn(scope, cb_gl_make_xr, "makeXRCompatible", 0, Some(cslot))
            {
                let k = v8_str(scope, "makeXRCompatible");
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
            if let Some(gf) = make_native_fn(scope, cb_gl_buf_format_get, "", 0, Some(slot)) {
                def_accessor(scope, global, proto, "drawingBufferFormat", gf, None);
            }
            if let Some(f) = make_native_fn(
                scope,
                cb_gl_tex_elem_sub,
                "texElementSubImage2D",
                5,
                Some(cslot),
            ) {
                let k = v8_str(scope, "texElementSubImage2D");
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }

        if let Some(f) = make_gl_method(scope, global, slot, is_gl2, 5, "shaderSource", 2) {
            let k = v8_str(scope, "shaderSource");
            let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
        if let Some(f) = make_gl_method(scope, global, slot, is_gl2, 6, "compileShader", 1) {
            let k = v8_str(scope, "compileShader");
            let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }

    install_webgl_ext_and_event(scope, global, slot);

    if let Some(attrs) = st_obj(scope, st, ST_ATTRS) {
        install_hidden_val(scope, global, "_glAttrs", attrs.into());
    }
    if let Some(base_of) = st_obj(scope, st, ST_BASE_OF) {
        install_hidden_val(scope, global, "_glBaseOf", base_of.into());
    }
    if let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) {
        install_hidden_val(scope, global, "_glCanvasMap", cmap.into());
    }
}
