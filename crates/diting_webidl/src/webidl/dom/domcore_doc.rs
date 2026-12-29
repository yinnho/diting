//! Native `Document` accessors, queries, node/event/range factories,
//! and `DOMImplementation`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{istr, priv_call, priv_get, webidl_cb};
use std::borrow::Cow;
use std::mem::MaybeUninit;

use v8::{Local, Name, PropertyDescriptor};

use super::dom_wrap_sel::{
    is_main_document_fast, wrap_new_html_elem_direct, wrap_new_html_elem_direct_ex, wrap_nid_fast,
};
pub(crate) use super::domcore_doc_impl::install_document;
use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, DOM_BRAND_HTML, HTML_TAG_FORM, HTML_TAG_SELECT, HTML_TAG_TEMPLATE,
    alloc_dom_node_from_template, cached_main_doc_create_fast, dom_brand_with_tag,
    dom_node_nid_unwrapped, known_html_tag_id, set_cached_main_doc_info,
    set_cached_main_doc_is_html, wrapper_insert_weak,
};
use crate::layout_host::with_layout_host_ref;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

use super::domcore_doc_impl::{
    cb_doc_create_event, cb_doc_create_leaf, cb_doc_create_range, cb_doc_get_selection,
    cb_doc_impl_mth,
};
use super::domcore_elem_query::{query_selector_all_on, query_selector_on};
use super::domcore_node::{
    nid_val, ops_obj, throw_dom_in_node_realm, throw_type_in_node_realm, wrap_elem,
};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::html::htmlelem_core::def_own_hidden;
use crate::webidl::svg::svg_values::{svg_throw_dom, svg_throw_type};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_document_ctor, cb_doc_get, cb_doc_set, cb_doc_clone_node, cb_doc_query_mth,
    cb_doc_create_elem, cb_doc_create_elem_ns, cb_doc_create_leaf, cb_doc_create_event,
    cb_doc_create_range, cb_doc_get_selection, cb_doc_impl_mth, cb_doc_loc_get, cb_doc_loc_set,
);

