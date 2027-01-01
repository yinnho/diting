//! Unified live `WindowProxy` for `<iframe>` elements.
//!
//! Preserves `WindowProxy` object identity across same-origin, `srcdoc`,
//! cross-origin, and sandboxed navigations while dynamically enforcing
//! cross-origin access restrictions against the iframe's current `_iframeWin`.

use super::iframe_doc::def_own_val;
use super::iframe_nav::{
    find_named_child_frame, frame_el_of_win, is_ascii_digits, is_same_origin_frame, is_xo_allowed,
    throw_xo_sec_err,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_i32, idx_obj, priv_call, priv_get_obj, priv_set, prop_arr,
    prop_bool, prop_obj, set_prop_bool, webidl_cb,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{get_prop, set_prop};
use crate::webidl::finalize::finalize_window::{make_native_fn, read_patch_slot};
use std::rc::Rc;
use v8::Local;

const WIN_PROXY_TARGET_MAGIC: i32 = 0x5750_5859;
const CTX_EMBEDDER_SLOT_WIN_PROXY: i32 = 3;

struct WinProxyCtxMarker;

#[inline]
fn win_proxy_dummy_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let p = Local::<v8::Proxy>::try_from(obj).ok()?;
    if p.is_revoked() {
        return None;
    }
    let target = as_obj(p.get_target(scope))?;
    if target.internal_field_count() != 3 {
        return None;
    }
    let tag_v: Local<v8::Value> = target.get_internal_field(scope, 0)?.try_into().ok()?;
    (tag_v.int32_value(scope) == Some(WIN_PROXY_TARGET_MAGIC)).then_some(target)
}

#[inline]
fn win_proxy_field<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'_, v8::Object>,
    slot: usize,
) -> Option<Local<'s, v8::Value>> {
    target.get_internal_field(scope, slot)?.try_into().ok()
}

/// Zero-`LookupIterator` lookup of `el`'s `WindowProxy` stored on the active
/// child iframe `v8::Context`'s embedder data (V8-GC-traced, zero `v8::Weak`).
#[inline]
pub(crate) fn cached_window_proxy_for_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let cur = scope.get_current_context();
    cur.get_slot::<WinProxyCtxMarker>()?;
    let pair = cur
        .get_embedder_data(scope, CTX_EMBEDDER_SLOT_WIN_PROXY)
        .and_then(as_arr)?;
    pair.get_index(scope, 0)
        .is_some_and(|e| e.strict_equals(el.into()))
        .then(|| idx_obj(scope, pair, 1))
        .flatten()
}

/// Store `(el, proxy)` on `w`'s own active child `v8::Context` embedder data
/// so subsequent iframe dispatches skip `el.get_private(diting#iframeWinProxy)`
/// without retaining any external root across iframe disposal.
#[inline]
pub(crate) fn cache_window_proxy_in_child_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    w: Local<'_, v8::Object>,
    proxy: Local<'_, v8::Object>,
) {
    if crate::dom_wrapper::fast_ptrs_from_iso(scope).is_none() {
        return;
    }
    let cur = scope.get_current_context();
    let cur_g = cur.global(scope);
    if !cur_g.strict_equals(top_global.into())
        && matches!(
            crate::dom_wrapper::iframe_fast_unwrap_win(scope, cur_g),
            crate::dom_wrapper::UnwrapWinLookup::Unwrapped(cw) if cw.strict_equals(w.into())
        )
    {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, el.into());
        pair.set_index(scope, 1, proxy.into());
        cur.set_embedder_data(CTX_EMBEDDER_SLOT_WIN_PROXY, pair.into());
        cur.set_slot(Rc::new(WinProxyCtxMarker));
    }
}

/// Zero-trap, zero-`priv_get` active check & backing `_IframeWindow` for a `WindowProxy`.
#[inline]
pub(crate) fn fast_window_proxy_active_and_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proxy: Local<'_, v8::Object>,
) -> Option<(bool, Option<Local<'s, v8::Object>>)> {
    let target = win_proxy_dummy_target(scope, proxy)?;
    let el = win_proxy_field(scope, target, 2).and_then(as_obj)?;
    let holder = win_proxy_field(scope, target, 1).and_then(as_arr)?;
    let live_w = idx_obj(scope, holder, 2)?;
    let rid = crate::dom_wrapper::iframe_fast_win_realm_id(scope, live_w)?;
    let doc = crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid)?;
    let ok = crate::dom_wrapper::iframe_fast_doc_iframe_el(scope, doc)
        .is_some_and(|del| del.strict_equals(el.into()))
        && crate::dom_wrapper::iframe_fast_doc_win(scope, doc)
            .is_some_and(|dw| dw.strict_equals(live_w.into()))
        && crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, doc) == Some(true);
    ok.then_some((true, Some(live_w)))
}

#[inline]
fn el_extra_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
    slot: usize,
    key: &[u8],
) -> Option<Local<'s, v8::Value>> {
    if !el.is_proxy() {
        let pk = crate::realm_state::cached_extra_priv(scope, slot, key);
        el.get_private(scope, pk)
    } else {
        crate::webidl::core::v8_util::priv_get(scope, el, key)
    }
}

fn live_win_from_holder<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(el) = idx_obj(scope, holder, 1)
        && let Some(w) = el_extra_priv(scope, el, 1, b"diting#iframeWin")
            .and_then(as_obj)
            .or_else(|| prop_obj(scope, el, "_iframeWin"))
    {
        return Some(w);
    }
    idx_obj(scope, holder, 2)
}

fn holder_is_same_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Array>,
) -> bool {
    let cur_win = live_win_from_holder(scope, holder);
    holder_is_same_origin_with_win(scope, global, holder, cur_win)
}

