//! Phase D2b: Native `Document` accessors, queries, node/event/range factories,
//! and `DOMImplementation`.

use std::borrow::Cow;

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::hide_own_underscore_props;
use super::dom_wrap_sel_d1h::{is_main_document_fast, wrap_new_html_elem_direct, wrap_nid_fast};
pub(crate) use super::domcore_doc_impl_d2::install_document;
use crate::dom_host::with_dom_host;

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn doc_ct_kind_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::docCtKind");
    v8::Private::for_api(scope, Some(k))
}
use super::domcore_doc_impl_d2::{
    cb_doc_create_event, cb_doc_create_leaf, cb_doc_create_range, cb_doc_get_selection,
    cb_doc_impl_mth,
};
use super::domcore_elem_query_d2::{query_selector_all_on, query_selector_on};
use super::domcore_node_d2::{
    dom_checked, nid_val, ops_obj, throw_dom_in_node_realm, throw_type_in_node_realm, wrap_elem,
};
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelem_core_d2::def_own_hidden;
use super::svg_values_d1q::{svg_throw_dom, svg_throw_type};

pub(crate) fn domcore_doc_external_refs() -> [RawCb; 14] {
    [
        cb_document_ctor,
        cb_doc_get,
        cb_doc_set,
        cb_doc_clone_node,
        cb_doc_query_mth,
        cb_doc_create_elem,
        cb_doc_create_elem_ns,
        cb_doc_create_leaf,
        cb_doc_create_event,
        cb_doc_create_range,
        cb_doc_get_selection,
        cb_doc_impl_mth,
        cb_doc_loc_get,
        cb_doc_loc_set,
    ]
}

pub(super) unsafe extern "C" fn cb_document_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'Document': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let is_minted = args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number();
    if is_minted {
        super::webmcp_api::stamp_document_brand(scope, this);
        def_own_hidden(scope, this, "_nid", args.get(1));
        hide_own_underscore_props(scope, this);
        return;
    }
    let emp = v8_str(scope, "");
    let Some(ns) = dom_checked(scope, global, "create_document", emp.into(), None) else {
        return;
    };
    let n = ns.number_value(scope).unwrap_or(f64::NAN);
    let nv = v8::Number::new(scope, n);
    if let Some(cache) =
        get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = cache.set(scope, nv.into(), this.into());
    }
    let xml_ct = v8_str(scope, "application/xml");
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_nid", nv.into());
    def_own_hidden(scope, this, "_contentType", xml_ct.into());
    def_own_hidden(scope, this, "_detachedDoc", bt.into());
    if get_prop(scope, global, "__diting_ceBind").is_some_and(|v| v.is_function()) {
        let nv_null = v8::null(scope);
        let _ = call_global(
            scope,
            global,
            "__diting_ceBind",
            &[this.into(), nv_null.into()],
        );
    }
    if let (Some(ldesc), Some(oc)) = (
        get_prop(scope, global, "__diting_docLocDesc").filter(|v| v.is_object()),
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
    hide_own_underscore_props(scope, this);
}

pub(super) unsafe extern "C" fn cb_doc_loc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if get_prop(scope, args.this(), "_detachedDoc").is_some_and(|v| v.boolean_value(scope)) {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(loc) = get_prop(scope, global, "location") {
        rv.set(loc);
    }
}

