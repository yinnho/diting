//! Phase D2b: Native `Element` selector/collection queries (`querySelector*`,
//! `getElementsBy*`, `matches`, `closest`), `insertAdjacent*`,
//! `__diting_resolveInlineHandler`, `slot`/`tabIndex`/ARIA reflectors,
//! and `attachShadow`/`shadowRoot`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::wrap_nid_fast;
use super::domcore_elem_aria_d2::{
    cb_attach_shadow, cb_refl_str_get, cb_refl_str_set, cb_shadow_root_get, cb_tab_index_get,
    cb_tab_index_set,
};
pub(crate) use super::domcore_elem_aria_d2::{
    cb_refl_null_get, cb_refl_null_set, install_element_aria_and_shadow, SR_CTOR_SLOT_KEY,
};
use super::domcore_node_d2::{
    nid_i32, nid_val, throw_dom_in_node_realm, throw_type_in_node_realm, wrap_node,
};
use super::finalize_window::RawCb;
use super::htmlelem_core_d2::def_own_hidden;
use super::svg_values_d1q::{svg_dmth, svg_throw_dom, svg_throw_type};
use crate::dom_host::with_dom_host;

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn parser_script_filter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(f64, Local<'s, v8::Value>)> {
    let ck = istr(scope, b"__parserScriptCeiling");
    let ceil = global
        .get(scope, ck.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.number_value(scope))
        .filter(|&c| c >= 0.0)?;
    let mk = istr(scope, b"__parserScriptIdx");
    let map_v = global.get(scope, mk.into())?;
    map_v.boolean_value(scope).then_some((ceil, map_v))
}

#[inline]
fn parser_map_idx(
    scope: &mut v8::PinScope<'_, '_>,
    map_v: Local<'_, v8::Value>,
    key: Local<'_, v8::Value>,
) -> Option<f64> {
    let v = if let Ok(m) = Local::<v8::Map>::try_from(map_v) {
        m.get(scope, key)?
    } else if let Ok(obj) = Local::<v8::Object>::try_from(map_v) {
        call_method(scope, obj, "get", &[key])?
    } else {
        return None;
    };
    (!v.is_undefined()).then(|| v.number_value(scope)).flatten()
}

#[inline]
fn make_static_nodelist<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    out: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, b"_nodeList");
    let f = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    f.call(scope, global.into(), &[out.into()])
}

#[inline]
fn eval_matches_selector(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    sel_str: &str,
) -> Option<bool> {
    let id = nid.int32_value(scope)?;
    let res = with_dom_host(scope, |h| h.matches_selector(id, sel_str))?;
    match res {
        Ok(m) => Some(m),
        Err(msg) => {
            throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            None
        }
    }
}

pub(crate) fn domcore_elem_query_external_refs() -> [RawCb; 19] {
    [
        cb_el_query_selector,
        cb_el_query_selector_all,
        cb_el_by_tag_name,
        cb_el_by_tag_name_ns,
        cb_el_by_class_name,
        cb_el_matches,
        cb_el_closest,
        cb_el_insert_adj_html,
        cb_el_insert_adj_elem,
        cb_el_insert_adj_text,
        cb_resolve_inline_handler,
        cb_refl_str_get,
        cb_refl_str_set,
        cb_refl_null_get,
        cb_refl_null_set,
        cb_tab_index_get,
        cb_tab_index_set,
        cb_attach_shadow,
        cb_shadow_root_get,
    ]
}

// ---------- Selector & collection queries -----------------------------------

fn iframe_doc_for_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let doc = if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
        Some(Local::new(scope, node))
    } else {
        get_prop(scope, node, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    }?;
    // `_IframeDocument` carries `_url` and `_root` (unlike the main document).
    get_prop(scope, doc, "_root")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|_| doc)
}

