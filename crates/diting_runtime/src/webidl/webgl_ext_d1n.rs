//! Native WebIDL WebGL extension state & handlers + `WebGLContextEvent` (Phase D1n-1).
//! Split partner of `webgl_d1n.rs` (replaces the extension half of `crates/diting_js/js/webgl.js`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{
    build_iface, call_method, is_instance_of_global, object_create, reflect_construct, seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

// Indices into the shared WebGL state array stored in a patch slot:
pub(super) const ST_CANVAS_MAP: u32 = 0;
pub(super) const ST_BASE_OF: u32 = 1;
pub(super) const ST_COLOR_SPACE: u32 = 2;
pub(super) const ST_ATTRS: u32 = 3;
pub(super) const ST_XR_PROMISE: u32 = 4;
pub(super) const ST_XST: u32 = 5;
pub(super) const ST_GLX_VALL: u32 = 6;
pub(super) const ST_GLX_QALL: u32 = 7;
pub(super) const ST_SH_SRC: u32 = 8;
pub(super) const ST_SH_COMPILED: u32 = 9;
pub(super) const ST_OBJ_PROTOS: u32 = 10;
pub(super) const ST_CE_SM: u32 = 11;
pub(super) const ST_SH_TYPE: u32 = 12;

pub(crate) fn webgl_ext_d1n_external_refs() -> [RawCb; 5] {
    [
        cb_gl_ext_call,
        cb_gl_lose_timer,
        cb_gl_restore_timer,
        cb_gl_ce_ctor,
        cb_gl_ce_status_message,
    ]
}

pub(super) fn get_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let v = read_patch_slot(scope, slot_val)?;
    Local::<v8::Array>::try_from(v).ok()
}

pub(super) fn st_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    let v = st.get_index(scope, idx)?;
    Local::<v8::Object>::try_from(v).ok()
}

pub(super) fn new_global_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let ctor =
        get_prop(scope, global, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    ctor.new_instance(scope, &[])
}

pub(super) fn wm_has(
    scope: &mut v8::PinScope<'_, '_>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let res = call_method(tc, wm, "has", &[key]);
    if tc.has_caught() {
        tc.reset();
        return false;
    }
    res.map(|v| v.boolean_value(tc)).unwrap_or(false)
}

pub(super) fn ws_add(
    scope: &mut v8::PinScope<'_, '_>,
    ws: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, ws, "add", &[key]);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn ws_delete(
    scope: &mut v8::PinScope<'_, '_>,
    ws: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, ws, "delete", &[key]);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn gl_base<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    this_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(base_of) = st_obj(scope, st, ST_BASE_OF) {
        if let Some(b) = wm_get(scope, base_of, this_val) {
            if !b.is_undefined() && !b.is_null() {
                return b;
            }
        }
    }
    this_val
}

pub(super) fn gl_x_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    base: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let xst = st_obj(scope, st, ST_XST)?;
    if let Some(existing) = wm_get(scope, xst, base) {
        if let Ok(obj) = Local::<v8::Object>::try_from(existing) {
            return Some(obj);
        }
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
    if let Some(va) = new_global_instance(scope, global, "WeakSet") {
        set_prop(scope, s, "vAct", va.into());
    }
    if let Some(qa) = new_global_instance(scope, global, "WeakSet") {
        set_prop(scope, s, "qAct", qa.into());
    }
    let (mut vp_w, mut vp_h) = (300i32, 150i32);
    if let Some(attrs) = st_obj(scope, st, ST_ATTRS)
        .and_then(|m| wm_get(scope, m, base))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(w) = get_prop(scope, attrs, "_initVpW").and_then(|v| v.int32_value(scope)) {
            vp_w = w.clamp(0, 16384);
        }
        if let Some(h) = get_prop(scope, attrs, "_initVpH").and_then(|v| v.int32_value(scope)) {
            vp_h = h.clamp(0, 16384);
        }
    } else if let Some(c) = st_obj(scope, st, ST_CANVAS_MAP)
        .and_then(|m| wm_get(scope, m, base))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(w) = get_prop(scope, c, "width").and_then(|v| v.int32_value(scope)) {
            vp_w = w.clamp(0, 16384);
        }
        if let Some(h) = get_prop(scope, c, "height").and_then(|v| v.int32_value(scope)) {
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
    wm_set(scope, xst, base, s.into());
    Some(s)
}