pub(super) unsafe extern "C" fn cb_doc_loc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(us) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(res_u) = call_global(scope, global, "_resolveUrl", &[us.into()]) else {
        return;
    };
    if let Some(ops) = ops_obj(scope, global) {
        let gm = v8_str(scope, "GET");
        let emp = v8_str(scope, "");
        let _ = call_method(scope, ops, "op_navigate", &[res_u, gm.into(), emp.into()]);
    }
}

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
    let k_if = istr(scope, b"_iframeEl");
    if this
        .get(scope, k_if.into())
        .is_some_and(|v| !v.is_undefined())
    {
        if let Some(ct) = get_prop(scope, this, "contentType")
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
        {
            return ct.to_rust_string_lossy(scope);
        }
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
        with_dom_host(scope, |h| h.document_url()).unwrap_or_else(|| {
            get_prop(scope, this, "URL")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default()
        })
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
    let raw = super::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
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
        if get_prop(scope, co, "nodeType").and_then(|v| v.int32_value(scope)) == Some(3) {
            if let Some(dv) = get_prop(scope, co, "data")
                .or_else(|| get_prop(scope, co, "nodeValue"))
                .filter(|v| v.is_string())
            {
                raw.push_str(&dv.to_rust_string_lossy(scope));
            }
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
    {
        if let Some(v) = get_prop(scope, cs, prop).filter(|v| v.is_string()) {
            let s = v.to_rust_string_lossy(scope);
            if !s.is_empty() {
                return s;
            }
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
pub(super) unsafe extern "C" fn cb_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
                        {
                            if get_prop(scope, ch, "nodeType").and_then(|v| v.int32_value(scope))
                                == Some(1)
                            {
                                rv.set(ch.into());
                                return;
                            }
                        }
                    }
                }
                rv.set_null();
                return;
            }
            if let Some(s) = with_dom_host(scope, |h| h.dom_raw("document_element", "", "")) {
                if let Ok(nid) = s.parse::<i32>() {
                    rv.set(wrap_nid_fast(scope, global, nid));
                    return;
                }
            }
            let emp = v8_str(scope, "");
            let Some(s) = dom_checked(scope, global, "document_element", emp.into(), None) else {
                return;
            };
            let n = s.number_value(scope).unwrap_or(f64::NAN);
            let nv = v8::Number::new(scope, n);
            rv.set(wrap_elem(scope, global, nv.into()));
        }
        1 => {
            if let Some(col) =
                super::live_collections::get_or_create_live_children(scope, global, this)
            {
                rv.set(col);
            }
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
            rv.set(v8::Integer::new(scope, n).into());
        }
        5 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let (ns, ln) = elem_ns_and_local(scope, de);
                if ns.as_deref() == Some(HTML_NS) && ln == "html" {
                    if let Some(h) = find_direct_child_elem(scope, global, de, HTML_NS, &["head"]) {
                        rv.set(h.into());
                        return;
                    }
                }
            }
            rv.set_null();
        }
        6 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let (ns, ln) = elem_ns_and_local(scope, de);
                if ns.as_deref() == Some(HTML_NS) && ln == "html" {
                    if let Some(b) =
                        find_direct_child_elem(scope, global, de, HTML_NS, &["body", "frameset"])
                    {
                        rv.set(b.into());
                        return;
                    }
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
                    {
                        if get_prop(scope, ch, "nodeType").and_then(|v| v.int32_value(scope))
                            == Some(10)
                        {
                            rv.set(ch.into());
                            return;
                        }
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
            if let Some(u) = with_dom_host(scope, |h| h.document_url()) {
                rv.set(v8_str(scope, &u).into());
                return;
            }
            let v = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_document_url_typed", &[]))
                .filter(|x| !x.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        10 => {
            if !is_detached {
                if let Some(u) = with_dom_host(scope, |h| h.document_url()) {
                    rv.set(v8_str(scope, &u).into());
                    return;
                }
            }
            if let Some(u) = get_prop(scope, this, "URL") {
                rv.set(u);
            }
        }
        11 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(d) = get_prop(scope, de, "dir") {
                    rv.set(d);
                }
            }
        }
        12 => {
            if is_detached {
                rv.set(v8_str(scope, "").into());
                return;
            }
            let cmd = v8_str(scope, "document_referrer");
            let v = call_global(scope, global, "_domParse", &[cmd.into()])
                .filter(|x| !x.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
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
                {
                    if let Some(d) = get_prop(scope, cd, "domain").filter(|v| v.is_string()) {
                        rv.set(d);
                        return;
                    }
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
        15 => rv.set(v8::Integer::new(scope, 9).into()),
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
            let quirks = is_html
                && with_dom_host(scope, |h| h.document_is_quirks()).unwrap_or_else(|| {
                    ops_obj(scope, global)
                        .and_then(|ops| call_method(scope, ops, "op_document_is_quirks", &[]))
                        .is_some_and(|v| v.boolean_value(scope))
                });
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
            let nid_opt = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_current_script_get", &[]))
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope));
            if let Some(n) = nid_opt {
                let nv = v8::Number::new(scope, n);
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
            let focused = get_prop(scope, global, "__diting_focused")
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
            let sel = v8_str(scope, "style, link");
            let out = v8::Array::new(scope, 0);
            if let Some(nl) = call_method(scope, this, "querySelectorAll", &[sel.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, nl, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let mut oi = 0u32;
                for i in 0..len {
                    if let Some(el) = nl.get_index(scope, i) {
                        if let Some(sh) = call_global(scope, global, "_elementSheet", &[el])
                            .filter(|v| v.boolean_value(scope))
                        {
                            out.set_index(scope, oi, sh);
                            oi += 1;
                        }
                    }
                }
            }
            if let Some(sl) = call_global(scope, global, "_sheetList", &[out.into()]) {
                rv.set(sl);
            }
        }
        29..=32 => {
            let kind = match args.data().int32_value(scope).unwrap_or(29) {
                29 => "docForms",
                30 => "docImages",
                31 => "docLinks",
                _ => "docScripts",
            };
            if let Some(col) =
                super::live_collections::get_or_create_doc_collection(scope, global, this, kind)
            {
                rv.set(col);
            }
        }
        _ => {
            let bf = v8::Boolean::new(scope, false);
            if call_global(scope, global, "__cookieGate", &[bf.into()]).is_none() {
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(c) = call_method(scope, ops, "op_get_cookies", &[]) {
                    rv.set(c);
                }
            }
        }
    }
}

// Setters on Document.prototype: 0=title, 1=dir, 2=domain, 3=cookie
pub(super) unsafe extern "C" fn cb_doc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let val = args.get(0);
    let global = scope.get_current_context().global(scope);
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            let Some(vs) = val.to_string(scope) else {
                return;
            };
            let is_detached =
                get_prop(scope, this, "_detachedDoc").is_some_and(|v| v.boolean_value(scope));
            let de_opt = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let is_svg_root = de_opt.is_some_and(|de| {
                let (ns, ln) = elem_ns_and_local(scope, de);
                ns.as_deref() == Some(SVG_NS) && ln == "svg"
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
            } else {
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
                let _ = dom_checked(scope, global, "set_document_title", vs.into(), None);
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
            let Some(vs_js) = val.to_string(scope) else {
                return;
            };
            let vs = vs_js.to_rust_string_lossy(scope);
            let cur = get_prop(scope, this, "domain")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if vs == cur || (!vs.is_empty() && cur.ends_with(&format!(".{vs}"))) {
                def_own_hidden(scope, this, "_domainOverride", vs_js.into());
            } else {
                svg_throw_dom(
                    scope,
                    &format!("Illegal document.domain value \"{vs}\""),
                    "SecurityError",
                );
            }
        }
        _ => {
            let bt = v8::Boolean::new(scope, true);
            if call_global(scope, global, "__cookieGate", &[bt.into()]).is_none() {
                return;
            }
            if !val.boolean_value(scope) {
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                let _ = call_method(scope, ops, "op_set_cookie", &[val]);
            }
        }
    }
}