fn iframe_doc_fragment_id(
    scope: &mut v8::PinScope<'_, '_>,
    idoc: Local<'_, v8::Object>,
) -> Option<String> {
    let url = get_prop(scope, idoc, "_url")
        .filter(|v| v.is_string())
        .or_else(|| get_prop(scope, idoc, "URL").filter(|v| v.is_string()))
        .map(|v| v.to_rust_string_lossy(scope))?;
    let (_, frag) = url.split_once('#')?;
    if frag.is_empty() {
        return None;
    }
    let decoded = super::fetch_helpers_d1j::percent_decode_to_bytes(frag);
    let s = String::from_utf8_lossy(&decoded).into_owned();
    (!s.is_empty()).then_some(s)
}

fn find_iframe_target_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idoc: Local<'s, v8::Object>,
    scope_node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let frag = iframe_doc_fragment_id(scope, idoc)?;
    let root =
        get_prop(scope, idoc, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let fk = v8_str(scope, &frag);
    let hit = call_method(scope, idoc, "getElementById", &[fk.into()])
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    // Must be inside `scope_node` (if scope_node is the document, any element in `_root` qualifies;
    // if scope_node is an Element, `hit` must be a strict descendant of `scope_node`).
    if scope_node.strict_equals(idoc.into()) || scope_node.strict_equals(root.into()) {
        if scope_node.strict_equals(root.into()) && hit.strict_equals(root.into()) {
            return None;
        }
        return Some(hit);
    }
    if hit.strict_equals(scope_node.into()) {
        return None;
    }
    let is_desc = call_method(scope, scope_node, "contains", &[hit.into()])
        .is_some_and(|v| v.boolean_value(scope));
    is_desc.then_some(hit)
}

pub(crate) fn frag_query_selector<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Option<Local<'s, v8::Object>>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let Some(r) = root else {
        let sel_s = sel.to_string(scope)?;
        let neg = v8::Integer::new(scope, -1);
        query_selector_on(scope, global, global, neg.into(), sel_s.into())?;
        return Some(v8::null(scope).into());
    };
    let hit = call_method(scope, r, "matches", &[sel])?;
    if hit.boolean_value(scope) {
        return Some(r.into());
    }
    if let Some(res) = call_method(scope, r, "querySelector", &[sel]) {
        if res.boolean_value(scope) {
            return Some(res);
        }
    }
    Some(v8::null(scope).into())
}

pub(crate) fn frag_query_selector_all<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Option<Local<'s, v8::Object>>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let Some(r) = root else {
        let sel_s = sel.to_string(scope)?;
        let neg = v8::Integer::new(scope, -1);
        query_selector_all_on(scope, global, global, neg.into(), sel_s.into())?;
        let empty = v8::Array::new(scope, 0);
        return Some(
            call_global(scope, global, "__diting_mkNodeList", &[empty.into()])
                .unwrap_or(empty.into()),
        );
    };
    let hit_v = call_method(scope, r, "matches", &[sel])?;
    let root_hit = hit_v.boolean_value(scope);
    let res = call_method(scope, r, "querySelectorAll", &[sel])?;
    if !root_hit {
        return Some(res);
    }
    let out = v8::Array::new(scope, 0);
    out.set_index(scope, 0, r.into());
    if let Ok(ro) = Local::<v8::Object>::try_from(res) {
        let len = get_prop(scope, ro, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = ro.get_index(scope, i) {
                out.set_index(scope, i + 1, el);
            }
        }
    }
    Some(call_global(scope, global, "__diting_mkNodeList", &[out.into()]).unwrap_or(out.into()))
}

pub(crate) fn query_selector_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    root_nid: Local<'s, v8::Value>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let sel_s = sel.to_string(scope)?;
    let sel_trim = sel_s.to_rust_string_lossy(scope);
    if sel_trim.trim() == ":target" {
        if let Some(idoc) = iframe_doc_for_node(scope, this) {
            return Some(
                find_iframe_target_elem(scope, idoc, this)
                    .map(Into::into)
                    .unwrap_or_else(|| v8::null(scope).into()),
            );
        }
    }
    let Some(root_i32) = root_nid.int32_value(scope) else {
        return Some(v8::null(scope).into());
    };
    let Some(res) = with_dom_host(scope, |h| h.query_selector(root_i32, &sel_trim)) else {
        return Some(v8::null(scope).into());
    };
    let id = match res {
        Ok(id) => id,
        Err(msg) => {
            throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return None;
        }
    };
    if id < 0 {
        return Some(v8::null(scope).into());
    }
    if let Some((ceil, map_v)) = parser_script_filter(scope, global) {
        let id_v: Local<v8::Value> = v8::Integer::new(scope, id).into();
        if parser_map_idx(scope, map_v, id_v).is_some_and(|idx| idx > ceil) {
            let nl = call_method(scope, this, "querySelectorAll", &[sel_s.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            return Some(
                nl.get_index(scope, 0)
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| v8::null(scope).into()),
            );
        }
    }
    Some(wrap_nid_fast(scope, global, id))
}

