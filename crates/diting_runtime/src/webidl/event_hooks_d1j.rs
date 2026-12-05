//! Phase D1j: Native EventTarget host hooks.
//!
//! Replaces: `event_hooks.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn event_hooks_d1j_external_refs() -> [RawCb; 11] {
    [
        cb_et_has_listeners,
        cb_eh_enter,
        cb_eh_exit,
        cb_eh_report,
        cb_eh_parent,
        cb_eh_handler,
        cb_eh_origin,
        cb_eh_act_pre,
        cb_eh_act_post,
        cb_eh_registered,
        cb_eh_unregistered,
    ]
}

const DEAD_HANDLERS: &[&str] = &[
    "onwebkitanimationend",
    "onwebkitanimationiteration",
    "onwebkitanimationstart",
    "onwebkittransitionend",
];

pub(super) fn read_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(super) fn is_instance_of_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    ctor: Local<'_, v8::Object>,
) -> bool {
    let mut cur_val: Option<Local<v8::Value>> = None;
    if let Ok(px) = Local::<v8::Proxy>::try_from(val) {
        let mut t = px.get_target(scope);
        while let Ok(px2) = Local::<v8::Proxy>::try_from(t) {
            t = px2.get_target(scope);
        }
        cur_val = Some(t);
    }
    let first_proto = if let Some(tv) = cur_val {
        let Ok(to) = Local::<v8::Object>::try_from(tv) else {
            return false;
        };
        to.get_prototype(scope)
    } else {
        let Ok(vo) = Local::<v8::Object>::try_from(val) else {
            return false;
        };
        vo.get_prototype(scope)
    };
    let Some(proto) = get_prop(scope, ctor, "prototype") else {
        return false;
    };
    if !proto.is_object() || proto.is_null() {
        return false;
    }
    let mut p = first_proto;
    for _ in 0..32 {
        let Some(pv) = p else {
            return false;
        };
        if pv.strict_equals(proto) {
            return true;
        }
        let Ok(next) = Local::<v8::Object>::try_from(pv) else {
            return false;
        };
        if next.is_null() {
            return false;
        }
        p = next.get_prototype(scope);
    }
    false
}

// =========================================================================
// event_hooks.js
// =========================================================================

fn is_handler_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    key: &str,
) -> bool {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let ks = v8_str(scope, key);
    let mut cur: Option<Local<v8::Object>> = Some(target);
    for _ in 0..12 {
        let Some(o) = cur else {
            break;
        };
        if let Some(d) = call_method(
            scope,
            oc,
            "getOwnPropertyDescriptor",
            &[o.into(), ks.into()],
        )
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let vk = v8_str(scope, "value");
            let has_val = d.has(scope, vk.into()).unwrap_or(false);
            let has_get = get_prop(scope, d, "get").is_some_and(|v| v.is_function());
            return !has_val && has_get;
        }
        cur = call_method(scope, oc, "getPrototypeOf", &[o.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

unsafe extern "C" fn cb_et_has_listeners(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Option<bool> {
        let arr = read_arr(scope, global, slot)?;
        let lt = arr
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        let t = Local::<v8::Object>::try_from(args.get(0)).ok()?;
        let set = wm_get(scope, lt, t.into()).and_then(|v| Local::<v8::Set>::try_from(v).ok())?;
        let ty = args.get(1).to_rust_string_lossy(scope);
        let ts = v8_str(scope, &ty);
        Some(set.has(scope, ts.into()).unwrap_or(false))
    })()
    .unwrap_or(false);
    rv.set(v8::Boolean::new(scope, res).into());
}

unsafe extern "C" fn cb_eh_enter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cur = get_prop(scope, global, "_mtDepth")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let nv = v8::Number::new(scope, cur + 1.0);
    set_prop(scope, global, "_mtDepth", nv.into());
}

unsafe extern "C" fn cb_eh_exit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cur = get_prop(scope, global, "_mtDepth")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let nv = v8::Number::new(scope, cur - 1.0);
    set_prop(scope, global, "_mtDepth", nv.into());
}

