//! Native EventTarget host hooks.
//!
//! Replaces: `event_hooks.js`

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    priv_call, priv_delete, priv_get_bool, priv_get_fn, priv_get_obj, priv_get_val,
};
use v8::{self, Local};

use super::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::RawCb;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

const PRIV_ET_LIVE_TYPES: &[u8] = b"diting#et_live_types";
const PRIV_NATIVE_EVENT_HOOKS: &[u8] = b"diting#native_event_hooks";

#[inline]
pub(crate) fn is_native_event_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    h: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, h, PRIV_NATIVE_EVENT_HOOKS).is_some_and(|v| v.is_true())
}

#[inline]
fn dom_has_shadow_roots(scope: &v8::PinScope<'_, '_>) -> bool {
    crate::dom_direct::with_dom_tree_ref(scope, |d| d.0.has_shadow_roots()).unwrap_or(true)
}

#[inline]
pub(crate) fn any_shadow_roots(scope: &v8::PinScope<'_, '_>) -> bool {
    dom_has_shadow_roots(scope)
}

#[inline]
pub(crate) fn eh_enter_direct(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if !crate::webidl::perf::timer_wheel::mt_depth_add(scope, 1.0) {
        let cur = prop_f64(scope, global, "_mtDepth").unwrap_or(0.0);
        set_prop_f64(scope, global, "_mtDepth", cur + 1.0);
    }
}

#[inline]
pub(crate) fn eh_exit_direct(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if !crate::webidl::perf::timer_wheel::mt_depth_add(scope, -1.0) {
        let cur = prop_f64(scope, global, "_mtDepth").unwrap_or(0.0);
        set_prop_f64(scope, global, "_mtDepth", (cur - 1.0).max(0.0));
    }
}

/// Fast Rust origin hook for ordinary non-mouse events on non-window targets
/// when no child iframes are present. Returns `true` if fully handled.
pub(crate) fn eh_origin_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    ty_str: &str,
) -> bool {
    if crate::dom_wrapper::has_child_iframes(scope) || target.strict_equals(global.into()) {
        return false;
    }
    let Some(_nid) = crate::dom_wrapper::dom_node_nid(scope, target) else {
        // Non-DOM EventTarget (e.g. `new EventTarget()`, `XMLHttpRequest`):
        // `peek_active_dispatch_ev` is only read during `click` activation.
        if ty_str == "click" {
            super::event_subclasses::push_active_dispatch_ev(scope, global, ev);
        }
        return true;
    };
    let cx_k = v8_str(scope, "clientX");
    if ev.has(scope, cx_k.into()) == Some(true) {
        // Mouse/PointerEvent may need `offsetX`/`offsetY`: let full hook run.
        return false;
    }
    if ty_str == "click" {
        super::event_subclasses::push_active_dispatch_ev(scope, global, ev);
    }
    true
}

/// Fast Rust event-path builder for ordinary DOM trees (no shadow roots, no
/// child iframes, no custom `PRIV_ET_PARENT` override). Avoids N× V8 function
/// bounces through `cb_eh_parent` + `is_instance_of_ctor` + `parentNode`.
pub(crate) fn eh_build_path_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    target: Local<'s, v8::Object>,
    ty_str: &str,
) -> Option<Vec<Local<'s, v8::Object>>> {
    if dom_has_shadow_roots(scope) || crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    if priv_get_val(
        scope,
        target.into(),
        crate::webidl::storage::idb_keys::PRIV_ET_PARENT,
    )
    .is_some_and(|v| v.boolean_value(scope))
    {
        return None;
    }
    if target.strict_equals(global.into()) {
        return Some(vec![target]);
    }
    let Some(start_nid) = crate::dom_wrapper::dom_node_nid(scope, target) else {
        // Plain non-DOM `EventTarget` (e.g. `new EventTarget()`) has no parent.
        return Some(vec![target]);
    };
    let mut parent_nids: Vec<i32> = Vec::with_capacity(8);
    let reached_doc = crate::dom_direct::with_dom_tree_ref(scope, |d| {
        let mut cur = start_nid;
        for _ in 0..4096 {
            let p = d.parent_node(cur);
            if p < 0 {
                return d.node_type(cur) == 9;
            }
            parent_nids.push(p);
            cur = p;
        }
        false
    })?;
    let mut path = Vec::with_capacity(parent_nids.len() + 2);
    path.push(target);
    for pnid in parent_nids {
        let obj = super::dom_wrap_sel::wrap_nid_fast(scope, global, pnid);
        let obj = as_obj(obj)?;
        path.push(obj);
    }
    if reached_doc && ty_str != "load" {
        // Main document bubbles to `window` unless `load`.
        if let Some(doc) = crate::dom_wrapper::cached_main_doc_fast(scope) {
            if path
                .last()
                .is_some_and(|last| last.strict_equals(doc.into()))
            {
                path.push(global);
            }
        } else if get_prop(scope, global, "document")
            .is_some_and(|d| path.last().is_some_and(|last| last.strict_equals(d)))
        {
            path.push(global);
        }
    }
    Some(path)
}