fn holder_is_same_origin_with_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Array>,
    cur_win: Option<Local<'_, v8::Object>>,
) -> bool {
    if let Some(el) = idx_obj(scope, holder, 1) {
        if el_extra_priv(scope, el, 0, b"diting#iframeBlocked")
            .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope))
        {
            return false;
        }
        if let Some(inc) = super::iframe_nav::active_incumbent_window(scope, global) {
            if holder
                .get_index(scope, 0)
                .is_some_and(|p| inc.strict_equals(p))
                || cur_win.is_some_and(|w| inc.strict_equals(w.into()))
            {
                return true;
            }
        } else if let Some(w) = cur_win
            && crate::dom_wrapper::iframe_fast_is_win_xo_or_sb(scope, w) == Some(false)
            && !super::iframe_context::any_iframe_domain_set(scope)
            && el_extra_priv(scope, el, 1, b"diting#iframeWin")
                .and_then(as_obj)
                .is_some_and(|ew| ew.strict_equals(w.into()))
            && let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
            && nid >= 0
            && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                h.is_connected(nid) && !h.has_attribute(nid, "sandbox")
            }) == Some(true)
        {
            return true;
        }
        return is_same_origin_frame(scope, global, el);
    }
    let Some(target_win) = cur_win else {
        return false;
    };
    let caller_win = super::iframe_nav::active_incumbent_window(scope, global)
        .and_then(as_obj)
        .unwrap_or(global);
    caller_win.strict_equals(target_win.into())
        || super::iframe_nav::is_same_origin_domain_windows(
            scope,
            global,
            Some(caller_win),
            Some(target_win),
        )
}

pub(crate) fn is_window_proxy(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    win_proxy_dummy_target(scope, obj).is_some()
}

pub(crate) fn is_same_origin_window_proxy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proxy: Local<'_, v8::Object>,
) -> bool {
    let Some(target) = win_proxy_dummy_target(scope, proxy) else {
        return false;
    };
    win_proxy_field(scope, target, 1)
        .and_then(as_arr)
        .is_some_and(|h| holder_is_same_origin(scope, global, h))
}

pub(crate) fn unwrap_window_proxy_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    proxy: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let target = win_proxy_dummy_target(scope, proxy)?;
    win_proxy_field(scope, target, 2).and_then(as_obj)
}

#[rustfmt::skip]
fn should_bind_window_proxy_method(prop: &str) -> bool {
    matches!(
        prop,
        "postMessage" | "setTimeout" | "clearTimeout" | "setInterval" | "clearInterval"
        | "requestAnimationFrame" | "cancelAnimationFrame" | "getComputedStyle" | "matchMedia"
        | "getSelection" | "fetch" | "close" | "focus" | "blur" | "scrollTo" | "scrollBy"
        | "scroll"
    )
}

pub(crate) fn clear_window_proxy_listeners(
    scope: &mut v8::PinScope<'_, '_>,
    proxy: Local<'_, v8::Object>,
) {
    let name = crate::webidl::fetch::blob_form::v8_str(scope, "diting#et-listeners");
    let key = v8::Private::for_api(scope, Some(name));
    let _ = proxy.delete_private(scope, key);
}

pub(crate) fn event_target_for_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let win_s = Local::new(scope, win);
    if let Some(el) = frame_el_of_win(scope, win_s)
        && super::iframe_nav::is_same_origin_with_host(scope, global, el)
        && let Some(p) = ensure_xo_window_proxy(scope, global, Some(el), win_s).and_then(as_obj)
    {
        return p;
    }
    win_s
}

webidl_cb!(pub(crate) fn cb_xo_loc_replace(scope, args) -> Option<()> {
    let holder = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let target = live_win_from_holder(scope, holder)?;
    if let Some(loc) = prop_obj(scope, target, "location")
        && let Some(rep_fn) = crate::webidl::core::v8_util::prop_fn(scope, loc, "replace")
    {
        let _ = super::iframe_xo_wrap::call_xo_forwarded(
            scope,
            rep_fn,
            loc.into(),
            &[args.get(0)],
            false,
        );
    }
});

fn is_protected_window_prop(prop: &str) -> bool {
    matches!(
        prop,
        "window"
            | "self"
            | "frames"
            | "globalThis"
            | "document"
            | "location"
            | "top"
            | "_url"
            | "_parentWin"
            | "_iframeWin"
            | "_iframeDoc"
            | "_iframeWinProxy"
    )
}

