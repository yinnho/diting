//! Native WebIDL WebGL extension state & handlers + `WebGLContextEvent` (Phase D1n-1).
//! Split partner of `webgl_d1n.rs` (replaces the extension half of `crates/diting_js/js/webgl.js`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::make_native_fn;
use super::v8_util::{
    as_arr, as_obj, idx_obj, priv_get, priv_get_obj, priv_get_val, priv_get_val_obj, priv_has_val,
    priv_set, priv_set_val, prop_bool, prop_fn, prop_i32, prop_obj, set_prop_bool, set_prop_i32,
    webidl_cb,
};
use super::value_families::{
    build_iface, call_method, is_instance_of_global, object_create, reflect_construct, seal_iface,
};
use v8::{Local, PropertyAttribute};

pub(super) const PRIV_GL_CANVAS: &[u8] = b"diting#gl_canvas";
pub(super) const PRIV_GL_ATTRS: &[u8] = b"diting#gl_attrs";
pub(super) const PRIV_GL_CS: &[u8] = b"diting#gl_cs";
pub(super) const PRIV_GL_XR: &[u8] = b"diting#gl_xr";
pub(super) const PRIV_GL_XST: &[u8] = b"diting#gl_xst";
pub(super) const PRIV_GL_SH_SRC: &[u8] = b"diting#gl_sh_src";
pub(super) const PRIV_GL_SH_COMP: &[u8] = b"diting#gl_sh_comp";
pub(super) const PRIV_GL_SH_TYPE: &[u8] = b"diting#gl_sh_type";
const PRIV_GL_VALL: &[u8] = b"diting#gl_vall";
const PRIV_GL_QALL: &[u8] = b"diting#gl_qall";
const PRIV_GL_VACT: &[u8] = b"diting#gl_vact";
const PRIV_GL_QACT: &[u8] = b"diting#gl_qact";
const PRIV_GL_CE_SM: &[u8] = b"diting#gl_ce_sm";
const PRIV_GL_OBJ_PROTOS: &[u8] = b"diting#gl_obj_protos";

crate::webidl::v8_util::ext_refs!(=>
    cb_gl_ext_call, cb_gl_lose_timer, cb_gl_restore_timer, cb_gl_ce_ctor,
    cb_gl_ce_status_message,
);

pub(super) fn new_global_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let ctor = prop_fn(scope, global, name)?;
    ctor.new_instance(scope, &[])
}

pub(super) fn gl_base<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(obj) = as_obj(this_val) {
        if let Some(unwrapped) = super::dispatch::unwrap_platform_proxy(scope, obj) {
            return unwrapped.into();
        }
    }
    this_val
}

pub(super) fn gl_x_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    base: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(existing) = priv_get_val_obj(scope, base, PRIV_GL_XST) {
        return Some(existing);
    }
    let s = v8::Object::new(scope);
    let zero = v8::Integer::new(scope, 0);
    let fls = v8::Boolean::new(scope, false);
    let nl = v8::null(scope);
    set_prop(scope, s, "err", zero.into());
    set_prop(scope, s, "lost", fls.into());
    set_prop(scope, s, "lostPrevented", fls.into());
    set_prop(scope, s, "restoring", fls.into());
    let clip_o = v8::Integer::new(scope, 36001);
    let clip_d = v8::Integer::new(scope, 37726);
    let poly_m = v8::Integer::new(scope, 6913);
    let prov = v8::Integer::new(scope, 36429);
    set_prop(scope, s, "clipO", clip_o.into());
    set_prop(scope, s, "clipD", clip_d.into());
    set_prop(scope, s, "polyMode", poly_m.into());
    set_prop(scope, s, "provoking", prov.into());
    set_prop(scope, s, "curQ", nl.into());
    if let Some(en) = new_global_instance(scope, global, "Set") {
        set_prop(scope, s, "en", en.into());
    }
    let v_tok = v8::Object::new(scope);
    let q_tok = v8::Object::new(scope);
    set_prop(scope, s, "vTok", v_tok.into());
    set_prop(scope, s, "qTok", q_tok.into());
    let (mut vp_w, mut vp_h) = (300i32, 150i32);
    if let Some(attrs) = priv_get_val_obj(scope, base, PRIV_GL_ATTRS) {
        if let Some(w) = prop_i32(scope, attrs, "_initVpW") {
            vp_w = w.clamp(0, 16384);
        }
        if let Some(h) = prop_i32(scope, attrs, "_initVpH") {
            vp_h = h.clamp(0, 16384);
        }
    } else if let Some(c) = priv_get_val_obj(scope, base, PRIV_GL_CANVAS) {
        if let Some(w) = prop_i32(scope, c, "width") {
            vp_w = w.clamp(0, 16384);
        }
        if let Some(h) = prop_i32(scope, c, "height") {
            vp_h = h.clamp(0, 16384);
        }
    }
    let vp_arr = v8::Array::new(scope, 4);
    let v0 = v8::Integer::new(scope, 0);
    let vw = v8::Integer::new(scope, vp_w);
    let vh = v8::Integer::new(scope, vp_h);
    vp_arr.set_index(scope, 0, v0.into());
    vp_arr.set_index(scope, 1, v0.into());
    vp_arr.set_index(scope, 2, vw.into());
    vp_arr.set_index(scope, 3, vh.into());
    set_prop(scope, s, "vp", vp_arr.into());
    priv_set_val(scope, base, PRIV_GL_XST, s.into());
    Some(s)
}