/// Fast Rust `activationPost` hook for non-click, non-lifecycle events on
/// non-iframe targets. Returns `true` if fully handled (no return override).
pub(crate) fn eh_act_post_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ty_str: &str,
    has_flip: bool,
) -> bool {
    if has_flip
        || ty_str == "click"
        || crate::dom_wrapper::has_child_iframes(scope)
        || ((ty_str == "DOMContentLoaded" || ty_str == "load")
            && (target.strict_equals(global.into())
                || crate::dom_wrapper::cached_main_doc_fast(scope)
                    .is_some_and(|d| target.strict_equals(d.into()))))
    {
        return false;
    }
    // Non-click events did not push onto `ev_dispatch_stack` when handled by
    // `eh_origin_fast`; pop only if the slow `cb_eh_origin` path pushed one
    // (e.g. MouseEvent with `clientX` on a non-click event like `mousemove`).
    true
}

/// Precompute the lowercase HTML `on<type>` attribute key once per dispatch.
#[inline]
pub(crate) fn eh_inline_handler_key(ty_str: &str) -> Option<String> {
    match ty_str {
        "webkitAnimationEnd" => Some("onwebkitanimationend".to_string()),
        "webkitAnimationIteration" => Some("onwebkitanimationiteration".to_string()),
        "webkitAnimationStart" => Some("onwebkitanimationstart".to_string()),
        "webkitTransitionEnd" => Some("onwebkittransitionend".to_string()),
        _ => {
            let k = format!("on{ty_str}");
            if DEAD_HANDLERS.contains(&k.as_str()) {
                None
            } else {
                Some(k)
            }
        }
    }
}

/// Fast check before invoking `hook_fn("handler")` on a DOM Element: returns
/// `true` iff the element definitely has neither an `__onHandlers` entry nor an
/// `on<ty>` inline HTML attribute, skipping V8 function call + `resolveInlineHandler`.
pub(crate) fn eh_dom_node_definitely_no_handler(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    on_key: Option<&str>,
) -> bool {
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, target) else {
        return false;
    };
    let oh_k = v8_str(scope, "__onHandlers");
    if target.has_own_property(scope, oh_k.into()) == Some(true) {
        return false;
    }
    let Some(key) = on_key else {
        return true;
    };
    crate::dom_direct::with_dom_tree_ref(scope, |d| {
        if nid < 0 {
            return false;
        }
        d.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            n.is_element() && n.get_attribute(key).is_none()
        })
        .unwrap_or(false)
    })
    .unwrap_or(false)
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_et_has_listeners, cb_eh_enter, cb_eh_exit, cb_eh_report, cb_eh_parent, cb_eh_handler,
    cb_eh_origin, cb_eh_act_pre, cb_eh_act_post, cb_eh_registered, cb_eh_unregistered,
);

const DEAD_HANDLERS: &[&str] = &[
    "onwebkitanimationend",
    "onwebkitanimationiteration",
    "onwebkitanimationstart",
    "onwebkittransitionend",
];

pub(crate) use crate::webidl::core::v8_util::read_slot_arr as read_arr;

pub(crate) fn is_instance_of_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    ctor: Local<'_, v8::Object>,
) -> bool {
    let Some(vo) = as_obj(val) else {
        return false;
    };
    let Some(to) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, vo) else {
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
        let Some(next) = as_obj(pv) else {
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

use super::events_handlers::{iframe_doc_is_fully_active, target_is_fully_active};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_set, evx_get, idx_obj, priv_get, priv_set, prop_bool, prop_f64, prop_fn,
    prop_i32, prop_obj, prop_set, prop_str_lossy, set_prop_bool, set_prop_f64, webidl_cb,
};

fn doc_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(doc.into())) {
        return true;
    }
    if get_prop(scope, doc, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null()) {
        return iframe_doc_is_fully_active(scope, global, doc);
    }
    get_prop(scope, doc, "defaultView").is_some_and(|v| !v.is_null_or_undefined())
}