// data: [holder, op]
// op: 0=get, 1=set, 2=has, 3=getOwnPropertyDescriptor, 4=deleteProperty, 5=defineProperty, 6=getPrototypeOf, 7=ownKeys
webidl_cb!(pub(crate) fn cb_xo_loc_trap(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let holder = idx_arr(scope, cfg, 0)?;
    let target = live_win_from_holder(scope, holder)?;
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let prop = args.get(1);
    if holder_is_same_origin(scope, global, holder)
        && let Some(loc) = prop_obj(scope, target, "location")
            && let Some(refl) = prop_obj(scope, global, "Reflect") {
                match op {
                    0 => {
                        rv_opt(&mut rv, call_method(scope, refl, "get", &[loc.into(), prop]));
                        return None;
                    }
                    1 => {
                        rv_opt(
                            &mut rv,
                            call_method(scope, refl, "set", &[loc.into(), prop, args.get(2)]),
                        );
                        return None;
                    }
                    2 => {
                        rv_opt(&mut rv, call_method(scope, refl, "has", &[loc.into(), prop]));
                        return None;
                    }
                    3 => {
                        let res = call_method(
                            scope,
                            refl,
                            "getOwnPropertyDescriptor",
                            &[loc.into(), prop],
                        );
                        let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
                        if caller_ctx != scope.get_current_context()
                            && let Some(dobj) = res.and_then(as_obj)
                        {
                            let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                            let cg = caller_ctx.global(cscope);
                            if super::iframe_context::is_global_xo_or_sb(cscope, cg) {
                                rv.set(
                                    super::iframe_xo_wrap::clone_desc_in_cscope(cscope, dobj)
                                        .into(),
                                );
                                return None;
                            }
                        }
                        rv_opt(&mut rv, res);
                        return None;
                    }
                    4 => {
                        rv_opt(
                            &mut rv,
                            call_method(scope, refl, "deleteProperty", &[loc.into(), prop]),
                        );
                        return None;
                    }
                    5 => {
                        rv_opt(
                            &mut rv,
                            call_method(
                                scope,
                                refl,
                                "defineProperty",
                                &[loc.into(), prop, args.get(2)],
                            ),
                        );
                        return None;
                    }
                    6 => {
                        rv_opt(&mut rv, call_method(scope, refl, "getPrototypeOf", &[loc.into()]));
                        return None;
                    }
                    7 => {
                        let res = call_method(scope, refl, "ownKeys", &[loc.into()]);
                        let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
                        if caller_ctx != scope.get_current_context()
                            && let Some(v) = res
                        {
                            let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                            let cg = caller_ctx.global(cscope);
                            if super::iframe_context::is_global_xo_or_sb(cscope, cg) {
                                rv.set(super::iframe_xo_wrap::re_realm_xo_val(cscope, v, 0));
                                return None;
                            }
                        }
                        rv_opt(&mut rv, res);
                        return None;
                    }
                    _ => {}
                }
            }
    let prop_str = if prop.is_string() {
        Some(prop.to_rust_string_lossy(scope))
    } else {
        None
    };
    match op {
        0 => {
            if prop.is_symbol() {
                rv.set_undefined();
                return None;
            }
            if let Some(ps) = prop_str {
                if ps == "replace" {
                    let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
                    let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                    let holder_l = Local::new(cscope, holder);
                    rv_opt(
                        &mut rv,
                        make_native_fn(
                            cscope,
                            cb_xo_loc_replace,
                            "replace",
                            1,
                            Some(holder_l.into()),
                        ),
                    );
                    return None;
                }
                if ps == "then" {
                    rv.set_undefined();
                    return None;
                }
            }
            throw_xo_sec_err(scope, global);
        }
        1 => {
            if prop_str.as_deref() == Some("href") {
                if let Some(loc) = prop_obj(scope, target, "location") {
                    set_prop(scope, loc, "href", args.get(2));
                }
                rv.set_bool(true);
                return None;
            }
            throw_xo_sec_err(scope, global);
        }
        2 => {
            let ok = matches!(prop_str.as_deref(), Some("href" | "replace"));
            rv.set_bool(ok);
        }
        3 => {
            if prop.is_symbol() {
                rv.set_undefined();
                return None;
            }
            if let Some(ps) = prop_str.as_deref()
                && (ps == "replace" || ps == "href") {
                    let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
                    let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                    let desc = v8::Object::new(cscope);
                    let tr = v8::Boolean::new(cscope, true);
                    let fl = v8::Boolean::new(cscope, false);
                    set_prop(cscope, desc, "configurable", tr.into());
                    set_prop(cscope, desc, "enumerable", fl.into());
                    set_prop(cscope, desc, "writable", fl.into());
                    if ps == "replace" {
                        let holder_l = Local::new(cscope, holder);
                        if let Some(rf) = make_native_fn(
                            cscope,
                            cb_xo_loc_replace,
                            "replace",
                            1,
                            Some(holder_l.into()),
                        ) {
                            set_prop(cscope, desc, "value", rf.into());
                        }
                    } else {
                        let und = v8::undefined(cscope);
                        set_prop(cscope, desc, "value", und.into());
                    }
                    rv.set(desc.into());
                    return None;
                }
            throw_xo_sec_err(scope, global);
        }
        4 | 5 => throw_xo_sec_err(scope, global),
        6 => rv.set_null(),
        7 => {
            let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
            let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
            let keys = v8::Array::new(cscope, 2);
            let hk = crate::webidl::fetch::blob_form::v8_str(cscope, "href");
            let rk = crate::webidl::fetch::blob_form::v8_str(cscope, "replace");
            keys.set_index(cscope, 0, hk.into());
            keys.set_index(cscope, 1, rk.into());
            rv.set(keys.into());
        }
        _ => {}
    }
});

webidl_cb!(pub(crate) fn cb_xo_empty_keys(scope, global, args, mut rv) {
    let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
    if let Some(holder) = read_patch_slot(scope, args.data()).and_then(as_arr)
        && holder_is_same_origin(scope, global, holder)
            && let Some(cur_win) = live_win_from_holder(scope, holder)
                && let Some(refl) = prop_obj(scope, global, "Reflect") {
                    if let Some(child_g) =
                        super::iframe_context::child_global_for_win(scope, global, cur_win)
                    {
                        let child_keys = call_method(scope, refl, "ownKeys", &[child_g.into()])
                            .and_then(as_arr);
                        let win_keys = call_method(scope, refl, "ownKeys", &[cur_win.into()])
                            .and_then(as_arr);
                        if let (Some(ck), Some(wk)) = (child_keys, win_keys) {
                            let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                            let seen = v8::Set::new(cscope);
                            let merged = v8::Array::new(cscope, 0);
                            let mut out_idx = 0u32;
                            for arr in [ck, wk] {
                                for i in 0..arr.length() {
                                    let Some(k) = arr.get_index(cscope, i) else {
                                        continue;
                                    };
                                    if seen.has(cscope, k).unwrap_or(false) {
                                        continue;
                                    }
                                    let _ = seen.add(cscope, k);
                                    merged.set_index(cscope, out_idx, k);
                                    out_idx += 1;
                                }
                            }
                            rv.set(merged.into());
                            return;
                        }
                    }
                    if let Some(keys) = call_method(scope, refl, "ownKeys", &[cur_win.into()]) {
                        if caller_ctx != scope.get_current_context() {
                            let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                            let cg = caller_ctx.global(cscope);
                            if super::iframe_context::is_global_xo_or_sb(cscope, cg) {
                                rv.set(super::iframe_xo_wrap::re_realm_xo_val(cscope, keys, 0));
                                return;
                            }
                        }
                        rv.set(keys);
                        return;
                    }
                }
    let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
    rv.set(v8::Array::new(cscope, 0).into());
});