fn gl_obj_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    tag: &str,
) -> Option<Local<'s, v8::Object>> {
    let protos = match priv_get_obj(scope, global, PRIV_GL_OBJ_PROTOS) {
        Some(m) => m,
        None => {
            let m = v8::Object::new(scope);
            priv_set(scope, global, PRIV_GL_OBJ_PROTOS, m.into());
            m
        }
    };
    if let Some(existing) = prop_obj(scope, protos, tag) {
        return Some(existing);
    }
    let p = v8::Object::new(scope);
    let tk = v8_str(scope, tag);
    let tag_sym: Local<v8::Name> = v8::Symbol::get_to_string_tag(scope).into();
    let _ = p.define_own_property(
        scope,
        tag_sym,
        tk.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    if let Some(wgo) = prop_obj(scope, global, "WebGLObject") {
        if let Some(wgp) = prop_obj(scope, wgo, "prototype") {
            let _ = p.set_prototype(scope, wgp.into());
        }
    }
    set_prop(scope, protos, tag, p.into());
    Some(p)
}

fn gl_mint<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    tag: &str,
    priv_tag: &[u8],
) -> Option<Local<'s, v8::Object>> {
    let p = gl_obj_proto(scope, global, tag)?;
    let o = object_create(scope, p)?;
    let tv = v8::Boolean::new(scope, true);
    priv_set(scope, o, priv_tag, tv.into());
    Some(o)
}

fn glx_check_type(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
    priv_tag: &[u8],
    meth: &str,
    iface: &str,
    param: u32,
    tname: &str,
) -> bool {
    if !priv_has_val(scope, v, priv_tag) {
        let msg = format!(
            "Failed to execute '{meth}' on '{iface}': parameter {param} is not of type '{tname}'."
        );
        throw_type_error(scope, &msg);
        return false;
    }
    true
}

fn arr_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    a: Local<'_, v8::Object>,
    idx: u32,
) -> Local<'s, v8::Value> {
    a.get_index(scope, idx)
        .unwrap_or_else(|| v8::undefined(scope).into())
}

fn u32_arg(scope: &mut v8::PinScope<'_, '_>, a: Local<'_, v8::Object>, idx: u32) -> u32 {
    arr_arg(scope, a, idx).uint32_value(scope).unwrap_or(0)
}

fn set_err(scope: &mut v8::PinScope<'_, '_>, xst: Local<'_, v8::Object>, code: i32) {
    set_prop_i32(scope, xst, "err", code);
}

webidl_cb!(fn cb_gl_lose_timer(scope, global, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let Some(xst) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(canvas) = idx_obj(scope, pair, 1) else {
        return;
    };
    let Some(ce_ctor) = prop_fn(scope, global, "WebGLContextEvent") else {
        return;
    };
    let init = v8::Object::new(scope);
    set_prop_bool(scope, init, "cancelable", true);
    let etype = v8_str(scope, "webglcontextlost");
    let Some(ev) = ce_ctor.new_instance(scope, &[etype.into(), init.into()]) else {
        return;
    };
    let _ = call_method(scope, canvas, "dispatchEvent", &[ev.into()]);
    if prop_bool(scope, ev, "defaultPrevented") {
        set_prop_bool(scope, xst, "lostPrevented", true);
    }
});