thread_local! {
    static INERT_HTML_TPL_DOC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` while marking `new Document()` constructions as HTML (`text/html`)
/// inert `<template>` documents so they preserve `DOM_BRAND_DOCUMENT` & null
/// `customElementRegistry` without latching `has_non_html_doc` or `ce_binds_ever`.
pub(crate) fn with_inert_html_tpl_doc<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            INERT_HTML_TPL_DOC.with(|c| c.set(self.0));
        }
    }
    let prev = INERT_HTML_TPL_DOC.with(|c| c.replace(true));
    let _g = Guard(prev);
    f()
}

webidl_cb!(pub(crate) fn cb_document_ctor(scope, args) -> Option<()> {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'Document': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let is_html_tpl = INERT_HTML_TPL_DOC.with(|c| c.get());
    let nid_i = crate::dom_direct::with_dom_tree_ref(scope, |h| h.create_document())?;
    if is_html_tpl {
        crate::dom_wrapper::write_dom_fields_unchecked(
            scope,
            this,
            nid_i,
            crate::dom_wrapper::DOM_BRAND_DOCUMENT,
        );
    } else {
        crate::dom_wrapper::write_dom_fields(
            scope,
            this,
            nid_i,
            crate::dom_wrapper::DOM_BRAND_DOCUMENT,
        );
    }
    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, this);
    let ct = v8_str(
        scope,
        if is_html_tpl {
            "text/html"
        } else {
            "application/xml"
        },
    );
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_contentType", ct.into());
    def_own_hidden(scope, this, "_detachedDoc", bt.into());
    let nv_null = v8::null(scope);
    if is_html_tpl {
        def_own_hidden(scope, this, "_customElementRegistry", nv_null.into());
    } else {
        let _ = priv_call(
            scope,
            global,
            b"diting#g:ceBind",
            &[this.into(), nv_null.into()],
        );
    }
    if let (Some(ldesc), Some(oc)) = (
        priv_get(scope, global, b"diting#g:docLocDesc")
            .filter(|v| v.is_object()),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        let lk = v8_str(scope, "location");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[this.into(), lk.into(), ldesc],
        );
    }
    super::webmcp_api::stamp_document_brand(scope, this);
});

webidl_cb!(pub(crate) fn cb_doc_loc_get(scope, args, mut rv) {
    if get_prop(scope, args.this(), "_detachedDoc").is_some_and(|v| v.boolean_value(scope)) {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    rv_opt(&mut rv, get_prop(scope, global, "location"));
});

webidl_cb!(pub(crate) fn cb_doc_loc_set(scope, args) -> Option<()> {
    let us = args.get(0).to_string(scope)?;
    let global = scope.get_current_context().global(scope);
    let res_u = call_global(scope, global, "_resolveUrl", &[us.into()])?;
    if let Some(ops) = ops_obj(scope, global) {
        let gm = v8_str(scope, "GET");
        let emp = v8_str(scope, "");
        let _ = call_method(scope, ops, "op_navigate", &[res_u, gm.into(), emp.into()]);
    }
});

fn doc_content_type_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> String {
    let k_ct = istr(scope, b"_contentType");
    if let Some(ct) = this
        .get(scope, k_ct.into())
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
    {
        return ct.to_rust_string_lossy(scope);
    }
    if crate::webidl::core::v8_util::priv_has(scope, this, b"diting#iframeEl")
        && let Some(ct) = get_prop(scope, this, "contentType")
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
    {
        return ct.to_rust_string_lossy(scope);
    }
    if nid_val(scope, this).is_null_or_undefined() {
        return "application/xml".to_string();
    }
    if let Some(rt) = call_global(scope, global, "_docContentType", &[])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
    {
        return rt.to_rust_string_lossy(scope);
    }
    let k_det = istr(scope, b"_detachedDoc");
    let is_det = this
        .get(scope, k_det.into())
        .is_some_and(|v| v.boolean_value(scope));
    let url = if !is_det {
        crate::document::document_url(scope).unwrap_or_default()
    } else {
        get_prop(scope, this, "URL")
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    if let Some(rest) = url
        .strip_prefix("data:")
        .or_else(|| url.strip_prefix("DATA:"))
    {
        let mime_raw = rest.split([',', ';']).next().unwrap_or("");
        if !mime_raw.is_empty() {
            let mime = mime_raw.to_ascii_lowercase();
            if mime == "application/xhtml+xml" {
                return "application/xhtml+xml".to_string();
            }
            if mime == "text/xml" {
                return "text/xml".to_string();
            }
            if mime == "application/xml" || mime.ends_with("+xml") {
                return "application/xml".to_string();
            }
        }
    }
    let path_part = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if path_part.ends_with(".xhtml") {
        return "application/xhtml+xml".to_string();
    }
    if path_part.ends_with(".xml") || path_part.ends_with(".svg") {
        return "application/xml".to_string();
    }
    "text/html".to_string()
}

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const SVG_NS: &str = "http://www.w3.org/2000/svg";

fn elem_ns_and_local(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> (Option<String>, String) {
    let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let ns = get_prop(scope, raw, "namespaceURI")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let ln = get_prop(scope, raw, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    (ns, ln)
}

fn find_direct_child_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    want_ns: &str,
    want_locals: &[&str],
) -> Option<Local<'s, v8::Object>> {
    for child in super::live_collections::live_children_of(scope, global, parent) {
        let Ok(el) = Local::<v8::Object>::try_from(child) else {
            continue;
        };
        if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
            continue;
        }
        let (ns, ln) = elem_ns_and_local(scope, el);
        if ns.as_deref() == Some(want_ns) && want_locals.iter().any(|&w| w == ln) {
            return Some(el);
        }
    }
    None
}

fn find_doc_title_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(de) =
        get_prop(scope, doc, "documentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let (ns, ln) = elem_ns_and_local(scope, de);
        if ns.as_deref() == Some(SVG_NS) && ln == "svg" {
            return find_direct_child_elem(scope, global, de, SVG_NS, &["title"]);
        }
    }
    let elems =
        super::live_collections::collect_descendant_elements_sel(scope, global, doc, "title");
    for el in elems {
        let (ns, ln) = elem_ns_and_local(scope, el);
        if ns.as_deref() == Some(HTML_NS) && ln == "title" {
            return Some(el);
        }
    }
    None
}

fn strip_and_collapse_ascii_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if matches!(ch, '\t' | '\n' | '\u{000C}' | '\r' | ' ') {
            if !out.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                out.push(' ');
                in_ws = false;
            }
            out.push(ch);
        }
    }
    out
}

pub(crate) fn iframe_doc_title_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let Some(root) =
        get_prop(scope, doc, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return v8_str(scope, "").into();
    };
    let (ns, ln) = elem_ns_and_local(scope, root);
    let tel_opt = if ns.as_deref() == Some(SVG_NS) && ln == "svg" {
        find_direct_child_elem(scope, global, root, SVG_NS, &["title"])
    } else {
        let elems =
            super::live_collections::collect_descendant_elements_sel(scope, global, doc, "title");
        elems.into_iter().find(|el| {
            let (ens, eln) = elem_ns_and_local(scope, *el);
            ens.as_deref() == Some(HTML_NS) && eln == "title"
        })
    };
    let raw = tel_opt
        .and_then(|el| get_prop(scope, el, "textContent"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    v8_str(scope, &strip_and_collapse_ascii_ws(&raw)).into()
}

pub(crate) fn iframe_doc_title_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let Some(vs) = val.to_string(scope) else {
        return;
    };
    set_prop(scope, doc, "_title", vs.into());
    let Some(root) =
        get_prop(scope, doc, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (ns, ln) = elem_ns_and_local(scope, root);
    let tk = v8_str(scope, "title");
    if ns.as_deref() == Some(SVG_NS) && ln == "svg" {
        let tel_opt =
            find_direct_child_elem(scope, global, root, SVG_NS, &["title"]).or_else(|| {
                let ns_v = v8_str(scope, SVG_NS);
                let el = call_method(scope, doc, "createElementNS", &[ns_v.into(), tk.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                let first =
                    get_prop(scope, root, "firstChild").unwrap_or_else(|| v8::null(scope).into());
                let _ = call_method(scope, root, "insertBefore", &[el.into(), first]);
                Some(el)
            });
        if let Some(tel) = tel_opt {
            set_prop(scope, tel, "textContent", vs.into());
        }
    } else if ns.as_deref() == Some(HTML_NS) {
        let tel_opt = call_method(scope, root, "querySelector", &[tk.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                let head = get_prop(scope, doc, "head")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                let ns_v = v8_str(scope, HTML_NS);
                let el = call_method(scope, doc, "createElementNS", &[ns_v.into(), tk.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                let _ = call_method(scope, head, "appendChild", &[el.into()]);
                Some(el)
            });
        if let Some(tel) = tel_opt {
            set_prop(scope, tel, "textContent", vs.into());
        }
    }
}

fn child_text_nodes_data(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> String {
    let mut raw = String::new();
    for ch in super::live_collections::live_children_of(scope, global, el) {
        let Ok(co) = Local::<v8::Object>::try_from(ch) else {
            continue;
        };
        if get_prop(scope, co, "nodeType").and_then(|v| v.int32_value(scope)) == Some(3)
            && let Some(dv) = get_prop(scope, co, "data")
                .or_else(|| get_prop(scope, co, "nodeValue"))
                .filter(|v| v.is_string())
        {
            raw.push_str(&dv.to_rust_string_lossy(scope));
        }
    }
    strip_and_collapse_ascii_ws(&raw)
}

fn computed_style_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
) -> String {
    if let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some(v) = get_prop(scope, cs, prop).filter(|v| v.is_string())
    {
        let s = v.to_rust_string_lossy(scope);
        if !s.is_empty() {
            return s;
        }
    }
    get_prop(scope, el, "style")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|st| {
            get_prop(scope, st, prop)
                .filter(|v| v.is_string() && v.boolean_value(scope))
                .or_else(|| {
                    if prop == "overflowX" || prop == "overflowY" {
                        get_prop(scope, st, "overflow").filter(|v| v.is_string())
                    } else {
                        None
                    }
                })
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn is_body_potentially_scrollable(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    body: Local<'_, v8::Object>,
) -> bool {
    let rd = computed_style_prop(scope, global, root, "display");
    let bd = computed_style_prop(scope, global, body, "display");
    if rd.eq_ignore_ascii_case("none") || bd.eq_ignore_ascii_case("none") {
        return false;
    }
    let rx = computed_style_prop(scope, global, root, "overflowX");
    let ry = computed_style_prop(scope, global, root, "overflowY");
    let root_non_visible = (!rx.is_empty() && !rx.eq_ignore_ascii_case("visible"))
        || (!ry.is_empty() && !ry.eq_ignore_ascii_case("visible"));
    if !root_non_visible {
        return false;
    }
    let bx = computed_style_prop(scope, global, body, "overflowX");
    let by = computed_style_prop(scope, global, body, "overflowY");
    let is_scroll = |v: &str| {
        !v.is_empty() && !v.eq_ignore_ascii_case("visible") && !v.eq_ignore_ascii_case("clip")
    };
    is_scroll(&bx) || is_scroll(&by)
}

// Getters on Document.prototype dispatched by Smi code:
// 0=documentElement, 1=children, 2=firstElementChild, 3=lastElementChild,
// 4=childElementCount, 5=head, 6=body, 7=doctype, 8=title, 9=URL, 10=documentURI,
// 11=dir, 12=referrer, 13=domain, 14=defaultView, 15=nodeType, 16=nodeName,
// 17=ownerDocument, 18=compatMode, 19=characterSet/charset/inputEncoding,
// 20=contentType, 21=readyState, 22=currentScript, 23=hidden, 24=visibilityState,
// 25=activeElement, 26=scrollingElement, 27=implementation, 28=styleSheets,
// 29=forms, 30=images, 31=links, 32=scripts, 33=cookie
webidl_cb!(pub(crate) fn cb_doc_get(scope, args, mut rv) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let is_detached = get_prop(scope, this, "_detachedDoc").is_some_and(|v| v.boolean_value(scope));
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            if is_detached {
                if let Some(kids) = get_prop(scope, this, "childNodes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(scope, kids, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    for i in 0..len {
                        if let Some(ch) = kids
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            && get_prop(scope, ch, "nodeType").and_then(|v| v.int32_value(scope))
                                == Some(1)
                            {
                                rv.set(ch.into());
                                return;
                            }
                    }
                }
                rv.set_null();
                return;
            }
            if let Some(nid) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.document_element()) {
                rv.set(wrap_nid_fast(scope, global, nid));
                return;
            }
            rv.set_null();
        }
        1 => {
            rv_opt(&mut rv, super::live_collections::get_or_create_live_children(scope, global, this));
        }
        2 | 3 => {
            let de = get_prop(scope, this, "documentElement")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(de);
        }
        4 => {
            let n = if get_prop(scope, this, "documentElement")
                .is_some_and(|v| v.boolean_value(scope))
            {
                1
            } else {
                0
            };
            rv.set_int32(n);
        }
        5 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let (ns, ln) = elem_ns_and_local(scope, de);
                if ns.as_deref() == Some(HTML_NS) && ln == "html"
                    && let Some(h) = find_direct_child_elem(scope, global, de, HTML_NS, &["head"]) {
                        rv.set(h.into());
                        return;
                    }
            }
            rv.set_null();
        }
        6 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let (ns, ln) = elem_ns_and_local(scope, de);
                if ns.as_deref() == Some(HTML_NS) && ln == "html"
                    && let Some(b) =
                        find_direct_child_elem(scope, global, de, HTML_NS, &["body", "frameset"])
                    {
                        rv.set(b.into());
                        return;
                    }
            }
            rv.set_null();
        }
        7 => {
            if let Some(kids) = get_prop(scope, this, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, kids, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(ch) = kids
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        && get_prop(scope, ch, "nodeType").and_then(|v| v.int32_value(scope))
                            == Some(10)
                        {
                            rv.set(ch.into());
                            return;
                        }
                }
            }
            rv.set_null();
        }
        8 => {
            if let Some(tel) = find_doc_title_elem(scope, global, this) {
                let norm = child_text_nodes_data(scope, global, tel);
                rv.set(v8_str(scope, &norm).into());
            } else {
                rv.set(v8_str(scope, "").into());
            }
        }
        9 => {
            if is_detached {
                let u = get_prop(scope, this, "_docUrl")
                    .filter(|v| v.is_string())
                    .filter(|v| v.to_string(scope).is_some_and(|s| s.length() > 0))
                    .unwrap_or_else(|| v8_str(scope, "about:blank").into());
                rv.set(u);
                return;
            }
            let u = crate::document::document_url(scope).unwrap_or_default();
            rv.set(v8_str(scope, &u).into());
        }
        10 => {
            if !is_detached
                && let Some(u) = crate::document::document_url(scope) {
                    rv.set(v8_str(scope, &u).into());
                    return;
                }
            rv_opt(&mut rv, get_prop(scope, this, "URL"));
        }
        11 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                rv_opt(&mut rv, get_prop(scope, de, "dir"));
            }
        }
        12 => {
            if is_detached {
                rv.set(v8_str(scope, "").into());
                return;
            }
            let r = crate::document::document_referrer(scope);
            rv.set(v8_str(scope, &r).into());
        }
        13 => {
            if let Some(ov) = get_prop(scope, this, "_domainOverride").filter(|v| !v.is_undefined())
            {
                rv.set(ov);
                return;
            }
            if is_detached {
                if let Some(cd) = get_prop(scope, this, "_creatorDoc")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    && let Some(d) = get_prop(scope, cd, "domain").filter(|v| v.is_string()) {
                        rv.set(d);
                        return;
                    }
                rv.set(v8_str(scope, "").into());
                return;
            }
            let host = get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|loc| get_prop(scope, loc, "hostname"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(host);
        }
        14 => {
            if is_detached {
                rv.set_null();
            } else {
                rv.set(global.into());
            }
        }
        15 => rv.set_int32(9),
        16 => rv.set(v8_str(scope, "#document").into()),
        17 => rv.set_null(),
        18 => {
            if is_detached {
                let cm = get_prop(scope, this, "_compatMode")
                    .filter(|v| v.is_string())
                    .unwrap_or_else(|| v8_str(scope, "CSS1Compat").into());
                rv.set(cm);
                return;
            }
            let is_html = doc_content_type_str(scope, global, this) == "text/html";
            let quirks =
                is_html && crate::dom_direct::with_dom_tree_ref(scope, |h| h.document_is_quirks()).unwrap_or(false);
            rv.set(v8_str(scope, if quirks { "BackCompat" } else { "CSS1Compat" }).into());
        }
        19 => {
            if is_detached || nid_val(scope, this).is_null_or_undefined() {
                let cs = get_prop(scope, this, "_characterSet")
                    .filter(|v| v.is_string())
                    .filter(|v| v.to_string(scope).is_some_and(|s| s.length() > 0))
                    .unwrap_or_else(|| v8_str(scope, "UTF-8").into());
                rv.set(cs);
            } else if let Some(enc) = call_global(scope, global, "_docEncoding", &[]) {
                rv.set(enc);
            }
        }
        20 => {
            let ct = doc_content_type_str(scope, global, this);
            rv.set(v8_str(scope, &ct).into());
        }
        21 => {
            if is_detached {
                rv.set(v8_str(scope, "complete").into());
                return;
            }
            let rs = get_prop(scope, global, "__documentReadyState__")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "complete").into());
            rv.set(rs);
        }
        22 => {
            if is_detached {
                rv.set_null();
                return;
            }
            let nid = crate::document::current_script_nid(scope);
            if nid > 0 {
                let nv = v8::Integer::new(scope, nid);
                rv.set(wrap_elem(scope, global, nv.into()));
            } else {
                rv.set_null();
            }
        }
        23 => rv.set_bool(false),
        24 => rv.set(v8_str(scope, "visible").into()),
        25 => {
            if is_detached {
                rv.set_null();
                return;
            }
            let focused = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(mut cur) = focused {
                for _ in 0..64 {
                    let Some(root) = call_method(scope, cur, "getRootNode", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        break;
                    };
                    if let Some(host) = get_prop(scope, root, "host")
                        .filter(|v| v.is_object() && !v.is_null())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        cur = host;
                    } else {
                        break;
                    }
                }
                rv.set(cur.into());
                return;
            }
            let ae = get_prop(scope, this, "body").unwrap_or_else(|| v8::null(scope).into());
            rv.set(ae);
        }
        26 => {
            let is_doc = is_detached
                || crate::dom_wrapper::dom_node_nid_and_brand(scope, this)
                    .is_some_and(|(_, b)| (b & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0)
                || crate::webidl::core::value_families::is_instance_of_global(
                    scope,
                    global,
                    this.into(),
                    "Document",
                );
            if !is_doc {
                crate::webidl::core::convert::illegal_invocation(scope);
                return;
            }
            let is_quirks = get_prop(scope, this, "compatMode")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat");
            let de_opt = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if is_quirks {
                let Some(root) = de_opt else {
                    rv.set_null();
                    return;
                };
                let (rns, rln) = elem_ns_and_local(scope, root);
                if rns.as_deref() != Some(HTML_NS) || rln != "html" {
                    rv.set_null();
                    return;
                }
                let Some(body) = find_direct_child_elem(scope, global, root, HTML_NS, &["body"])
                else {
                    rv.set_null();
                    return;
                };
                if is_body_potentially_scrollable(scope, global, root, body) {
                    rv.set_null();
                } else {
                    rv.set(body.into());
                }
                return;
            }
            if let Some(de) = de_opt {
                rv.set(de.into());
            } else {
                rv.set_null();
            }
        }
        27 => {
            rv.set(get_or_create_doc_implementation(scope, global, this));
        }
        28 => {
            rv_opt(
                &mut rv,
                crate::webidl::core::value_families::make_live_sheet_list(scope, global, this),
            );
        }
        29..=32 => {
            let kind = match args.data().int32_value(scope).unwrap_or(29) {
                29 => "docForms",
                30 => "docImages",
                31 => "docLinks",
                _ => "docScripts",
            };
            rv_opt(&mut rv, super::live_collections::get_or_create_doc_collection(scope, global, this, kind));
        }
        _ => {
            if is_detached
                || get_prop(scope, this, "defaultView").is_some_and(|v| v.is_null_or_undefined())
            {
                rv.set(v8_str(scope, "").into());
                return;
            }
            let bf = v8::Boolean::new(scope, false);
            if call_global(scope, global, "__cookieGate", &[bf.into()]).is_none() {
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                rv_opt(&mut rv, call_method(scope, ops, "op_get_cookies", &[]));
            }
        }
    }
});

// Setters on Document.prototype: 0=title, 1=dir, 2=domain, 3=cookie
webidl_cb!(pub(crate) fn cb_doc_set(scope, args) -> Option<()> {
    let this = args.this();
    let val = args.get(0);
    let global = scope.get_current_context().global(scope);
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            let vs = val.to_string(scope)?;
            let is_detached =
                get_prop(scope, this, "_detachedDoc").is_some_and(|v| v.boolean_value(scope));
            let de_opt = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let is_svg_root = de_opt.is_some_and(|de| {
                let (ns, ln) = elem_ns_and_local(scope, de);
                ns.as_deref() == Some(SVG_NS) && ln == "svg"
            });
            let is_html_root = de_opt.is_some_and(|de| {
                let (ns, _) = elem_ns_and_local(scope, de);
                ns.as_deref() == Some(HTML_NS)
            });
            let tk = v8_str(scope, "title");
            if is_svg_root {
                let de = de_opt.unwrap();
                let tel_opt = find_direct_child_elem(scope, global, de, SVG_NS, &["title"])
                    .or_else(|| {
                        let ns_v = v8_str(scope, SVG_NS);
                        let el =
                            call_method(scope, this, "createElementNS", &[ns_v.into(), tk.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                        let first = get_prop(scope, de, "firstChild")
                            .unwrap_or_else(|| v8::null(scope).into());
                        let _ = call_method(scope, de, "insertBefore", &[el.into(), first]);
                        Some(el)
                    });
                if let Some(tel) = tel_opt {
                    set_prop(scope, tel, "textContent", vs.into());
                }
            } else if is_html_root {
                let tel_opt = find_doc_title_elem(scope, global, this).or_else(|| {
                    let head = get_prop(scope, this, "head")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let ns_v = v8_str(scope, HTML_NS);
                    let el = call_method(scope, this, "createElementNS", &[ns_v.into(), tk.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let _ = call_method(scope, head, "appendChild", &[el.into()]);
                    Some(el)
                });
                if let Some(tel) = tel_opt {
                    set_prop(scope, tel, "textContent", vs.into());
                }
            }
            if !is_detached {
                let title_s = vs.to_rust_string_lossy(scope);
                crate::document::set_document_title(scope, &title_s);
            }
        }
        1 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let dk: Local<Name> = v8_str(scope, "dir").into();
                let _ = de.set(scope, dk.into(), val);
            }
        }
        2 => {
            let vs_js = val.to_string(scope)?;
            let vs = vs_js.to_rust_string_lossy(scope).trim().to_ascii_lowercase();
            let cur = get_prop(scope, this, "domain")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
                .unwrap_or_default();
            fn unbracket(h: &str) -> &str {
                h.strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or(h)
            }
            let is_ip = unbracket(&vs).parse::<std::net::IpAddr>().is_ok()
                || unbracket(&cur).parse::<std::net::IpAddr>().is_ok();
            let is_same = !vs.is_empty() && vs == cur;
            let is_valid_suffix = !vs.is_empty()
                && !is_ip
                && cur.ends_with(&format!(".{vs}"))
                && !diting_runtime::is_known_public_suffix(&vs)
                && (vs.contains('.') || vs == "localhost");
            if is_same || is_valid_suffix {
                let norm_v = v8_str(scope, &vs);
                def_own_hidden(scope, this, "_domainOverride", norm_v.into());
                let tv = v8::Boolean::new(scope, true);
                def_own_hidden(scope, this, "_domainSet", tv.into());
                crate::webidl::iframe::iframe_context::mark_iframe_domain_set(scope);
            } else {
                svg_throw_dom(
                    scope,
                    &format!("Illegal document.domain value \"{vs}\""),
                    "SecurityError",
                );
            }
        }
        _ => {
            if get_prop(scope, this, "_detachedDoc").is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, this, "defaultView").is_some_and(|v| v.is_null_or_undefined())
            {
                return None;
            }
            let bt = v8::Boolean::new(scope, true);
            call_global(scope, global, "__cookieGate", &[bt.into()])?;
            if !val.boolean_value(scope) {
                return None;
            }
            if let Some(ops) = ops_obj(scope, global) {
                let _ = call_method(scope, ops, "op_set_cookie", &[val]);
            }
        }
    }
});

webidl_cb!(pub(crate) fn cb_doc_clone_node(scope, args, mut rv) {
    let deep = args.get(0).boolean_value(scope);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ct = doc_content_type_str(scope, global, this);
    let is_xml_doc = crate::webidl::core::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "XMLDocument",
    );
    let Some(doc_ctor) =
        get_prop(scope, global, "Document").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let Some(cloned) = doc_ctor.new_instance(scope, &[]) else {
        rv.set_null();
        return;
    };
    if is_xml_doc
        && let Some(xp) = get_prop(scope, global, "XMLDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .filter(|v| v.is_object())
        {
            let _ = cloned.set_prototype(scope, xp);
        }
    let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, this);
    if rid != 0 {
        crate::webidl::iframe::iframe_proto::set_doc_realm_id(scope, cloned, rid);
        if let Some(dnid) = crate::dom_wrapper::dom_node_nid(scope, cloned).filter(|&n| n >= 0) {
            crate::dom_wrapper::record_node_creation_realm(scope, dnid, rid);
        }
        let top_g =
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                .unwrap_or(global);
        crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(scope, top_g, rid, cloned);
    }
    let ctv = v8_str(scope, &ct);
    def_own_hidden(scope, cloned, "_contentType", ctv.into());
    if let Some(u) = get_prop(scope, this, "URL").filter(|v| v.is_string()) {
        def_own_hidden(scope, cloned, "_docUrl", u);
    }
    super::domcore_node::copy_cloned_doc_base(scope, global, this, cloned);
    if let Some(cs) = get_prop(scope, this, "characterSet").filter(|v| v.is_string()) {
        def_own_hidden(scope, cloned, "_characterSet", cs);
    }
    if let Some(cm) = get_prop(scope, this, "compatMode").filter(|v| v.is_string()) {
        def_own_hidden(scope, cloned, "_compatMode", cm);
    }
    // HTML §4.5: cloning a Document copies its "allow declarative shadow roots" flag.
    let main_doc = get_prop(scope, global, "document");
    let allow_dsd = main_doc.is_some_and(|md| md.strict_equals(this.into()))
        || get_prop(scope, this, "_iframeEl").is_some_and(|v| !v.is_undefined())
        || get_prop(scope, this, "_allowDeclarativeShadowRoots")
            .is_some_and(|v| v.boolean_value(scope));
    if allow_dsd {
        let tv = v8::Boolean::new(scope, true);
        def_own_hidden(scope, cloned, "_allowDeclarativeShadowRoots", tv.into());
    }
    if deep
        && let Some(kids) =
            get_prop(scope, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, kids, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let bt = v8::Boolean::new(scope, true);
            for i in 0..len {
                let Some(ch) = kids
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let nt = get_prop(scope, ch, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let cloned_child: Option<Local<v8::Value>> = if nt == 10 {
                    let nm =
                        get_prop(scope, ch, "name").unwrap_or_else(|| v8_str(scope, "").into());
                    let pb =
                        get_prop(scope, ch, "publicId").unwrap_or_else(|| v8_str(scope, "").into());
                    let sy =
                        get_prop(scope, ch, "systemId").unwrap_or_else(|| v8_str(scope, "").into());
                    get_prop(scope, cloned, "implementation")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|imp| {
                            call_method(scope, imp, "createDocumentType", &[nm, pb, sy])
                        })
                } else {
                    call_method(scope, ch, "cloneNode", &[bt.into()])
                };
                if let Some(cc) = cloned_child.filter(|v| v.is_object()) {
                    let _ = crate::webidl::window::face::adopt_node_impl(scope, global, cloned, cc);
                    let _ = call_method(scope, cloned, "appendChild", &[cc]);
                }
            }
        }
    rv.set(cloned.into());
});

fn css_escape_attr_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\a "),
            '\r' => out.push_str("\\d "),
            '\x0c' => out.push_str("\\c "),
            '\0' => out.push('\u{FFFD}'),
            other => out.push(other),
        }
    }
    out
}

// mode: 0 = getElementById, 1 = querySelector, 2 = querySelectorAll, 3 = getElementsByName
webidl_cb!(pub(crate) fn cb_doc_query_mth(scope, args, mut rv) -> Option<()> {
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let mth = match mode {
        0 => "getElementById",
        1 => "querySelector",
        2 => "querySelectorAll",
        _ => "getElementsByName",
    };
    if matches!(mode, 0 | 3)
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "Document",
            mth,
        )
    {
        return None;
    }
    let raw_this = args.this();
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    let global = scope.get_current_context().global(scope);
    let iframe_root =
        get_prop(scope, this, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let k_det = istr(scope, b"_detachedDoc");
    let is_detached = iframe_root.is_some()
        || this
            .get(scope, k_det.into())
            .is_some_and(|v| v.boolean_value(scope));
    let scope_nid = if let Some(root) = iframe_root {
        nid_val(scope, root)
    } else if is_detached {
        nid_val(scope, this)
    } else {
        v8::Integer::new(scope, -1).into()
    };
    let out: Option<Local<v8::Value>> = match mode {
        0 => {
            let ns = args.get(0).to_string(scope)?;
            if ns.length() == 0 {
                rv.set_null();
                return None;
            }
            let id_str = ns.to_rust_string_lossy(scope);
            if is_detached {
                let escaped = css_escape_attr_str(&id_str);
                let sel = v8_str(scope, &format!("[id=\"{escaped}\"]"));
                query_selector_on(scope, global, this, scope_nid, sel.into())
            } else if let Some(found_nid) =
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.get_element_by_id(&id_str))
            {
                Some(wrap_nid_fast(scope, global, found_nid))
            } else {
                Some(v8::null(scope).into())
            }
        }
        1 => {
            if args.length() < 1 {
                throw_type_in_node_realm(scope, this, "Failed to execute 'querySelector' on 'Document': 1 argument required, but only 0 present.");
                return None;
            }
            query_selector_on(scope, global, this, scope_nid, args.get(0))
        }
        2 => {
            if args.length() < 1 {
                throw_type_in_node_realm(scope, this, "Failed to execute 'querySelectorAll' on 'Document': 1 argument required, but only 0 present.");
                return None;
            }
            query_selector_all_on(scope, global, this, scope_nid, args.get(0))
        }
        _ => {
            if args.length() < 1 {
                svg_throw_type(
                    scope,
                    "Failed to execute 'getElementsByName' on 'Document': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let ns = args.get(0).to_string(scope)?;
            super::live_collections::make_live_elements_by_name(scope, global, this, ns)
        }
    };
    if let Some(res) = out {
        let final_v = if raw_this.is_proxy() {
            crate::webidl::core::world_membrane::wrap_if_receiver_is_membrane(
                scope, global, raw_this, res,
            )
        } else {
            res
        };
        rv.set(final_v);
    }
});

#[inline]
fn doc_html_flags(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    is_main: bool,
) -> (bool, bool) {
    let ct = doc_content_type_str(scope, global, doc);
    let is_raster_img_doc = ct
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("image/"))
        && !ct.to_ascii_lowercase().contains("svg");
    let code: i8 = if ct == "text/html" || is_raster_img_doc {
        0
    } else if ct == "application/xhtml+xml" {
        1
    } else {
        2
    };
    if is_main
        && let Some(dn) = dom_node_nid_unwrapped(scope, doc).filter(|&n| n >= 0)
        && with_layout_host_ref(scope, |_| ()).is_some()
    {
        set_cached_main_doc_info(scope, dn, code);
        set_cached_main_doc_is_html(scope, code == 0);
    }
    (code == 0, code <= 1)
}

fn finish_created_elem(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    el_v: Local<'_, v8::Value>,
    is_main: bool,
    is_template: bool,
) {
    if is_main && !is_template {
        return;
    }
    let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
        return;
    };
    if !el_v.boolean_value(scope) {
        return;
    }
    if !is_main {
        super::domcore_node_tree::mark_foreign_doc_active(scope, global);
        crate::webidl::core::v8_util::owner_doc_set(scope, global, el.into(), doc.into());
        let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, doc);
        if rid != 0 {
            let nid_opt = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0);
            if let Some(nid) = nid_opt {
                crate::dom_wrapper::record_node_creation_realm(scope, nid, rid);
            }
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or(global);
            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(scope, top_g, rid, el);
            if let Some(nid) = nid_opt {
                crate::dom_wrapper::maybe_cache_realm_template_from_obj(scope, nid, el);
            }
        }
    }
    if is_template && let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[]) {
        def_own_hidden(scope, el, "_templateContent", frag);
    }
}

#[inline]
pub(crate) fn doc_create_elem_with_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ts: Local<'s, v8::String>,
    raw: &str,
) -> Option<Local<'s, v8::Value>> {
    let fast_tag_id = known_html_tag_id(raw);
    if fast_tag_id != 0 {
        // Known lowercase ASCII HTML tag: guaranteed valid element name and no prefix.
        if !matches!(
            fast_tag_id,
            HTML_TAG_TEMPLATE | HTML_TAG_FORM | HTML_TAG_SELECT
        ) && let Some(doc_nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
            .map(|(n, _)| n)
            .or_else(|| dom_node_nid_unwrapped(scope, this))
            && let Some((_, true, Some(tmpl))) =
                cached_main_doc_create_fast(scope, doc_nid, fast_tag_id)
            && let Some(nid_i32) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.create_known_html_element(fast_tag_id)
            })
        {
            let brand_flags = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, fast_tag_id);
            if let Some(el) = alloc_dom_node_from_template(scope, tmpl, nid_i32, brand_flags) {
                wrapper_insert_weak(scope, nid_i32, el);
                return Some(el.into());
            }
        }
    } else if !super::dom_names::is_valid_element_name(raw) {
        throw_dom_in_node_realm(
            scope,
            this,
            &format!(
                "Failed to execute 'createElement' on 'Document': The tag name provided ('{raw}') is not a valid name."
            ),
            "InvalidCharacterError",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let is_main = is_main_document_fast(scope, global, this);
    let (is_html_doc, use_html_ns) = doc_html_flags(scope, global, this, is_main);
    if !is_main
        && use_html_ns
        && fast_tag_id != 0
        && !matches!(
            fast_tag_id,
            HTML_TAG_TEMPLATE | HTML_TAG_FORM | HTML_TAG_SELECT
        )
    {
        let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, this);
        if rid != 0
            && let Some(tmpl) =
                crate::dom_wrapper::cached_realm_html_tag_template(scope, rid, fast_tag_id)
            && let Some(nid_i32) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.create_known_html_element(fast_tag_id)
            })
        {
            let brand_flags = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, fast_tag_id);
            if let Some(el) = alloc_dom_node_from_template(scope, tmpl, nid_i32, brand_flags) {
                wrapper_insert_weak(scope, nid_i32, el);
                super::domcore_node_tree::mark_foreign_doc_active(scope, global);
                crate::webidl::core::v8_util::owner_doc_set(scope, global, el.into(), this.into());
                crate::dom_wrapper::record_node_creation_realm(scope, nid_i32, rid);
                return Some(el.into());
            }
        }
    }
    let (tag_str, lv, is_template) =
        if fast_tag_id == 0 && is_html_doc && raw.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = raw.to_ascii_lowercase();
            let is_tpl = lower == "template";
            let lv = v8_str(scope, &lower);
            (Cow::Owned(lower), lv, is_tpl)
        } else {
            let is_tpl = use_html_ns && (fast_tag_id == HTML_TAG_TEMPLATE || raw == "template");
            (Cow::Borrowed(raw), ts, is_tpl)
        };
    let ns_str = if use_html_ns { HTML_NS } else { "" };
    let nid_i32 =
        crate::dom_direct::with_dom_tree_ref(scope, |h| h.create_element(&tag_str, ns_str))?;
    let el_v = if use_html_ns {
        wrap_new_html_elem_direct(scope, global, nid_i32, &tag_str, lv)
    } else {
        wrap_nid_fast(scope, global, nid_i32)
    };
    if fast_tag_id == 0
        && tag_str.contains(':')
        && let Ok(el_o) = Local::<v8::Object>::try_from(el_v)
    {
        let pk_s = istr(scope, b"diting::elPfx");
        let pfx_pk = v8::Private::for_api(scope, Some(pk_s));
        let nl = v8::null(scope);
        let _ = el_o.set_private(scope, pfx_pk, nl.into());
        let lk_s = istr(scope, b"diting::elLname");
        let ln_pk = v8::Private::for_api(scope, Some(lk_s));
        let _ = el_o.set_private(scope, ln_pk, lv.into());
    }
    finish_created_elem(scope, global, this, el_v, is_main, is_template);
    Some(el_v)
}

#[inline]
pub(crate) fn doc_create_elem_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    tag_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let ts = tag_arg.to_string(scope)?;
    let mut raw_buf = [MaybeUninit::<u8>::uninit(); 256];
    let raw = ts.to_rust_cow_lossy(scope, &mut raw_buf);
    doc_create_elem_with_str(scope, this, ts, &raw)
}

webidl_cb!(pub(crate) fn cb_doc_create_elem(scope, global, args, mut rv) {
    let raw_this = args.this();
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    if let Some(el) = doc_create_elem_direct(scope, this, args.get(0)) {
        let out = if raw_this.is_proxy() {
            crate::webidl::core::world_membrane::wrap_if_receiver_is_membrane(
                scope, global, raw_this, el,
            )
        } else {
            el
        };
        rv.set(out);
    }
});

pub(crate) fn doc_create_elem_ns_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ns_arg: Local<'_, v8::Value>,
    tag_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let s = ns_arg.to_string(scope)?;
        Some(s.to_rust_string_lossy(scope))
    };
    let ts = tag_arg.to_string(scope)?;
    let name_rust = ts.to_rust_string_lossy(scope);
    let (norm_ns, pfx_opt, lname) =
        super::dom_names::validate_and_extract_element_for(scope, Some(this), ns_opt, &name_rust)?;
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let is_html_ns = norm_ns.as_deref() == Some(HTML_NS);
    let global = scope.get_current_context().global(scope);
    let lnv = if lname == name_rust {
        ts
    } else {
        v8_str(scope, &lname)
    };
    let nid_i32 = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        h.create_element_qname(pfx_opt.as_deref(), &lname, ns_str)
    })?;
    let has_prefix = pfx_opt.is_some() || name_rust.contains(':');
    let el_v = if is_html_ns {
        wrap_new_html_elem_direct_ex(scope, global, nid_i32, &lname, lnv, has_prefix)
    } else {
        wrap_nid_fast(scope, global, nid_i32)
    };
    if has_prefix && let Ok(el_o) = Local::<v8::Object>::try_from(el_v) {
        let pk_s = istr(scope, b"diting::elPfx");
        let pfx_pk = v8::Private::for_api(scope, Some(pk_s));
        if let Some(pfx) = pfx_opt {
            let pv = v8_str(scope, &pfx);
            let _ = el_o.set_private(scope, pfx_pk, pv.into());
        } else {
            let nl = v8::null(scope);
            let _ = el_o.set_private(scope, pfx_pk, nl.into());
        }
        let lk_s = istr(scope, b"diting::elLname");
        let ln_pk = v8::Private::for_api(scope, Some(lk_s));
        let _ = el_o.set_private(scope, ln_pk, lnv.into());
    }
    let is_main = is_main_document_fast(scope, global, this);
    finish_created_elem(
        scope,
        global,
        this,
        el_v,
        is_main,
        is_html_ns && lname == "template",
    );
    Some(el_v)
}

webidl_cb!(pub(crate) fn cb_doc_create_elem_ns(scope, global, args, mut rv) {
    let raw_this = args.this();
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    if let Some(el) = doc_create_elem_ns_direct(scope, this, args.get(0), args.get(1)) {
        let out = if raw_this.is_proxy() {
            crate::webidl::core::world_membrane::wrap_if_receiver_is_membrane(
                scope, global, raw_this, el,
            )
        } else {
            el
        };
        rv.set(out);
    }
});

pub(crate) fn get_or_create_doc_implementation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    this: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(imp) = get_prop(scope, this, "__diting_impl").filter(|v| v.boolean_value(scope)) {
        return imp;
    }
    let impl_o = v8::Object::new(scope);
    if let Some(di_proto) = get_prop(scope, global, "DOMImplementation")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object())
    {
        let _ = impl_o.set_prototype(scope, di_proto);
    }
    for (mname, arity, mode) in [
        ("createHTMLDocument", 0, 0),
        ("createDocument", 2, 1),
        ("createDocumentType", 3, 2),
        ("hasFeature", 0, 3),
    ] {
        let cfg = v8::Array::new(scope, 2);
        let mv = v8::Integer::new(scope, mode);
        cfg.set_index(scope, 0, mv.into());
        cfg.set_index(scope, 1, this.into());
        if let Some(f) = make_native_fn(scope, cb_doc_impl_mth, mname, arity, Some(cfg.into())) {
            set_prop(scope, impl_o, mname, f.into());
        }
    }
    let mut d = PropertyDescriptor::new_from_value_writable(impl_o.into(), false);
    d.set_enumerable(false);
    d.set_configurable(true);
    let ik: Local<Name> = v8_str(scope, "__diting_impl").into();
    let _ = this.define_property(scope, ik, &d);
    let _ = priv_call(scope, global, b"diting#g:demote_own", &[]);
    impl_o.into()
}