fn iframe_win_for_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !crate::dom_wrapper::has_child_iframes(scope) || target.strict_equals(global.into()) {
        return None;
    }
    let nt = prop_i32(scope, target, "nodeType").unwrap_or(0);
    let doc = if nt == 9 {
        target
    } else if nt > 0 {
        prop_obj(scope, target, "ownerDocument")?
    } else {
        prop_obj(scope, target, "document")
            .filter(|d| get_prop(scope, *d, "_iframeEl").is_some_and(|v| !v.is_undefined()))?
    };
    if get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(doc.into())) {
        return None;
    }
    let el = prop_obj(scope, doc, "_iframeEl")?;
    if !prop_bool(scope, el, "isConnected")
        && !prop_bool(scope, el, "_isAuxPopup")
        && !prop_bool(scope, el, "_iframeUnloading")
    {
        return None;
    }
    prop_obj(scope, el, "_iframeWin")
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
    let Some(oc) = prop_obj(scope, global, "Object") else {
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
        .and_then(as_obj)
        {
            let vk = v8_str(scope, "value");
            let has_val = d.has(scope, vk.into()).unwrap_or(false);
            let has_get = get_prop(scope, d, "get").is_some_and(|v| v.is_function());
            return !has_val && has_get;
        }
        cur = call_method(scope, oc, "getPrototypeOf", &[o.into()]).and_then(as_obj);
    }
    false
}

webidl_cb!(fn cb_et_has_listeners(scope, args, mut rv) {
    let res = (|| -> Option<bool> {
        let t = as_obj(args.get(0))?;
        let set = priv_get(scope, t, PRIV_ET_LIVE_TYPES).and_then(as_set)?;
        let ty = args.get(1).to_rust_string_lossy(scope);
        let ts = v8_str(scope, &ty);
        Some(set.has(scope, ts.into()).unwrap_or(false))
    })()
    .unwrap_or(false);
    rv.set_bool(res);
});

webidl_cb!(fn cb_eh_enter(scope, global, _) {
    eh_enter_direct(scope, global);
});

webidl_cb!(fn cb_eh_exit(scope, global, _) {
    eh_exit_direct(scope, global);
});

