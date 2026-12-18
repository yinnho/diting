//! Phase D1q: Native `Window.getComputedStyle` with element + pseudo `WeakMap` snapshot
//! caches and `v8::Proxy`-backed `CSSStyleDeclaration` surface.
//!
//! Replaces `computed_style.js`.

use std::collections::HashSet;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::computed_style_norm_d1q::{
    cb_cs_get_prop_prio, cb_cs_px_set, cb_cs_readonly_throw, columns_string,
    css_animation_shorthand, css_collapse4, css_computed_color, css_computed_keyword, css_expand4,
    css_pair, css_transition_shorthand, emphasis_style, font_synthesis_bits,
    is_computed_color_prop, is_css_wide_kw, is_len_unit_tok, is_rebuilt_shorthand,
    parse_border_edge, parse_columns, parse_text_decoration, prop_to_kebab,
};
pub use super::computed_style_proxy_d1q::install_computed_style;
use super::computed_style_proxy_d1q::{
    cb_cs_get_prop_val, cb_cs_item_checked, cb_cs_px_get, cb_cs_px_gopd, cb_cs_px_has,
    cb_cs_px_own_keys, cb_get_computed_style,
};
use super::computed_style_tables_d1q::default_kebab;
use super::finalize_window::{wm_get, wm_set, RawCb};

pub(crate) fn computed_style_external_refs() -> [RawCb; 11] {
    [
        cb_get_computed_style,
        cb_cs_lookup_fn,
        cb_cs_get_prop_val,
        cb_cs_get_prop_prio,
        cb_cs_item_checked,
        cb_cs_px_get,
        cb_cs_px_set,
        cb_cs_px_own_keys,
        cb_cs_px_gopd,
        cb_cs_px_has,
        cb_cs_readonly_throw,
    ]
}

/// Sentinel pseudo name marking an invalid/unknown pseudo-element argument
/// (e.g. `"::before(test)"`, `"::part(foo)"`, `":invalid"`), which per CSSOM
/// produces an empty `CSSStyleDeclaration` (`length === 0`, all values `""`).
pub(super) const INVALID_PSEUDO_SENTINEL: &str = "\0invalid";

fn is_valid_css_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80)
}

const KNOWN_PSEUDOS: &[&str] = &[
    "::before",
    "::after",
    "::first-line",
    "::first-letter",
    "::marker",
    "::backdrop",
    "::placeholder",
    "::selection",
    "::file-selector-button",
    "::cue",
    "::target-text",
    "::spelling-error",
    "::grammar-error",
    "::details-content",
    "::checkmark",
    "::picker-icon",
    "::view-transition",
];

const CURRENTCOLOR_PROPS: &[&str] = &[
    "-webkit-text-fill-color",
    "-webkit-text-stroke-color",
    "-webkit-text-emphasis-color",
    "outline-color",
    "text-decoration-color",
    "text-emphasis-color",
    "column-rule-color",
    "border-block-start-color",
    "border-block-end-color",
    "border-inline-start-color",
    "border-inline-end-color",
    "row-rule-color",
    "caret-color",
];

const EMPHASIS_KW: &[&str] = &[
    "none",
    "dot",
    "circle",
    "double-circle",
    "triangle",
    "sesame",
    "filled",
    "open",
];

/// CSSOM §6.4 `getComputedStyle(elt, pseudoElt)` pseudo-element parsing.
/// Never throws `TypeError` for string inputs:
/// - `null` / `undefined` / empty / string without leading `:` -> `Ok(None)` (element style)
/// - known pseudo-element (`::before`, `:before`, `::after`, `:after`, `::first-line`,
///   `::first-letter`, `::marker`, `::backdrop`, `::placeholder`, `::selection`, etc.)
///   -> `Ok(Some(canonical))`
/// - starts with `:` but unknown/invalid (`::before(test)`, `::part(foo)`, `:invalid`)
///   -> `Ok(Some(INVALID_PSEUDO_SENTINEL))` (empty `CSSStyleDeclaration`)
pub(super) fn normalize_pseudo_elt(
    scope: &mut v8::PinScope<'_, '_>,
    pseudo_val: Local<'_, v8::Value>,
) -> Result<Option<String>, ()> {
    if pseudo_val.is_null_or_undefined() {
        return Ok(None);
    }
    let Some(raw_js) = pseudo_val.to_string(scope) else {
        return Err(());
    };
    let raw = raw_js.to_rust_string_lossy(scope);
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || !s.starts_with(':') {
        return Ok(None);
    }
    if matches!(
        s.as_str(),
        ":before" | ":after" | ":first-line" | ":first-letter"
    ) {
        return Ok(Some(format!(":{s}")));
    }
    if KNOWN_PSEUDOS.contains(&s.as_str()) {
        return Ok(Some(s));
    }
    if let Some(rest) = s
        .strip_prefix("::highlight(")
        .or_else(|| s.strip_prefix("::view-transition-group("))
        .or_else(|| s.strip_prefix("::view-transition-image-pair("))
        .or_else(|| s.strip_prefix("::view-transition-old("))
        .or_else(|| s.strip_prefix("::view-transition-new("))
    {
        if let Some(arg) = rest.strip_suffix(')') {
            let t = arg.trim();
            if is_valid_css_ident(t) || t == "*" {
                return Ok(Some(s));
            }
        }
    }
    Ok(Some(INVALID_PSEUDO_SENTINEL.to_string()))
}