unsafe extern "C" fn cb_eh_report(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let err = args.get(0);
    if let Some(tap) = get_prop(scope, global, "__diting_etErrTap")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let active = get_prop(scope, tap, "active")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let tap_err = get_prop(scope, tap, "err");
        if active > 0.0 && tap_err.is_some_and(|v| v.is_null()) {
            let stored: Local<v8::Value> = if err.is_null_or_undefined() {
                let msg = v8_str(scope, "handler threw");
                v8::Exception::error(scope, msg)
            } else {
                err
            };
            set_prop(scope, tap, "err", stored);
        }
    }
    let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
}

unsafe extern "C" fn cb_eh_parent(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let target = args.get(0);
    let ev = args.get(1);

    if let Some(hop) = get_prop(scope, global, "__diting_etParents")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = call_method(scope, hop, "get", &[target]) {
            if p.boolean_value(scope) {
                rv.set(p);
                return;
            }
        }
    }
    let Some(arr) = read_arr(scope, global, slot) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let Some(node_c) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    if !is_instance_of_ctor(scope, target, node_c) {
        rv.set(v8::null(scope).into());
        return;
    }
    let Ok(tobj) = Local::<v8::Object>::try_from(target) else {
        rv.set(v8::null(scope).into());
        return;
    };
    if let Some(pn) = get_prop(scope, tobj, "parentNode") {
        if pn.boolean_value(scope) {
            rv.set(pn);
            return;
        }
    }
    let is_load = Local::<v8::Object>::try_from(ev)
        .ok()
        .and_then(|e| get_prop(scope, e, "type"))
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "load");
    let doc_c = arr.get_index(scope, 1);
    let live_doc = get_prop(scope, global, "document");
    if doc_c.is_some_and(|d| target.strict_equals(d))
        || live_doc.is_some_and(|d| target.strict_equals(d))
    {
        if is_load {
            rv.set(v8::null(scope).into());
        } else {
            rv.set(global.into());
        }
        return;
    }
    if get_prop(scope, tobj, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
        let od = get_prop(scope, tobj, "_ownerDoc")
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(od);
        return;
    }
    if get_prop(scope, tobj, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9)
        && get_prop(scope, tobj, "_iframeEl").is_some_and(|v| !v.is_undefined())
    {
        if let Some(dv) = get_prop(scope, tobj, "defaultView") {
            if dv.boolean_value(scope) && !dv.strict_equals(global.into()) && !is_load {
                rv.set(dv);
                return;
            }
        }
        rv.set(v8::null(scope).into());
        return;
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_eh_handler(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Ok(ev) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let ev_type = get_prop(scope, ev, "type")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let key = format!("on{ev_type}");
    if DEAD_HANDLERS.contains(&key.as_str()) {
        return;
    }
    if target.strict_equals(global.into()) {
        if ev_type == "error" {
            return;
        }
        let ks = v8_str(scope, &key);
        let store = get_prop(scope, global, "__windowOnHandlers")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let has = store
            .and_then(|s| s.has_own_property(scope, ks.into()))
            .unwrap_or(false);
        let h = if has {
            store.and_then(|s| s.get(scope, ks.into()))
        } else {
            let in_body_set = get_prop(scope, global, "_BODY_WINDOW_EVENT_SET")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .is_some_and(|set| {
                    let ts = v8_str(scope, &ev_type);
                    set.has(scope, ts.into()).unwrap_or(false)
                });
            if in_body_set {
                call_global(scope, global, "_bodyWindowInline", &[ks.into()])
            } else {
                None
            }
        };
        if let Some(hv) = h {
            if hv.is_function() {
                rv.set(hv);
            }
        }
        return;
    }
    if let Some(hv) = get_prop(scope, target, &key) {
        if hv.is_function() && is_handler_slot(scope, global, target, &key) {
            rv.set(hv);
            return;
        }
    }
    let is_node = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
    if is_node && get_prop(scope, target, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
    {
        let ks = v8_str(scope, &key);
        if let Some(inline) = call_global(
            scope,
            global,
            "__diting_resolveInlineHandler",
            &[target.into(), ks.into()],
        ) {
            if inline.is_function() {
                rv.set(inline);
            }
        }
    }
}

unsafe extern "C" fn cb_eh_origin(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Ok(ev) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let is_node = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
    if !is_node {
        return;
    }
    let Some(cx) = get_prop(scope, ev, "clientX")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
    else {
        return;
    };
    let Some(cy) = get_prop(scope, ev, "clientY")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
    else {
        return;
    };
    let Some(nid) = get_prop(scope, target, "_nid")
        .filter(|v| !v.is_undefined())
        .and_then(|v| v.int32_value(scope))
    else {
        return;
    };
    let sx = get_prop(scope, global, "scrollX")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, global, "pageXOffset").filter(|v| v.boolean_value(scope)))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let sy = get_prop(scope, global, "scrollY")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, global, "pageYOffset").filter(|v| v.boolean_value(scope)))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let cmd = v8_str(scope, "event_offset");
    let ns = v8_str(scope, &nid.to_string());
    let pt = v8_str(scope, &format!("{},{}", cx + sx, cy + sy));
    v8::tc_scope!(let tc, scope);
    let Some(raw) = call_global(tc, global, "_domRaw", &[cmd.into(), ns.into(), pt.into()]) else {
        return;
    };
    let raw_s = raw.to_rust_string_lossy(tc);
    if raw_s.is_empty() || raw_s == "null" {
        return;
    }
    let rs = v8_str(tc, &raw_s);
    let Some(pair) = v8::json::parse(tc, rs).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if pair.length() == 2 {
        let ox = pair
            .get_index(tc, 0)
            .and_then(|v| v.number_value(tc))
            .unwrap_or(f64::NAN);
        let oy = pair
            .get_index(tc, 1)
            .and_then(|v| v.number_value(tc))
            .unwrap_or(f64::NAN);
        if ox.is_finite() && oy.is_finite() {
            let vox = v8::Number::new(tc, ox);
            let voy = v8::Number::new(tc, oy);
            if get_prop(tc, global, "__diting_uiOffset").is_some_and(|v| v.is_function()) {
                let _ = call_global(
                    tc,
                    global,
                    "__diting_uiOffset",
                    &[ev.into(), vox.into(), voy.into()],
                );
            } else {
                set_prop(tc, ev, "offsetX", vox.into());
                set_prop(tc, ev, "offsetY", voy.into());
            }
        }
    }
}