pub(crate) fn query_selector_all_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    root_nid: Local<'s, v8::Value>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let sel_s = sel.to_string(scope)?;
    let sel_trim = sel_s.to_rust_string_lossy(scope);
    if sel_trim.trim() == ":target" {
        if let Some(idoc) = iframe_doc_for_node(scope, this) {
            let out = v8::Array::new(scope, 0);
            if let Some(hit) = find_iframe_target_elem(scope, idoc, this) {
                out.set_index(scope, 0, hit.into());
            }
            return make_static_nodelist(scope, global, out);
        }
    }
    let Some(root_i32) = root_nid.int32_value(scope) else {
        let empty = v8::Array::new(scope, 0);
        return make_static_nodelist(scope, global, empty);
    };
    let Some(res) = with_dom_host(scope, |h| h.query_selector_all(root_i32, &sel_trim)) else {
        let empty = v8::Array::new(scope, 0);
        return make_static_nodelist(scope, global, empty);
    };
    let ids = match res {
        Ok(ids) => ids,
        Err(msg) => {
            throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return None;
        }
    };
    if ids.is_empty() {
        let empty = v8::Array::new(scope, 0);
        return make_static_nodelist(scope, global, empty);
    }
    let pfilter = parser_script_filter(scope, global);
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
    for id in ids {
        if id < 0 {
            continue;
        }
        if let Some((ceil, map_v)) = pfilter {
            let id_v: Local<v8::Value> = v8::Integer::new(scope, id).into();
            if parser_map_idx(scope, map_v, id_v).is_some_and(|idx| idx > ceil) {
                continue;
            }
        }
        if let Some(hit) = crate::dom_wrapper::wrapper_get(scope, id) {
            elems.push(hit.into());
            continue;
        }
        let w = wrap_nid_fast(scope, global, id);
        if w.boolean_value(scope) {
            elems.push(w);
        }
    }
    let out = v8::Array::new_with_elements(scope, &elems);
    make_static_nodelist(scope, global, out)
}

#[inline]
fn receiver_node_type_fast(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> i32 {
    if let Some(id) = nid_i32(scope, this).filter(|&n| n >= 0) {
        if let Some(t) = with_dom_host(scope, |h| h.node_type(id)).filter(|&t| t > 0) {
            return t;
        }
    }
    get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

fn check_parent_node_receiver(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> bool {
    let nt = receiver_node_type_fast(scope, this);
    if !matches!(nt, 1 | 9 | 11) {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    true
}

fn check_elem_receiver(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    let nt = receiver_node_type_fast(scope, this);
    if nt != 1 {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    true
}

pub(crate) unsafe extern "C" fn cb_el_query_selector(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let iface = if args.data().int32_value(scope) == Some(2) {
        "DocumentFragment"
    } else {
        "Element"
    };
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, iface, "querySelector") {
        return;
    }
    let this = args.this();
    if !check_parent_node_receiver(scope, this) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(res) = query_selector_on(scope, global, this, nid, args.get(0)) {
        rv.set(res);
    }
}

pub(crate) unsafe extern "C" fn cb_el_query_selector_all(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let iface = if args.data().int32_value(scope) == Some(2) {
        "DocumentFragment"
    } else {
        "Element"
    };
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, iface, "querySelectorAll")
    {
        return;
    }
    let this = args.this();
    if !check_parent_node_receiver(scope, this) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(res) = query_selector_all_on(scope, global, this, nid, args.get(0)) {
        rv.set(res);
    }
}

pub(crate) unsafe extern "C" fn cb_el_by_tag_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let iface = if args.data().int32_value(scope) == Some(1) {
        "Document"
    } else {
        "Element"
    };
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        iface,
        "getElementsByTagName",
    ) {
        return;
    }
    let Some(qn_js) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(col) = super::live_collections::make_live_html_collection(
        scope,
        global,
        args.this(),
        "tagName",
        Some(qn_js.into()),
        None,
    ) {
        rv.set(col);
    }
}

pub(crate) unsafe extern "C" fn cb_el_by_tag_name_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let iface = if args.data().int32_value(scope) == Some(1) {
        "Document"
    } else {
        "Element"
    };
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        iface,
        "getElementsByTagNameNS",
    ) {
        return;
    }
    let ns_arg = args.get(0);
    let ns_v: Local<v8::Value> = if ns_arg.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        s.into()
    };
    let Some(ln_js) = args.get(1).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(col) = super::live_collections::make_live_html_collection(
        scope,
        global,
        args.this(),
        "tagNameNS",
        Some(ns_v),
        Some(ln_js.into()),
    ) {
        rv.set(col);
    }
}

