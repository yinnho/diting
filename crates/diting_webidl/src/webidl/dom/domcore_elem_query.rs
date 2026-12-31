//! Native `Element` selector/collection queries (`querySelector*`,
//! `getElementsBy*`, `matches`, `closest`), `insertAdjacent*`,
//! `__diting_resolveInlineHandler`, `slot`/`tabIndex`/ARIA reflectors,
//! and `attachShadow`/`shadowRoot`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{istr, priv_call, webidl_cb};
use v8::{FunctionCallbackArguments, Local, Name, ReturnValue};

use super::dom_wrap_sel::wrap_nid_fast;
use super::domcore_elem_aria::{
    cb_attach_shadow, cb_refl_str_get, cb_refl_str_set, cb_shadow_root_get, cb_tab_index_get,
    cb_tab_index_set,
};
pub(crate) use super::domcore_elem_aria::{
    cb_refl_null_get, cb_refl_null_set, install_element_aria_and_shadow,
};
use super::domcore_node::{
    nid_i32, nid_val, throw_dom_in_node_realm, throw_type_in_node_realm, wrap_node,
};
pub(crate) use super::domcore_query_fast::direct::{
    arg_as_v8_string, query_selector_hit_in_scope, wrap_query_hit_fast,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::html::htmlelem_core::def_own_hidden;
use crate::webidl::svg::svg_values::{svg_dmth, svg_throw_dom, svg_throw_type};

#[inline]
pub(crate) fn parser_script_filter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(f64, Local<'s, v8::Value>)> {
    let ceil_obj = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or_else(|| Local::new(scope, global))
    } else {
        Local::new(scope, global)
    };
    let ck = crate::dom_wrapper::cached_parser_ceil_key(scope);
    if ceil_obj.has_own_property(scope, ck.into()) != Some(true) {
        return None;
    }
    let ceil = ceil_obj
        .get(scope, ck.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.number_value(scope))
        .filter(|&c| c >= 0.0)?;
    let mk = istr(scope, b"__parserScriptIdx");
    let map_v = ceil_obj.get(scope, mk.into())?;
    map_v.boolean_value(scope).then_some((ceil, map_v))
}

#[inline]
pub(crate) fn parser_map_idx(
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
    receiver: Local<'_, v8::Object>,
    elems: &[Local<'s, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    super::domcore_query_fast::build_static_nodelist_direct(scope, global, receiver, elems)
}

#[inline]
fn eval_matches_selector(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    id: i32,
    sel_str: &str,
) -> Option<bool> {
    if id >= 0
        && let Some(hit) = super::domcore_query_fast::matches_fast_in_scope(scope, id, sel_str)
    {
        return Some(hit);
    }
    let res = crate::dom_direct::with_dom_tree_ref(scope, |h| h.matches_selector(id, sel_str))?;
    match res {
        Ok(m) => Some(m),
        Err(msg) => {
            if crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this) == 0
                && super::domcore_elem_fast_api::try_throw_dom_exc_pure(scope, &msg, "SyntaxError")
            {
                return None;
            }
            throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            None
        }
    }
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_el_query_selector, cb_el_query_selector_all, cb_el_by_tag_name, cb_el_by_tag_name_ns,
    cb_el_by_class_name, cb_el_matches, cb_el_closest, cb_el_insert_adj_html,
    cb_el_insert_adj_elem, cb_el_insert_adj_text, cb_resolve_inline_handler, cb_refl_str_get,
    cb_refl_str_set, cb_refl_null_get, cb_refl_null_set, cb_tab_index_get, cb_tab_index_set,
    cb_attach_shadow, cb_shadow_root_get,
);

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
    let s = diting_dom::data_url::percent_decode_utf8(frag);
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