webidl_cb!(fn cb_gl_restore_timer(scope, global, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let Some(xst) = idx_obj(scope, pair, 0) else {
        return;
    };
    let fls = v8::Boolean::new(scope, false);
    let zero = v8::Integer::new(scope, 0);
    let nl = v8::null(scope);
    set_prop(scope, xst, "lost", fls.into());
    set_prop(scope, xst, "restoring", fls.into());
    set_prop(scope, xst, "lostPrevented", fls.into());
    set_prop(scope, xst, "err", zero.into());
    set_prop(scope, xst, "curQ", nl.into());
    let clip_o = v8::Integer::new(scope, 36001);
    let clip_d = v8::Integer::new(scope, 37726);
    let poly_m = v8::Integer::new(scope, 6913);
    let prov = v8::Integer::new(scope, 36429);
    set_prop(scope, xst, "clipO", clip_o.into());
    set_prop(scope, xst, "clipD", clip_d.into());
    set_prop(scope, xst, "polyMode", poly_m.into());
    set_prop(scope, xst, "provoking", prov.into());
    if let Some(en) = new_global_instance(scope, global, "Set") {
        set_prop(scope, xst, "en", en.into());
    }
    let v_tok = v8::Object::new(scope);
    let q_tok = v8::Object::new(scope);
    set_prop(scope, xst, "vTok", v_tok.into());
    set_prop(scope, xst, "qTok", q_tok.into());
    if let Some(canvas) = idx_obj(scope, pair, 1) {
        if let Some(ce_ctor) = prop_fn(scope, global, "WebGLContextEvent") {
            let etype = v8_str(scope, "webglcontextrestored");
            if let Some(ev) = ce_ctor.new_instance(scope, &[etype.into()]) {
                let _ = call_method(scope, canvas, "dispatchEvent", &[ev.into()]);
            }
        }
    }
});