pub(crate) unsafe extern "C" fn cb_el_by_class_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let iface = if args.data().int32_value(scope) == Some(1) {
        "Document"
    } else {
        "Element"
    };
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        iface,
        "getElementsByClassName",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(col) = call_global(
        scope,
        global,
        "_getElementsByClassName",
        &[args.this().into(), args.get(0)],
    ) {
        rv.set(col);
    }
}

pub(crate) unsafe fn el_matches_entry(info: *const FunctionCallbackInfo, mth: &str) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if mth == "matches"
        && !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "matches")
    {
        return;
    }
    let this = args.this();
    if !check_elem_receiver(scope, this) {
        return;
    }
    if args.length() < 1 {
        throw_type_in_node_realm(
            scope,
            this,
            &format!(
                "Failed to execute '{mth}' on 'Element': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let s_arg = args.get(0);
    let nid = nid_val(scope, this);
    let mut cached_str: Option<(Local<v8::String>, String)> = None;
    if s_arg.is_string() {
        if let Some(s_v8) = s_arg.to_string(scope) {
            let s_rust = s_v8.to_rust_string_lossy(scope);
            let st = s_rust.trim();
            if st == ":root"
                && get_prop(scope, this, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope))
            {
                rv.set_bool(true);
                return;
            }
            if st == ":target" {
                if let Some(idoc) = iframe_doc_for_node(scope, this) {
                    let matched = find_iframe_target_elem(scope, idoc, idoc)
                        .is_some_and(|hit| hit.strict_equals(this.into()));
                    rv.set_bool(matched);
                    return;
                }
            }
            if st == ":valid" || st == ":invalid" {
                if let Some(matched) = super::htmlelem_img_win_d2::eval_valid_invalid_pseudo(
                    scope,
                    this,
                    st == ":valid",
                ) {
                    rv.set_bool(matched);
                    return;
                }
            }
            if s_rust.contains(":popover-open") {
                let showing = get_prop(scope, this, "_popoverState")
                    .and_then(|v| v.to_string(scope))
                    .is_some_and(|x| x.to_rust_string_lossy(scope) == "showing");
                let rest = s_rust.replace(":popover-open", "");
                let trimmed = rest.trim();
                if trimmed.is_empty() {
                    rv.set_bool(showing);
                    return;
                }
                if let Some(r) = eval_matches_selector(scope, this, nid, trimmed) {
                    rv.set_bool(showing && r);
                }
                return;
            }
            if s_rust.contains(":modal") {
                let modal = get_prop(scope, this, "_dialogModal").is_some_and(|v| v.is_true());
                let rest = s_rust.replace(":modal", "");
                let trimmed = rest.trim();
                if trimmed.is_empty() {
                    rv.set_bool(modal);
                    return;
                }
                if let Some(r) = eval_matches_selector(scope, this, nid, trimmed) {
                    rv.set_bool(modal && r);
                }
                return;
            }
            cached_str = Some((s_v8, s_rust));
        }
    }
    let (_, s_rust) = match cached_str {
        Some(pair) => pair,
        None => {
            let Some(s_v8) = s_arg.to_string(scope) else {
                return;
            };
            let s_r = s_v8.to_rust_string_lossy(scope);
            (s_v8, s_r)
        }
    };
    if let Some(matched) = eval_matches_selector(scope, this, nid, &s_rust) {
        rv.set_bool(matched);
    }
}

unsafe extern "C" fn cb_el_matches(info: *const FunctionCallbackInfo) {
    unsafe { el_matches_entry(info, "matches") };
}

unsafe extern "C" fn cb_el_closest(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "closest") {
        return;
    }
    let this = args.this();
    if !check_elem_receiver(scope, this) {
        return;
    }
    let s_arg = args.get(0);
    let mut cached_str: Option<(Local<v8::String>, String)> = None;
    if s_arg.is_string() {
        if let Some(s_v8) = s_arg.to_string(scope) {
            let s_rust = s_v8.to_rust_string_lossy(scope);
            let st = s_rust.trim();
            if s_rust.contains(":popover-open")
                || s_rust.contains(":modal")
                || st == ":valid"
                || st == ":invalid"
            {
                let mut cur = Some(this);
                let mut steps = 0usize;
                while let Some(el) = cur {
                    if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
                    {
                        break;
                    }
                    steps += 1;
                    if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
                        && get_prop(scope, el, "matches").is_some_and(|v| v.is_function())
                    {
                        let Some(m) = call_method(scope, el, "matches", &[s_arg]) else {
                            return;
                        };
                        if m.boolean_value(scope) {
                            rv.set(el.into());
                            return;
                        }
                    }
                    cur = get_prop(scope, el, "parentNode")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .filter(|next| !next.strict_equals(el.into()));
                }
                rv.set_null();
                return;
            }
            cached_str = Some((s_v8, s_rust));
        }
    }
    let (_, s_rust) = match cached_str {
        Some(pair) => pair,
        None => {
            let Some(s_v8) = s_arg.to_string(scope) else {
                return;
            };
            let s_r = s_v8.to_rust_string_lossy(scope);
            (s_v8, s_r)
        }
    };
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(id) = nid.int32_value(scope) {
        if let Some(res) = with_dom_host(scope, |h| h.closest_selector(id, &s_rust)) {
            match res {
                Ok(hit) if hit >= 0 => rv.set(wrap_nid_fast(scope, global, hit)),
                Ok(_) => rv.set_null(),
                Err(msg) => throw_dom_in_node_realm(scope, this, &msg, "SyntaxError"),
            }
            return;
        }
    }
    rv.set_null();
}