/// Rewrite standalone `:root` pseudo-classes to `:scope` when querying a
/// detached `DOMParser` / `XMLDocument` whose `documentElement` has no
/// `NodeKind::Document` parent in `DomTree`.
pub(crate) fn rewrite_doc_root_pseudo<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sel: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(js_s) = sel.to_string(scope) else {
        return sel;
    };
    let raw = js_s.to_rust_string_lossy(scope);
    if !raw
        .as_bytes()
        .windows(5)
        .any(|w| w.eq_ignore_ascii_case(b":root"))
    {
        return sel;
    }
    let b = raw.as_bytes();
    let mut out = String::with_capacity(raw.len() + 4);
    let mut i = 0usize;
    let mut quote: u8 = 0;
    let mut changed = false;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' && i + 1 < b.len() {
                out.push('\\');
                i += 1;
                let ch = raw[i..].chars().next().unwrap_or('\0');
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
            if c == quote {
                quote = 0;
            }
            let ch = raw[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = c;
            out.push(c as char);
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < b.len() {
            out.push('\\');
            i += 1;
            let ch = raw[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if i + 5 <= b.len()
            && b[i..i + 5].eq_ignore_ascii_case(b":root")
            && (i == 0 || b[i - 1] != b':')
            && b.get(i + 5).is_none_or(|&nc| {
                !(nc.is_ascii_alphanumeric() || nc == b'-' || nc == b'_' || nc >= 0x80)
            })
        {
            out.push_str(":scope");
            changed = true;
            i += 5;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    if changed {
        v8_str(scope, &out).into()
    } else {
        sel
    }
}

pub(crate) fn frag_query_selector<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Option<Local<'s, v8::Object>>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let Some(r) = root else {
        let sel_s = super::domcore_query_fast::direct::arg_as_v8_string(scope, sel)?;
        let neg = v8::Integer::new(scope, -1);
        query_selector_on(scope, global, global, neg.into(), sel_s.into())?;
        return Some(v8::null(scope).into());
    };
    if let Some(fast_res) =
        super::domcore_query_fast::direct::try_frag_query_selector_fast(scope, r, sel)
    {
        return Some(fast_res);
    }
    let hit = call_method(scope, r, "matches", &[sel])?;
    if hit.boolean_value(scope) {
        return Some(r.into());
    }
    if let Some(res) = call_method(scope, r, "querySelector", &[sel])
        && res.boolean_value(scope)
    {
        return Some(res);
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
            priv_call(scope, global, b"diting#g:mkNodeList", &[empty.into()])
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
    let nl = priv_call(scope, global, b"diting#g:mkNodeList", &[out.into()]).unwrap_or(out.into());
    if crate::dom_wrapper::has_creation_realms(scope) {
        let rid = crate::webidl::iframe::iframe_proto::receiver_realm_id(scope, r);
        if rid != 0
            && let Ok(nl_obj) = Local::<v8::Object>::try_from(nl)
        {
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or_else(|| Local::new(scope, global));
            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                scope, top_g, rid, nl_obj,
            );
        }
    }
    Some(nl)
}

pub(crate) fn query_selector_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    root_nid: Local<'s, v8::Value>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let sel_s = super::domcore_query_fast::direct::arg_as_v8_string(scope, sel)?;
    let mut sel_buf = [0u8; 256];
    let sel_owned: String;
    let sel_trim: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, sel_s, &mut sel_buf) {
        Some(a) => a,
        None => {
            sel_owned = sel_s.to_rust_string_lossy(scope);
            &sel_owned
        }
    };
    if sel_trim.as_bytes().contains(&b':')
        && sel_trim.trim() == ":target"
        && let Some(idoc) = iframe_doc_for_node(scope, this)
    {
        return Some(
            find_iframe_target_elem(scope, idoc, this)
                .map(Into::into)
                .unwrap_or_else(|| v8::null(scope).into()),
        );
    }
    let Some(root_i32) = root_nid.int32_value(scope) else {
        return Some(v8::null(scope).into());
    };
    let Some(res) =
        super::domcore_query_fast::direct::query_selector_hit_in_scope(scope, root_i32, sel_trim)
    else {
        return Some(v8::null(scope).into());
    };
    let hit_opt = match res {
        Ok(h) => h,
        Err(msg) => {
            throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return None;
        }
    };
    let Some(hit) = hit_opt else {
        return Some(v8::null(scope).into());
    };
    if hit.is_script
        && let Some((ceil, map_v)) = parser_script_filter(scope, global)
    {
        let id_v: Local<v8::Value> = v8::Integer::new(scope, hit.nid).into();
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
    Some(super::domcore_query_fast::direct::wrap_query_hit_fast(
        scope, hit,
    ))
}