/// True when the computed-style proxy must behave as an empty
/// `CSSStyleDeclaration` (`length === 0`, all values `""`): either an
/// unknown/invalid pseudo-element OR an element not connected to an active
/// document (CSSOM §6.4).
pub(super) fn is_empty_computed_style(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Array>,
) -> bool {
    if ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == INVALID_PSEUDO_SENTINEL)
    {
        return true;
    }
    let Some(el) = ctx.get_index(scope, 0) else {
        return false;
    };
    let Ok(eo) = Local::<v8::Object>::try_from(el) else {
        return false;
    };
    if el.is_null_or_undefined() {
        return false;
    }
    let Some(nid) = get_prop(scope, eo, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return false;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(conn) = super::domcore_node_d2::main_doc_connected_fast(scope, global, nid) {
        return !conn;
    }
    let doc_opt = get_prop(scope, eo, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let is_conn = get_prop(scope, eo, "isConnected").is_some_and(|v| v.boolean_value(scope));
    if is_conn {
        return doc_opt
            .and_then(|doc| get_prop(scope, doc, "defaultView"))
            .is_some_and(|dv| dv.is_null());
    }
    if let Some(doc) = doc_opt {
        if get_prop(scope, doc, "defaultView").is_some_and(|v| !v.is_null_or_undefined()) {
            if let Some(iframe) = get_prop(scope, doc, "_iframeEl")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if get_prop(scope, iframe, "isConnected").is_some_and(|v| v.boolean_value(scope))
                    && call_method(scope, doc, "contains", &[el])
                        .is_some_and(|v| v.boolean_value(scope))
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Hard cap on per-realm cached `getComputedStyle` snapshots retained in
/// `global.__diting_cs_st` (FIFO eviction ring prevents V8 wrapper retention
/// from accumulating hundreds/thousands of snapshots on long-lived pages).
const CS_CACHE_CAP: u32 = 64;

fn wm_insert_bounded(
    scope: &mut v8::PinScope<'_, '_>,
    st_arr: Local<'_, v8::Array>,
    wm: Local<'_, v8::Object>,
    slots: (u32, u32),
    key: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) {
    let (ring_slot, head_slot) = slots;
    let ring = match st_arr
        .get_index(scope, ring_slot)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(r) => r,
        None => {
            let r = v8::Array::new(scope, CS_CACHE_CAP as i32);
            st_arr.set_index(scope, ring_slot, r.into());
            r
        }
    };
    let head = st_arr
        .get_index(scope, head_slot)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        % CS_CACHE_CAP;
    if let Some(old_key) = ring
        .get_index(scope, head)
        .filter(|v| !v.is_null_or_undefined() && !v.strict_equals(key))
    {
        let dk = v8::String::new_from_one_byte(scope, b"delete", v8::NewStringType::Internalized)
            .unwrap();
        if let Some(dfn) = wm
            .get(scope, dk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let _ = dfn.call(tc, wm.into(), &[old_key]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    ring.set_index(scope, head, key);
    let next = v8::Integer::new_from_unsigned(scope, (head + 1) % CS_CACHE_CAP);
    st_arr.set_index(scope, head_slot, next.into());
    wm_set(scope, wm, key, val);
}

pub(super) fn get_snapshot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
) -> Local<'s, v8::Object> {
    if !((!el.is_null() && el.is_object()) || el.is_function()) {
        return new_empty_snapshot(scope);
    }
    let Some(st) = get_prop(scope, global, "__diting_cs_st")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return new_empty_snapshot(scope);
    };
    let wm_idx = u32::from(pseudo_name.is_some());
    let Some(wm) = st
        .get_index(scope, wm_idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return new_empty_snapshot(scope);
    };
    if let Some(pn) = pseudo_name {
        let per_pseudo = match wm_get(scope, wm, el)
            .filter(|v| !v.is_undefined())
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            Some(m) => m,
            None => {
                let m = v8::Map::new(scope);
                wm_insert_bounded(scope, st, wm, (4, 5), el, m.into());
                m
            }
        };
        let pk = v8_str(scope, pn);
        if let Some(hit) = per_pseudo
            .get(scope, pk.into())
            .filter(|v| !v.is_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return hit;
        }
        let snap = new_empty_snapshot(scope);
        let _ = per_pseudo.set(scope, pk.into(), snap.into());
        return snap;
    }
    if let Some(hit) = wm_get(scope, wm, el)
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return hit;
    }
    let snap = new_empty_snapshot(scope);
    wm_insert_bounded(scope, st, wm, (2, 3), el, snap.into());
    snap
}

fn new_empty_snapshot<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let snap = v8::Object::new(scope);
    let nul = v8::null(scope);
    let neg1 = v8::Number::new(scope, -1.0);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, snap, "rendered", nul.into());
    set_prop(scope, snap, "epoch", neg1.into());
    set_prop(scope, snap, "customAll", f.into());
    set_prop(scope, snap, "hasLayout", f.into());
    snap
}