// ---------- insertAdjacentHTML / Element / Text -----------------------------

pub(super) fn insert_adj_node_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    dst_parent: Local<'_, v8::Value>,
    ref_nid: Option<i32>,
    cid: Local<'s, v8::Value>,
) -> bool {
    let bf: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let wrapped = wrap_node(scope, global, cid);
    let scan_v = if let Some(rn) = ref_nid.filter(|&r| r >= 0) {
        let rv_nid: Local<v8::Value> = v8::Integer::new(scope, rn).into();
        call_global(scope, global, "_scanInsertBefore", &[cid, rv_nid, bf])
    } else {
        call_global(scope, global, "_scanAppend", &[dst_parent, cid, bf])
    };
    let Some(sv) = scan_v else {
        return false;
    };
    super::domcore_node_d2::post_insert_scan_reactions(scope, global, wrapped, sv);
    true
}

unsafe extern "C" fn cb_el_insert_adj_html(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Element",
        "insertAdjacentHTML",
    ) {
        return;
    }
    let this = args.this();
    let this_nid = nid_val(scope, this);
    if !this_nid.is_number() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    let Some(pos_raw_js) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(html_js) = args.get(1).to_string(scope) else {
        return;
    };
    let pos_raw = pos_raw_js.to_rust_string_lossy(scope);
    let pos = pos_raw.to_ascii_lowercase();
    if !matches!(
        pos.as_str(),
        "beforebegin" | "afterbegin" | "beforeend" | "afterend"
    ) {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute 'insertAdjacentHTML' on 'Element': The value provided ('{pos_raw}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."
            ),
            "SyntaxError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(this_nid_i) = this_nid.int32_value(scope) else {
        return;
    };
    let needs_parent = pos == "beforebegin" || pos == "afterend";
    let Some(parent_nid_i32) = with_dom_host(scope, |h| h.parent_node(this_nid_i)) else {
        return;
    };
    if needs_parent {
        if parent_nid_i32 < 0 {
            svg_throw_dom(
                scope,
                "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.",
                "NoModificationAllowedError",
            );
            return;
        }
        let p_type = with_dom_host(scope, |h| h.node_type(parent_nid_i32)).unwrap_or(0);
        if p_type == 9 {
            svg_throw_dom(
                scope,
                "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.",
                "NoModificationAllowedError",
            );
            return;
        }
    }
    let ctx_nid_i = if needs_parent {
        parent_nid_i32
    } else {
        this_nid_i
    };
    let tag = with_dom_host(scope, |h| {
        if h.node_type(ctx_nid_i) == 1 {
            let raw = h.raw_tag_name(ctx_nid_i).to_ascii_lowercase();
            if raw.is_empty() || raw == "html" {
                "body".to_string()
            } else {
                raw
            }
        } else {
            "body".to_string()
        }
    })
    .unwrap_or_else(|| "body".to_string());
    let Some(holder_nid_i) = with_dom_host(scope, |h| {
        if tag == "template" {
            h.create_document_fragment()
        } else {
            h.create_element(&tag, "http://www.w3.org/1999/xhtml")
        }
    })
    .filter(|&id| id >= 0) else {
        return;
    };
    let holder_nid_v: Local<v8::Value> = v8::Integer::new(scope, holder_nid_i).into();
    let sih = v8_str(scope, "set_inner_html");
    if call_global(
        scope,
        global,
        "_dom",
        &[sih.into(), holder_nid_v, html_js.into()],
    )
    .is_none()
    {
        return;
    }
    let child_i32s = with_dom_host(scope, |h| {
        let mut out = Vec::new();
        let mut c = h.first_child(holder_nid_i);
        while c >= 0 {
            out.push(c);
            c = h.next_sibling(c);
        }
        out
    })
    .unwrap_or_default();
    if child_i32s.is_empty() {
        return;
    }
    match pos.as_str() {
        "beforebegin" => {
            let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
            let ref_id = Some(this_nid_i);
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, p_nid_v, ref_id, cid) {
                    return;
                }
            }
        }
        "afterbegin" => {
            let first_id = with_dom_host(scope, |h| h.first_child(this_nid_i));
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, this_nid, first_id, cid) {
                    return;
                }
            }
        }
        "beforeend" => {
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, this_nid, None, cid) {
                    return;
                }
            }
        }
        _ => {
            let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
            let next_id = with_dom_host(scope, |h| h.next_sibling(this_nid_i));
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, p_nid_v, next_id, cid) {
                    return;
                }
            }
        }
    }
}