pub(crate) fn query_selector_all_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    root_nid: Local<'s, v8::Value>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let sel_s = super::domcore_query_fast::direct::arg_as_v8_string(scope, sel)?;
    let mut sel_buf = [0u8; 256];
    let sel_owned: String;
    let sel_trim: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, sel_s, &mut sel_buf) {
        Some(a) => a,
        None => {
            sel_owned = sel_s.to_rust_string_lossy(scope);
            &sel_owned
        }
    };
    if sel_trim.as_bytes().contains(&b':')
        && sel_trim.trim() == ":target"
        && let Some(idoc) = iframe_doc_for_node(scope, this)
    {
        let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(1);
        if let Some(hit) = find_iframe_target_elem(scope, idoc, this) {
            elems.push(hit.into());
        }
        return make_static_nodelist(scope, global, this, &elems);
    }
    let Some(root_i32) = root_nid.int32_value(scope) else {
        return make_static_nodelist(scope, global, this, &[]);
    };
    let Some(res) = super::domcore_query_fast::direct::query_selector_all_hits_in_scope(
        scope, root_i32, sel_trim,
    ) else {
        return make_static_nodelist(scope, global, this, &[]);
    };
    let (ids, any_script) = match res {
        Ok(v) => v,
        Err(msg) => {
            throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return None;
        }
    };
    if ids.is_empty() {
        return make_static_nodelist(scope, global, this, &[]);
    }
    let pfilter = if any_script {
        parser_script_filter(scope, global)
    } else {
        None
    };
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
        if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, id) {
            elems.push(hit.into());
            continue;
        }
        let w = wrap_nid_fast(scope, global, id);
        if w.boolean_value(scope) {
            elems.push(w);
        }
    }
    make_static_nodelist(scope, global, this, &elems)
}