// data: [xo_loc, holder([proxy, el, fallback_win]), op]
// op: 0=get, 1=set, 2=has, 3=getOwnPropertyDescriptor, 4=deleteProperty, 5=defineProperty, 6=getPrototypeOf
webidl_cb!(pub(crate) fn cb_xo_win_trap(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let holder = idx_arr(scope, cfg, 1)?;
    let op = idx_i32(scope, cfg, 2).unwrap_or(-1);
    let prop = args.get(1);
    let mut prop_buf = [0u8; 48];
    let prop_owned;
    let prop_str: Option<&str> = if let Ok(s) = Local::<v8::String>::try_from(prop) {
        if let Some(fast) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut prop_buf) {
            Some(fast)
        } else {
            prop_owned = s.to_rust_string_lossy(scope);
            Some(prop_owned.as_str())
        }
    } else {
        None
    };
    let cur_win = live_win_from_holder(scope, holder);
    let same_origin = holder_is_same_origin_with_win(scope, global, holder, cur_win);

    if same_origin {
        let Some(cur_win) = cur_win else {
            match op {
                0 => match prop_str {
                    Some("closed") => rv.set_bool(true),
                    Some("window" | "self" | "frames" | "globalThis") => {
                        rv_opt(&mut rv, holder.get_index(scope, 0));
                    }
                    Some("length") => rv.set_int32(0),
                    Some("opener" | "frameElement") => rv.set_null(),
                    _ => rv.set_undefined(),
                },
                1 => rv.set_bool(true),
                2 => rv.set_bool(matches!(
                    prop_str,
                    Some("closed" | "window" | "self" | "frames" | "globalThis" | "length")
                )),
                3 => rv.set_undefined(),
                4 | 5 => rv.set_bool(false),
                6 => rv.set_null(),
                _ => {}
            }
            return None;
        };
        if op == 0
            && matches!(prop_str, Some("window" | "self" | "frames" | "globalThis"))
            && let Some(p) = holder.get_index(scope, 0)
        {
            rv.set(p);
            return None;
        }
        let child_g = super::iframe_context::child_global_for_win(scope, global, cur_win);
        let t = child_g.unwrap_or(cur_win);
        match op {
            0 => {
                if child_g.is_some()
                    && matches!(
                        prop_str,
                        Some("addEventListener" | "removeEventListener" | "dispatchEvent" | "when")
                    )
                {
                    let has_own = Local::<v8::Name>::try_from(prop)
                        .ok()
                        .and_then(|nk| t.has_own_property(scope, nk))
                        .unwrap_or(false);
                    if !has_own
                        && let Some(v) = cur_win.get(scope, prop) {
                            rv.set(v);
                            return None;
                        }
                }
                if let Some(v) = t.get(scope, prop) {
                    if child_g.is_some() && prop_str == Some("eval")
                        && let (Some(orig_e), Some(inc_e)) = (
                            crate::webidl::core::v8_util::priv_get(
                                scope,
                                t,
                                super::iframe_context::PRIV_ORIG_CHILD_EVAL,
                            ),
                            crate::webidl::core::v8_util::priv_get(
                                scope,
                                t,
                                super::iframe_context::PRIV_INCUMBENT_CHILD_EVAL,
                            ),
                        )
                            && v.strict_equals(orig_e) {
                                rv.set(inc_e);
                                return None;
                            }
                    if child_g.is_none()
                        && v.is_function()
                        && prop_str.is_some_and(should_bind_window_proxy_method)
                        && let Some(f) = as_obj(v)
                            && let Some(bound) = call_method(scope, f, "bind", &[cur_win.into()]) {
                                rv.set(bound);
                                return None;
                            }
                    rv.set(v);
                }
            }
            1 => {
                if prop_str == Some("location")
                    && let Some(loc) = prop_obj(scope, cur_win, "location") {
                        let hk = crate::webidl::fetch::blob_form::v8_str(scope, "href");
                        let ok = loc.set(scope, hk.into(), args.get(2)).unwrap_or(false);
                        rv.set_bool(ok);
                        return None;
                    }
                let ok = t.set(scope, prop, args.get(2)).unwrap_or(false);
                rv.set_bool(ok);
            }
            2 => {
                let ok = t.has(scope, prop).unwrap_or(false);
                rv.set_bool(ok);
            }
            3 => {
                if let Some(oc) = prop_obj(scope, global, "Object") {
                    let desc = call_method(
                        scope,
                        oc,
                        "getOwnPropertyDescriptor",
                        &[t.into(), prop],
                    )
                    .and_then(as_obj)
                    .or_else(|| {
                        child_g?;
                        call_method(
                            scope,
                            oc,
                            "getOwnPropertyDescriptor",
                            &[cur_win.into(), prop],
                        )
                        .and_then(as_obj)
                    });
                    if let Some(dobj) = desc {
                        if matches!(
                            prop_str,
                            Some("window" | "self" | "frames" | "globalThis")
                        )
                            && let Some(p) = holder.get_index(scope, 0) {
                                set_prop(scope, dobj, "value", p);
                            }
                        set_prop_bool(scope, dobj, "configurable", true);
                        let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
                        if caller_ctx != scope.get_current_context() {
                            let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                            let cg = caller_ctx.global(cscope);
                            if super::iframe_context::is_global_xo_or_sb(cscope, cg) {
                                rv.set(
                                    super::iframe_xo_wrap::clone_desc_in_cscope(cscope, dobj)
                                        .into(),
                                );
                                return None;
                            }
                        }
                        rv.set(dobj.into());
                        return None;
                    }
                }
                rv.set_undefined();
            }
            4 => {
                if prop_str.is_some_and(is_protected_window_prop) {
                    rv.set_bool(false);
                    return None;
                }
                if let Some(oc) = prop_obj(scope, global, "Object")
                    && let Some(d) = call_method(
                        scope,
                        oc,
                        "getOwnPropertyDescriptor",
                        &[t.into(), prop],
                    )
                    .and_then(as_obj)
                        && !prop_bool(scope, d, "configurable") {
                            rv.set_bool(false);
                            return None;
                        }
                let ok = t.delete(scope, prop).unwrap_or(false);
                if ok && child_g.is_some()
                    && let Ok(name_k) = Local::<v8::Name>::try_from(prop)
                        && cur_win.has_own_property(scope, name_k).unwrap_or(false) {
                            let ok2 = cur_win.delete(scope, prop).unwrap_or(false);
                            rv.set_bool(ok2);
                            return None;
                        }
                rv.set_bool(ok);
            }
            5 => {
                if matches!(
                    prop_str,
                    Some("window" | "document" | "location" | "top")
                ) {
                    rv.set_bool(false);
                    return None;
                }
                let desc_v = args.get(2);
                let mut effective_desc = desc_v;
                if let Some(dobj) = as_obj(desc_v) {
                    let ck = crate::webidl::fetch::blob_form::v8_str(scope, "configurable");
                    if dobj.has(scope, ck.into()).unwrap_or(false) {
                        if !prop_bool(scope, dobj, "configurable") {
                            // HTML WindowProxy.[[DefineOwnProperty]]: reject
                            // configurable:false without mutating `t` (also
                            // satisfies JSProxy invariant on dummy_target).
                            rv.set_bool(false);
                            return None;
                        }
                    } else if let Some(oc) = prop_obj(scope, global, "Object") {
                        // Omitted `configurable` on a new property defaults to
                        // configurable:true on WindowProxy so subsequent
                        // getOwnPropertyDescriptor / redefine stays consistent.
                        let cloned = v8::Object::new(scope);
                        let _ = call_method(scope, oc, "assign", &[cloned.into(), dobj.into()]);
                        set_prop_bool(scope, cloned, "configurable", true);
                        effective_desc = cloned.into();
                    }
                }
                let ok = prop_obj(scope, global, "Reflect")
                    .and_then(|r| {
                        call_method(scope, r, "defineProperty", &[t.into(), prop, effective_desc])
                    })
                    .is_some_and(|v| v.boolean_value(scope));
                rv.set_bool(ok);
            }
            6 => {
                if let Some(proto) = cur_win.get_prototype(scope) {
                    rv.set(proto);
                } else {
                    rv.set_null();
                }
            }
            _ => {}
        }
        return None;
    }

    match op {
        0 => {
            if prop.is_symbol() {
                rv.set_undefined();
                return None;
            }
            if let Some(ps) = prop_str {
                if ps == "then" {
                    rv.set_undefined();
                    return None;
                }
                if ps == "location" {
                    rv_opt(&mut rv, cfg.get_index(scope, 0));
                    return None;
                }
                if ps == "window" || ps == "self" || ps == "frames" {
                    rv_opt(&mut rv, holder.get_index(scope, 0));
                    return None;
                }
                if cur_win.is_none() {
                    if ps == "closed" {
                        rv.set_bool(true);
                        return None;
                    }
                    if ps == "length" {
                        rv.set_int32(0);
                        return None;
                    }
                }
                if ps == "top" || ps == "parent" {
                    if cur_win.is_some_and(|t| t.strict_equals(global.into())) {
                        rv_opt(&mut rv, holder.get_index(scope, 0));
                        return None;
                    }
                    if let Some(t) = cur_win
                        && let Some(v) = t.get(scope, prop) {
                            let inc = super::iframe_nav::active_incumbent_window(scope, global);
                            let top_px = top_xo_window_proxy(scope, global);
                            let is_top_val = v.strict_equals(global.into())
                                || top_px.is_some_and(|tp| v.strict_equals(tp));
                            if is_top_val {
                                let caller_same_with_top = inc.is_none_or(|iw| {
                                    super::iframe_nav::frame_el_of_win(scope, iw).is_some_and(|fe| {
                                        super::iframe_nav::is_same_origin_with_host(
                                            scope, global, fe,
                                        )
                                    }) || super::iframe_nav::is_same_origin_domain_windows(
                                        scope,
                                        global,
                                        Some(iw),
                                        Some(global),
                                    )
                                });
                                if caller_same_with_top {
                                    rv.set(global.into());
                                    return None;
                                }
                                if let Some(tp) = top_px {
                                    rv.set(tp);
                                    return None;
                                }
                            } else if let Some(vo) = as_obj(v).filter(|o| !o.is_proxy()) {
                                let target_el = super::iframe_nav::frame_el_of_win(scope, vo);
                                let same = if let Some(fe) = target_el {
                                    super::iframe_nav::is_same_origin_frame(scope, global, fe)
                                } else {
                                    let caller_o = super::iframe_nav::window_origin(
                                        scope, global, inc, "",
                                    );
                                    let target_o = super::iframe_nav::window_origin(
                                        scope,
                                        global,
                                        Some(vo),
                                        "",
                                    );
                                    (!caller_o.is_empty()
                                        && caller_o != "null"
                                        && caller_o == target_o)
                                        || super::iframe_nav::is_same_origin_domain_windows(
                                            scope,
                                            global,
                                            inc,
                                            Some(vo),
                                        )
                                };
                                if !same
                                    && let Some(xp) =
                                        ensure_xo_window_proxy(scope, global, target_el, vo)
                                    {
                                        rv.set(xp);
                                        return None;
                                    }
                            }
                            rv.set(v);
                            return None;
                        }
                }
                if let Some(t) = cur_win {
                    if is_ascii_digits(ps) || is_xo_allowed(ps) {
                        if is_ascii_digits(ps)
                            && let Ok(idx) = ps.parse::<u32>() {
                                let child_w = t
                                    .get(scope, prop)
                                    .filter(|v| !v.is_undefined())
                                    .or_else(|| {
                                        let arr = prop_arr(scope, t, "__ditingFrames")?;
                                        let fe = idx_obj(scope, arr, idx)?;
                                        priv_call(scope, global, b"diting#g:frameWindowFace", &[fe.into()])
                                            .or_else(|| get_prop(scope, fe, "contentWindow"))
                                    });
                                if let Some(cw) = child_w {
                                    if let (Some(cw_obj), Some(inc)) = (
                                        as_obj(cw),
                                        super::iframe_nav::active_incumbent_window(scope, global),
                                    ) {
                                        let target_win = unwrap_window_proxy_el(scope, global, cw_obj)
                                            .and_then(|fe| prop_obj(scope, fe, "_iframeWin"))
                                            .unwrap_or(cw_obj);
                                        if target_win.strict_equals(inc.into())
                                            && let Some(cg) =
                                                super::iframe_context::existing_child_global_for_win(
                                                    scope, inc,
                                                )
                                            {
                                                rv.set(cg.into());
                                                return None;
                                            }
                                    }
                                    rv.set(cw);
                                    return None;
                                }
                                rv.set_undefined();
                                return None;
                            }
                        if let Some(v) = t.get(scope, prop) {
                            if v.is_function() {
                                // Wrap cross-origin allowed methods (`postMessage`, `close`,
                                // `focus`, `blur`) in a caller-realm native forwarder instead
                                // of parent `f.bind(t)` so `top.postMessage.constructor(...)`
                                // stays inside the caller's realm and cannot reach parent `Function`.
                                let caller_ctx =
                                    super::iframe_xo_wrap::xo_caller_context(scope, global);
                                let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                                let pair = v8::Array::new(cscope, 2);
                                pair.set_index(cscope, 0, v);
                                pair.set_index(cscope, 1, t.into());
                                let fn_len = as_obj(v)
                                    .and_then(|vo| {
                                        crate::webidl::core::v8_util::prop_i32(cscope, vo, "length")
                                    })
                                    .unwrap_or(0);
                                let fwd_cb = |sc: &mut v8::PinScope<'_, '_>,
                                              args: v8::FunctionCallbackArguments<'_>,
                                              rv: v8::ReturnValue<'_, v8::Value>| {
                                    diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |s, args, mut rv| {
                                        let Some(p) = as_arr(args.data()) else {
                                            return;
                                        };
                                        let Some(orig) = p.get_index(s, 0).and_then(crate::webidl::core::v8_util::as_fn) else {
                                            return;
                                        };
                                        let Some(recv) = p.get_index(s, 1) else {
                                            return;
                                        };
                                        let argc = args.length().max(0) as usize;
                                        let mut fwd = Vec::with_capacity(argc);
                                        for i in 0..argc {
                                            fwd.push(args.get(i as i32));
                                        }
                                        rv_opt(
                                            &mut rv,
                                            super::iframe_xo_wrap::call_xo_forwarded(
                                                s, orig, recv, &fwd, false,
                                            ),
                                        );
                                    });
                                };
                                if let Some(bound) = v8::Function::builder(fwd_cb)
                                    .data(pair.into())
                                    .length(fn_len)
                                    .constructor_behavior(v8::ConstructorBehavior::Throw)
                                    .build(cscope)
                                {
                                    let ns = crate::webidl::fetch::blob_form::v8_str(cscope, ps);
                                    bound.set_name(ns);
                                    rv.set(bound.into());
                                    return None;
                                }
                            }
                            rv.set(v);
                            return None;
                        }
                    }
                    if let Some(named_child) = find_named_child_frame(scope, global, t, ps) {
                        rv.set(named_child);
                        return None;
                    }
                }
            }
            throw_xo_sec_err(scope, global);
        }
        1 => {
            if prop_str == Some("location") {
                if let Some(t) = cur_win
                    && let Some(loc) = prop_obj(scope, t, "location") {
                        set_prop(scope, loc, "href", args.get(2));
                    }
                rv.set_bool(true);
                return None;
            }
            throw_xo_sec_err(scope, global);
        }
        2 => {
            let ok = prop_str
                .map(|ps| {
                    is_ascii_digits(ps)
                        || is_xo_allowed(ps)
                        || cur_win
                            .and_then(|t| find_named_child_frame(scope, global, t, ps))
                            .is_some()
                })
                .unwrap_or(false);
            rv.set_bool(ok);
        }
        3 => {
            if prop.is_symbol() {
                rv.set_undefined();
                return None;
            }
            if let Some(ps) = prop_str
                && is_xo_allowed(ps) {
                    let caller_ctx = super::iframe_xo_wrap::xo_caller_context(scope, global);
                    let cscope = &mut v8::ContextScope::new(scope, caller_ctx);
                    let desc = v8::Object::new(cscope);
                    let tr = v8::Boolean::new(cscope, true);
                    let fl = v8::Boolean::new(cscope, false);
                    let und = v8::undefined(cscope);
                    set_prop(cscope, desc, "configurable", tr.into());
                    set_prop(cscope, desc, "enumerable", fl.into());
                    set_prop(cscope, desc, "writable", fl.into());
                    set_prop(cscope, desc, "value", und.into());
                    rv.set(desc.into());
                    return None;
                }
            throw_xo_sec_err(scope, global);
        }
        4 | 5 => throw_xo_sec_err(scope, global),
        6 => rv.set_null(),
        _ => {}
    }
});