unsafe extern "C" fn cb_el_insert_adj_elem(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Element",
        "insertAdjacentElement",
    ) {
        return;
    }
    let this = args.this();
    let Some(pos_raw_js) = args.get(0).to_string(scope) else {
        return;
    };
    let pos_raw = pos_raw_js.to_rust_string_lossy(scope);
    let pos = pos_raw.to_ascii_lowercase();
    let elem = args.get(1);
    let is_elem = Local::<v8::Object>::try_from(elem)
        .ok()
        .and_then(|o| get_prop(scope, o, "nodeType"))
        .and_then(|v| v.int32_value(scope))
        == Some(1);
    if !is_elem {
        svg_throw_type(
            scope,
            "Failed to execute 'insertAdjacentElement' on 'Element': parameter 2 is not of type 'Element'.",
        );
        return;
    }
    let parent =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    match pos.as_str() {
        "beforebegin" => {
            let Some(p) = parent else {
                rv.set_null();
                return;
            };
            if call_method(scope, p, "insertBefore", &[elem, this.into()]).is_none() {
                return;
            }
        }
        "afterbegin" => {
            let first =
                get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
            if call_method(scope, this, "insertBefore", &[elem, first]).is_none() {
                return;
            }
        }
        "beforeend" => {
            if call_method(scope, this, "appendChild", &[elem]).is_none() {
                return;
            }
        }
        "afterend" => {
            let Some(p) = parent else {
                rv.set_null();
                return;
            };
            let next =
                get_prop(scope, this, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
            if call_method(scope, p, "insertBefore", &[elem, next]).is_none() {
                return;
            }
        }
        _ => {
            svg_throw_dom(
                scope,
                &format!(
                    "Failed to execute 'insertAdjacentElement' on 'Element': The value provided ('{pos_raw}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."
                ),
                "SyntaxError",
            );
            return;
        }
    }
    rv.set(elem);
}