webidl_cb!(fn cb_gl_ext_call(scope, global, args, mut rv) {
    let iface = args.get(0).to_rust_string_lossy(scope);
    let meth = args.get(1).to_rust_string_lossy(scope);
    let nreq = args.get(2).int32_value(scope).unwrap_or(0);
    let recv = args.get(3);
    let a_val = args.get(4);
    let Some(a_obj) = as_obj(a_val) else {
        return;
    };
    let a_len = prop_i32(scope, a_obj, "length").unwrap_or(0);
    if a_len < nreq {
        let plural = if nreq > 1 { "s" } else { "" };
        let msg = format!(
            "Failed to execute '{meth}' on '{iface}': {nreq} argument{plural} required, but only {a_len} present."
        );
        throw_type_error(scope, &msg);
        return;
    }
    let Some(base) = call_global(scope, global, "__diting_glExtBaseOf", &[recv]) else {
        return;
    };
    if base.is_null() || !priv_has_val(scope, base, PRIV_GL_CANVAS) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let Some(xst) = gl_x_state(scope, global, base) else {
        return;
    };
    let key = format!("{iface}.{meth}");
    match key.as_str() {
        "OESVertexArrayObject.createVertexArrayOES" => {
            if prop_bool(scope, xst, "lost") {
                rv.set(v8::null(scope).into());
                return;
            }
            if let Some(o) = gl_mint(scope, global, "WebGLVertexArrayObjectOES", PRIV_GL_VALL) {
                rv.set(o.into());
            }
        }
        "OESVertexArrayObject.bindVertexArrayOES" => {
            let v = arr_arg(scope, a_obj, 0);
            if v.is_null() || v.is_undefined() {
                return;
            }
            if !glx_check_type(
                scope,
                v,
                PRIV_GL_VALL,
                "bindVertexArrayOES",
                "OESVertexArrayObject",
                1,
                "WebGLVertexArrayObjectOES",
            ) {
                return;
            }
            if let Some(v_tok) = get_prop(scope, xst, "vTok") {
                priv_set_val(scope, v, PRIV_GL_VACT, v_tok);
            }
        }
        "OESVertexArrayObject.deleteVertexArrayOES" => {
            let v = arr_arg(scope, a_obj, 0);
            if v.is_null() || v.is_undefined() {
                return;
            }
            if !glx_check_type(
                scope,
                v,
                PRIV_GL_VALL,
                "deleteVertexArrayOES",
                "OESVertexArrayObject",
                1,
                "WebGLVertexArrayObjectOES",
            ) {
                return;
            }
            let undef = v8::undefined(scope);
            priv_set_val(scope, v, PRIV_GL_VACT, undef.into());
        }
        "OESVertexArrayObject.isVertexArrayOES" => {
            let v = arr_arg(scope, a_obj, 0);
            if v.is_null() || v.is_undefined() {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            if !glx_check_type(
                scope,
                v,
                PRIV_GL_VALL,
                "isVertexArrayOES",
                "OESVertexArrayObject",
                1,
                "WebGLVertexArrayObjectOES",
            ) {
                return;
            }
            let has = get_prop(scope, xst, "vTok")
                .zip(priv_get_val(scope, v, PRIV_GL_VACT))
                .is_some_and(|(tok, cur)| cur.strict_equals(tok));
            rv.set(v8::Boolean::new(scope, has).into());
        }
        "EXTDisjointTimerQuery.createQueryEXT" => {
            if prop_bool(scope, xst, "lost") {
                rv.set(v8::null(scope).into());
                return;
            }
            if let Some(o) = gl_mint(scope, global, "WebGLTimerQueryEXT", PRIV_GL_QALL) {
                rv.set(o.into());
            }
        }
        "EXTDisjointTimerQuery.beginQueryEXT" => {
            let q = arr_arg(scope, a_obj, 1);
            if !glx_check_type(
                scope,
                q,
                PRIV_GL_QALL,
                "beginQueryEXT",
                "EXTDisjointTimerQuery",
                2,
                "WebGLTimerQueryEXT",
            ) {
                return;
            }
            if u32_arg(scope, a_obj, 0) != 35007 {
                set_err(scope, xst, 1280);
                return;
            }
            let has_cur = get_prop(scope, xst, "curQ")
                .map(|v| !v.is_null() && !v.is_undefined())
                .unwrap_or(false);
            if has_cur {
                set_err(scope, xst, 1282);
                return;
            }
            set_prop(scope, xst, "curQ", q);
            if let Some(q_tok) = get_prop(scope, xst, "qTok") {
                priv_set_val(scope, q, PRIV_GL_QACT, q_tok);
            }
        }
        "EXTDisjointTimerQuery.endQueryEXT" => {
            if u32_arg(scope, a_obj, 0) != 35007 {
                set_err(scope, xst, 1280);
                return;
            }
            let has_cur = get_prop(scope, xst, "curQ")
                .map(|v| !v.is_null() && !v.is_undefined())
                .unwrap_or(false);
            if !has_cur {
                set_err(scope, xst, 1282);
                return;
            }
            let nl = v8::null(scope);
            set_prop(scope, xst, "curQ", nl.into());
        }
        "EXTDisjointTimerQuery.getQueryEXT" => {
            let t = u32_arg(scope, a_obj, 0);
            let p = u32_arg(scope, a_obj, 1);
            if t == 35007 {
                if p == 34917 {
                    let cur =
                        get_prop(scope, xst, "curQ").unwrap_or_else(|| v8::null(scope).into());
                    rv.set(if cur.is_undefined() {
                        v8::null(scope).into()
                    } else {
                        cur
                    });
                } else if p == 34916 {
                    rv.set(v8::Integer::new(scope, 64).into());
                } else {
                    rv.set(v8::null(scope).into());
                }
            } else if t == 36392 {
                if p == 34916 {
                    rv.set(v8::Integer::new(scope, 0).into());
                } else {
                    rv.set(v8::null(scope).into());
                }
            } else {
                rv.set(v8::null(scope).into());
            }
        }
        "EXTDisjointTimerQuery.getQueryObjectEXT" => {
            let q = arr_arg(scope, a_obj, 0);
            if !glx_check_type(
                scope,
                q,
                PRIV_GL_QALL,
                "getQueryObjectEXT",
                "EXTDisjointTimerQuery",
                1,
                "WebGLTimerQueryEXT",
            ) {
                return;
            }
            let p = u32_arg(scope, a_obj, 1);
            if p == 34919 {
                rv.set(v8::Boolean::new(scope, false).into());
            } else if p == 34918 {
                rv.set(v8::Integer::new(scope, 0).into());
            } else {
                set_err(scope, xst, 1280);
                rv.set(v8::null(scope).into());
            }
        }
        "EXTDisjointTimerQuery.queryCounterEXT" => {
            let q = arr_arg(scope, a_obj, 0);
            if !glx_check_type(
                scope,
                q,
                PRIV_GL_QALL,
                "queryCounterEXT",
                "EXTDisjointTimerQuery",
                1,
                "WebGLTimerQueryEXT",
            ) {
                return;
            }
            if u32_arg(scope, a_obj, 1) != 36392 {
                set_err(scope, xst, 1280);
                return;
            }
            if let Some(q_tok) = get_prop(scope, xst, "qTok") {
                priv_set_val(scope, q, PRIV_GL_QACT, q_tok);
            }
        }
        "EXTDisjointTimerQuery.isQueryEXT" => {
            let q = arr_arg(scope, a_obj, 0);
            if q.is_null() || q.is_undefined() {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            if !glx_check_type(
                scope,
                q,
                PRIV_GL_QALL,
                "isQueryEXT",
                "EXTDisjointTimerQuery",
                1,
                "WebGLTimerQueryEXT",
            ) {
                return;
            }
            let has = get_prop(scope, xst, "qTok")
                .zip(priv_get_val(scope, q, PRIV_GL_QACT))
                .is_some_and(|(tok, cur)| cur.strict_equals(tok));
            rv.set(v8::Boolean::new(scope, has).into());
        }
        "EXTDisjointTimerQuery.deleteQueryEXT" => {
            let q = arr_arg(scope, a_obj, 0);
            if q.is_null() || q.is_undefined() {
                return;
            }
            if !glx_check_type(
                scope,
                q,
                PRIV_GL_QALL,
                "deleteQueryEXT",
                "EXTDisjointTimerQuery",
                1,
                "WebGLTimerQueryEXT",
            ) {
                return;
            }
            let undef = v8::undefined(scope);
            priv_set_val(scope, q, PRIV_GL_QACT, undef.into());
            if let Some(cur) = get_prop(scope, xst, "curQ") {
                if cur.strict_equals(q) {
                    let nl = v8::null(scope);
                    set_prop(scope, xst, "curQ", nl.into());
                }
            }
        }
        "EXTDisjointTimerQueryWebGL2.queryCounterEXT" => {
            let q = arr_arg(scope, a_obj, 0);
            if !is_instance_of_global(scope, global, q, "WebGLQuery") {
                throw_type_error(
                    scope,
                    "Failed to execute 'queryCounterEXT' on 'EXTDisjointTimerQueryWebGL2': parameter 1 is not of type 'WebGLQuery'.",
                );
                return;
            }
            if u32_arg(scope, a_obj, 1) != 36392 {
                set_err(scope, xst, 1280);
            }
        }
        "WebGLDebugShaders.getTranslatedShaderSource" => {
            let s = arr_arg(scope, a_obj, 0);
            if !is_instance_of_global(scope, global, s, "WebGLShader") {
                throw_type_error(
                    scope,
                    "Failed to execute 'getTranslatedShaderSource' on 'WebGLDebugShaders': parameter 1 is not of type 'WebGLShader'.",
                );
                return;
            }
            if priv_has_val(scope, s, PRIV_GL_SH_COMP) {
                if let Some(v) = priv_get_val(scope, s, PRIV_GL_SH_SRC) {
                    if !v.is_null() {
                        rv.set(v);
                        return;
                    }
                }
            }
            rv.set(v8_str(scope, "").into());
        }
        "WebGLCompressedTextureASTC.getSupportedProfiles" => {
            let arr = v8::Array::new(scope, 2);
            let s0 = v8_str(scope, "ldr");
            let s1 = v8_str(scope, "hdr");
            arr.set_index(scope, 0, s0.into());
            arr.set_index(scope, 1, s1.into());
            rv.set(arr.into());
        }
        "ANGLEInstancedArrays.drawArraysInstancedANGLE"
        | "ANGLEInstancedArrays.drawElementsInstancedANGLE"
        | "WebGLMultiDraw.multiDrawArraysWEBGL"
        | "WebGLMultiDraw.multiDrawArraysInstancedWEBGL"
        | "WebGLMultiDraw.multiDrawElementsWEBGL"
        | "WebGLMultiDraw.multiDrawElementsInstancedWEBGL" => {
            set_err(scope, xst, 1282);
        }
        "ANGLEInstancedArrays.vertexAttribDivisorANGLE" => {
            if u32_arg(scope, a_obj, 0) >= 16 {
                set_err(scope, xst, 1281);
            }
        }
        "WebGLDrawBuffers.drawBuffersWEBGL" => {
            let bufs = arr_arg(scope, a_obj, 0);
            let is_iter = if let Some(bo) = as_obj(bufs) {
                let iter_sym: Local<v8::Name> = v8::Symbol::get_iterator(scope).into();
                bo.get(scope, iter_sym.into())
                    .map(|v| v.is_function())
                    .unwrap_or(false)
            } else {
                false
            };
            if bufs.is_null() || !bufs.is_object() || !is_iter {
                throw_type_error(
                    scope,
                    "Failed to execute 'drawBuffersWEBGL' on 'WebGLDrawBuffers': The provided value cannot be converted to a sequence.",
                );
                return;
            }
            let Some(items) = super::blob_form_d1e::collect_iterable(scope, bufs) else {
                return;
            };
            let len = items.len();
            if len == 0 {
                set_err(scope, xst, 1282);
                return;
            }
            if len > 1 {
                set_err(scope, xst, 1280);
                return;
            }
            let e = items[0].uint32_value(scope).unwrap_or(0);
            if e != 1029 && e != 0 {
                set_err(scope, xst, 1282);
            }
        }
        "OESDrawBuffersIndexed.blendFunciOES"
        | "OESDrawBuffersIndexed.blendFuncSeparateiOES"
        | "OESDrawBuffersIndexed.blendEquationiOES"
        | "OESDrawBuffersIndexed.blendEquationSeparateiOES"
        | "OESDrawBuffersIndexed.colorMaskiOES" => {
            if u32_arg(scope, a_obj, 0) >= 8 {
                set_err(scope, xst, 1281);
            }
        }
        "OESDrawBuffersIndexed.enableiOES" | "OESDrawBuffersIndexed.disableiOES" => {
            if u32_arg(scope, a_obj, 0) != 3042 {
                set_err(scope, xst, 1280);
                return;
            }
            if u32_arg(scope, a_obj, 1) >= 8 {
                set_err(scope, xst, 1281);
            }
        }
        "EXTClipControl.clipControlEXT" => {
            let o = u32_arg(scope, a_obj, 0);
            let d = u32_arg(scope, a_obj, 1);
            if o != 36001 && o != 36002 {
                set_err(scope, xst, 1280);
                return;
            }
            if d != 37726 && d != 37727 {
                set_err(scope, xst, 1280);
                return;
            }
            let ov = v8::Integer::new_from_unsigned(scope, o);
            let dv = v8::Integer::new_from_unsigned(scope, d);
            set_prop(scope, xst, "clipO", ov.into());
            set_prop(scope, xst, "clipD", dv.into());
        }
        "WebGLPolygonMode.polygonModeWEBGL" => {
            let f = u32_arg(scope, a_obj, 0);
            let m = u32_arg(scope, a_obj, 1);
            if f != 1032 || (m != 6913 && m != 6914) {
                set_err(scope, xst, 1280);
                return;
            }
            let mv = v8::Integer::new_from_unsigned(scope, m);
            set_prop(scope, xst, "polyMode", mv.into());
        }
        "WebGLProvokingVertex.provokingVertexWEBGL" => {
            let c = u32_arg(scope, a_obj, 0);
            if c != 36429 && c != 36430 {
                set_err(scope, xst, 1280);
                return;
            }
            let cv = v8::Integer::new_from_unsigned(scope, c);
            set_prop(scope, xst, "provoking", cv.into());
        }
        "WebGLLoseContext.loseContext" => {
            if prop_bool(scope, xst, "lost") {
                return;
            }
            let tr = v8::Boolean::new(scope, true);
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, xst, "lost", tr.into());
            set_prop(scope, xst, "lostPrevented", fl.into());
            if let Some(c) = priv_get_val(scope, base, PRIV_GL_CANVAS) {
                if !c.is_null() {
                    let pair = v8::Array::new(scope, 2);
                    pair.set_index(scope, 0, xst.into());
                    pair.set_index(scope, 1, c);
                    if let Some(cb) =
                        make_native_fn(scope, cb_gl_lose_timer, "", 0, Some(pair.into()))
                    {
                        let z = v8::Integer::new(scope, 0);
                        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                    }
                }
            }
        }
        "WebGLLoseContext.restoreContext" => {
            let lost = prop_bool(scope, xst, "lost");
            let restoring = prop_bool(scope, xst, "restoring");
            let prevented = prop_bool(scope, xst, "lostPrevented");
            if !lost || restoring || !prevented {
                return;
            }
            set_prop_bool(scope, xst, "restoring", true);
            let c = priv_get_val(scope, base, PRIV_GL_CANVAS)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, xst.into());
            pair.set_index(scope, 1, c);
            if let Some(cb) = make_native_fn(scope, cb_gl_restore_timer, "", 0, Some(pair.into())) {
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
            }
        }
        _ => {}
    }
});