pub(crate) fn top_xo_window_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    const PRIV_TOP_XO_PROXY: &[u8] = b"diting#g:topXoWinProxy";
    if let Some(cached) = crate::webidl::core::v8_util::priv_get(scope, global, PRIV_TOP_XO_PROXY)
        .filter(|v| v.is_object())
    {
        return Some(cached);
    }
    let proxy = ensure_xo_window_proxy(scope, global, None, global)?;
    priv_set(scope, global, PRIV_TOP_XO_PROXY, proxy);
    Some(proxy)
}

pub(crate) fn ensure_xo_window_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(el) = el
        && let Some(cached) = get_prop(scope, el, "_iframeWinProxy")
        && cached.boolean_value(scope)
    {
        return Some(cached);
    }
    let holder = v8::Array::new(scope, 3);
    if let Some(el) = el {
        holder.set_index(scope, 1, el.into());
    } else {
        let nl = v8::null(scope);
        holder.set_index(scope, 1, nl.into());
    }
    holder.set_index(scope, 2, target.into());

    let loc_handler = v8::Object::new(scope);
    for (tname, len, op) in [
        ("get", 2, 0),
        ("set", 3, 1),
        ("has", 2, 2),
        ("getOwnPropertyDescriptor", 2, 3),
        ("deleteProperty", 2, 4),
        ("defineProperty", 3, 5),
        ("getPrototypeOf", 1, 6),
        ("ownKeys", 0, 7),
    ] {
        let loc_cfg = v8::Array::new(scope, 2);
        loc_cfg.set_index(scope, 0, holder.into());
        let ov = v8::Integer::new(scope, op);
        loc_cfg.set_index(scope, 1, ov.into());
        if let Some(f) = make_native_fn(scope, cb_xo_loc_trap, tname, len, Some(loc_cfg.into())) {
            set_prop(scope, loc_handler, tname, f.into());
        }
    }
    let loc_target = v8::Object::new(scope);
    let xo_loc = v8::Proxy::new(scope, loc_target, loc_handler)?;

    let win_handler = v8::Object::new(scope);
    for (tname, len, op) in [
        ("get", 2, 0),
        ("set", 3, 1),
        ("has", 2, 2),
        ("getOwnPropertyDescriptor", 2, 3),
        ("deleteProperty", 2, 4),
        ("defineProperty", 3, 5),
        ("getPrototypeOf", 1, 6),
    ] {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, xo_loc.into());
        cfg.set_index(scope, 1, holder.into());
        let ov = v8::Integer::new(scope, op);
        cfg.set_index(scope, 2, ov.into());
        if let Some(f) = make_native_fn(scope, cb_xo_win_trap, tname, len, Some(cfg.into())) {
            set_prop(scope, win_handler, tname, f.into());
        }
    }
    if let Some(ok_fn) = make_native_fn(scope, cb_xo_empty_keys, "ownKeys", 0, Some(holder.into()))
    {
        set_prop(scope, win_handler, "ownKeys", ok_fn.into());
    }
    let ot = v8::ObjectTemplate::new(scope);
    ot.set_internal_field_count(3);
    let dummy_target = ot.new_instance(scope)?;
    let magic: Local<v8::Value> = v8::Integer::new(scope, WIN_PROXY_TARGET_MAGIC).into();
    dummy_target.set_internal_field(0, magic.into());
    dummy_target.set_internal_field(1, Local::<v8::Value>::from(holder).into());
    let el_val: Local<v8::Value> = el.map_or_else(|| v8::null(scope).into(), Into::into);
    dummy_target.set_internal_field(2, el_val.into());
    let proxy = v8::Proxy::new(scope, dummy_target, win_handler)?;
    holder.set_index(scope, 0, proxy.into());
    if let Some(el) = el {
        def_own_val(scope, global, el, "_iframeWinProxy", proxy.into());
    }
    Some(proxy.into())
}