#[inline]
fn receiver_node_type_fast(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> i32 {
    if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, this) {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            return 1;
        }
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
            return 9;
        }
        if (brand
            & (crate::dom_wrapper::DOM_BRAND_FRAGMENT | crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT))
            != 0
        {
            return 11;
        }
        return 0;
    }
    // fast-path: non-platform user Proxy objects never satisfy DOM brand checks.
    if this.is_proxy() {
        return 0;
    }
    if let Some(id) = nid_i32(scope, this).filter(|&n| n >= 0)
        && let Some(t) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_type(id)).filter(|&t| t > 0)
    {
        return t;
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

webidl_cb!(pub(crate) fn cb_el_query_selector(scope, args, mut rv) {
    let this = args.this();
    if args.length() < 1 {
        let iface = if args.data().int32_value(scope) == Some(2) {
            "DocumentFragment"
        } else {
            "Element"
        };
        throw_type_in_node_realm(
            scope,
            this,
            &format!(
                "Failed to execute 'querySelector' on '{iface}': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    if super::domcore_query_fast::direct::try_cb_parent_query_selector_fast(scope, &args, &mut rv) {
        return;
    }
    if !check_parent_node_receiver(scope, this) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    rv_opt(&mut rv, query_selector_on(scope, global, this, nid, args.get(0)));
});

webidl_cb!(pub(crate) fn cb_el_query_selector_all(scope, args, mut rv) {
    let this = args.this();
    if args.length() < 1 {
        let iface = if args.data().int32_value(scope) == Some(2) {
            "DocumentFragment"
        } else {
            "Element"
        };
        throw_type_in_node_realm(
            scope,
            this,
            &format!(
                "Failed to execute 'querySelectorAll' on '{iface}': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    if super::domcore_query_fast::direct::try_cb_parent_query_selector_all_fast(
        scope, &args, &mut rv,
    ) {
        return;
    }
    if !check_parent_node_receiver(scope, this) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    rv_opt(&mut rv, query_selector_all_on(scope, global, this, nid, args.get(0)));
});

webidl_cb!(pub(crate) fn cb_el_by_tag_name(scope, args, mut rv) -> Option<()> {
    let iface = if args.data().int32_value(scope) == Some(1) {
        "Document"
    } else {
        "Element"
    };
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        iface,
        "getElementsByTagName",
    ) {
        return None;
    }
    let qn_js = args.get(0).to_string(scope)?;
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
});

webidl_cb!(pub(crate) fn cb_el_by_tag_name_ns(scope, args, mut rv) -> Option<()> {
    let iface = if args.data().int32_value(scope) == Some(1) {
        "Document"
    } else {
        "Element"
    };
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        iface,
        "getElementsByTagNameNS",
    ) {
        return None;
    }
    let ns_arg = args.get(0);
    let ns_v: Local<v8::Value> = if ns_arg.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        let s = ns_arg.to_string(scope)?;
        s.into()
    };
    let ln_js = args.get(1).to_string(scope)?;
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
});

webidl_cb!(pub(crate) fn cb_el_by_class_name(scope, args, mut rv) -> Option<()> {
    let iface = if args.data().int32_value(scope) == Some(1) {
        "Document"
    } else {
        "Element"
    };
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        iface,
        "getElementsByClassName",
    ) {
        return None;
    }
    let class_js = args.get(0).to_string(scope)?;
    let global = scope.get_current_context().global(scope);
    if let Some(col) = super::live_collections::make_live_html_collection(
        scope,
        global,
        args.this(),
        "className",
        Some(class_js.into()),
        None,
    ) {
        rv.set(col);
    }
});

pub(crate) fn el_matches_entry(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
    mth: &str,
) {
    let this = args.this();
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
    let fast_id = if let Some((id, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
            svg_throw_type(scope, "Illegal invocation");
            return;
        }
        Some(id)
    } else {
        if !check_elem_receiver(scope, this) {
            return;
        }
        nid_i32(scope, this)
    };
    let s_arg = args.get(0);
    let Some(s_v8) = super::domcore_query_fast::direct::arg_as_v8_string(scope, s_arg) else {
        return;
    };
    let mut s_buf = [0u8; 256];
    let s_owned: String;
    let s_rust: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, s_v8, &mut s_buf) {
        Some(a) => a,
        None => {
            s_owned = s_v8.to_rust_string_lossy(scope);
            &s_owned
        }
    };
    if s_arg.is_string() && s_rust.as_bytes().contains(&b':') {
        let st = s_rust.trim();
        if st == ":root"
            && get_prop(scope, this, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope))
        {
            rv.set_bool(true);
            return;
        }
        if st == ":target"
            && let Some(idoc) = iframe_doc_for_node(scope, this)
        {
            let matched = find_iframe_target_elem(scope, idoc, idoc)
                .is_some_and(|hit| hit.strict_equals(this.into()));
            rv.set_bool(matched);
            return;
        }
        if (st == ":valid" || st == ":invalid")
            && let Some(matched) = crate::webidl::html::htmlelem_img_win::eval_valid_invalid_pseudo(
                scope,
                this,
                st == ":valid",
            )
        {
            rv.set_bool(matched);
            return;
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
            if let Some(id) = fast_id
                && let Some(r) = eval_matches_selector(scope, this, id, trimmed)
            {
                rv.set_bool(showing && r);
            }
            return;
        }
    }
    if let Some(id) = fast_id
        && let Some(matched) = eval_matches_selector(scope, this, id, s_rust)
    {
        rv.set_bool(matched);
    }
}