unsafe extern "C" fn cb_el_insert_adj_text(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Element",
        "insertAdjacentText",
    ) {
        return;
    }
    let this = args.this();
    if !nid_val(scope, this).is_number() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    let Some(pos_raw_js) = args.get(0).to_string(scope) else {
        return;
    };
    let pos_raw = pos_raw_js.to_rust_string_lossy(scope);
    let pos = pos_raw.to_ascii_lowercase();
    let Some(txt_s) = args.get(1).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(node) = call_method(scope, doc, "createTextNode", &[txt_s.into()]) else {
        return;
    };
    let parent =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    match pos.as_str() {
        "beforebegin" => {
            if let Some(p) = parent {
                let _ = call_method(scope, p, "insertBefore", &[node, this.into()]);
            }
        }
        "afterbegin" => {
            let first =
                get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
            let _ = call_method(scope, this, "insertBefore", &[node, first]);
        }
        "beforeend" => {
            let _ = call_method(scope, this, "appendChild", &[node]);
        }
        "afterend" => {
            if let Some(p) = parent {
                let next =
                    get_prop(scope, this, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
                let _ = call_method(scope, p, "insertBefore", &[node, next]);
            }
        }
        _ => {
            svg_throw_dom(
                scope,
                &format!(
                    "Failed to execute 'insertAdjacentText' on 'Element': The value provided ('{pos_raw}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."
                ),
                "SyntaxError",
            );
        }
    }
}

// ---------- Inline handler, reflectors & Shadow DOM -------------------------