pub(crate) fn frame_window_face_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let target = prop_obj(scope, el, "_iframeWin")?;
    ensure_xo_window_proxy(scope, global, Some(el), target)
}

/// Update `proxy`'s fallback window slot (`holder[2]`) to `new_win` when an
/// `<iframe>` navigates to a fresh `_IframeWindow`, releasing the previous
/// navigated-away window from the long-lived `WindowProxy`.
pub(crate) fn update_window_proxy_target(
    scope: &mut v8::PinScope<'_, '_>,
    proxy: Local<'_, v8::Object>,
    new_win: Local<'_, v8::Object>,
) {
    if let Some(target) = win_proxy_dummy_target(scope, proxy)
        && let Some(holder) = win_proxy_field(scope, target, 1).and_then(as_arr)
    {
        holder.set_index(scope, 2, new_win.into());
    }
}

pub(crate) fn window_proxy_for_receiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sender_win: Option<Local<'s, v8::Object>>,
    receiver_win: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Value> {
    let Some(sw) = sender_win else {
        if let Some(rw) = receiver_win {
            let rw_top = prop_obj(scope, rw, "top");
            if rw_top.is_some_and(|t| !t.strict_equals(global.into()))
                && let Some(tp) = top_xo_window_proxy(scope, global)
            {
                return tp;
            }
        }
        return global.into();
    };
    if let Some(rw) = receiver_win
        && sw.strict_equals(rw.into())
        && let Some(cg) = super::iframe_context::existing_child_global_for_win(scope, sw)
    {
        return cg.into();
    }
    if let Some(fe) = frame_el_of_win(scope, sw) {
        if let Some(aux_ret) = prop_obj(scope, fe, "_auxPopupReturn") {
            return aux_ret.into();
        }
        if let Some(proxy) = frame_window_face_for(scope, global, fe) {
            return proxy;
        }
    }
    ensure_xo_window_proxy(scope, global, None, sw).unwrap_or_else(|| sw.into())
}