fn el_nid_and_arg2(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
) -> Option<(u32, String)> {
    let el_o = Local::<v8::Object>::try_from(el)
        .ok()
        .filter(|_| !el.is_null_or_undefined())?;
    let nid_v = get_prop(scope, el_o, "_nid").filter(|v| !v.is_null_or_undefined())?;
    let nid_i = nid_v.int32_value(scope).unwrap_or(0);
    if nid_i < 0 {
        return None;
    }
    let vp_suffix =
        if super::domcore_node_d2::main_doc_connected_fast(scope, global, nid_v).is_none() {
            get_prop(scope, el_o, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .filter(|d| get_prop(scope, *d, "_iframeEl").is_some_and(|v| v.is_object()))
                .and_then(|_| call_global(scope, global, "_ditingIframeViewport", &[el]))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ivp| get_prop(scope, ivp, "arg"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        } else {
            None
        };
    let arg2 = match (pseudo_name, vp_suffix) {
        (Some(p), Some(vp)) => format!("{p}|vp={vp}"),
        (None, Some(vp)) => format!("|vp={vp}"),
        (Some(p), None) => p.to_string(),
        (None, None) => String::new(),
    };
    Some((nid_i as u32, arg2))
}

fn call_custom_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    op_name: &str,
    extra: Option<&str>,
) -> Option<String> {
    let (nid, arg2) = el_nid_and_arg2(scope, global, el, pseudo_name)?;
    let ops =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    v8::tc_scope!(let tc, scope);
    let nv: Local<v8::Value> = v8::Integer::new_from_unsigned(tc, nid).into();
    let av: Local<v8::Value> = v8_str(tc, &arg2).into();
    let res = match extra {
        Some(p) => {
            let pv: Local<v8::Value> = v8_str(tc, p).into();
            call_method(tc, ops, op_name, &[nv, av, pv])
        }
        None => call_method(tc, ops, op_name, &[nv, av]),
    }
    .and_then(|v| Local::<v8::String>::try_from(v).ok())
    .map(|s| s.to_rust_string_lossy(tc));
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    res
}

fn hydrate_all_custom_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    snapshot: Local<'_, v8::Object>,
) {
    if get_prop(scope, snapshot, "customAll").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(rend) = get_prop(scope, snapshot, "rendered")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let t = v8::Boolean::new(scope, true);
    set_prop(scope, snapshot, "customAll", t.into());
    let Some(raw) = call_custom_op(
        scope,
        global,
        el,
        pseudo_name,
        "op_dom_custom_props_all",
        None,
    ) else {
        return;
    };
    if raw.is_empty() || raw == "{}" {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let raw_js = v8_str(tc, &raw);
    if let Some(all_obj) =
        v8::json::parse(tc, raw_js).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(keys) = all_obj.get_own_property_names(tc, Default::default()) {
            for i in 0..keys.length() {
                if !tc.can_continue() {
                    break;
                }
                if let Some(k) = keys.get_index(tc, i) {
                    if let Some(v) = all_obj.get(tc, k) {
                        let _ = rend.set(tc, k, v);
                    }
                }
            }
        }
    }
    if tc.has_caught() && tc.can_continue() {
        tc.reset();
    }
}

pub(super) fn refresh_rendered_for_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pseudo_opt = ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(snapshot) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        refresh_rendered(scope, global, el, pseudo_opt.as_deref(), snapshot, false);
        hydrate_all_custom_props(scope, global, el, pseudo_opt.as_deref(), snapshot);
    }
}

fn refresh_rendered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    need_layout: bool,
) {
    let now = call_global(scope, global, "_ditingEpochNow", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let cur_ep = get_prop(scope, snapshot, "epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let has_layout = get_prop(scope, snapshot, "hasLayout").is_some_and(|v| v.boolean_value(scope));
    if cur_ep == now && (!need_layout || has_layout) {
        return;
    }
    let nv = v8::Number::new(scope, now);
    let nul = v8::null(scope);
    let f = v8::Boolean::new(scope, false);
    let hl = v8::Boolean::new(scope, need_layout);
    set_prop(scope, snapshot, "epoch", nv.into());
    set_prop(scope, snapshot, "rendered", nul.into());
    set_prop(scope, snapshot, "customAll", f.into());
    set_prop(scope, snapshot, "hasLayout", hl.into());

    let Some((nid, mut arg2_str)) = el_nid_and_arg2(scope, global, el, pseudo_name) else {
        return;
    };
    if !need_layout {
        arg2_str.push_str("|style_only");
    }
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "computed_style");
    let ns = v8_str(tc, &nid.to_string());
    let ps = v8_str(tc, &arg2_str);
    if let Some(raw_s) = call_global(tc, global, "_domRaw", &[cmd.into(), ns.into(), ps.into()])
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
    {
        let txt = raw_s.to_rust_string_lossy(tc);
        if !txt.is_empty() && txt != "null" {
            if let Some(parsed) = v8::json::parse(tc, raw_s) {
                set_prop(tc, snapshot, "rendered", parsed);
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

fn dimension_for(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Value>,
    name: &str,
) -> Option<String> {
    let fld = match name {
        "width" | "inline-size" | "client-width" | "offset-width" => "width",
        "height" | "block-size" | "client-height" | "offset-height" => "height",
        "left" => "left",
        "top" => "top",
        "right" => "right",
        "bottom" => "bottom",
        _ => return None,
    };
    let el_o = Local::<v8::Object>::try_from(el)
        .ok()
        .filter(|_| !el.is_null_or_undefined())?;
    v8::tc_scope!(let tc, scope);
    let res = call_method(tc, el_o, "getBoundingClientRect", &[]);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let r_obj = res
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let fv = get_prop(tc, r_obj, fld).filter(|v| !v.is_null_or_undefined())?;
    let s = fv.to_string(tc)?.to_rust_string_lossy(tc);
    Some(format!("{s}px"))
}

fn read_inline_prop(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    prop: &str,
) -> String {
    if get_prop(scope, target, "getPropertyValue").is_none_or(|v| !v.is_function()) {
        return String::new();
    }
    let pv = v8_str(scope, prop);
    v8::tc_scope!(let tc, scope);
    let out = call_method(tc, target, "getPropertyValue", &[pv.into()])
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_default();
    if tc.has_caught() {
        tc.reset();
    }
    // Never leak raw unresolved `var(...)` tokens through the inline fallback.
    if out
        .as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"var("))
    {
        return String::new();
    }
    out
}

pub(super) fn rendered_own_prop(
    scope: &mut v8::PinScope<'_, '_>,
    snapshot: Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    if key.starts_with('_') {
        return None;
    }
    rendered_raw_prop(scope, snapshot, key)
}

fn rendered_raw_prop(
    scope: &mut v8::PinScope<'_, '_>,
    snapshot: Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    let rend = get_prop(scope, snapshot, "rendered")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ks = v8_str(scope, key);
    if !rend.has_own_property(scope, ks.into()).unwrap_or(false) {
        return None;
    }
    rend.get(scope, ks.into())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
}

pub(super) unsafe extern "C" fn cb_cs_lookup_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let arg0 = args.get(0);
    if !arg0.is_string() {
        rv.set(v8_str(scope, "").into());
        return;
    }
    let prop = arg0.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let val = lookup_prop(scope, global, ctx, &prop);
    rv.set(v8_str(scope, &val).into());
}

// `ctx` Array layout: [0: el, 1: target(style), 2: pseudoName_or_null, 3: snapshot, 4: lookup_fn]
pub(super) fn lookup_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    raw_prop: &str,
) -> String {
    if is_empty_computed_style(scope, ctx) {
        return String::new();
    }
    let base = lookup_prop_base(scope, global, ctx, raw_prop);
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pseudo_opt = ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(snapshot) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let kebab = prop_to_kebab(raw_prop);
        if let Some(anim_v) = super::anim_interp_d2::flush_and_sample(
            scope,
            global,
            el,
            pseudo_opt.as_deref(),
            &kebab,
            &base,
            snapshot,
        ) {
            return anim_v;
        }
    }
    base
}