pub(super) unsafe extern "C" fn cb_doc_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let deep = args.get(0).boolean_value(scope);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ct = doc_content_type_str(scope, global, this);
    let is_xml_doc = get_prop(scope, global, "XMLDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| this.instance_of(scope, c))
        .unwrap_or(false);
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
    if is_xml_doc {
        if let Some(xp) = get_prop(scope, global, "XMLDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .filter(|v| v.is_object())
        {
            let _ = cloned.set_prototype(scope, xp);
        }
    }
    let ctv = v8_str(scope, &ct);
    def_own_hidden(scope, cloned, "_contentType", ctv.into());
    if let Some(u) = get_prop(scope, this, "URL").filter(|v| v.is_string()) {
        def_own_hidden(scope, cloned, "_docUrl", u);
    }
    super::domcore_node_d2::copy_cloned_doc_base(scope, global, this, cloned);
    if let Some(cs) = get_prop(scope, this, "characterSet").filter(|v| v.is_string()) {
        def_own_hidden(scope, cloned, "_characterSet", cs);
    }
    if let Some(cm) = get_prop(scope, this, "compatMode").filter(|v| v.is_string()) {
        def_own_hidden(scope, cloned, "_compatMode", cm);
    }
    if deep {
        if let Some(kids) =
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
                    let _ = super::face_d1q::adopt_node_impl(scope, global, cloned, cc);
                    let _ = call_method(scope, cloned, "appendChild", &[cc]);
                }
            }
        }
    }
    rv.set(cloned.into());
}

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
pub(super) unsafe extern "C" fn cb_doc_query_mth(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let mth = match mode {
        0 => "getElementById",
        1 => "querySelector",
        2 => "querySelectorAll",
        _ => "getElementsByName",
    };
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", mth) {
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let k_det = istr(scope, b"_detachedDoc");
    let is_detached = this
        .get(scope, k_det.into())
        .is_some_and(|v| v.boolean_value(scope));
    let scope_nid = if is_detached {
        nid_val(scope, this)
    } else {
        v8::Integer::new(scope, -1).into()
    };
    match mode {
        0 => {
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            if ns.length() == 0 {
                rv.set_null();
                return;
            }
            let id_str = ns.to_rust_string_lossy(scope);
            if is_detached {
                let escaped = css_escape_attr_str(&id_str);
                let sel = v8_str(scope, &format!("[id=\"{escaped}\"]"));
                if let Some(r) = query_selector_on(scope, global, this, scope_nid, sel.into()) {
                    rv.set(r);
                }
                return;
            }
            if let Some(found_nid) = with_dom_host(scope, |h| h.get_element_by_id(&id_str)) {
                rv.set(wrap_nid_fast(scope, global, found_nid));
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(id_v) = call_method(scope, ops, "op_get_element_by_id", &[ns.into()]) {
                    rv.set(wrap_elem(scope, global, id_v));
                    return;
                }
            }
            rv.set_null();
        }
        1 => {
            if args.length() < 1 {
                throw_type_in_node_realm(scope, this, "Failed to execute 'querySelector' on 'Document': 1 argument required, but only 0 present.");
                return;
            }
            if let Some(r) = query_selector_on(scope, global, this, scope_nid, args.get(0)) {
                rv.set(r);
            }
        }
        2 => {
            if args.length() < 1 {
                throw_type_in_node_realm(scope, this, "Failed to execute 'querySelectorAll' on 'Document': 1 argument required, but only 0 present.");
                return;
            }
            if let Some(r) = query_selector_all_on(scope, global, this, scope_nid, args.get(0)) {
                rv.set(r);
            }
        }
        _ => {
            if args.length() < 1 {
                throw_type_in_node_realm(
                    scope,
                    this,
                    "Failed to execute 'getElementsByName' on 'Document': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            if let Some(nl) =
                super::live_collections::make_live_elements_by_name(scope, global, this, ns)
            {
                rv.set(nl);
            }
        }
    }
}

#[inline]
fn doc_html_flags(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    is_main: bool,
) -> (bool, bool) {
    if is_main {
        let pk = doc_ct_kind_priv_key(scope);
        if let Some(code) = doc
            .get_private(scope, pk)
            .and_then(|v| v.int32_value(scope))
        {
            return match code {
                0 => (true, true),
                1 => (false, true),
                _ => (false, false),
            };
        }
        let ct = doc_content_type_str(scope, global, doc);
        let code = if ct == "text/html" {
            0
        } else if ct == "application/xhtml+xml" {
            1
        } else {
            2
        };
        let cv = v8::Integer::new(scope, code);
        let _ = doc.set_private(scope, pk, cv.into());
        return (code == 0, code <= 1);
    }
    let ct = doc_content_type_str(scope, global, doc);
    let is_html_doc = ct == "text/html";
    (is_html_doc, is_html_doc || ct == "application/xhtml+xml")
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
        super::domcore_node_tree_d2::mark_foreign_doc_active(scope, global);
        let k_od = istr(scope, b"__diting_ownerDocs");
        if let Some(od) = global
            .get(scope, k_od.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, od, "set", &[el.into(), doc.into()]);
        }
    }
    if is_template {
        if let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[]) {
            def_own_hidden(scope, el, "_templateContent", frag);
        }
    }
}