webidl_cb!(fn cb_el_matches(scope, args, mut rv) {
    el_matches_entry(scope, &args, &mut rv, "matches");
});

webidl_cb!(fn cb_el_closest(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "closest") {
        return None;
    }
    let this = args.this();
    let fast_id = if let Some((id, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
            svg_throw_type(scope, "Illegal invocation");
            return None;
        }
        Some(id)
    } else {
        if !check_elem_receiver(scope, this) {
            return None;
        }
        nid_i32(scope, this)
    };
    let s_arg = args.get(0);
    let s_v8 = super::domcore_query_fast::direct::arg_as_v8_string(scope, s_arg)?;
    let mut s_buf = [0u8; 256];
    let s_owned: String;
    let s_rust: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, s_v8, &mut s_buf) {
        Some(a) => a,
        None => {
            s_owned = s_v8.to_rust_string_lossy(scope);
            &s_owned
        }
    };
    if s_arg.is_string() && s_rust.as_bytes().contains(&b':') {
        let st = s_rust.trim();
        if s_rust.contains(":popover-open")
            || s_rust.contains(":modal")
            || st == ":valid"
            || st == ":invalid"
        {
            let mut cur = Some(this);
            let mut steps = 0usize;
            while let Some(el) = cur {
                if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                    break;
                }
                steps += 1;
                if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
                    && get_prop(scope, el, "matches").is_some_and(|v| v.is_function())
                {
                    let m = call_method(scope, el, "matches", &[s_arg])?;
                    if m.boolean_value(scope) {
                        rv.set(el.into());
                        return None;
                    }
                }
                cur = get_prop(scope, el, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|next| !next.strict_equals(el.into()));
            }
            rv.set_null();
            return None;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(id) = fast_id
        && let Some(res) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.closest_selector(id, s_rust))
    {
        match res {
            Ok(hit) if hit >= 0 => rv.set(wrap_nid_fast(scope, global, hit)),
            Ok(_) => rv.set_null(),
            Err(msg) => throw_dom_in_node_realm(scope, this, &msg, "SyntaxError"),
        }
        return None;
    }
    rv.set_null();
});

// ---------- insertAdjacentHTML / Element / Text -----------------------------

pub(crate) fn insert_adj_node_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    dst_parent: Local<'_, v8::Value>,
    ref_nid: Option<i32>,
    cid: Local<'s, v8::Value>,
) -> bool {
    let wrapped = wrap_node(scope, global, cid);
    let hint = cid
        .int32_value(scope)
        .and_then(|id| Local::<v8::Object>::try_from(wrapped).ok().map(|o| (id, o)));
    let scan_v = if let Some(rn) = ref_nid.filter(|&r| r >= 0) {
        let rv_nid: Local<v8::Value> = v8::Integer::new(scope, rn).into();
        super::dom_tokens_life::run_scan_op(scope, global, 1, cid, rv_nid, false, hint)
    } else {
        super::dom_tokens_life::run_scan_op(scope, global, 0, dst_parent, cid, false, hint)
    };
    let Some(sv) = scan_v else {
        return false;
    };
    super::domcore_node::post_insert_scan_reactions(scope, global, wrapped, sv);
    true
}