unsafe extern "C" fn cb_eh_act_pre(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let ty = args.get(1).to_rust_string_lossy(scope);
    if ty != "click" {
        return;
    }
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let is_node = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
    if !is_node
        || get_prop(scope, target, "_ditingClickInProgress").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if let Some(res) = call_global(scope, global, "_preClickFlip", &[target.into()]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_eh_act_post(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let target = args.get(0);
    let Ok(ev) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let flip = args.get(2);
    let dp = get_prop(scope, ev, "defaultPrevented").is_some_and(|v| v.boolean_value(scope));
    if flip.boolean_value(scope) {
        if dp {
            let _ = call_global(scope, global, "_cancelPreClickFlip", &[flip]);
            return;
        }
        let _ = call_global(scope, global, "_commitPreClickFlip", &[flip]);
        if let Ok(fo) = Local::<v8::Object>::try_from(flip) {
            let el_checked = get_prop(scope, fo, "el")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|el| get_prop(scope, el, "checked"))
                .is_some_and(|v| v.boolean_value(scope));
            let old_checked =
                get_prop(scope, fo, "oldChecked").is_some_and(|v| v.boolean_value(scope));
            if el_checked != old_checked {
                let dp2 =
                    get_prop(scope, ev, "defaultPrevented").is_some_and(|v| v.boolean_value(scope));
                rv.set(v8::Boolean::new(scope, !dp2).into());
                return;
            }
        }
        let _ = call_global(scope, global, "_postClickActivation", &[target]);
        return;
    }
    let ty = get_prop(scope, ev, "type")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ty == "click" && !dp {
        if let Ok(tobj) = Local::<v8::Object>::try_from(target) {
            let in_prog = get_prop(scope, tobj, "_ditingClickInProgress")
                .is_some_and(|v| v.boolean_value(scope));
            let is_node = read_arr(scope, global, slot)
                .and_then(|a| a.get_index(scope, 0))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|nc| is_instance_of_ctor(scope, target, nc));
            if !in_prog && is_node {
                let _ = call_global(scope, global, "_postClickActivation", &[target]);
            }
        }
    }
}