fn gl_obj_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    tag: &str,
) -> Option<Local<'s, v8::Object>> {
    let protos = st_obj(scope, st, ST_OBJ_PROTOS)?;
    let tk = v8_str(scope, tag);
    if let Some(existing) = call_method(scope, protos, "get", &[tk.into()]) {
        if let Ok(obj) = Local::<v8::Object>::try_from(existing) {
            return Some(obj);
        }
    }
    let p = v8::Object::new(scope);
    let tag_sym: Local<v8::Name> = v8::Symbol::get_to_string_tag(scope).into();
    let _ = p.define_own_property(
        scope,
        tag_sym,
        tk.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    if let Some(wgo) =
        get_prop(scope, global, "WebGLObject").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(wgp) =
            get_prop(scope, wgo, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = p.set_prototype(scope, wgp.into());
        }
    }
    let _ = call_method(scope, protos, "set", &[tk.into(), p.into()]);
    Some(p)
}

fn gl_mint<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    tag: &str,
    ws_idx: u32,
) -> Option<Local<'s, v8::Object>> {
    let p = gl_obj_proto(scope, global, st, tag)?;
    let o = object_create(scope, p)?;
    if let Some(ws) = st_obj(scope, st, ws_idx) {
        ws_add(scope, ws, o.into());
    }
    Some(o)
}

fn glx_check_type(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
    ws: Local<'_, v8::Object>,
    meth: &str,
    iface: &str,
    param: u32,
    tname: &str,
) -> bool {
    if v.is_null() || v.is_undefined() || !v.is_object() || !wm_has(scope, ws, v) {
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
    let v = v8::Integer::new(scope, code);
    set_prop(scope, xst, "err", v.into());
}

unsafe extern "C" fn cb_gl_lose_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(xst) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(canvas) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ce_ctor) = get_prop(scope, global, "WebGLContextEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, init, "cancelable", tr.into());
    let etype = v8_str(scope, "webglcontextlost");
    let Some(ev) = ce_ctor.new_instance(scope, &[etype.into(), init.into()]) else {
        return;
    };
    let _ = call_method(scope, canvas, "dispatchEvent", &[ev.into()]);
    if get_prop(scope, ev, "defaultPrevented")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, xst, "lostPrevented", t.into());
    }
}