webidl_cb!(fn cb_el_insert_adj_html(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Element",
        "insertAdjacentHTML",
    ) {
        return None;
    }
    let this = args.this();
    let this_nid = nid_val(scope, this);
    if !this_nid.is_number() {
        svg_throw_type(scope, "Illegal invocation");
        return None;
    }
    let pos_raw_js = args.get(0).to_string(scope)?;
    let html_js = args.get(1).to_string(scope)?;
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
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this_nid_i = this_nid.int32_value(scope)?;
    let needs_parent = pos == "beforebegin" || pos == "afterend";
    let parent_nid_i32 = crate::dom_direct::with_dom_tree(scope, |h| h.parent_node(this_nid_i))?;
    if needs_parent {
        if parent_nid_i32 < 0 {
            svg_throw_dom(
                scope,
                "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.",
                "NoModificationAllowedError",
            );
            return None;
        }
        let p_type = crate::dom_direct::with_dom_tree(scope, |h| h.node_type(parent_nid_i32)).unwrap_or(0);
        if p_type == 9 {
            svg_throw_dom(
                scope,
                "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.",
                "NoModificationAllowedError",
            );
            return None;
        }
    }
    let ctx_nid_i = if needs_parent {
        parent_nid_i32
    } else {
        this_nid_i
    };
    let is_xml = crate::dom_core::with_dom_core_and_tree(scope, |_, dom| dom.is_xml_document())
        .unwrap_or(false);
    let html_s = html_js.to_rust_string_lossy(scope);
    let holder_nid_i = if is_xml {
        let holder = crate::dom_direct::with_dom_tree(scope, |h| h.create_document_fragment())
            .filter(|&id| id >= 0)?;
        let res = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_xml_fragment(dom, h, holder, Some(ctx_nid_i), &html_s)
        })?;
        match res {
            Ok(hw) => {
                if !hw.detached.is_empty() {
                    crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
                    crate::dom_wrapper::queue_detached_roots_for_gc(scope, &hw.detached_roots);
                }
            }
            Err(msg) => {
                super::domcore_node::throw_dom_in_node_realm(
                    scope,
                    args.this(),
                    &msg,
                    "SyntaxError",
                );
                return None;
            }
        }
        holder
    } else {
        let tag = crate::dom_direct::with_dom_tree(scope, |h| {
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
        let holder = crate::dom_direct::with_dom_tree(scope, |h| {
            if tag == "template" {
                h.create_document_fragment()
            } else {
                h.create_element(&tag, "http://www.w3.org/1999/xhtml")
            }
        })
        .filter(|&id| id >= 0)?;
        let hw = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_inner_html(dom, h, holder, &html_s, false)
        })?;
        if !hw.detached.is_empty() {
            crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
            crate::dom_wrapper::queue_detached_roots_for_gc(scope, &hw.detached_roots);
        }
        holder
    };
    if crate::dom_wrapper::has_creation_realms(scope) {
        let rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
        if rid != 0 {
            crate::dom_wrapper::stamp_subtree_creation_realm(scope, holder_nid_i, rid, false);
        }
    }
    let child_i32s = crate::dom_direct::with_dom_tree(scope, |h| {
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
        return None;
    }
    match pos.as_str() {
        "beforebegin" => {
            let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
            let ref_id = Some(this_nid_i);
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, p_nid_v, ref_id, cid) {
                    return None;
                }
            }
        }
        "afterbegin" => {
            let first_id = crate::dom_direct::with_dom_tree(scope, |h| h.first_child(this_nid_i));
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, this_nid, first_id, cid) {
                    return None;
                }
            }
        }
        "beforeend" => {
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, this_nid, None, cid) {
                    return None;
                }
            }
        }
        _ => {
            let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
            let next_id = crate::dom_direct::with_dom_tree(scope, |h| h.next_sibling(this_nid_i));
            for cid_i in child_i32s {
                let cid: Local<v8::Value> = v8::Integer::new(scope, cid_i).into();
                if !insert_adj_node_native(scope, global, p_nid_v, next_id, cid) {
                    return None;
                }
            }
        }
    }
    if html_s.to_ascii_lowercase().contains("<img") {
        let has_browsing_ctx = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, this, "ownerDocument")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            })
            .is_some_and(|od| {
                crate::webidl::core::v8_util::priv_has(scope, od, b"diting#iframeEl")
                    || get_prop(scope, global, "document").is_some_and(|d| od.strict_equals(d))
            });
        if has_browsing_ctx {
            let scan_root = if needs_parent {
                get_prop(scope, this, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or(this)
            } else {
                this
            };
            crate::webidl::iframe::iframe_runner::boot_iframe_parser_images_in(
                scope, global, scan_root,
            );
        }
    }
});

