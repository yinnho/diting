//! Phase D1j: Native EventTarget host hooks.
//!
//! Replaces: `event_hooks.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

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

pub(super) use super::v8_util::read_slot_arr as read_arr;

pub(super) fn is_instance_of_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    ctor: Local<'_, v8::Object>,
) -> bool {
    let Ok(vo) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let Some(to) = super::dispatch::unwrap_platform_proxy(scope, vo) else {
        return false;
    };
    let first_proto = to.get_prototype(scope);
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

fn doc_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(doc.into())) {
        return true;
    }
    if let Some(el) =
        get_prop(scope, doc, "_iframeEl").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope));
    }
    get_prop(scope, doc, "defaultView").is_some_and(|v| !v.is_null_or_undefined())
}

fn iframe_win_for_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if target.strict_equals(global.into()) {
        return None;
    }
    let nt = get_prop(scope, target, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let doc = if nt == 9 {
        target
    } else if nt > 0 {
        get_prop(scope, target, "ownerDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?
    } else {
        get_prop(scope, target, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|d| get_prop(scope, *d, "_iframeEl").is_some_and(|v| !v.is_undefined()))?
    };
    if get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(doc.into())) {
        return None;
    }
    let el =
        get_prop(scope, doc, "_iframeEl").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return None;
    }
    get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(crate) fn is_iframe_win_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> bool {
    iframe_win_for_target(scope, global, target).is_some()
}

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
    let sw_act_pk = v8::String::new_from_one_byte(
        scope,
        b"diting:active_sw_inst",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let sw_act_priv = v8::Private::for_api(scope, Some(sw_act_pk));
    if let Some(sw_inst) = global
        .get_private(scope, sw_act_priv)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let wscope =
            get_prop(scope, sw_inst, "scope").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let wself = get_prop(scope, sw_inst, "wself")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or(wscope);
        let et =
            get_prop(scope, sw_inst, "_et").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let sw_url = get_prop(scope, sw_inst, "shim")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|s| get_prop(scope, s, "_url"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        super::worker_classic_d1m::report_worker_exception(
            scope, global, wscope, wself, et, None, err, &sw_url,
        );
        return;
    }
    let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
}

fn shadow_host_of_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if super::domcore_node_d2::is_native_shadow_root(scope, global, obj.into()) {
        if let Some(h) =
            get_prop(scope, obj, "_host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(h);
        }
    }
    let nid = super::domcore_node_d2::nid_i32(scope, obj)?;
    let ops = super::domcore_node_d2::ops_obj(scope, global)?;
    let cmd = v8_str(scope, "shadow_host_of");
    let ns = v8_str(scope, &nid.to_string());
    let emp = v8_str(scope, "");
    let host_nid = call_method(scope, ops, "op_dom", &[cmd.into(), ns.into(), emp.into()])?
        .to_rust_string_lossy(scope)
        .parse::<i32>()
        .ok()?;
    if host_nid < 0 {
        return None;
    }
    let hv = v8::Integer::new(scope, host_nid);
    Local::<v8::Object>::try_from(super::domcore_node_d2::wrap_node(scope, global, hv.into())).ok()
}

fn tree_scope_root_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if node.strict_equals(global.into()) {
        if let Some(doc) =
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return doc;
        }
        return node;
    }
    let mut cur = node;
    for _ in 0..4096 {
        if shadow_host_of_obj(scope, global, cur).is_some() {
            return cur;
        }
        let Some(pn) = get_prop(scope, cur, "parentNode")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return cur;
        };
        cur = pn;
    }
    cur
}

fn can_access_shadow_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    current_target: Local<'s, v8::Object>,
    shadow_root: Local<'_, v8::Object>,
) -> bool {
    let mut cur_root = tree_scope_root_obj(scope, global, current_target);
    for _ in 0..256 {
        if cur_root.strict_equals(shadow_root.into()) {
            return true;
        }
        let Some(host) = shadow_host_of_obj(scope, global, cur_root) else {
            return false;
        };
        cur_root = tree_scope_root_obj(scope, global, host);
    }
    false
}

pub(crate) fn path_has_shadow_root(
    scope: &mut v8::PinScope<'_, '_>,
    path: &[Local<'_, v8::Object>],
) -> bool {
    let global = scope.get_current_context().global(scope);
    path.iter()
        .any(|o| shadow_host_of_obj(scope, global, *o).is_some())
}

pub(crate) fn retarget_for_current<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    orig_target: Local<'s, v8::Object>,
    current_target: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let global = scope.get_current_context().global(scope);
    let mut candidate = orig_target;
    for _ in 0..256 {
        let root = tree_scope_root_obj(scope, global, candidate);
        let Some(host) = shadow_host_of_obj(scope, global, root) else {
            return candidate;
        };
        if can_access_shadow_root(scope, global, current_target, root) {
            return candidate;
        }
        candidate = host;
    }
    candidate
}