unsafe extern "C" fn cb_gl_restore_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(xst) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    if let Some(va) = new_global_instance(scope, global, "WeakSet") {
        set_prop(scope, xst, "vAct", va.into());
    }
    if let Some(qa) = new_global_instance(scope, global, "WeakSet") {
        set_prop(scope, xst, "qAct", qa.into());
    }
    if let Some(canvas) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ce_ctor) = get_prop(scope, global, "WebGLContextEvent")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let etype = v8_str(scope, "webglcontextrestored");
            if let Some(ev) = ce_ctor.new_instance(scope, &[etype.into()]) {
                let _ = call_method(scope, canvas, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

unsafe extern "C" fn cb_gl_ext_call(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = get_state(scope, args.data()) else {
        return;
    };
    let iface = args.get(0).to_rust_string_lossy(scope);
    let meth = args.get(1).to_rust_string_lossy(scope);
    let nreq = args.get(2).int32_value(scope).unwrap_or(0);
    let recv = args.get(3);
    let a_val = args.get(4);
    let Ok(a_obj) = Local::<v8::Object>::try_from(a_val) else {
        return;
    };
    let a_len = get_prop(scope, a_obj, "length")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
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
    let Some(cmap) = st_obj(scope, st, ST_CANVAS_MAP) else {
        return;
    };
    if base.is_null() || !wm_has(scope, cmap, base) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let Some(xst) = gl_x_state(scope, global, st, base) else {
        return;
    };
    let key = format!("{iface}.{meth}");
    match key.as_str() {
        "OESVertexArrayObject.createVertexArrayOES" => {
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                rv.set(v8::null(scope).into());
                return;
            }
            if let Some(o) = gl_mint(scope, global, st, "WebGLVertexArrayObjectOES", ST_GLX_VALL) {
                rv.set(o.into());
            }
        }
        "OESVertexArrayObject.bindVertexArrayOES" => {
            let v = arr_arg(scope, a_obj, 0);
            if v.is_null() || v.is_undefined() {
                return;
            }
            let Some(vall) = st_obj(scope, st, ST_GLX_VALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                v,
                vall,
                "bindVertexArrayOES",
                "OESVertexArrayObject",
                1,
                "WebGLVertexArrayObjectOES",
            ) {
                return;
            }
            if let Some(vact) =
                get_prop(scope, xst, "vAct").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                ws_add(scope, vact, v);
            }
        }
        "OESVertexArrayObject.deleteVertexArrayOES" => {
            let v = arr_arg(scope, a_obj, 0);
            if v.is_null() || v.is_undefined() {
                return;
            }
            let Some(vall) = st_obj(scope, st, ST_GLX_VALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                v,
                vall,
                "deleteVertexArrayOES",
                "OESVertexArrayObject",
                1,
                "WebGLVertexArrayObjectOES",
            ) {
                return;
            }
            if let Some(vact) =
                get_prop(scope, xst, "vAct").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                ws_delete(scope, vact, v);
            }
        }
        "OESVertexArrayObject.isVertexArrayOES" => {
            let v = arr_arg(scope, a_obj, 0);
            if v.is_null() || v.is_undefined() {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            let Some(vall) = st_obj(scope, st, ST_GLX_VALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                v,
                vall,
                "isVertexArrayOES",
                "OESVertexArrayObject",
                1,
                "WebGLVertexArrayObjectOES",
            ) {
                return;
            }
            let has = get_prop(scope, xst, "vAct")
                .and_then(|o| Local::<v8::Object>::try_from(o).ok())
                .map(|vact| wm_has(scope, vact, v))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, has).into());
        }
        "EXTDisjointTimerQuery.createQueryEXT" => {
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                rv.set(v8::null(scope).into());
                return;
            }
            if let Some(o) = gl_mint(scope, global, st, "WebGLTimerQueryEXT", ST_GLX_QALL) {
                rv.set(o.into());
            }
        }
        "EXTDisjointTimerQuery.beginQueryEXT" => {
            let q = arr_arg(scope, a_obj, 1);
            let Some(qall) = st_obj(scope, st, ST_GLX_QALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                q,
                qall,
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
            if let Some(qact) =
                get_prop(scope, xst, "qAct").and_then(|o| Local::<v8::Object>::try_from(o).ok())
            {
                ws_add(scope, qact, q);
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
            let Some(qall) = st_obj(scope, st, ST_GLX_QALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                q,
                qall,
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
            let Some(qall) = st_obj(scope, st, ST_GLX_QALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                q,
                qall,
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
            if let Some(qact) =
                get_prop(scope, xst, "qAct").and_then(|o| Local::<v8::Object>::try_from(o).ok())
            {
                ws_add(scope, qact, q);
            }
        }
        "EXTDisjointTimerQuery.isQueryEXT" => {
            let q = arr_arg(scope, a_obj, 0);
            if q.is_null() || q.is_undefined() {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            let Some(qall) = st_obj(scope, st, ST_GLX_QALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                q,
                qall,
                "isQueryEXT",
                "EXTDisjointTimerQuery",
                1,
                "WebGLTimerQueryEXT",
            ) {
                return;
            }
            let has = get_prop(scope, xst, "qAct")
                .and_then(|o| Local::<v8::Object>::try_from(o).ok())
                .map(|qact| wm_has(scope, qact, q))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, has).into());
        }
        "EXTDisjointTimerQuery.deleteQueryEXT" => {
            let q = arr_arg(scope, a_obj, 0);
            if q.is_null() || q.is_undefined() {
                return;
            }
            let Some(qall) = st_obj(scope, st, ST_GLX_QALL) else {
                return;
            };
            if !glx_check_type(
                scope,
                q,
                qall,
                "deleteQueryEXT",
                "EXTDisjointTimerQuery",
                1,
                "WebGLTimerQueryEXT",
            ) {
                return;
            }
            if let Some(qact) =
                get_prop(scope, xst, "qAct").and_then(|o| Local::<v8::Object>::try_from(o).ok())
            {
                ws_delete(scope, qact, q);
            }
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
            let compiled = st_obj(scope, st, ST_SH_COMPILED)
                .map(|ws| wm_has(scope, ws, s))
                .unwrap_or(false);
            if compiled {
                if let Some(src_map) = st_obj(scope, st, ST_SH_SRC) {
                    if let Some(v) = wm_get(scope, src_map, s) {
                        if !v.is_undefined() && !v.is_null() {
                            rv.set(v);
                            return;
                        }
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
            let is_iter = if let Ok(bo) = Local::<v8::Object>::try_from(bufs) {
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
            let Some(arr_ctor) = get_prop(scope, global, "Array")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(arr_val) = call_method(scope, arr_ctor, "from", &[bufs]) else {
                return;
            };
            let Ok(arr) = Local::<v8::Array>::try_from(arr_val) else {
                return;
            };
            let len = arr.length();
            if len == 0 {
                set_err(scope, xst, 1282);
                return;
            }
            if len > 1 {
                set_err(scope, xst, 1280);
                return;
            }
            let e = arr
                .get_index(scope, 0)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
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
            if get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                return;
            }
            let tr = v8::Boolean::new(scope, true);
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, xst, "lost", tr.into());
            set_prop(scope, xst, "lostPrevented", fl.into());
            if let Some(c) = wm_get(scope, cmap, base) {
                if !c.is_undefined() && !c.is_null() {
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
            let lost = get_prop(scope, xst, "lost")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            let restoring = get_prop(scope, xst, "restoring")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            let prevented = get_prop(scope, xst, "lostPrevented")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !lost || restoring || !prevented {
                return;
            }
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, xst, "restoring", tr.into());
            let c = wm_get(scope, cmap, base).unwrap_or_else(|| v8::undefined(scope).into());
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
}

unsafe extern "C" fn cb_gl_ce_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if args.new_target().is_undefined() {
        throw_type_error(
            scope,
            "Failed to construct 'WebGLContextEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let Some(st) = get_state(scope, args.data()) else {
        return;
    };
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
    let sm = if let Ok(io) = Local::<v8::Object>::try_from(init_v) {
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
    if let Some(sm_map) = st_obj(scope, st, ST_CE_SM) {
        let sv = v8_str(scope, &sm);
        wm_set(scope, sm_map, ev, sv.into());
    }
    rv.set(ev);
}

unsafe extern "C" fn cb_gl_ce_status_message(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) = get_state(scope, args.data()) else {
        return;
    };
    if let Some(sm_map) = st_obj(scope, st, ST_CE_SM) {
        if wm_has(scope, sm_map, args.this().into()) {
            if let Some(v) = wm_get(scope, sm_map, args.this().into()) {
                rv.set(v);
                return;
            }
        }
    }
    rv.set(v8_str(scope, "").into());
}

pub(super) fn alloc_webgl_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Array>, Local<'s, v8::Value>)> {
    let st = v8::Array::new(scope, 13);
    for idx in [
        ST_CANVAS_MAP,
        ST_BASE_OF,
        ST_COLOR_SPACE,
        ST_ATTRS,
        ST_XR_PROMISE,
        ST_XST,
        ST_SH_SRC,
        ST_CE_SM,
        ST_SH_TYPE,
    ] {
        let wm = new_weak_map(scope, global)?;
        st.set_index(scope, idx, wm.into());
    }
    for idx in [ST_GLX_VALL, ST_GLX_QALL, ST_SH_COMPILED] {
        let ws = new_global_instance(scope, global, "WeakSet")?;
        st.set_index(scope, idx, ws.into());
    }
    let protos = new_global_instance(scope, global, "Map")?;
    st.set_index(scope, ST_OBJ_PROTOS, protos.into());
    let slot = alloc_patch_slot(scope, global, st.into());
    Some((st, slot))
}

pub(super) fn install_webgl_ext_and_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: Local<'s, v8::Value>,
) {
    if let Some(ext_fn) = make_native_fn(scope, cb_gl_ext_call, "", 5, Some(slot)) {
        let k = v8_str(scope, "__diting_glExtCall");
        let _ = global.define_own_property(
            scope,
            k.into(),
            ext_fn.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }

    if let Some((ctor_obj, proto)) = build_iface(
        scope,
        global,
        "WebGLContextEvent",
        1,
        cb_gl_ce_ctor,
        Some(slot),
    ) {
        if let Some(getter) = make_native_fn(
            scope,
            cb_gl_ce_status_message,
            "statusMessage",
            0,
            Some(slot),
        ) {
            let desc = v8::Object::new(scope);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", getter.into());
            set_prop(scope, desc, "enumerable", tr.into());
            set_prop(scope, desc, "configurable", tr.into());
            if let Some(obj_ctor) = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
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

    if let Some(wgo) =
        get_prop(scope, global, "WebGLObject").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(wgp) =
            get_prop(scope, wgo, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let tag_sym: Local<v8::Name> = v8::Symbol::get_to_string_tag(scope).into();
            let tv = v8_str(scope, "WebGLObject");
            let _ =
                wgp.define_own_property(scope, tag_sym, tv.into(), PropertyAttribute::DONT_ENUM);
        }
    }
}