fn inline_non_wide(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    pseudo_ref: Option<&str>,
    prop: &str,
) -> Option<String> {
    if pseudo_ref.is_some() {
        return None;
    }
    let spec = read_inline_prop(scope, target, prop);
    (!spec.is_empty() && !is_css_wide_kw(&spec)).then_some(spec)
}

fn fill_prop(
    dst: &mut String,
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    prop: &str,
) {
    if dst.is_empty() {
        *dst = lookup_prop(scope, global, ctx, prop);
    }
}

fn lookup_sides4(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    prefix: &str,
) -> String {
    let p = |s: &str| {
        if prefix.is_empty() {
            s.to_string()
        } else {
            format!("{prefix}-{s}")
        }
    };
    let t = lookup_prop(scope, global, ctx, &p("top"));
    let r = lookup_prop(scope, global, ctx, &p("right"));
    let b = lookup_prop(scope, global, ctx, &p("bottom"));
    let l = lookup_prop(scope, global, ctx, &p("left"));
    css_collapse4(&t, &r, &b, &l)
}

fn lookup_edge_tri(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    prefix: &str,
) -> Option<String> {
    let w = lookup_prop(scope, global, ctx, &format!("{prefix}-width"));
    let s = lookup_prop(scope, global, ctx, &format!("{prefix}-style"));
    let c = lookup_prop(scope, global, ctx, &format!("{prefix}-color"));
    (!w.is_empty() && !s.is_empty() && !c.is_empty()).then(|| format!("{w} {s} {c}"))
}

fn lookup_all<const N: usize>(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    names: [&str; N],
) -> Option<[String; N]> {
    let vals = names.map(|n| lookup_prop(scope, global, ctx, n));
    vals.iter().all(|v| !v.is_empty()).then_some(vals)
}