webidl_cb!(pub(crate) fn cb_frame_window_face(scope, global, args, mut rv) {
    let Some(el) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    if let Some(face) = frame_window_face_for(scope, global, el) {
        rv.set(face);
    } else {
        rv.set_null();
    }
});

pub(crate) fn eval_code_in_iframe_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'_, v8::Object>,
    code: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    super::iframe_context::eval_in_child(scope, global, w, code)
}

/// Compile and execute a classic `<script>` natively inside the iframe's child
/// `v8::Context` (real per-realm intrinsics, native global lexical environment
/// across sibling `<script>`s, zero `with(__scope)` / regex hoisting, and
/// `eval()` / `new Function()` inside the script still gated by V8's codegen
/// callback).
pub(crate) fn exec_script_in_iframe_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'_, v8::Object>,
    code_str: &str,
    script_url: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    super::iframe_context::exec_script_in_child(scope, global, w, code_str, script_url)
}

pub(crate) fn exec_script_in_iframe_window_with_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'_, v8::Object>,
    code_str: &str,
    script_url: Option<&str>,
    host_opts: Option<&diting_runtime::modules::ScriptHostOptions>,
) -> Option<Local<'s, v8::Value>> {
    super::iframe_context::exec_script_in_child_with_options(
        scope, global, w, code_str, script_url, host_opts,
    )
}

pub(crate) fn is_iframe_win_live(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> bool {
    let win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    if let Some(rid) = crate::dom_wrapper::iframe_fast_win_realm_id(scope, win)
        && let Some(doc) = crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid)
        && crate::dom_wrapper::iframe_fast_doc_win(scope, doc)
            .is_some_and(|dw| dw.strict_equals(win.into()))
        && crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, doc) == Some(true)
    {
        return true;
    }
    if prop_bool(scope, win, "closed")
        || crate::webidl::core::v8_util::priv_get(
            scope,
            win,
            super::iframe_context::PRIV_IFRAME_DISPOSED,
        )
        .is_some_and(|v| v.boolean_value(scope))
    {
        return false;
    }
    let Some(fe) = super::iframe_nav::frame_el_of_win(scope, win) else {
        return true;
    };
    if let Some(cur_win) = prop_obj(scope, fe, "_iframeWin")
        && !cur_win.strict_equals(win.into())
    {
        return false;
    }
    if prop_bool(scope, fe, "isConnected")
        || prop_bool(scope, fe, "_isAuxPopup")
        || prop_bool(scope, fe, "_iframeUnloading")
    {
        return true;
    }
    let mut cur = get_prop(scope, fe, "parentNode");
    for _ in 0..512 {
        let Some(cv) = cur.filter(|v| v.is_object() && !v.is_null()) else {
            break;
        };
        let Some(co) = as_obj(cv) else {
            break;
        };
        if prop_bool(scope, co, "_isIframeDocRoot") {
            return true;
        }
        cur = get_prop(scope, co, "parentNode");
    }
    false
}