pub(crate) fn retarget_value_for_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(vo) = Local::<v8::Object>::try_from(val) else {
        return val;
    };
    if val.is_null() {
        return val;
    }
    let anchor = get_prop(scope, ev_obj, "currentTarget")
        .filter(|v| !v.is_null_or_undefined())
        .or_else(|| get_prop(scope, ev_obj, "target").filter(|v| !v.is_null_or_undefined()));
    let Some(ct) = anchor.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return val;
    };
    retarget_for_current(scope, vo, ct).into()
}

pub(crate) fn is_in_shadow_tree<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'s, v8::Object>,
) -> bool {
    let nt = get_prop(scope, obj, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 0 {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    let root = tree_scope_root_obj(scope, global, obj);
    shadow_host_of_obj(scope, global, root).is_some()
}

pub(crate) fn is_default_passive_target(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    ty_str: &str,
) -> bool {
    if !matches!(ty_str, "touchstart" | "touchmove" | "wheel" | "mousewheel") {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    if target.strict_equals(global.into()) {
        return true;
    }
    let fe_k = v8_str(scope, "frameElement");
    let u_k = v8_str(scope, "_url");
    if target.has_own_property(scope, fe_k.into()) == Some(true)
        && target.has_own_property(scope, u_k.into()) == Some(true)
    {
        return true;
    }
    let nt = get_prop(scope, target, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 {
        return true;
    }
    if nt == 1 {
        let doc_opt = get_prop(scope, target, "ownerDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        if let Some(doc) = doc_opt {
            if get_prop(scope, doc, "documentElement")
                .is_some_and(|de| de.strict_equals(target.into()))
                || get_prop(scope, doc, "body").is_some_and(|b| b.strict_equals(target.into()))
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn set_event_related_target(
    scope: &mut v8::PinScope<'_, '_>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    if let Some(s) = get_prop(scope, global, "_evx")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, ev_obj.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let rk = v8_str(scope, "relatedTarget");
        if s.has_own_property(scope, rk.into()) == Some(true) {
            let _ = s.set(scope, rk.into(), val);
        }
    }
    super::uievent_api::set_internal_uievent_related_target(scope, global, ev_obj, val);
}

pub(crate) fn pre_dispatch_retarget_related<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ev_obj: Local<'_, v8::Object>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let rel_from_evx = get_prop(scope, global, "_evx")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, ev_obj.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|s| get_prop(scope, s, "relatedTarget"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let rel_obj = rel_from_evx
        .or_else(|| super::uievent_api::internal_uievent_related_target(scope, global, ev_obj))?;
    if !is_in_shadow_tree(scope, rel_obj) {
        return None;
    }
    Some(retarget_for_current(scope, rel_obj, target))
}

pub(crate) fn should_suppress_related_target_at<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ev_obj: Local<'_, v8::Object>,
    orig_target: Local<'s, v8::Object>,
    current_target: Local<'s, v8::Object>,
) -> bool {
    let global = scope.get_current_context().global(scope);
    let rel_from_evx = get_prop(scope, global, "_evx")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, ev_obj.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|s| get_prop(scope, s, "relatedTarget"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(rel_obj) = rel_from_evx
        .or_else(|| super::uievent_api::internal_uievent_related_target(scope, global, ev_obj))
    else {
        return false;
    };
    if orig_target.strict_equals(rel_obj.into()) {
        return false;
    }
    let rt_t = retarget_for_current(scope, orig_target, current_target);
    let rt_r = retarget_for_current(scope, rel_obj, current_target);
    rt_t.strict_equals(rt_r.into())
}

pub(crate) fn visible_composed_path_for_current<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    path: &[Local<'s, v8::Object>],
    current_target: Local<'s, v8::Object>,
) -> Local<'s, v8::Array> {
    let global = scope.get_current_context().global(scope);
    let mut hidden_closed_roots: Vec<Local<'s, v8::Object>> = Vec::new();
    for &entry in path {
        if shadow_host_of_obj(scope, global, entry).is_some() {
            let is_closed = get_prop(scope, entry, "_mode")
                .map(|v| v.to_rust_string_lossy(scope) == "closed")
                .unwrap_or(false);
            if is_closed && !can_access_shadow_root(scope, global, current_target, entry) {
                hidden_closed_roots.push(entry);
            }
        }
    }
    if hidden_closed_roots.is_empty() {
        let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
        return v8::Array::new_with_elements(scope, &elems);
    }
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(path.len());
    'outer: for &entry in path {
        let mut r = tree_scope_root_obj(scope, global, entry);
        for _ in 0..256 {
            if hidden_closed_roots
                .iter()
                .any(|cr| r.strict_equals((*cr).into()))
            {
                continue 'outer;
            }
            let Some(host) = shadow_host_of_obj(scope, global, r) else {
                break;
            };
            r = tree_scope_root_obj(scope, global, host);
        }
        elems.push(entry.into());
    }
    v8::Array::new_with_elements(scope, &elems)
}

fn light_tree_contains(
    scope: &mut v8::PinScope<'_, '_>,
    ancestor: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(c) = cur else {
            return false;
        };
        if c.strict_equals(ancestor.into()) {
            return true;
        }
        cur = get_prop(scope, c, "parentNode")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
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
    let orig_target = args.get(2);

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
    // 1. Slottable routing: if `tobj` is assigned to a `<slot>` (open or closed
    // shadow root), route through `<slot>` before walking `parentNode` (WHATWG
    // DOM §2.9 & Moli `build_propagation_path`).
    if let Some(nid) = super::domcore_node_d2::nid_i32(scope, tobj) {
        let nt = get_prop(scope, tobj, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt == 1 || nt == 3 {
            if let Some(ops) = super::domcore_node_d2::ops_obj(scope, global) {
                let cmd = v8_str(scope, "assigned_slot");
                let ns = v8_str(scope, &nid.to_string());
                let emp = v8_str(scope, "");
                if let Some(slot_nid) =
                    call_method(scope, ops, "op_dom", &[cmd.into(), ns.into(), emp.into()])
                        .and_then(|v| v.to_rust_string_lossy(scope).parse::<i32>().ok())
                        .filter(|&id| id >= 0)
                {
                    let sv = v8::Integer::new(scope, slot_nid);
                    let slot_obj = super::domcore_node_d2::wrap_node(scope, global, sv.into());
                    if !slot_obj.is_null_or_undefined() && slot_obj.boolean_value(scope) {
                        rv.set(slot_obj);
                        return;
                    }
                }
            }
        }
    }
    // 2. Ordinary tree parent.
    if let Some(pn) = get_prop(scope, tobj, "parentNode") {
        if pn.boolean_value(scope) {
            rv.set(pn);
            return;
        }
    }
    // 3. ShadowRoot -> host crossing gated by `event.composed` or light-tree
    // containment of `orig_target` (slotted light child exiting back to host).
    if let Some(host) = shadow_host_of_obj(scope, global, tobj) {
        let composed = Local::<v8::Object>::try_from(ev)
            .ok()
            .and_then(|e| get_prop(scope, e, "composed"))
            .is_some_and(|v| v.boolean_value(scope));
        if composed {
            rv.set(host.into());
            return;
        }
        if let Ok(orig_obj) = Local::<v8::Object>::try_from(orig_target) {
            if light_tree_contains(scope, host, orig_obj) {
                rv.set(host.into());
                return;
            }
        }
        rv.set(v8::null(scope).into());
        return;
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
        if !is_load && doc_is_fully_active(scope, global, tobj) {
            if let Some(el) = get_prop(scope, tobj, "_iframeEl")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(w) = get_prop(scope, el, "_iframeWin")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let et = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, w);
                    if !et.strict_equals(global.into()) {
                        rv.set(et.into());
                        return;
                    }
                }
            }
            if let Some(dv) = get_prop(scope, tobj, "defaultView") {
                if dv.boolean_value(scope) && !dv.strict_equals(global.into()) {
                    rv.set(dv);
                    return;
                }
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
    let key = match ev_type.as_str() {
        "webkitAnimationEnd" => "onwebkitanimationend".to_string(),
        "webkitAnimationIteration" => "onwebkitanimationiteration".to_string(),
        "webkitAnimationStart" => "onwebkitanimationstart".to_string(),
        "webkitTransitionEnd" => "onwebkittransitionend".to_string(),
        _ => {
            let k = format!("on{ev_type}");
            if DEAD_HANDLERS.contains(&k.as_str()) {
                return;
            }
            k
        }
    };
    if target.strict_equals(global.into()) {
        if ev_type == "error"
            && get_prop(scope, global, "__diting_reporting").is_some_and(|v| v.boolean_value(scope))
        {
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
    let is_node = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
    if is_node {
        // For DOM Nodes, read the internal `__onHandlers` slot directly instead
        // of invoking `target[key]` so author-defined property getters on
        // `on*` are never triggered during native event dispatch.
        let ks = v8_str(scope, &key);
        if let Some(store) = get_prop(scope, target, "__onHandlers")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if store.has_own_property(scope, ks.into()) == Some(true) {
                if let Some(hv) = store.get(scope, ks.into()) {
                    if hv.is_function() {
                        rv.set(hv);
                        return;
                    }
                }
            }
        }
        if get_prop(scope, target, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            let active_doc = get_prop(scope, target, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_none_or(|od| doc_is_fully_active(scope, global, od));
            if active_doc {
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
        return;
    }
    if let Some(iwin) = iframe_win_for_target(scope, global, target) {
        if ev_type == "error"
            && (get_prop(scope, global, "__diting_reporting")
                .is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, iwin, "_ditingIframeReportingError")
                    .is_some_and(|v| v.boolean_value(scope)))
        {
            return;
        }
        if let Some(hv) = get_prop(scope, iwin, &key)
            .filter(|v| v.is_function())
            .or_else(|| get_prop(scope, target, &key).filter(|v| v.is_function()))
        {
            rv.set(hv);
            return;
        }
    }
    if let Some(hv) = get_prop(scope, target, &key) {
        if hv.is_function() && is_handler_slot(scope, global, target, &key) {
            rv.set(hv);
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
    if target.strict_equals(global.into()) {
        let ev_type = get_prop(scope, ev, "type")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let set_doc_target = (ev_type == "load"
            && super::perf_api_d1n::has_lifecycle_flag(scope, global, "_pendingPageLoadLifecycle"))
            || (ev_type == "pageshow"
                && super::perf_api_d1n::has_lifecycle_flag(
                    scope,
                    global,
                    "_pendingPageshowLifecycle",
                ));
        if set_doc_target {
            if let Some(doc) = get_prop(scope, global, "document") {
                if let Some(ev_st) = crate::native::event::state_of(scope, ev) {
                    ev_st.set_index(scope, crate::native::event::S_TARGET, doc);
                }
            }
        }
        if ev_type == "hashchange" || ev_type == "popstate" {
            super::html_dialog_d2::expand_details_for_fragment(scope, global);
        }
        return;
    }
    if let Some(iwin) = iframe_win_for_target(scope, global, target) {
        let sk_s = v8_str(scope, "diting#iframe-ev-stack");
        let sk = v8::Private::for_api(scope, Some(sk_s));
        let stack = iwin
            .get_private(scope, sk)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .unwrap_or_else(|| {
                let a = v8::Array::new(scope, 0);
                let _ = iwin.set_private(scope, sk, a.into());
                a
            });
        let prev = get_prop(scope, iwin, "event").unwrap_or_else(|| v8::undefined(scope).into());
        let len = stack.length();
        stack.set_index(scope, len, prev);
        set_prop(scope, iwin, "event", ev.into());
    }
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
    if let Ok(tobj) = Local::<v8::Object>::try_from(target) {
        if let Some(iwin) = iframe_win_for_target(scope, global, tobj) {
            let sk_s = v8_str(scope, "diting#iframe-ev-stack");
            let sk = v8::Private::for_api(scope, Some(sk_s));
            if let Some(stack) = iwin
                .get_private(scope, sk)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let len = stack.length();
                if len > 0 {
                    let prev = stack
                        .get_index(scope, len - 1)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let _ = call_method(scope, stack.into(), "pop", &[]);
                    set_prop(scope, iwin, "event", prev);
                }
            }
        }
    }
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
    let is_doc_dcl = ty == "DOMContentLoaded"
        && get_prop(scope, global, "document").is_some_and(|d| target.strict_equals(d));
    if target.strict_equals(global.into()) || is_doc_dcl {
        if ty == "DOMContentLoaded"
            && super::perf_api_d1n::take_lifecycle_flag(scope, global, "_pendingDclLifecycle")
        {
            super::perf_api_d1n::stamp_page_lifecycle_timing(scope, global, "dcl-end");
        } else if target.strict_equals(global.into())
            && ty == "load"
            && super::perf_api_d1n::take_lifecycle_flag(scope, global, "_pendingPageLoadLifecycle")
        {
            // Microtasks queued inside `load` handlers must still see
            // `loadEventEnd === 0` before the load task completes.
            scope.perform_microtask_checkpoint();
            super::perf_api_d1n::stamp_page_lifecycle_timing(scope, global, "load-end");
            super::perf_api_d1n::set_lifecycle_flag(
                scope,
                global,
                "_pendingPageshowLifecycle",
                true,
            );
            {
                v8::tc_scope!(let tc, scope);
                let ps_ev = get_prop(tc, global, "PageTransitionEvent")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|ctor| {
                        let t = v8_str(tc, "pageshow");
                        let init = v8::Object::new(tc);
                        let f = v8::Boolean::new(tc, false);
                        set_prop(tc, init, "persisted", f.into());
                        ctor.new_instance(tc, &[t.into(), init.into()])
                    });
                if let Some(ev_obj) = ps_ev {
                    let _ = call_method(tc, global, "dispatchEvent", &[ev_obj.into()]);
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            super::perf_api_d1n::set_lifecycle_flag(
                scope,
                global,
                "_pendingPageshowLifecycle",
                false,
            );
        }
        return;
    }
    if ty == "wheel" && !dp {
        if let Ok(tobj) = Local::<v8::Object>::try_from(target) {
            try_scroll_overflow_wheel(scope, global, tobj, ev);
        }
        return;
    }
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

fn wheel_priv_sym<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_wheel_consumed");
    v8::Private::for_api(scope, Some(k))
}

fn try_scroll_overflow_wheel(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    let dx = get_prop(scope, ev, "deltaX")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let dy = get_prop(scope, ev, "deltaY")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let doc_el = doc.and_then(|d| get_prop(scope, d, "documentElement"));
    let doc_body = doc.and_then(|d| get_prop(scope, d, "body"));
    let mut cur: Option<Local<v8::Object>> = Some(target);
    for _ in 0..64 {
        let Some(el) = cur else {
            break;
        };
        if doc_el.is_some_and(|v| v.strict_equals(el.into()))
            || doc_body.is_some_and(|v| v.strict_equals(el.into()))
        {
            break;
        }
        let cs = call_global(scope, global, "getComputedStyle", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(style) = cs {
            let ox = get_prop(scope, style, "overflowX")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let oy = get_prop(scope, style, "overflowY")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let scroll_x_ok = matches!(ox.as_str(), "auto" | "scroll" | "overlay");
            let scroll_y_ok = matches!(oy.as_str(), "auto" | "scroll" | "overlay");
            if scroll_x_ok || scroll_y_ok {
                let sw = get_prop(scope, el, "scrollWidth")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let cw = get_prop(scope, el, "clientWidth")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let sh = get_prop(scope, el, "scrollHeight")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let ch = get_prop(scope, el, "clientHeight")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let max_x = (sw - cw).max(0.0);
                let max_y = (sh - ch).max(0.0);
                let can_x = scroll_x_ok && max_x > 0.0 && dx != 0.0;
                let can_y = scroll_y_ok && max_y > 0.0 && dy != 0.0;
                if can_x || can_y {
                    if can_x {
                        let cur_l = get_prop(scope, el, "scrollLeft")
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(0.0);
                        let next_l = (cur_l + dx).clamp(0.0, max_x);
                        let nv = v8::Number::new(scope, next_l);
                        set_prop(scope, el, "scrollLeft", nv.into());
                    }
                    if can_y {
                        let cur_t = get_prop(scope, el, "scrollTop")
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(0.0);
                        let next_t = (cur_t + dy).clamp(0.0, max_y);
                        let nv = v8::Number::new(scope, next_t);
                        set_prop(scope, el, "scrollTop", nv.into());
                    }
                    let pair = v8::Array::new(scope, 2);
                    pair.set_index(scope, 0, v8::Number::new(scope, dx).into());
                    pair.set_index(scope, 1, v8::Number::new(scope, dy).into());
                    let sym = wheel_priv_sym(scope);
                    let _ = global.set_private(scope, sym, pair.into());
                    super::intersection_api::schedule_intersection_recheck(scope, global);
                    return;
                }
            }
        }
        cur = get_prop(scope, el, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
}

pub(crate) fn consume_wheel_container_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dx: f64,
    dy: f64,
) -> bool {
    let sym = wheel_priv_sym(scope);
    let Some(pair) = global
        .get_private(scope, sym)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return false;
    };
    let _ = global.delete_private(scope, sym);
    let cdx = pair
        .get_index(scope, 0)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    let cdy = pair
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    (cdx - dx).abs() < 1e-6 && (cdy - dy).abs() < 1e-6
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