unsafe extern "C" fn cb_eh_registered(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let ty_val = args.get(1);
    let ty_str = ty_val.to_rust_string_lossy(scope);
    let Some(arr) = read_arr(scope, global, slot) else {
        return;
    };
    if let Some(lt) = arr
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let set = wm_get(scope, lt, target.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .unwrap_or_else(|| {
                let s = v8::Set::new(scope);
                wm_set(scope, lt, target.into(), s.into());
                s
            });
        let ts = v8_str(scope, &ty_str);
        let _ = set.add(scope, ts.into());
    }
    if ty_str == "message" {
        if let Some(port_c) = arr
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if is_instance_of_ctor(scope, target.into(), port_c)
                && get_prop(scope, target, "start").is_some_and(|v| v.is_function())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, target, "start", &[]);
            }
        }
    }
    if ty_val.is_string() && ty_str.starts_with("animation") {
        let is_node = arr
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
        if is_node
            && call_global(scope, global, "_nodeInDocument", &[target.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            let root = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "body"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| target.into());
            let _ = call_global(scope, global, "_scheduleAnimationCheck", &[root]);
        }
    }
}

unsafe extern "C" fn cb_eh_unregistered(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let ty_str = args.get(1).to_rust_string_lossy(scope);
    if let Some(lt) = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 3))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(set) =
            wm_get(scope, lt, target.into()).and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let ts = v8_str(scope, &ty_str);
            let _ = set.delete(scope, ts.into());
        }
    }
}

pub fn install_event_hooks(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let reg = get_prop(scope, global, "__diting_event_hooks_set")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let rk = v8_str(scope, "__diting_event_hooks_set");
    global.delete(scope, rk.into());

    let node_c = get_prop(scope, global, "Node").unwrap_or_else(|| v8::undefined(scope).into());
    let doc_c = get_prop(scope, global, "document").unwrap_or_else(|| v8::undefined(scope).into());
    let port_c =
        get_prop(scope, global, "MessagePort").unwrap_or_else(|| v8::undefined(scope).into());
    let live_types = new_wm(scope, global).unwrap();

    let state = v8::Array::new(scope, 4);
    state.set_index(scope, 0, node_c);
    state.set_index(scope, 1, doc_c);
    state.set_index(scope, 2, port_c);
    state.set_index(scope, 3, live_types.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let has_fn = mk_fn(
        scope,
        cb_et_has_listeners,
        "__diting_etHasListeners",
        2,
        data,
    );
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let desc = v8::Object::new(scope);
        set_prop(scope, desc, "value", has_fn.into());
        let t = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, desc, "writable", t.into());
        set_prop(scope, desc, "enumerable", fl.into());
        set_prop(scope, desc, "configurable", t.into());
        let hk = v8_str(scope, "__diting_etHasListeners");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[global.into(), hk.into(), desc.into()],
        );
    }

    if let Some(register) = reg {
        let hooks = v8::Object::new(scope);
        let pairs: [(&str, RawCb, i32); 10] = [
            ("enter", cb_eh_enter, 0),
            ("exit", cb_eh_exit, 0),
            ("report", cb_eh_report, 1),
            ("parent", cb_eh_parent, 2),
            ("handler", cb_eh_handler, 2),
            ("origin", cb_eh_origin, 2),
            ("activationPre", cb_eh_act_pre, 2),
            ("activationPost", cb_eh_act_post, 3),
            ("registered", cb_eh_registered, 2),
            ("unregistered", cb_eh_unregistered, 2),
        ];
        for (name, cb, len) in pairs {
            let f = mk_fn(scope, cb, name, len, data);
            set_prop(scope, hooks, name, f.into());
        }
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = register.call(scope, undef, &[hooks.into()]);
    }

    if let (Some(nc), Some(oc)) = (
        Local::<v8::Object>::try_from(node_c).ok(),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if let Some(nproto) =
            get_prop(scope, nc, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for m in ["addEventListener", "removeEventListener", "dispatchEvent"] {
                let mk = v8_str(scope, m);
                let is_cfg = call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[nproto.into(), mk.into()],
                )
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "configurable"))
                .is_some_and(|v| v.boolean_value(scope));
                if is_cfg {
                    v8::tc_scope!(let tc, scope);
                    nproto.delete(tc, mk.into());
                }
            }
        }
    }
}