webidl_cb!(fn cb_el_insert_adj_elem(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Element",
        "insertAdjacentElement",
    ) {
        return None;
    }
    let this = args.this();
    let pos_raw_js = args.get(0).to_string(scope)?;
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
        return None;
    }
    let parent =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    match pos.as_str() {
        "beforebegin" => {
            let Some(p) = parent else {
                rv.set_null();
                return None;
            };
            call_method(scope, p, "insertBefore", &[elem, this.into()])?;
        }
        "afterbegin" => {
            let first =
                get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
            call_method(scope, this, "insertBefore", &[elem, first])?;
        }
        "beforeend" => {
            call_method(scope, this, "appendChild", &[elem])?;
        }
        "afterend" => {
            let Some(p) = parent else {
                rv.set_null();
                return None;
            };
            let next =
                get_prop(scope, this, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
            call_method(scope, p, "insertBefore", &[elem, next])?;
        }
        _ => {
            svg_throw_dom(
                scope,
                &format!(
                    "Failed to execute 'insertAdjacentElement' on 'Element': The value provided ('{pos_raw}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."
                ),
                "SyntaxError",
            );
            return None;
        }
    }
    rv.set(elem);
});

webidl_cb!(fn cb_el_insert_adj_text(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Element",
        "insertAdjacentText",
    ) {
        return None;
    }
    let this = args.this();
    if !nid_val(scope, this).is_number() {
        svg_throw_type(scope, "Illegal invocation");
        return None;
    }
    let pos_raw_js = args.get(0).to_string(scope)?;
    let pos_raw = pos_raw_js.to_rust_string_lossy(scope);
    let pos = pos_raw.to_ascii_lowercase();
    let txt_s = args.get(1).to_string(scope)?;
    let global = scope.get_current_context().global(scope);
    let doc = get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let node = call_method(scope, doc, "createTextNode", &[txt_s.into()])?;
    if crate::dom_wrapper::has_creation_realms(scope) {
        let rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
        if rid != 0
            && let Ok(no) = Local::<v8::Object>::try_from(node)
        {
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, no).filter(|&n| n >= 0) {
                crate::dom_wrapper::record_node_creation_realm(scope, nid, rid);
            }
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or(global);
            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(scope, top_g, rid, no);
        }
    }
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
});

// ---------- Inline handler, reflectors & Shadow DOM -------------------------