pub(super) unsafe extern "C" fn cb_resolve_inline_handler(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let name_v = args.get(1);
    let Ok(name_nm) = Local::<Name>::try_from(name_v) else {
        rv.set_null();
        return;
    };
    let cache = get_prop(scope, el, "__inlineHandlerCache")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            def_own_hidden(scope, el, "__inlineHandlerCache", o.into());
            o
        });
    if cache.has_own_property(scope, name_nm).unwrap_or(false) {
        if let Some(hit) = cache.get(scope, name_v) {
            rv.set(hit);
            return;
        }
    }
    let src = if get_prop(scope, el, "getAttribute").is_some_and(|v| v.is_function()) {
        call_method(scope, el, "getAttribute", &[name_v]).filter(|v| v.boolean_value(scope))
    } else {
        None
    };
    let nl: Local<v8::Value> = v8::null(scope).into();
    let Some(src_v) = src else {
        let _ = cache.set(scope, name_v, nl);
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(csp_fn) = get_prop(scope, global, "__diting_checkElementCsp")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let kind_v = v8_str(scope, "script-attr");
        let emp_v = v8_str(scope, "");
        if csp_fn
            .call(scope, global.into(), &[kind_v.into(), emp_v.into(), src_v])
            .is_some_and(|v| !v.boolean_value(scope))
        {
            rv.set_null();
            return;
        }
    }
    if let Some(doc_base) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
    {
        let base_s = doc_base.to_rust_string_lossy(scope);
        let _ = with_dom_host(scope, |h| {
            h.dom_raw("script_ctx_sync_doc_base", &base_s, "")
        });
    }
    let mut compile_err: Option<Local<v8::Value>> = None;
    let fn_val = {
        v8::tc_scope!(let tc, scope);
        let raw_src = src_v.to_rust_string_lossy(tc);
        let wrapped = format!("(function(event){{\n{raw_src}\n}})");
        let compiled = crate::vm::with_internal_codegen_allowed(tc, |s| {
            let src_s = v8_str(s, &wrapped);
            let name_s = v8_str(s, "<inline-handler>");
            let origin = v8::ScriptOrigin::new(
                s,
                name_s.into(),
                0,
                0,
                false,
                -1,
                None,
                false,
                false,
                false,
                None,
            );
            v8::Script::compile(s, src_s, Some(&origin)).and_then(|sc| sc.run(s))
        });
        if tc.has_caught() {
            compile_err = tc.exception();
            tc.reset();
        }
        compiled.unwrap_or(nl)
    };
    let _ = cache.set(scope, name_v, fn_val);
    if let Some(err) = compile_err {
        v8::tc_scope!(let tc, scope);
        let msg = Local::<v8::Object>::try_from(err)
            .ok()
            .and_then(|o| get_prop(tc, o, "message"))
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_else(|| err.to_rust_string_lossy(tc));
        if let Some(ee_ctor) =
            get_prop(tc, global, "ErrorEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let init = v8::Object::new(tc);
            let mv = v8_str(tc, &msg);
            let tr = v8::Boolean::new(tc, true);
            set_prop(tc, init, "message", mv.into());
            set_prop(tc, init, "error", err);
            set_prop(tc, init, "cancelable", tr.into());
            let ty = v8_str(tc, "error");
            if let Some(ev) = ee_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    rv.set(fn_val);
}

pub(crate) fn invalidate_inline_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
    was_present: bool,
) {
    if !attr_name.starts_with("on") || attr_name.len() <= 2 {
        return;
    }
    let ks = v8_str(scope, attr_name);
    if let Some(cache) = get_prop(scope, el, "__inlineHandlerCache")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = cache.delete(scope, ks.into());
    }
    if was_present {
        if let Some(store) =
            get_prop(scope, el, "__onHandlers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = store.delete(scope, ks.into());
        }
    }
    super::htmlelem_img_win_d2::sync_body_frameset_inline_handler(
        scope,
        global,
        el,
        attr_name,
        ks.into(),
        was_present,
    );
}

pub(crate) fn install_element_queries_and_aria(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    svg_dmth(scope, ep, "querySelector", 1, cb_el_query_selector, None);
    svg_dmth(
        scope,
        ep,
        "querySelectorAll",
        1,
        cb_el_query_selector_all,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "getElementsByTagName",
        1,
        cb_el_by_tag_name,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "getElementsByTagNameNS",
        2,
        cb_el_by_tag_name_ns,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "getElementsByClassName",
        1,
        cb_el_by_class_name,
        None,
    );
    svg_dmth(scope, ep, "matches", 1, cb_el_matches, None);
    svg_dmth(scope, ep, "closest", 1, cb_el_closest, None);
    svg_dmth(
        scope,
        ep,
        "insertAdjacentHTML",
        2,
        cb_el_insert_adj_html,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "insertAdjacentElement",
        2,
        cb_el_insert_adj_elem,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "insertAdjacentText",
        2,
        cb_el_insert_adj_text,
        None,
    );
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        ep,
        "Element",
        &[
            ("querySelector", 1, false),
            ("querySelectorAll", 1, false),
            ("getElementsByTagName", 1, false),
            ("getElementsByTagNameNS", 2, false),
            ("getElementsByClassName", 1, false),
            ("matches", 1, false),
            ("closest", 1, false),
            ("insertAdjacentHTML", 2, false),
            ("insertAdjacentElement", 2, false),
            ("insertAdjacentText", 2, false),
        ],
    );
}