webidl_cb!(fn cb_eh_report(scope, global, args) {
    let err = args.get(0);
    if let Some(tap) = priv_get_obj(scope, global, b"diting#g:etErrTap") {
        let active = prop_f64(scope, tap, "active").unwrap_or(0.0);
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
    if let Some(sw_inst) = global.get_private(scope, sw_act_priv).and_then(as_obj) {
        let wscope = prop_obj(scope, sw_inst, "scope");
        let wself = prop_obj(scope, sw_inst, "wself").or(wscope);
        let et = prop_obj(scope, sw_inst, "_et");
        let sw_url = prop_obj(scope, sw_inst, "shim")
            .and_then(|s| get_prop(scope, s, "_url"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        crate::webidl::worker::worker_classic::report_worker_exception(
            scope, global, wscope, wself, et, None, err, &sw_url,
        );
        return;
    }
    let _ = crate::webidl::core::v8_util::priv_call(scope, global, b"diting#g:reportUncaughtError", &[err]);
});

fn shadow_host_of_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !dom_has_shadow_roots(scope) {
        return None;
    }
    if super::domcore_node::is_native_shadow_root(scope, global, obj.into()) {
        if let Some(h) = prop_obj(scope, obj, "_host") {
            return Some(h);
        }
    }
    let nid = super::domcore_node::nid_i32(scope, obj)?;
    let host_nid = crate::dom_direct::with_dom_tree_ref(scope, |h| h.shadow_host_of(nid))?;
    if host_nid < 0 {
        return None;
    }
    let hv = v8::Integer::new(scope, host_nid);
    as_obj(super::domcore_node::wrap_node(scope, global, hv.into()))
}

fn tree_scope_root_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if node.strict_equals(global.into()) {
        if let Some(doc) = prop_obj(scope, global, "document") {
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
            .and_then(as_obj)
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
    if !dom_has_shadow_roots(scope) && !crate::dom_wrapper::has_child_iframes(scope) {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    path.iter().any(|o| {
        shadow_host_of_obj(scope, global, *o).is_some()
            || !target_is_fully_active(scope, global, *o)
    })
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
    let Some(vo) = as_obj(val) else {
        return val;
    };
    if val.is_null() {
        return val;
    }
    let anchor = get_prop(scope, ev_obj, "currentTarget")
        .filter(|v| !v.is_null_or_undefined())
        .or_else(|| get_prop(scope, ev_obj, "target").filter(|v| !v.is_null_or_undefined()));
    let Some(ct) = anchor.and_then(as_obj) else {
        return val;
    };
    retarget_for_current(scope, vo, ct).into()
}

pub(crate) fn is_in_shadow_tree<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'s, v8::Object>,
) -> bool {
    if !dom_has_shadow_roots(scope) {
        return false;
    }
    let nt = prop_i32(scope, obj, "nodeType").unwrap_or(0);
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
    let nt = prop_i32(scope, target, "nodeType").unwrap_or(0);
    if nt == 9 {
        return true;
    }
    if nt == 1 {
        let doc_opt = prop_obj(scope, target, "ownerDocument")
            .or_else(|| prop_obj(scope, global, "document"));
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
    if let Some(s) = evx_get(scope, ev_obj.into()) {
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
    let rel_from_evx = evx_get(scope, ev_obj.into())
        .and_then(|s| get_prop(scope, s, "relatedTarget"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj);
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
    if !target_is_fully_active(scope, global, current_target) {
        return true;
    }
    let rel_from_evx = evx_get(scope, ev_obj.into())
        .and_then(|s| get_prop(scope, s, "relatedTarget"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj);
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
            .and_then(as_obj);
    }
    false
}

webidl_cb!(fn cb_eh_parent(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let target = args.get(0);
    let ev = args.get(1);
    let orig_target = args.get(2);

    if let Some(p) =
        priv_get_val(scope, target, crate::webidl::storage::idb_keys::PRIV_ET_PARENT)
    {
        if p.boolean_value(scope) {
            rv.set(p);
            return;
        }
    }
    let Some(arr) = read_arr(scope, global, slot) else {
        rv.set_null();
        return;
    };
    let Some(node_c) = idx_obj(scope, arr, 0) else {
        rv.set_null();
        return;
    };
    if !is_instance_of_ctor(scope, target, node_c) {
        rv.set_null();
        return;
    }
    let Some(tobj) = as_obj(target) else {
        rv.set_null();
        return;
    };
    // 1. Slottable routing: if `tobj` is assigned to a `<slot>` (open or closed
    // shadow root), route through `<slot>` before walking `parentNode` (WHATWG
    // DOM §2.9 & Moli `build_propagation_path`).
    if let Some(nid) = super::domcore_node::nid_i32(scope, tobj) {
        let nt = prop_i32(scope, tobj, "nodeType").unwrap_or(0);
        if nt == 1 || nt == 3 {
            if let Some(slot_nid) =
                crate::dom_direct::with_dom_tree_ref(scope, |d| d.assigned_slot(nid))
                    .filter(|&id| id >= 0)
            {
                let slot_obj = super::dom_wrap_sel::wrap_nid_fast(scope, global, slot_nid);
                if !slot_obj.is_null_or_undefined() && slot_obj.boolean_value(scope) {
                    rv.set(slot_obj);
                    return;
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
        let composed = as_obj(ev)
            .and_then(|e| get_prop(scope, e, "composed"))
            .is_some_and(|v| v.boolean_value(scope));
        if composed {
            rv.set(host.into());
            return;
        }
        if let Some(orig_obj) = as_obj(orig_target) {
            if light_tree_contains(scope, host, orig_obj) {
                rv.set(host.into());
                return;
            }
        }
        rv.set_null();
        return;
    }
    let is_load = as_obj(ev)
        .and_then(|e| get_prop(scope, e, "type"))
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "load");
    if prop_bool(scope, tobj, "_isIframeDocRoot") {
        let od = get_prop(scope, tobj, "_ownerDoc")
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(od);
        return;
    }
    if prop_i32(scope, tobj, "nodeType") == Some(9)
        && get_prop(scope, tobj, "_iframeEl").is_some_and(|v| !v.is_undefined())
    {
        if !is_load && doc_is_fully_active(scope, global, tobj) {
            if let Some(el) = prop_obj(scope, tobj, "_iframeEl") {
                if let Some(w) = prop_obj(scope, el, "_iframeWin") {
                    let et = crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(
                        scope, global, w,
                    );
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
        rv.set_null();
        return;
    }
    let doc_c = arr.get_index(scope, 1);
    let live_doc = get_prop(scope, global, "document");
    if doc_c.is_some_and(|d| target.strict_equals(d))
        || live_doc.is_some_and(|d| target.strict_equals(d))
    {
        if is_load {
            rv.set_null();
        } else {
            rv.set(global.into());
        }
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_eh_handler(scope, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let target = as_obj(args.get(0))?;
    let ev = as_obj(args.get(1))?;
    let ev_type = prop_str_lossy(scope, ev, "type").unwrap_or_default();
    let key = match ev_type.as_str() {
        "webkitAnimationEnd" => "onwebkitanimationend".to_string(),
        "webkitAnimationIteration" => "onwebkitanimationiteration".to_string(),
        "webkitAnimationStart" => "onwebkitanimationstart".to_string(),
        "webkitTransitionEnd" => "onwebkittransitionend".to_string(),
        _ => {
            let k = format!("on{ev_type}");
            if DEAD_HANDLERS.contains(&k.as_str()) {
                return None;
            }
            k
        }
    };
    if target.strict_equals(global.into()) {
        if ev_type == "error" && priv_get_bool(scope, global, b"diting#g:reporting") {
            return None;
        }
        let ks = v8_str(scope, &key);
        let store = prop_obj(scope, global, "__windowOnHandlers");
        let has = store
            .and_then(|s| s.has_own_property(scope, ks.into()))
            .unwrap_or(false);
        let h = if has {
            store.and_then(|s| s.get(scope, ks.into()))
        } else {
            let in_body_set =
                prop_set(scope, global, "_BODY_WINDOW_EVENT_SET").is_some_and(|set| {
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
        return None;
    }
    let is_node = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(as_obj)
        .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
    if is_node {
        // For DOM Nodes, read the internal `__onHandlers` slot directly instead
        // of invoking `target[key]` so author-defined property getters on
        // `on*` are never triggered during native event dispatch.
        let ks = v8_str(scope, &key);
        if let Some(store) = prop_obj(scope, target, "__onHandlers") {
            if store.has_own_property(scope, ks.into()) == Some(true) {
                if let Some(hv) = store.get(scope, ks.into()) {
                    if hv.is_function() {
                        rv.set(hv);
                        return None;
                    }
                }
            }
        }
        if prop_i32(scope, target, "nodeType") == Some(1) {
            let active_doc = prop_obj(scope, target, "ownerDocument")
                .is_none_or(|od| doc_is_fully_active(scope, global, od));
            if active_doc {
                if let Some(inline) = priv_call(
                    scope,
                    global,
                    b"diting#g:resolveInlineHandler",
                    &[target.into(), ks.into()],
                ) {
                    if inline.is_function() {
                        rv.set(inline);
                    }
                }
            }
        }
        return None;
    }
    if let Some(iwin) = iframe_win_for_target(scope, global, target) {
        if ev_type == "error"
            && (priv_get_bool(scope, global, b"diting#g:reporting")
                || prop_bool(scope, iwin, "_ditingIframeReportingError"))
        {
            return None;
        }
        if let Some(hv) = get_prop(scope, iwin, &key)
            .filter(|v| v.is_function())
            .or_else(|| get_prop(scope, target, &key).filter(|v| v.is_function()))
        {
            rv.set(hv);
            return None;
        }
    }
    if let Some(hv) = get_prop(scope, target, &key) {
        if hv.is_function() && is_handler_slot(scope, global, target, &key) {
            rv.set(hv);
        }
    }
});

webidl_cb!(fn cb_eh_origin(scope, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let target = as_obj(args.get(0))?;
    let ev = as_obj(args.get(1))?;
    let ev_type = prop_str_lossy(scope, ev, "type").unwrap_or_default();
    if ev_type == "click" {
        super::event_subclasses::push_active_dispatch_ev(scope, global, ev);
    }
    if target.strict_equals(global.into()) {
        let set_doc_target = (ev_type == "load"
            && crate::webidl::perf::perf_api::has_lifecycle_flag(scope, global, "_pendingPageLoadLifecycle"))
            || (ev_type == "pageshow"
                && crate::webidl::perf::perf_api::has_lifecycle_flag(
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
            crate::webidl::html::html_dialog::expand_details_for_fragment(scope, global);
        }
        return None;
    }
    if let Some(iwin) = iframe_win_for_target(scope, global, target) {
        let sk_s = v8_str(scope, "diting#iframe-ev-stack");
        let sk = v8::Private::for_api(scope, Some(sk_s));
        let stack = iwin
            .get_private(scope, sk)
            .and_then(as_arr)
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
        .and_then(as_obj)
        .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
    if !is_node {
        return None;
    }
    let cx = get_prop(scope, ev, "clientX")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))?;
    let cy = get_prop(scope, ev, "clientY")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))?;
    let nid = crate::dom_wrapper::dom_node_nid_opt(scope, target)
        .and_then(|v| v.int32_value(scope))?;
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
    let [ox, oy] = crate::layout_host::with_layout_host_ref(scope, |h| {
        h.event_offset(nid, (cx + sx) as f32, (cy + sy) as f32)
    })
    .flatten()?;
    if ox.is_finite() && oy.is_finite() {
        let vox = v8::Number::new(scope, ox);
        let voy = v8::Number::new(scope, oy);
        if priv_get_fn(scope, global, b"diting#g:uiOffset").is_some() {
            let _ = priv_call(
                scope,
                global,
                b"diting#g:uiOffset",
                &[ev.into(), vox.into(), voy.into()],
            );
        } else {
            set_prop(scope, ev, "offsetX", vox.into());
            set_prop(scope, ev, "offsetY", voy.into());
        }
    }
});

webidl_cb!(fn cb_eh_act_pre(scope, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let ty = args.get(1).to_rust_string_lossy(scope);
    if ty != "click" {
        return None;
    }
    let target = as_obj(args.get(0))?;
    let is_node = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(as_obj)
        .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
    if !is_node || prop_bool(scope, target, "_ditingClickInProgress") {
        return None;
    }
    rv_opt(&mut rv, super::event_subclasses::act_pre_click(scope, global, target));
});

webidl_cb!(fn cb_eh_act_post(scope, args, mut rv) -> Option<()> {
    let _slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let target = args.get(0);
    let ev = as_obj(args.get(1))?;
    let ty = prop_str_lossy(scope, ev, "type").unwrap_or_default();
    if ty == "click" {
        super::event_subclasses::pop_active_dispatch_ev(scope, global);
    }
    if let Some(tobj) = as_obj(target) {
        if let Some(iwin) = iframe_win_for_target(scope, global, tobj) {
            let sk_s = v8_str(scope, "diting#iframe-ev-stack");
            let sk = v8::Private::for_api(scope, Some(sk_s));
            if let Some(stack) = iwin.get_private(scope, sk).and_then(as_arr) {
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
    if ty == "click" {
        if as_obj(target).is_some_and(|tobj| prop_bool(scope, tobj, "_ditingClickInProgress")) {
            return None;
        }
        if let Some(override_ret) = super::event_subclasses::act_post_click(scope, global, ev, flip)
        {
            rv.set_bool(override_ret);
        }
        return None;
    }
    let is_doc_dcl = ty == "DOMContentLoaded"
        && get_prop(scope, global, "document").is_some_and(|d| target.strict_equals(d));
    if target.strict_equals(global.into()) || is_doc_dcl {
        if ty == "DOMContentLoaded"
            && crate::webidl::perf::perf_api::take_lifecycle_flag(scope, global, "_pendingDclLifecycle")
        {
            crate::webidl::perf::perf_api::stamp_page_lifecycle_timing(scope, global, "dcl-end");
        } else if target.strict_equals(global.into())
            && ty == "load"
            && crate::webidl::perf::perf_api::take_lifecycle_flag(scope, global, "_pendingPageLoadLifecycle")
        {
            // Microtasks queued inside `load` handlers must still see
            // `loadEventEnd === 0` before the load task completes.
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
            crate::webidl::perf::perf_api::stamp_page_lifecycle_timing(scope, global, "load-end");
            crate::webidl::perf::perf_api::set_lifecycle_flag(
                scope,
                global,
                "_pendingPageshowLifecycle",
                true,
            );
            {
                v8::tc_scope!(let tc, scope);
                let ps_ev = prop_fn(tc, global, "PageTransitionEvent").and_then(|ctor| {
                    let t = v8_str(tc, "pageshow");
                    let init = v8::Object::new(tc);
                    set_prop_bool(tc, init, "persisted", false);
                    ctor.new_instance(tc, &[t.into(), init.into()])
                });
                if let Some(ev_obj) = ps_ev {
                    let _ = call_method(tc, global, "dispatchEvent", &[ev_obj.into()]);
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            crate::webidl::perf::perf_api::set_lifecycle_flag(
                scope,
                global,
                "_pendingPageshowLifecycle",
                false,
            );
        }
        return None;
    }
});

webidl_cb!(fn cb_eh_registered(scope, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let target = as_obj(args.get(0))?;
    let ty_val = args.get(1);
    let ty_str = ty_val.to_rust_string_lossy(scope);
    let set = priv_get(scope, target, PRIV_ET_LIVE_TYPES)
        .and_then(as_set)
        .unwrap_or_else(|| {
            let s = v8::Set::new(scope);
            priv_set(scope, target, PRIV_ET_LIVE_TYPES, s.into());
            s
        });
    let ts = v8_str(scope, &ty_str);
    let _ = set.add(scope, ts.into());
    let arr = read_arr(scope, global, slot)?;
    let is_anim_ev = ty_val.is_string()
        && (ty_str.starts_with("animation")
            || matches!(
                ty_str.as_str(),
                "webkitAnimationStart" | "webkitAnimationIteration" | "webkitAnimationEnd"
            ));
    if is_anim_ev {
        let is_win_or_doc = target.strict_equals(global.into())
            || prop_obj(scope, global, "document")
                .is_some_and(|d| target.strict_equals(d.into()));
        let is_node = !is_win_or_doc
            && idx_obj(scope, arr, 0)
                .is_some_and(|nc| is_instance_of_ctor(scope, target.into(), nc));
        if is_win_or_doc
            || (is_node
                && call_global(scope, global, "_nodeInDocument", &[target.into()])
                    .is_some_and(|v| v.boolean_value(scope)))
        {
            let root = prop_obj(scope, global, "document")
                .and_then(|d| get_prop(scope, d, "body"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| target.into());
            let _ = call_global(scope, global, "_scheduleAnimationCheck", &[root]);
        }
    }
});

webidl_cb!(fn cb_eh_unregistered(scope, args) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let ty_str = args.get(1).to_rust_string_lossy(scope);
    if let Some(set) = priv_get(scope, target, PRIV_ET_LIVE_TYPES).and_then(as_set) {
        let ts = v8_str(scope, &ty_str);
        let _ = set.delete(scope, ts.into());
    }
});

pub fn install_event_hooks(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let reg = priv_get_fn(scope, global, b"diting#g:event_hooks_set");
    priv_delete(scope, global, b"diting#g:event_hooks_set");

    let node_c = get_prop(scope, global, "Node").unwrap_or_else(|| v8::undefined(scope).into());
    let doc_c = get_prop(scope, global, "document").unwrap_or_else(|| v8::undefined(scope).into());
    let port_c =
        get_prop(scope, global, "MessagePort").unwrap_or_else(|| v8::undefined(scope).into());

    let state = v8::Array::new(scope, 3);
    state.set_index(scope, 0, node_c);
    state.set_index(scope, 1, doc_c);
    state.set_index(scope, 2, port_c);
    let slot = alloc_patch_slot(scope, global, state.into());
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let has_fn = mk_fn(scope, cb_et_has_listeners, "etHasListeners", 2, data);
    priv_set(scope, global, b"diting#g:etHasListeners", has_fn.into());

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
        let tv = v8::Boolean::new(scope, true);
        priv_set(scope, hooks, PRIV_NATIVE_EVENT_HOOKS, tv.into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = register.call(scope, undef, &[hooks.into()]);
    }

    if let (Some(nc), Some(oc)) = (as_obj(node_c), prop_obj(scope, global, "Object")) {
        if let Some(nproto) = prop_obj(scope, nc, "prototype") {
            for m in ["addEventListener", "removeEventListener", "dispatchEvent"] {
                let mk = v8_str(scope, m);
                let is_cfg = call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[nproto.into(), mk.into()],
                )
                .and_then(as_obj)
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