/// Effective URL of an iframe window for SameSite / site-for-cookies classification:
/// `"null"` when its container iframe is sandboxed without `allow-same-origin`,
/// otherwise its `http://`/`https://` URL when present.
pub(crate) fn iframe_window_site_url(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<String> {
    let fe_opt = frame_el_of_win(scope, win);
    if let Some(fe) = fe_opt
        && super::iframe_nav::is_sandboxed_opaque(scope, fe)
    {
        return Some("null".to_string());
    }
    let real_win = if win.is_proxy() {
        fe_opt.and_then(|fe| {
            priv_get_obj(scope, fe, b"diting#iframeWin")
                .or_else(|| prop_obj(scope, fe, "_iframeWin"))
        })?
    } else {
        Local::new(scope, win)
    };
    let raw = get_prop(scope, real_win, "_url")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            prop_obj(scope, real_win, "document")
                .and_then(|d| get_prop(scope, d, "_url"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })?;
    if raw.starts_with("http://") || raw.starts_with("https://") {
        Some(raw)
    } else {
        None
    }
}

/// Collect the `\n`-separated ancestor chain URLs (`"null"` for any sandboxed-opaque
/// frame) used to compute RFC 6265bis §5.2.1 `site_for_cookies` without duplicating
/// eTLD+1 logic outside `diting_net`.
///
/// - When `start_el_opt` is `Some(el)` (iframe navigation or `iframe.contentDocument.cookie`),
///   `el`'s own sandbox-opaque flag is checked and then traversal walks `el._parentWin` up
///   to the top-level document (skipping `el`'s previous URL so cross-site->same-site
///   re-navigation does not poison post-commit `document.cookie`).
/// - When `start_win_opt` is `Some(w)` (subresource fetch/XHR inside an iframe), `w`
///   itself and every ancestor up to top-level are included.
pub(crate) fn collect_ancestor_chain_urls(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    start_el_opt: Option<Local<'_, v8::Object>>,
    start_win_opt: Option<Local<'_, v8::Object>>,
) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut cur_win = if let Some(el) = start_el_opt {
        if super::iframe_nav::is_sandboxed_opaque(scope, el) {
            entries.push("null".to_string());
        }
        prop_obj(scope, el, "_parentWin")
    } else {
        start_win_opt
    };
    for _ in 0..32 {
        let Some(w) = cur_win else {
            break;
        };
        if w.strict_equals(global.into()) {
            if let Some(du) = crate::document::document_url(scope)
                && (du.starts_with("http://") || du.starts_with("https://"))
            {
                entries.push(du);
            }
            break;
        }
        if let Some(fe) = frame_el_of_win(scope, w) {
            if super::iframe_nav::is_sandboxed_opaque(scope, fe) {
                entries.push("null".to_string());
            } else if let Some(u) = iframe_window_site_url(scope, w) {
                entries.push(u);
            }
            cur_win = prop_obj(scope, fe, "_parentWin");
        } else {
            if let Some(u) = iframe_window_site_url(scope, w) {
                entries.push(u);
            }
            break;
        }
    }
    entries.join("\n")
}

// HTML §7.3.3 named access on iframe child `Window`: resolves `<el id="...">`
// inside the iframe's own document when not shadowed by own/prototype
// properties on `child_proxy` / `child_proto`.
webidl_cb!(pub(super) fn cb_child_named_get(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let receiver = as_obj(args.get(2)).unwrap_or(target);
    {
        v8::tc_scope!(let tc, scope);
        let res = target.get_with_receiver(tc, prop, receiver);
        if tc.has_caught() {
            let _ = tc.rethrow();
            return None;
        }
        if let Some(v) = res
            && !v.is_undefined()
        {
            rv.set(v);
            return None;
        }
    }
    if prop.is_string()
        && let Some(win) = as_obj(args.data())
    {
        let name_s = prop.to_rust_string_lossy(scope);
        if !name_s.is_empty()
            && !name_s.starts_with('_')
            && let Some(doc) = prop_obj(scope, win, "document")
        {
            if let Some(found) =
                super::iframe_doc::iframe_doc_get_element_by_id_nid(scope, doc, &name_s)
            {
                if let Some(nid) = found {
                    let cur_g = scope.get_current_context().global(scope);
                    let top_g =
                        super::iframe_context::top_global_for_child_global(scope, cur_g)
                            .unwrap_or(cur_g);
                    rv.set(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                        scope,
                        top_g,
                        nid.raw() as i32,
                    ));
                    return None;
                }
                rv.set_undefined();
                return None;
            }
            v8::tc_scope!(let tc, scope);
            if let Some(el) = crate::webidl::fetch::blob_form::call_method(
                tc,
                doc,
                "getElementById",
                &[prop],
            )
            .filter(|v| !v.is_null_or_undefined())
            {
                rv.set(el);
                return None;
            }
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
    }
    rv.set_undefined();
});

webidl_cb!(pub(super) fn cb_child_named_has(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    if target.has(scope, prop).unwrap_or(false) {
        rv.set_bool(true);
        return None;
    }
    if prop.is_string()
        && let Some(win) = as_obj(args.data())
    {
        let name_s = prop.to_rust_string_lossy(scope);
        if !name_s.is_empty()
            && !name_s.starts_with('_')
            && let Some(doc) = prop_obj(scope, win, "document")
        {
            if let Some(found) =
                super::iframe_doc::iframe_doc_get_element_by_id_nid(scope, doc, &name_s)
            {
                rv.set_bool(found.is_some());
                return None;
            }
            v8::tc_scope!(let tc, scope);
            let found = crate::webidl::fetch::blob_form::call_method(
                tc,
                doc,
                "getElementById",
                &[prop],
            )
            .is_some_and(|v| !v.is_null_or_undefined());
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
            } else if found {
                rv.set_bool(true);
                return None;
            }
        }
    }
    rv.set_bool(false);
});