fn lookup_prop_base(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    raw_prop: &str,
) -> String {
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let Some(target) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    let pseudo_opt = ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let pseudo_ref = pseudo_opt.as_deref();
    let Some(snapshot) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };

    let kebab = prop_to_kebab(raw_prop);
    let need_layout = super::computed_style_proxy_d1q::prop_needs_layout(&kebab);
    refresh_rendered(scope, global, el, pseudo_ref, snapshot, need_layout);
    if let Some(hit) = rendered_own_prop(scope, snapshot, &kebab) {
        return hit;
    }
    let has_rendered =
        get_prop(scope, snapshot, "rendered").is_some_and(|v| v.is_object() && !v.is_null());
    // When `snapshot.rendered` is populated for a connected node, resolve `--*`
    // lazily via `op_dom_custom_prop` (caching non-empty hits on `rendered`)
    // and NEVER fall back to raw inline (guaranteed-invalid).
    if kebab.starts_with("--") && has_rendered {
        if get_prop(scope, snapshot, "customAll").is_some_and(|v| v.boolean_value(scope)) {
            return String::new();
        }
        let val = call_custom_op(
            scope,
            global,
            el,
            pseudo_ref,
            "op_dom_custom_prop",
            Some(&kebab),
        )
        .unwrap_or_default();
        if !val.is_empty() {
            if let Some(rend) = get_prop(scope, snapshot, "rendered")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let rv = v8_str(scope, &val);
                set_prop(scope, rend, &kebab, rv.into());
            }
        }
        return val;
    }

    if pseudo_ref.is_none() && matches!(kebab.as_str(), "left" | "top" | "right" | "bottom") {
        if let Some(dim) = dimension_for(scope, el, &kebab) {
            return dim;
        }
    }

    if pseudo_ref.is_none() {
        if let Some(used_fn) = get_prop(scope, global, "__usedSize")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let used_kebab = match kebab.as_str() {
                "inline-size" | "block-size" => {
                    let wm = lookup_prop(scope, global, ctx, "writing-mode");
                    let vertical = matches!(
                        wm.as_str(),
                        "vertical-rl" | "vertical-lr" | "sideways-rl" | "sideways-lr"
                    );
                    if (kebab == "inline-size") != vertical {
                        "width"
                    } else {
                        "height"
                    }
                }
                other => other,
            };
            let kv = v8_str(scope, used_kebab);
            let lfn = ctx
                .get_index(scope, 4)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let used_v = used_fn.call(scope, global.into(), &[el, kv.into(), lfn]);
            if let Some(uv) = used_v.filter(|v| !v.is_null_or_undefined()) {
                let raw_used = uv
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if let Some(px_str) = raw_used.strip_suffix("px") {
                    if let (Ok(px), Some(z)) = (
                        px_str.parse::<f64>(),
                        rendered_raw_prop(scope, snapshot, "_zoom_accum")
                            .and_then(|s| s.parse::<f64>().ok())
                            .filter(|z| z.is_finite() && *z > 0.0 && (*z - 1.0).abs() > 1e-6),
                    ) {
                        return super::computed_style_proxy_d1q::unzoom_used_size(
                            scope, snapshot, used_kebab, px, z,
                        );
                    }
                }
                return raw_used;
            }
        }
    }

    if pseudo_ref.is_none() {
        let inline_val = read_inline_prop(scope, target, &kebab);
        if !inline_val.is_empty() && !is_css_wide_kw(&inline_val) && !is_rebuilt_shorthand(&kebab) {
            if kebab == "line-height" {
                if let Ok(n) = inline_val.trim().parse::<f64>() {
                    if n.is_finite() && n >= 0.0 {
                        let fs = lookup_prop(scope, global, ctx, "font-size")
                            .strip_suffix("px")
                            .and_then(|s| s.parse::<f64>().ok())
                            .unwrap_or(16.0);
                        let px = ((n * fs) * 1000.0).round() / 1000.0;
                        return if px.fract() == 0.0 {
                            format!("{}px", px as i64)
                        } else {
                            format!("{px}px")
                        };
                    }
                }
            }
            if is_computed_color_prop(&kebab) {
                if let Some(painted) = css_computed_color(&inline_val) {
                    return painted;
                }
            }
            if let Some(folded) = css_computed_keyword(&kebab, &inline_val) {
                return folded;
            }
            let caret_auto = kebab == "caret-color"
                && matches!(
                    inline_val.trim().to_ascii_lowercase().as_str(),
                    "auto" | "currentcolor"
                );
            if !caret_auto {
                return inline_val;
            }
        }
    }

    if pseudo_ref.is_some() {
        if matches!(
            kebab.as_str(),
            "width" | "inline-size" | "height" | "block-size"
        ) {
            return "auto".to_string();
        }
    } else if let Some(dim) = dimension_for(scope, el, &kebab) {
        return dim;
    }

    if CURRENTCOLOR_PROPS.contains(&kebab.as_str()) {
        if let Some(specified) = inline_non_wide(scope, target, pseudo_ref, &kebab) {
            let low = specified.trim().to_ascii_lowercase();
            if low != "currentcolor" && !(kebab == "caret-color" && low == "auto") {
                return css_computed_color(&specified).unwrap_or(specified);
            }
        }
        return lookup_prop(scope, global, ctx, "color");
    }

    if kebab == "margin" || kebab == "padding" {
        let c = lookup_sides4(scope, global, ctx, &kebab);
        if !c.is_empty() {
            return c;
        }
    }

    if matches!(
        kebab.as_str(),
        "border-top" | "border-right" | "border-bottom" | "border-left"
    ) {
        if let Some(v) = lookup_edge_tri(scope, global, ctx, &kebab) {
            return v;
        }
    }

    if kebab == "border" {
        let t = lookup_edge_tri(scope, global, ctx, "border-top").unwrap_or_default();
        let r = lookup_edge_tri(scope, global, ctx, "border-right").unwrap_or_default();
        let b = lookup_edge_tri(scope, global, ctx, "border-bottom").unwrap_or_default();
        let l = lookup_edge_tri(scope, global, ctx, "border-left").unwrap_or_default();
        return if !t.is_empty() && t == r && t == b && t == l {
            t
        } else {
            String::new()
        };
    }

    if kebab == "font" {
        let style = lookup_prop(scope, global, ctx, "font-style");
        let variant = lookup_prop(scope, global, ctx, "font-variant");
        let weight = lookup_prop(scope, global, ctx, "font-weight");
        let stretch = lookup_prop(scope, global, ctx, "font-stretch");
        let size = lookup_prop(scope, global, ctx, "font-size");
        let lh = lookup_prop(scope, global, ctx, "line-height");
        let family = lookup_prop(scope, global, ctx, "font-family");
        if !size.is_empty() && !family.is_empty() {
            let mut bits = Vec::new();
            if !style.is_empty() && style != "normal" {
                bits.push(style);
            }
            if !variant.is_empty() && variant != "normal" {
                bits.push(variant);
            }
            if !weight.is_empty() && weight != "400" && weight != "normal" {
                bits.push(weight);
            }
            if !stretch.is_empty() && stretch != "100%" && stretch != "normal" {
                bits.push(stretch);
            }
            bits.push(if !lh.is_empty() && lh != "normal" {
                format!("{size} / {lh}")
            } else {
                size
            });
            bits.push(family);
            return bits.join(" ");
        }
    }

    if kebab == "flex" {
        if let Some([g, s, b]) = lookup_all(
            scope,
            global,
            ctx,
            ["flex-grow", "flex-shrink", "flex-basis"],
        ) {
            return format!("{g} {s} {b}");
        }
    }

    if kebab == "flex-flow" {
        if let Some([d, w]) = lookup_all(scope, global, ctx, ["flex-direction", "flex-wrap"]) {
            return format!("{d} {w}");
        }
    }

    if kebab == "list-style" {
        if let Some([t, p, i]) = lookup_all(
            scope,
            global,
            ctx,
            ["list-style-type", "list-style-position", "list-style-image"],
        ) {
            return format!("{p} {i} {t}");
        }
    }

    if kebab == "background" {
        if let Some([c, img, rep, att, pos, size, origin, clip]) = lookup_all(
            scope,
            global,
            ctx,
            [
                "background-color",
                "background-image",
                "background-repeat",
                "background-attachment",
                "background-position",
                "background-size",
                "background-origin",
                "background-clip",
            ],
        ) {
            return format!("{c} {img} {rep} {att} {pos} / {size} {origin} {clip}");
        }
    }

    if kebab == "animation" {
        if let Some([dur, ease, delay, iter, dir, fill, play, name]) = lookup_all(
            scope,
            global,
            ctx,
            [
                "animation-duration",
                "animation-timing-function",
                "animation-delay",
                "animation-iteration-count",
                "animation-direction",
                "animation-fill-mode",
                "animation-play-state",
                "animation-name",
            ],
        ) {
            return css_animation_shorthand(&dur, &ease, &delay, &iter, &dir, &fill, &play, &name);
        }
    }

    if kebab == "transition" {
        if let Some([prop, dur, ease, delay, behavior]) = lookup_all(
            scope,
            global,
            ctx,
            [
                "transition-property",
                "transition-duration",
                "transition-timing-function",
                "transition-delay",
                "transition-behavior",
            ],
        ) {
            return css_transition_shorthand(&prop, &dur, &ease, &delay, &behavior);
        }
    }

    if let Some((a_nm, b_nm)) = match kebab.as_str() {
        "margin-block" => Some(("margin-block-start", "margin-block-end")),
        "margin-inline" => Some(("margin-inline-start", "margin-inline-end")),
        "padding-block" => Some(("padding-block-start", "padding-block-end")),
        "padding-inline" => Some(("padding-inline-start", "padding-inline-end")),
        "inset-block" => Some(("top", "bottom")),
        "inset-inline" => Some(("left", "right")),
        _ => None,
    } {
        let a = lookup_prop(scope, global, ctx, a_nm);
        let b = lookup_prop(scope, global, ctx, b_nm);
        return css_pair(&a, &b);
    }

    if kebab == "inset" {
        return lookup_sides4(scope, global, ctx, "");
    }

    if let Some(rest) =
        lookup_more_shorthands(scope, global, ctx, target, pseudo_ref, snapshot, &kebab)
    {
        return rest;
    }

    if kebab == "perspective-origin" {
        if let Some(el_o) = Local::<v8::Object>::try_from(el)
            .ok()
            .filter(|_| !el.is_null_or_undefined())
        {
            if let Some(nid_v) = get_prop(scope, el_o, "_nid").filter(|v| !v.is_null_or_undefined())
            {
                let nid = nid_v.int32_value(scope).unwrap_or(0);
                let geom_opt = {
                    v8::tc_scope!(let tc, scope);
                    let c = v8_str(tc, "local_geom");
                    let ns = v8_str(tc, &nid.to_string());
                    let es = v8_str(tc, "");
                    let g = call_global(tc, global, "_domRaw", &[c.into(), ns.into(), es.into()])
                        .and_then(|v| Local::<v8::String>::try_from(v).ok())
                        .filter(|s| {
                            let t = s.to_rust_string_lossy(tc);
                            !t.is_empty() && t != "null"
                        })
                        .and_then(|s| v8::json::parse(tc, s))
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .filter(|a| a.length() >= 4)
                        .and_then(|a| {
                            let w = a.get_index(tc, 2)?.number_value(tc)?;
                            let h = a.get_index(tc, 3)?.number_value(tc)?;
                            Some((w, h))
                        });
                    if tc.has_caught() {
                        tc.reset();
                    }
                    g
                };
                if let Some((w, h)) = geom_opt {
                    let fmt = |n: f64| {
                        let r = ((n * 100.0) + 0.5).floor() / 100.0;
                        let rnd = (r + 0.5).floor();
                        if (r - rnd).abs() < 1e-6 {
                            format!("{}", rnd as i64)
                        } else {
                            format!("{r}")
                        }
                    };
                    return format!("{}px {}px", fmt(w / 2.0), fmt(h / 2.0));
                }
            }
        }
    }

    if kebab == "display" {
        if let Ok(eo) = Local::<v8::Object>::try_from(el) {
            if get_prop(scope, eo, "tagName").is_some_and(|v| v.to_rust_string_lossy(scope) == "LI")
            {
                return "list-item".to_string();
            }
        }
    }
    if let Some(d) = default_kebab(raw_prop) {
        return d.to_string();
    }
    if let Some(d) = default_kebab(&kebab) {
        return d.to_string();
    }
    if let Some(cp_fn) = get_prop(scope, global, "__customPropInitial")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let kv = v8_str(scope, &kebab);
        if let Some(cv) = cp_fn
            .call(scope, global.into(), &[kv.into()])
            .filter(|v| !v.is_null_or_undefined())
        {
            return cv
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
        }
    }
    String::new()
}