webidl_cb!(pub(crate) fn cb_resolve_inline_handler(scope, args, mut rv) {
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
    if cache.has_own_property(scope, name_nm).unwrap_or(false)
        && let Some(hit) = cache.get(scope, name_v) {
            rv.set(hit);
            return;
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
    let owner_doc = crate::webidl::core::v8_util::owner_doc_get(scope, el.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, el, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    if let Some(od) = owner_doc.filter(|d| {
        crate::webidl::core::v8_util::priv_has(scope, *d, b"diting#iframeEl")
    }) {
        let code_s = src_v.to_rust_string_lossy(scope);
        if !crate::webidl::security::csp_report::check_iframe_script_attr_csp(
            scope,
            global,
            od,
            Some(el),
            &code_s,
        ) {
            rv.set_null();
            return;
        }
    } else if let Some(csp_fn) = crate::webidl::core::v8_util::priv_get_fn(
        scope,
        global,
        b"diting#g:checkElementCsp",
    ) {
        let prev_tgt = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:nextSpvTarget")
            .unwrap_or_else(|| v8::undefined(scope).into());
        crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:nextSpvTarget", el.into());
        let kind_v = v8_str(scope, "script-attr");
        let emp_v = v8_str(scope, "");
        let allowed = csp_fn
            .call(scope, global.into(), &[kind_v.into(), emp_v.into(), src_v])
            .is_none_or(|v| v.boolean_value(scope));
        crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:nextSpvTarget", prev_tgt);
        if !allowed {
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
        crate::document::sync_script_doc_base(scope, &base_s);
    }
    let iframe_child_ctx = owner_doc
        .filter(|d| crate::webidl::core::v8_util::priv_has(scope, *d, b"diting#iframeEl"))
        .and_then(|d| {
            crate::webidl::core::v8_util::priv_get_obj(scope, d, b"diting#iframeEl")
                .or_else(|| get_prop(scope, d, "_iframeEl").and_then(|v| Local::<v8::Object>::try_from(v).ok()))
        })
        .and_then(|fe| get_prop(scope, fe, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok()))
        .and_then(|win| {
            crate::webidl::iframe::iframe_context::ensure_child_context_for_win(scope, global, win)
        });
    let mut compile_err: Option<Local<v8::Value>> = None;
    let fn_val = {
        let raw_src = src_v.to_rust_string_lossy(scope);
        // Compile the inline handler body directly via V8's `compile_function`
        // rather than interpolating into `(function(event){...})`: prevents
        // syntax breakout (`}); evil(); (function(){`) and guarantees zero JS
        // executes while internal codegen bypass is active.
        // For iframe-owned elements, compile inside the iframe's child realm so
        // bare globals and intrinsics resolve against the iframe window.
        let compile_in_scope = |s: &mut v8::PinScope<'_, '_>| -> (Option<v8::Global<v8::Value>>, Option<v8::Global<v8::Value>>) {
            v8::tc_scope!(let tc, s);
            let compiled = diting_runtime::vm::with_internal_codegen_allowed(tc, |cs| {
                let src_s = v8_str(cs, &raw_src);
                let name_s = v8_str(cs, "<inline-handler>");
                let origin = v8::ScriptOrigin::new(
                    cs,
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
                let mut source = v8::script_compiler::Source::new(src_s, Some(&origin));
                let arg_name = v8_str(cs, "event");
                v8::script_compiler::compile_function(
                    cs,
                    &mut source,
                    &[arg_name],
                    &[],
                    v8::script_compiler::CompileOptions::NoCompileOptions,
                    v8::script_compiler::NoCacheReason::NoReason,
                )
                .map(|f| v8::Global::new(cs, Local::<v8::Value>::from(f)))
            });
            let err = if tc.has_caught() {
                let ex = tc.exception().map(|e| v8::Global::new(tc, e));
                diting_runtime::tc_reset_safe!(tc);
                ex
            } else {
                None
            };
            (compiled, err)
        };
        let (compiled_g, err_g) = if let Some(child_ctx) = iframe_child_ctx {
            let child_ctx_g = v8::Global::new(scope, child_ctx);
            v8::scope!(let hs, scope);
            let ctx_l = Local::new(hs, &child_ctx_g);
            let cs = &mut v8::ContextScope::new(hs, ctx_l);
            compile_in_scope(cs)
        } else {
            compile_in_scope(scope)
        };
        if let Some(eg) = err_g {
            compile_err = Some(Local::new(scope, &eg));
        }
        compiled_g
            .map(|fg| Local::new(scope, &fg))
            .unwrap_or(nl)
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
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    rv.set(fn_val);
});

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
    if was_present
        && let Some(store) =
            get_prop(scope, el, "__onHandlers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = store.delete(scope, ks.into());
    }
    crate::webidl::html::htmlelem_img_win::sync_body_frameset_inline_handler(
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
    super::domcore_elem_fast_api::install_el_matches_fast(scope, ep, cb_el_matches);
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
}