pub(super) unsafe extern "C" fn cb_doc_create_elem(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = ts.to_rust_string_lossy(scope);
    if !super::dom_names::is_valid_element_name(&raw) {
        throw_dom_in_node_realm(
            scope,
            this,
            &format!("Failed to execute 'createElement' on 'Document': The tag name provided ('{raw}') is not a valid name."),
            "InvalidCharacterError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let is_main = is_main_document_fast(scope, global, this);
    let (is_html_doc, use_html_ns) = doc_html_flags(scope, global, this, is_main);
    let (tag_str, lv, is_template) = if is_html_doc && raw.bytes().any(|b| b.is_ascii_uppercase()) {
        let lower = raw.to_ascii_lowercase();
        let is_tpl = lower == "template";
        let lv = v8_str(scope, &lower);
        (Cow::Owned(lower), lv, is_tpl)
    } else {
        let is_tpl = use_html_ns && raw == "template";
        (Cow::Borrowed(raw.as_str()), ts, is_tpl)
    };
    let ns_str = if use_html_ns { HTML_NS } else { "" };
    let el_v = if let Some(nid_i32) = with_dom_host(scope, |h| h.create_element(&tag_str, ns_str)) {
        if use_html_ns {
            wrap_new_html_elem_direct(scope, global, nid_i32, &tag_str, lv)
        } else {
            wrap_nid_fast(scope, global, nid_i32)
        }
    } else {
        let Some(ops) = ops_obj(scope, global) else {
            return;
        };
        let ns_v = v8_str(scope, ns_str);
        let Some(nid_v) = call_method(scope, ops, "op_create_element", &[lv.into(), ns_v.into()])
        else {
            return;
        };
        if use_html_ns {
            call_global(scope, global, "_wrapEl", &[nid_v, lv.into()])
                .unwrap_or_else(|| v8::null(scope).into())
        } else {
            wrap_elem(scope, global, nid_v)
        }
    };
    if tag_str.contains(':') {
        if let Ok(el_o) = Local::<v8::Object>::try_from(el_v) {
            let pk_s = istr(scope, b"diting::elPfx");
            let pfx_pk = v8::Private::for_api(scope, Some(pk_s));
            let nl = v8::null(scope);
            let _ = el_o.set_private(scope, pfx_pk, nl.into());
            let lk_s = istr(scope, b"diting::elLname");
            let ln_pk = v8::Private::for_api(scope, Some(lk_s));
            let _ = el_o.set_private(scope, ln_pk, lv.into());
        }
    }
    finish_created_elem(scope, global, this, el_v, is_main, is_template);
    rv.set(el_v);
}

pub(super) unsafe extern "C" fn cb_doc_create_elem_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let ns_arg = args.get(0);
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        Some(s.to_rust_string_lossy(scope))
    };
    let Some(ts) = args.get(1).to_string(scope) else {
        return;
    };
    let this = args.this();
    let name_rust = ts.to_rust_string_lossy(scope);
    let Some((norm_ns, pfx_opt, lname)) =
        super::dom_names::validate_and_extract_element_for(scope, Some(this), ns_opt, &name_rust)
    else {
        return;
    };
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let is_html_ns = norm_ns.as_deref() == Some(HTML_NS);
    let global = scope.get_current_context().global(scope);
    let lnv = if lname == name_rust {
        ts
    } else {
        v8_str(scope, &lname)
    };
    let el_v = if let Some(nid_i32) = with_dom_host(scope, |h| h.create_element(&name_rust, ns_str))
    {
        if is_html_ns {
            wrap_new_html_elem_direct(scope, global, nid_i32, &lname, lnv)
        } else {
            wrap_nid_fast(scope, global, nid_i32)
        }
    } else {
        let Some(ops) = ops_obj(scope, global) else {
            return;
        };
        let ns_s = v8_str(scope, ns_str);
        let Some(nid_v) = call_method(scope, ops, "op_create_element", &[ts.into(), ns_s.into()])
        else {
            return;
        };
        if is_html_ns {
            call_global(scope, global, "_wrapEl", &[nid_v, lnv.into()])
                .unwrap_or_else(|| wrap_elem(scope, global, nid_v))
        } else {
            wrap_elem(scope, global, nid_v)
        }
    };
    if pfx_opt.is_some() || name_rust.contains(':') {
        if let Ok(el_o) = Local::<v8::Object>::try_from(el_v) {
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
    rv.set(el_v);
}

pub(super) fn get_or_create_doc_implementation<'s>(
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
    if get_prop(scope, global, "__diting_demote_own").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "__diting_demote_own", &[]);
    }
    impl_o.into()
}