fn lookup_more_shorthands(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    target: Local<'_, v8::Object>,
    pseudo_ref: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    kebab: &str,
) -> Option<String> {
    if matches!(
        kebab,
        "border-block-start" | "border-block-end" | "border-inline-start" | "border-inline-end"
    ) {
        let shared_nm = if kebab.contains("block") {
            "border-block"
        } else {
            "border-inline"
        };
        for nm in [kebab, shared_nm] {
            if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, nm) {
                let (w, s, c) = parse_border_edge(&spec);
                if !w.is_empty() && !s.is_empty() && !c.is_empty() {
                    return Some(format!("{w} {s} {c}"));
                }
            }
        }
        return lookup_edge_tri(scope, global, ctx, kebab);
    }

    if kebab == "border-block" || kebab == "border-inline" {
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            let (w, s, c) = parse_border_edge(&spec);
            if !w.is_empty() && !s.is_empty() && !c.is_empty() {
                return Some(format!("{w} {s} {c}"));
            }
        }
        let axis = if kebab.ends_with("block") {
            "block"
        } else {
            "inline"
        };
        let a = lookup_prop(scope, global, ctx, &format!("border-{axis}-start"));
        let b = lookup_prop(scope, global, ctx, &format!("border-{axis}-end"));
        return Some(if !a.is_empty() && a == b {
            a
        } else {
            String::new()
        });
    }

    if kebab == "column-rule" || kebab == "row-rule" {
        let (mut width, mut style, mut color) = inline_non_wide(scope, target, pseudo_ref, kebab)
            .map(|spec| parse_border_edge(&spec))
            .unwrap_or_default();
        fill_prop(&mut width, scope, global, ctx, &format!("{kebab}-width"));
        fill_prop(&mut style, scope, global, ctx, &format!("{kebab}-style"));
        fill_prop(&mut color, scope, global, ctx, &format!("{kebab}-color"));
        if !width.is_empty() && !color.is_empty() {
            return Some(if !style.is_empty() && style != "none" {
                format!("{width} {style} {color}")
            } else {
                format!("{width} {color}")
            });
        }
        return None;
    }

    if kebab == "scroll-margin" || kebab == "scroll-padding" {
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            if let Some(sides) = css_expand4(&spec) {
                return Some(css_collapse4(&sides[0], &sides[1], &sides[2], &sides[3]));
            }
        }
        return Some(lookup_sides4(scope, global, ctx, kebab));
    }

    if kebab == "text-emphasis" {
        let (mut style, mut color) = (String::new(), String::new());
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            let mut parts = Vec::new();
            for p in spec.split_whitespace() {
                let low = p.to_ascii_lowercase();
                if EMPHASIS_KW.contains(&low.as_str()) {
                    parts.push(low);
                } else {
                    color = css_computed_color(p).unwrap_or_else(|| p.to_string());
                }
            }
            style = emphasis_style(&parts.join(" "));
        }
        if style.is_empty() {
            style = emphasis_style(&lookup_prop(scope, global, ctx, "text-emphasis-style"));
        }
        fill_prop(&mut color, scope, global, ctx, "text-emphasis-color");
        return (!style.is_empty() && !color.is_empty()).then(|| format!("{style} {color}"));
    }

    if kebab == "text-wrap" {
        let (mut mode, mut tws) = (String::new(), String::new());
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            for p in spec.to_ascii_lowercase().split_whitespace() {
                if p == "wrap" || p == "nowrap" {
                    mode = p.to_string();
                } else if matches!(p, "auto" | "balance" | "pretty" | "stable") {
                    tws = p.to_string();
                }
            }
        }
        fill_prop(&mut mode, scope, global, ctx, "text-wrap-mode");
        fill_prop(&mut tws, scope, global, ctx, "text-wrap-style");
        if !tws.is_empty() && tws != "auto" {
            return Some(tws);
        }
        return (!mode.is_empty()).then_some(mode);
    }

    if kebab == "columns" {
        if rendered_own_prop(scope, snapshot, "column-width").is_none() {
            if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
                let (w, c) = parse_columns(&spec);
                return Some(columns_string(&w, &c));
            }
        }
        let w = lookup_prop(scope, global, ctx, "column-width");
        let c = lookup_prop(scope, global, ctx, "column-count");
        return Some(columns_string(&w, &c));
    }

    if kebab == "font-synthesis" {
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            let low = spec.trim().to_ascii_lowercase();
            if low == "none" {
                return Some("none".to_string());
            }
            let on: HashSet<&str> = low.split_whitespace().collect();
            let bit = |k: &str| if on.contains(k) { "auto" } else { "none" };
            return Some(font_synthesis_bits(
                bit("weight"),
                bit("style"),
                bit("small-caps"),
            ));
        }
        let w = lookup_prop(scope, global, ctx, "font-synthesis-weight");
        let s = lookup_prop(scope, global, ctx, "font-synthesis-style");
        let sc = lookup_prop(scope, global, ctx, "font-synthesis-small-caps");
        return Some(font_synthesis_bits(&w, &s, &sc));
    }

    if kebab == "-webkit-text-stroke" {
        let (mut width, mut color) = (String::new(), String::new());
        if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, kebab) {
            for p in spec.split_whitespace() {
                let low = p.to_ascii_lowercase();
                if let Some(w) = match low.as_str() {
                    "thin" => Some("1px"),
                    "medium" => Some("3px"),
                    "thick" => Some("5px"),
                    _ => None,
                } {
                    width = w.to_string();
                } else if is_len_unit_tok(&low) {
                    width = if low == "0" {
                        "0px".to_string()
                    } else {
                        p.to_string()
                    };
                } else {
                    color = css_computed_color(p).unwrap_or_else(|| p.to_string());
                }
            }
        }
        fill_prop(&mut width, scope, global, ctx, "-webkit-text-stroke-width");
        fill_prop(&mut color, scope, global, ctx, "-webkit-text-stroke-color");
        return (!width.is_empty() && !color.is_empty()).then(|| format!("{width} {color}"));
    }

    if kebab == "offset" {
        return lookup_all(
            scope,
            global,
            ctx,
            ["offset-path", "offset-distance", "offset-rotate"],
        )
        .map(|[path, dist, rot]| format!("{path} {dist} {rot}"));
    }

    if kebab == "mask" || kebab == "-webkit-mask" {
        let img = lookup_prop(
            scope,
            global,
            ctx,
            if kebab == "mask" {
                "mask-image"
            } else {
                "-webkit-mask-image"
            },
        );
        return Some(if img.is_empty() || img == "none" {
            "none".to_string()
        } else {
            img
        });
    }

    if kebab == "text-decoration" {
        let (mut style, mut color, mut thick) = inline_non_wide(scope, target, pseudo_ref, kebab)
            .map(|spec| {
                let (_, ps, pc, pt) = parse_text_decoration(&spec);
                (ps, pc, pt)
            })
            .unwrap_or_default();
        if style.is_empty() {
            style = lookup_prop(scope, global, ctx, "text-decoration-style").to_ascii_lowercase();
        }
        if color.is_empty() {
            if let Some(sc) = rendered_own_prop(scope, snapshot, "text-decoration-color") {
                color = sc;
            } else if let Some(c) =
                inline_non_wide(scope, target, pseudo_ref, "text-decoration-color")
                    .filter(|c| !c.eq_ignore_ascii_case("currentcolor"))
            {
                color = css_computed_color(&c).unwrap_or(c);
            }
        }
        fill_prop(&mut thick, scope, global, ctx, "text-decoration-thickness");
        let line = lookup_prop(scope, global, ctx, "text-decoration-line");
        let mut bits = Vec::new();
        if !line.is_empty() && line != "none" {
            bits.push(line);
        }
        if !style.is_empty() && style != "solid" {
            bits.push(style);
        }
        if !color.is_empty() {
            bits.push(color);
        }
        if !thick.is_empty() && !thick.eq_ignore_ascii_case("auto") {
            bits.push(if thick == "0" {
                "0px".to_string()
            } else {
                thick
            });
        }
        return Some(if bits.is_empty() {
            "none".to_string()
        } else {
            bits.join(" ")
        });
    }

    if kebab == "gap" {
        return lookup_all(scope, global, ctx, ["row-gap", "column-gap"])
            .map(|[row, col]| css_pair(&row, &col));
    }

    if kebab == "grid-area" {
        let rs = lookup_prop(scope, global, ctx, "grid-row-start");
        let cs = lookup_prop(scope, global, ctx, "grid-column-start");
        let re = lookup_prop(scope, global, ctx, "grid-row-end");
        let ce = lookup_prop(scope, global, ctx, "grid-column-end");
        if rs.is_empty() || cs.is_empty() || re.is_empty() || ce.is_empty() {
            return Some("auto".to_string());
        }
        let starts_num = rs
            .strip_prefix('-')
            .unwrap_or(&rs)
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit());
        if rs == cs && cs == re && re == ce && rs != "auto" && !rs.contains(' ') && !starts_num {
            return Some(rs);
        }
        let mut parts = vec![rs, cs, re, ce];
        while parts.len() > 1 && parts.last().is_some_and(|s| s == "auto") {
            parts.pop();
        }
        return Some(parts.join(" / "));
    }

    if kebab == "grid" {
        return lookup_all(
            scope,
            global,
            ctx,
            [
                "grid-template-rows",
                "grid-template-columns",
                "grid-template-areas",
                "grid-auto-flow",
                "grid-auto-rows",
                "grid-auto-columns",
            ],
        )
        .map(|parts| parts.join(" / "));
    }

    if let Some((a_nm, j_nm)) = match kebab {
        "place-content" => Some(("align-content", "justify-content")),
        "place-items" => Some(("align-items", "justify-items")),
        "place-self" => Some(("align-self", "justify-self")),
        _ => None,
    } {
        return lookup_all(scope, global, ctx, [a_nm, j_nm]).map(|[a, j]| css_pair(&a, &j));
    }

    if kebab == "border-image" {
        let src = lookup_prop(scope, global, ctx, "border-image-source");
        if src.is_empty() || src == "none" {
            return Some("none".to_string());
        }
        return None;
    }

    if kebab == "marker" {
        return lookup_all(
            scope,
            global,
            ctx,
            ["marker-start", "marker-mid", "marker-end"],
        )
        .map(|[s, m, e]| if s == m && m == e { s } else { String::new() });
    }

    if kebab == "outline" {
        if rendered_own_prop(scope, snapshot, "outline-style").is_none() {
            if let Some(spec) = inline_non_wide(scope, target, pseudo_ref, "outline") {
                let (mut width, mut style, mut color) = parse_border_edge(&spec);
                fill_prop(&mut color, scope, global, ctx, "outline-color");
                fill_prop(&mut style, scope, global, ctx, "outline-style");
                fill_prop(&mut width, scope, global, ctx, "outline-width");
                if !color.is_empty() && !style.is_empty() && !width.is_empty() {
                    return Some(format!("{color} {style} {width}"));
                }
            }
        }
        return lookup_all(
            scope,
            global,
            ctx,
            ["outline-color", "outline-style", "outline-width"],
        )
        .map(|[c, s, w]| format!("{c} {s} {w}"));
    }

    None
}