webidl_cb!(fn cb_gl_ce_ctor(scope, global, args, mut rv) {
    if args.new_target().is_undefined() {
        throw_type_error(
            scope,
            "Failed to construct 'WebGLContextEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let type_v = args.get(0);
    let init_v = args.get(1);
    let init_obj = if init_v.is_object() {
        init_v
    } else {
        v8::Object::new(scope).into()
    };
    let Some(ev) = reflect_construct(
        scope,
        global,
        "Event",
        &[type_v, init_obj],
        args.new_target(),
    ) else {
        return;
    };
    let sm = if let Some(io) = as_obj(init_v) {
        if let Some(sv) = get_prop(scope, io, "statusMessage") {
            if !sv.is_undefined() && !sv.is_null() {
                sv.to_rust_string_lossy(scope)
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let sv = v8_str(scope, &sm);
    priv_set_val(scope, ev, PRIV_GL_CE_SM, sv.into());
    rv.set(ev);
});

webidl_cb!(fn cb_gl_ce_status_message(scope, args, mut rv) {
    if let Some(v) = priv_get(scope, args.this(), PRIV_GL_CE_SM) {
        rv.set(v);
        return;
    }
    rv.set(v8_str(scope, "").into());
});

pub(super) fn install_webgl_ext_and_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(ext_fn) = make_native_fn(scope, cb_gl_ext_call, "", 5, None) {
        let k = v8_str(scope, "__diting_glExtCall");
        let _ = global.define_own_property(
            scope,
            k.into(),
            ext_fn.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }

    if let Some((ctor_obj, proto)) =
        build_iface(scope, global, "WebGLContextEvent", 1, cb_gl_ce_ctor, None)
    {
        if let Some(getter) =
            make_native_fn(scope, cb_gl_ce_status_message, "statusMessage", 0, None)
        {
            let desc = v8::Object::new(scope);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", getter.into());
            set_prop(scope, desc, "enumerable", tr.into());
            set_prop(scope, desc, "configurable", tr.into());
            if let Some(obj_ctor) = prop_obj(scope, global, "Object") {
                let sk = v8_str(scope, "statusMessage");
                let _ = call_method(
                    scope,
                    obj_ctor,
                    "defineProperty",
                    &[proto.into(), sk.into(), desc.into()],
                );
            }
        }
        seal_iface(scope, ctor_obj, proto);
    }

    if let Some(wgo) = prop_obj(scope, global, "WebGLObject") {
        if let Some(wgp) = prop_obj(scope, wgo, "prototype") {
            let tag_sym: Local<v8::Name> = v8::Symbol::get_to_string_tag(scope).into();
            let tv = v8_str(scope, "WebGLObject");
            let _ =
                wgp.define_own_property(scope, tag_sym, tv.into(), PropertyAttribute::DONT_ENUM);
        }
    }
}
