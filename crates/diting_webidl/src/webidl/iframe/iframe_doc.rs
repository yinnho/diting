//! Native WebIDL `_IframeDocument` implementation.
//! Split partner of `iframe_nav_d1n.rs` and `iframe_win_d1n.rs`.

#[path = "iframe_doc_fast.rs"]
mod iframe_doc_fast;

use super::iframe_html::{
    extract_body_content, extract_head_inner, extract_inter_head_body_ws,
    extract_outer_frameset_inner, parse_open_tag_attrs,
};
use super::iframe_nav::cb_frame_window_face;
use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_obj, idx_obj, istr, priv_get, priv_get_i32, priv_get_obj, priv_set_i32, prop_arr, prop_bool,
    prop_fn, prop_obj, prop_str, prop_u32, set_prop_bool, set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::{build_iface, call_method, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_iframe_doc_ctor, cb_iframe_doc_acc, cb_iframe_doc_method,
);

pub(crate) fn def_own_val(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    if let Some(pk) = crate::webidl::core::v8_util::internal_priv_key(name) {
        crate::webidl::core::v8_util::priv_set(scope, obj, pk, val);
        return;
    }
    if name == "_customElementRegistry" {
        crate::webidl::core::v8_util::priv_set(scope, obj, iframe_doc_fast::PRIV_IFRAME_CER, val);
    }
    let k = v8_str(scope, name);
    let mut d = v8::PropertyDescriptor::new_from_value_writable(val, true);
    d.set_enumerable(false);
    d.set_configurable(true);
    let _ = obj.define_property(scope, k.into(), &d);
}

fn extract_doctype_name(html: &str) -> Option<String> {
    let trimmed = html.trim_start();
    let lower = trimmed.get(..9)?.to_ascii_lowercase();
    if lower != "<!doctype" {
        return None;
    }
    let rest = &trimmed[9..];
    let end = rest.find('>')?;
    let name = rest[..end].split_ascii_whitespace().next()?;
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

fn populate_iframe_doc_html(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    html: &str,
) {
    if let Some(old_root) = prop_obj(scope, this, "_root") {
        crate::dom_wrapper::set_iframe_doc_root_flag(scope, old_root, false);
    }
    let doctype_val: Local<v8::Value> = if let Some(dt_name) = extract_doctype_name(html) {
        let nv = v8_str(scope, &dt_name);
        let emp = v8_str(scope, "");
        if let Some(nid_i) =
            crate::dom_direct::with_dom_tree_ref(scope, |d| d.create_doctype(&dt_name, "", ""))
        {
            if let Some(dt) = crate::webidl::dom::dom_wrap_sel::mint_doctype(
                scope,
                global,
                nid_i,
                nv.into(),
                emp.into(),
                emp.into(),
            ) {
                crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, dt);
                crate::webidl::core::v8_util::owner_doc_set(scope, global, dt.into(), this.into());
                dt.into()
            } else {
                v8::null(scope).into()
            }
        } else {
            v8::null(scope).into()
        }
    } else {
        v8::null(scope).into()
    };
    def_own_val(scope, global, this, "_doctype", doctype_val);
    let cm_v = v8_str(
        scope,
        if doctype_val.is_null() {
            "BackCompat"
        } else {
            "CSS1Compat"
        },
    );
    def_own_val(scope, global, this, "_compatMode", cm_v.into());

    let Some(doc) = prop_obj(scope, global, "document") else {
        return;
    };
    let is_std_blank = html == "<!DOCTYPE html><html><head></head><body></body></html>";
    let body_content = if is_std_blank {
        String::new()
    } else {
        extract_body_content(html)
    };
    let frameset_inner = if is_std_blank {
        None
    } else {
        extract_outer_frameset_inner(&body_content)
    };
    let t_html = istr(scope, b"html");
    let t_head = istr(scope, b"head");
    let t_body = istr(
        scope,
        if frameset_inner.is_some() {
            b"frameset" as &[u8]
        } else {
            b"body"
        },
    );
    let root = call_method(scope, doc, "createElement", &[t_html.into()]).and_then(as_obj);
    let head = call_method(scope, doc, "createElement", &[t_head.into()]).and_then(as_obj);
    let body = call_method(scope, doc, "createElement", &[t_body.into()]).and_then(as_obj);
    if let (Some(root), Some(head), Some(body)) = (root, head, body) {
        def_own_val(scope, global, this, "_root", root.into());
        def_own_val(scope, global, this, "_head", head.into());
        def_own_val(scope, global, this, "_body", body.into());
        let _ = call_method(scope, root, "appendChild", &[head.into()]);
        if !is_std_blank && let Some(ws) = extract_inter_head_body_ws(html) {
            let wsv = v8_str(scope, ws);
            if let Some(tn) = call_method(scope, doc, "createTextNode", &[wsv.into()]) {
                let _ = call_method(scope, root, "appendChild", &[tn]);
            }
        }
        let _ = call_method(scope, root, "appendChild", &[body.into()]);
        crate::dom_wrapper::set_iframe_doc_root_flag(scope, root, true);
        set_prop(scope, root, "_ownerDoc", this.into());
        iframe_doc_fast::set_iframe_doc_root_fast(scope, this, root);
        crate::webidl::dom::domcore_node::raise_foreign_doc_state(
            scope,
            global,
            crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED,
        );

        let mut head_has_title = false;
        if !is_std_blank {
            for (attr_k, attr_v) in parse_open_tag_attrs(html, "html") {
                let k = v8_str(scope, &attr_k);
                let v = v8_str(scope, &attr_v);
                let _ = call_method(scope, root, "setAttribute", &[k.into(), v.into()]);
            }
            let body_tag_name = if frameset_inner.is_some() {
                "frameset"
            } else {
                "body"
            };
            for (attr_k, attr_v) in parse_open_tag_attrs(html, body_tag_name) {
                let k = v8_str(scope, &attr_k);
                let v = v8_str(scope, &attr_v);
                let _ = call_method(scope, body, "setAttribute", &[k.into(), v.into()]);
            }

            if let Some(head_inner) = extract_head_inner(html) {
                head_has_title =
                    super::iframe_html::find_tag_ci(&head_inner, "<title", 0).is_some();
                let hs = v8_str(scope, &head_inner);
                crate::webidl::dom::domcore_elem::set_element_inner_html_native(
                    scope, global, head, hs,
                );
            }
            let inner_to_parse = frameset_inner.as_deref().unwrap_or(&body_content);
            if !inner_to_parse.is_empty() {
                let bs = v8_str(scope, inner_to_parse);
                crate::webidl::dom::domcore_elem::set_element_inner_html_native(
                    scope, global, body, bs,
                );
            }
        }
        let emp_t = v8::String::empty(scope);
        def_own_val(scope, global, this, "_title", emp_t.into());
        if head_has_title {
            let ts = istr(scope, b"title");
            if let Some(tel) =
                call_method(scope, head, "querySelector", &[ts.into()]).and_then(as_obj)
                && let Some(tc) = get_prop(scope, tel, "textContent")
            {
                def_own_val(scope, global, this, "_title", tc);
            }
        }
        if let Some(win) = prop_obj(scope, this, "_win") {
            super::iframe_proto::reproto_iframe_doc_initial_nodes(scope, global, win, this);
        }
    }
}

webidl_cb!(fn cb_iframe_doc_ctor(scope, global, args, mut rv) {
    crate::dom_wrapper::mark_child_iframes_present(scope);
    let this = args.this();
    crate::webidl::dom::webmcp_api::stamp_document_brand(scope, this);
    let html = args.get(0).to_rust_string_lossy(scope);
    let url = args.get(1);
    let iframe_el = args.get(2);
    let ct_s = if args.length() >= 4 && args.get(3).is_string() {
        let s = args.get(3).to_rust_string_lossy(scope);
        if s.is_empty() {
            "text/html".to_string()
        } else {
            s
        }
    } else {
        "text/html".to_string()
    };

    set_prop(scope, this, "_iframeEl", iframe_el);
    set_prop(scope, this, "_url", url);
    let url_s = url.to_rust_string_lossy(scope);
    super::iframe_origin::inherit_creator_domain(scope, global, this, iframe_el, &url_s);

    let v9 = v8::Integer::new(scope, 9);
    let complete = v8_str(scope, "complete");
    let ctype = v8_str(scope, &ct_s);
    let fls = v8::Boolean::new(scope, false);
    let null_v = v8::null(scope);
    def_own_val(scope, global, this, "nodeType", v9.into());
    for (k, val) in [
        ("nodeName", "#document"),
        ("characterSet", "UTF-8"),
        ("inputEncoding", "UTF-8"),
        ("charset", "UTF-8"),
        ("visibilityState", "visible"),
    ] {
        let vs = v8_str(scope, val);
        def_own_val(scope, global, this, k, vs.into());
    }
    def_own_val(scope, global, this, "_readyState", complete.into());
    def_own_val(scope, global, this, "contentType", ctype.into());
    def_own_val(scope, global, this, "_contentType", ctype.into());
    def_own_val(scope, global, this, "hidden", fls.into());
    def_own_val(scope, global, this, "_currentScript", null_v.into());

    let cnt = priv_get_i32(scope, global, b"diting#g:iframeDocCount")
        .unwrap_or(0)
        + 1;
    priv_set_i32(scope, global, b"diting#g:iframeDocCount", cnt);
    crate::webidl::dom::domcore_node::raise_foreign_doc_state(
        scope,
        global,
        crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED,
    );
    let is_xml = ct_s == "application/xml" || ct_s == "text/xml" || ct_s.ends_with("+xml");
    crate::webidl::core::v8_util::priv_set_bool(
        scope,
        this,
        iframe_doc_fast::PRIV_IFRAME_IS_HTML,
        ct_s == "text/html",
    );
    iframe_doc_fast::register_iframe_doc_fast(scope, this, iframe_el, ct_s == "text/html");
    crate::webidl::core::v8_util::priv_set_bool(scope, global, b"diting#g:hasForeignDoc", true);
    if is_xml
        && crate::webidl::html::htmlelem_iframe::populate_iframe_doc_xml(
            scope, global, this, &html, &ct_s,
        )
    {
        let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    } else {
        populate_iframe_doc_html(scope, global, this, &html);
    }
    rv.set(this.into());
});

#[inline]
fn iget<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    bytes: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, bytes);
    obj.get(scope, k.into())
}

fn resolve_iframe_cookie_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    is_set: bool,
) -> Option<String> {
    let verb = if is_set { "set" } else { "read" };
    let prep = if is_set { "on" } else { "from" };
    if let Some(fe) = priv_get_obj(scope, this, b"diting#iframeEl") {
        if prop_obj(scope, fe, "_iframeDoc").is_some_and(|cur| !cur.strict_equals(this.into())) {
            return Some(String::new());
        }
        if super::iframe_nav::is_sandboxed_opaque(scope, fe) {
            crate::webidl::core::convert::throw_dom_exception(
                scope,
                &format!(
                    "Failed to {verb} the 'cookie' property {prep} 'Document': The document is sandboxed and lacks the 'allow-same-origin' flag."
                ),
                "SecurityError",
            );
            return None;
        }
    }
    let raw_url = get_prop(scope, this, "_url")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let effective_url = if super::iframe_nav::url_inherits_parent_origin(&raw_url) {
        if super::iframe_nav::page_origin(scope, global, "null") == "null" {
            crate::webidl::core::convert::throw_dom_exception(
                scope,
                &format!(
                    "Failed to {verb} the 'cookie' property {prep} 'Document': Access is denied for this document."
                ),
                "SecurityError",
            );
            return None;
        }
        call_global(scope, global, "_docBase", &[])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or(raw_url)
    } else if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        raw_url
    } else {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            &format!(
                "Failed to {verb} the 'cookie' property {prep} 'Document': Access is denied for this document."
            ),
            "SecurityError",
        );
        return None;
    };
    let gate_arg = v8::Boolean::new(scope, is_set);
    call_global(scope, global, "__cookieGate", &[gate_arg.into()])?;
    let fe_opt = priv_get_obj(scope, this, b"diting#iframeEl");
    let chain = super::iframe_proxy::collect_ancestor_chain_urls(scope, global, fe_opt, None);
    Some(if chain.is_empty() {
        effective_url
    } else {
        format!("{effective_url}\0{chain}")
    })
}

#[inline]
fn active_iframe_doc_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, bool)> {
    let el = iframe_doc_fast::iframe_doc_el_fast(scope, this)?;
    let pend_k = istr(scope, b"_ditingIframePending");
    let fast_active = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, this)
        == Some(true)
        && priv_get_obj(scope, el, b"diting#iframeDoc")
            .is_some_and(|d| d.strict_equals(this.into()))
        && !crate::webidl::core::v8_util::priv_get_bool(scope, el, b"diting#iframeBlocked")
        && (el.has_own_property(scope, pend_k.into()) != Some(true)
            || !el
                .get(scope, pend_k.into())
                .is_some_and(|v| v.boolean_value(scope)));
    Some((el, fast_active))
}

// _IframeDocument accessors:
// 0: documentElement, 1: parentNode, 2: head, 3: body, 4: get title, 5: set title,
// 6: URL, 7: documentURI, 8: location, 9: defaultView, 10: ownerDocument,
// 11: compatMode, 12: activeElement, 13: get cookie, 14: set cookie,
// 15: implementation, 16: styleSheets, 17: baseURI, 18: currentScript
webidl_cb!(fn cb_iframe_doc_acc(scope, global, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            if let Some(root) = iframe_doc_fast::iframe_doc_root_obj_fast(scope, this) {
                rv.set(root.into());
            } else {
                rv_opt(&mut rv, iget(scope, this, b"_root"));
            }
        }
        1 | 10 => rv.set_null(),
        2 | 3 => {
            iframe_doc_fast::iframe_doc_head_or_body_acc(scope, global, this, op == 2, &mut rv);
        }
        12 => {
            let ae_k = istr(scope, b"_activeEl");
            if this.has_own_property(scope, ae_k.into()) == Some(true)
                && let Some(ae) =
                    this.get(scope, ae_k.into()).filter(|v| v.is_object() && !v.is_null())
            {
                rv.set(ae);
                return;
            }
            if let Some(focused) = priv_get(scope, global, b"diting#g:focused")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
            {
                let my_root = iframe_doc_fast::iframe_doc_root_obj_fast(scope, this)
                    .map(Local::<v8::Value>::from);
                let mut need_js_walk = true;
                if let Some(mr_obj) = my_root.and_then(as_obj)
                    && let (Some(fnid), Some(rnid)) = (
                        crate::dom_wrapper::dom_node_nid_and_brand_fast(focused)
                            .map(|(n, _)| n)
                            .or_else(|| crate::dom_wrapper::dom_node_nid(scope, focused)),
                        crate::dom_wrapper::dom_node_nid_and_brand_fast(mr_obj)
                            .map(|(n, _)| n)
                            .or_else(|| crate::dom_wrapper::dom_node_nid(scope, mr_obj)),
                    )
                    && fnid >= 0
                    && rnid >= 0
                    && let Some(res) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                        let root_id = diting_dom::NodeId::new(rnid as u32);
                        let mut cur = diting_dom::NodeId::new(fnid as u32);
                        let view = h.0.read_view();
                        let mut out = 0i8; // 0 = not found, 1 = direct match, 2 = cross-iframe fallback
                        for _ in 0..128 {
                            if cur == root_id {
                                out = 1;
                                break;
                            }
                            if h.0.is_subdoc_root(cur) {
                                out = 2;
                                break;
                            }
                            let Some(p) = view.get(cur).and_then(|n| n.parent) else {
                                break;
                            };
                            cur = p;
                        }
                        out
                    })
                {
                    if res == 1 {
                        rv.set(focused.into());
                        return;
                    }
                    need_js_walk = res == 2;
                }
                if need_js_walk {
                    let mut cur = Some(focused);
                    let mut hit = Some(focused);
                    for _ in 0..128 {
                        let Some(c) = cur else { break };
                        if my_root.is_some_and(|mr| mr.strict_equals(c.into()))
                            && let Some(h) = hit
                        {
                            rv.set(h.into());
                            return;
                        }
                        if prop_bool(scope, c, "_isIframeDocRoot") {
                            let next_ifr = iget(scope, c, b"_ownerDoc")
                                .and_then(as_obj)
                                .and_then(|d| priv_get_obj(scope, d, b"diting#iframeEl"));
                            hit = next_ifr;
                            cur = next_ifr;
                            continue;
                        }
                        cur = iget(scope, c, b"parentNode").and_then(as_obj);
                    }
                }
            }
            iframe_doc_fast::iframe_doc_head_or_body_acc(scope, global, this, false, &mut rv);
        }
        4 => {
            rv.set(crate::webidl::dom::domcore_doc::iframe_doc_title_get(
                scope, global, this,
            ));
        }
        5 => {
            crate::webidl::dom::domcore_doc::iframe_doc_title_set(scope, global, this, args.get(0));
        }
        6 | 7 => {
            if let Some(v) = priv_get(scope, this, b"diting#iframeUrl") {
                rv.set(v);
            } else {
                rv_opt(&mut rv, iget(scope, this, b"_url"));
            }
        }
        8 => {
            if let Some((el, fast_active)) = active_iframe_doc_el(scope, this) {
                if fast_active
                    && let Some(win) = priv_get_obj(scope, el, b"diting#iframeWin")
                    && crate::dom_wrapper::iframe_fast_is_win_xo_or_sb(scope, win) == Some(false)
                    && !super::iframe_context::any_iframe_domain_set(scope)
                    && let Some(loc) = priv_get_obj(scope, win, super::iframe_win::PRIV_IFRAME_LOC)
                {
                    rv.set(loc.into());
                    return;
                }
                let loc = iget(scope, el, b"contentWindow")
                    .and_then(as_obj)
                    .and_then(|w| iget(scope, w, b"location"));
                rv_opt(&mut rv, loc);
            }
        }
        27 => {
            if let Some(loc) = iframe_doc_fast::iframe_doc_el_fast(scope, this)
                .and_then(|el| iget(scope, el, b"contentWindow"))
                .and_then(as_obj)
                .and_then(|w| iget(scope, w, b"location"))
                .and_then(as_obj)
            {
                set_prop(scope, loc, "href", args.get(0));
            }
        }
        9 => {
            if let Some((el, fast_active)) = active_iframe_doc_el(scope, this) {
                if fast_active {
                    if let Some(proxy) = priv_get_obj(scope, el, b"diting#iframeWinProxy") {
                        rv.set(proxy.into());
                        return;
                    }
                    if let Some(win) = priv_get_obj(scope, el, b"diting#iframeWin") {
                        let top_g = super::iframe_context::top_global_for_child_global(
                            scope, global,
                        )
                        .unwrap_or(global);
                        if let Some(face) =
                            super::iframe_proxy::ensure_xo_window_proxy(scope, top_g, Some(el), win)
                        {
                            rv.set(face);
                            return;
                        }
                    }
                }
                rv_opt(&mut rv, iget(scope, el, b"contentWindow"));
            }
        }
        11 => {
            let cm = iget(scope, this, b"_compatMode")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| istr(scope, b"CSS1Compat").into());
            rv.set(cm);
        }
        13 => {
            let Some(packed) = resolve_iframe_cookie_target(scope, global, this, false) else {
                return;
            };
            if packed.is_empty() {
                rv.set(v8_str(scope, "").into());
                return;
            }
            if let Some(ops) = prop_obj(scope, global, "_OPS") {
                let doc_url = v8_str(scope, &packed);
                let res = call_method(scope, ops, "op_get_cookies_for", &[doc_url.into()]);
                rv_opt(&mut rv, res);
            }
        }
        14 => {
            let Some(packed) = resolve_iframe_cookie_target(scope, global, this, true) else {
                return;
            };
            if packed.is_empty() {
                return;
            }
            let v = args.get(0);
            if !v.boolean_value(scope) {
                return;
            }
            if let Some(ops) = prop_obj(scope, global, "_OPS") {
                let doc_url = v8_str(scope, &packed);
                let _ = call_method(scope, ops, "op_set_cookie_for", &[doc_url.into(), v]);
            }
        }
        15 => {
            rv.set(crate::webidl::dom::domcore_doc::get_or_create_doc_implementation(
                scope, global, this,
            ));
        }
        16 => rv.set(v8::Array::new(scope, 0).into()),
        17 => {
            let doc_url = prop_str(scope, this, "_url").unwrap_or_default();
            let fallback = if !doc_url.is_empty()
                && doc_url != "about:srcdoc"
                && doc_url != "about:blank"
                && doc_url.contains("://")
            {
                doc_url
            } else {
                prop_obj(scope, global, "document")
                    .and_then(|d| get_prop(scope, d, "baseURI"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or(doc_url)
            };
            let mut out = fallback.clone();
            if crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.may_have_base())
                .unwrap_or(true)
                && let Some(search_root) = get_prop(scope, this, "_root")
                    .or_else(|| get_prop(scope, this, "_head"))
                    .and_then(as_obj)
            {
                let sel = v8_str(scope, "base[href]");
                let href_k = v8_str(scope, "href");
                let bases_opt = call_method(scope, search_root, "querySelectorAll", &[sel.into()])
                    .and_then(as_obj);
                if let Some(bases) = bases_opt {
                    let blen = prop_u32(scope, bases, "length").unwrap_or(0);
                    for bi in 0..blen {
                        let Some(b) = idx_obj(scope, bases, bi) else {
                            continue;
                        };
                        if prop_bool(scope, b, "_ditingCspBaseBlocked") {
                            continue;
                        }
                        let Some(raw_href) = call_method(scope, b, "getAttribute", &[href_k.into()])
                            .filter(|v| !v.is_null_or_undefined())
                            .map(|v| v.to_rust_string_lossy(scope))
                        else {
                            continue;
                        };
                        if let Ok(resolved) = url::Url::parse(&fallback)
                            .and_then(|u| u.join(raw_href.trim()))
                            .or_else(|_| url::Url::parse(raw_href.trim()))
                        {
                            let res_s = resolved.to_string();
                            let low = res_s.to_ascii_lowercase();
                            if low.starts_with("data:") || low.starts_with("javascript:") {
                                break;
                            }
                            // If this iframe carries CSP, re-verify dynamic `<base>` elements too.
                            let mut blocked = false;
                            if let Some(iframe_csp) = prop_obj(scope, this, "__diting_iframeCsp") {
                                let win = prop_obj(scope, this, "__diting_iframeWin")
                                    .or_else(|| prop_obj(scope, this, "_win"))
                                    .unwrap_or(global);
                                let opts = v8::Object::new(scope);
                                set_prop_str(scope, opts, "kind", "base-uri");
                                set_prop_str(scope, opts, "targetUrl", &res_s);
                                set_prop_bool(scope, opts, "isInline", false);
                                set_prop_bool(scope, opts, "recordViolation", false);
                                if let Some(chk) = crate::webidl::security::trusted_types::eval_iframe_csp_action(
                                    scope, global, iframe_csp, this, win, b, opts,
                                ) {
                                    blocked = prop_bool(scope, chk, "blocked");
                                }
                            }
                            if !blocked {
                                out = res_s;
                                break;
                            }
                        }
                    }
                }
            }
            rv.set(v8_str(scope, &out).into());
        }
        28 => {
            let r = get_prop(scope, this, "_referrer")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(r);
        }
        25 => {
            if let Some(ov) = get_prop(scope, this, "_domainOverride").filter(|v| !v.is_undefined())
            {
                rv.set(ov);
                return;
            }
            if let Some(fe) = prop_obj(scope, this, "_iframeEl")
                && super::iframe_nav::is_sandboxed_opaque(scope, fe) {
                    rv.set(v8_str(scope, "").into());
                    return;
                }
            let doc_url = prop_str(scope, this, "_url").unwrap_or_default();
            let host = if let Ok(u) = url::Url::parse(&doc_url) {
                if matches!(u.scheme(), "http" | "https") {
                    u.host_str().unwrap_or("").to_string()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            let host = if !host.is_empty() {
                host
            } else if super::iframe_nav::url_inherits_parent_origin(&doc_url) {
                super::iframe_origin::inherited_parent_domain(scope, global, this)
            } else {
                String::new()
            };
            rv.set(v8_str(scope, &host).into());
        }
        26 => {
            if let Some(fe) = prop_obj(scope, this, "_iframeEl")
                && super::iframe_nav::is_sandboxed_opaque(scope, fe) {
                    crate::webidl::core::convert::throw_dom_exception(
                        scope,
                        "Failed to set the 'domain' property on 'Document': Assignment is forbidden for sandboxed iframes.",
                        "SecurityError",
                    );
                    return;
                }
            let Some(vs_js) = args.get(0).to_string(scope) else {
                return;
            };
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
                def_own_val(scope, global, this, "_domainOverride", norm_v.into());
                let tv = v8::Boolean::new(scope, true);
                def_own_val(scope, global, this, "_domainSet", tv.into());
                super::iframe_context::mark_iframe_domain_set(scope);
            } else {
                crate::webidl::core::convert::throw_dom_exception(
                    scope,
                    &format!("Illegal document.domain value \"{vs}\""),
                    "SecurityError",
                );
            }
        }
        18 => {
            let cs = iget(scope, this, b"_currentScript").unwrap_or_else(|| v8::null(scope).into());
            rv.set(cs);
        }
        19 => {
            let rs = iget(scope, this, b"_readyState")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| istr(scope, b"complete").into());
            rv.set(rs);
        }
        20 => {
            let dt = iget(scope, this, b"_doctype").unwrap_or_else(|| v8::null(scope).into());
            rv.set(dt);
        }
        21 => {
            let arr = v8::Array::new(scope, 0);
            let mut idx = 0u32;
            if let Some(dt) =
                iget(scope, this, b"_doctype").filter(|v| v.is_object() && !v.is_null())
            {
                arr.set_index(scope, idx, dt);
                idx += 1;
            }
            if let Some(root) =
                iget(scope, this, b"_root").filter(|v| v.is_object() && !v.is_null())
            {
                arr.set_index(scope, idx, root);
            }
            rv.set(arr.into());
        }
        22 => {
            rv.set_null();
        }
        23 => {
            let first = iget(scope, this, b"_doctype")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| iget(scope, this, b"_root").filter(|v| v.is_object() && !v.is_null()))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(first);
        }
        24 => {
            let last = iframe_doc_fast::iframe_doc_root_obj_fast(scope, this)
                .map(Local::<v8::Value>::from)
                .or_else(|| {
                    iget(scope, this, b"_doctype").filter(|v| v.is_object() && !v.is_null())
                })
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(last);
        }
        _ => {}
    }
});

/// Fast O(1) id lookup inside an `_IframeDocument`'s orphan DOM subtree.
/// Returns `None` if `doc` is not an `_IframeDocument` (no `_root`), or
/// `Some(hit)` with the first matching element `NodeId` in document order.
pub(super) fn iframe_doc_get_element_by_id_nid(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    id: &str,
) -> Option<Option<diting_dom::NodeId>> {
    let rnid = iframe_doc_fast::iframe_doc_root_nid_fast(scope, doc)?;
    if rnid < 0 {
        return Some(None);
    }
    Some(
        crate::dom_direct::with_dom_tree_ref(scope, |dom| {
            dom.0
                .get_element_by_id_within(diting_dom::NodeId::new(rnid as u32), id)
        })
        .flatten(),
    )
}

fn iframe_root_matches_fast(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
    root_nid: Option<i32>,
    sel_v: Local<'_, v8::Value>,
    sel_str: &str,
) -> bool {
    if let Some(nid) = root_nid.filter(|&n| n >= 0) {
        if let Some(hit) =
            crate::webidl::dom::domcore_query_fast::matches_fast_in_scope(scope, nid, sel_str)
        {
            return hit;
        }
        if !sel_str.as_bytes().contains(&b':') {
            return crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.matches_selector(nid, sel_str)
            })
            .and_then(Result::ok)
            .unwrap_or(false);
        }
    }
    v8::tc_scope!(let tc, scope);
    let m = call_method(tc, root, "matches", &[sel_v]).is_some_and(|v| v.boolean_value(tc));
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    m
}

fn wrap_iframe_nodelist<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    top_g: Local<'_, v8::Object>,
    arr: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let nl = call_global(scope, global, "_nodeList", &[arr.into()])?;
    if let Some(nlo) = as_obj(nl) {
        if let Some(win) = crate::dom_wrapper::iframe_fast_doc_win(scope, this)
            .or_else(|| iget(scope, this, b"_win").and_then(as_obj))
        {
            super::iframe_proto::reproto_host_obj_to_iframe(scope, top_g, win, nlo);
        } else {
            let rid = super::iframe_proto::doc_realm_id(scope, this);
            if rid != 0 {
                super::iframe_proto::reproto_host_obj_to_realm(scope, top_g, rid, nlo);
            }
        }
    }
    Some(nl)
}

fn prepend_root_nodelist<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    top_g: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    ro: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let len = prop_u32(scope, ro, "length").unwrap_or(0);
    let arr = v8::Array::new(scope, (len + 1) as i32);
    arr.set_index(scope, 0, root.into());
    for i in 0..len {
        if let Some(item) = ro.get_index(scope, i) {
            arr.set_index(scope, i + 1, item);
        }
    }
    wrap_iframe_nodelist(scope, global, this, top_g, arr)
}

// _IframeDocument methods:
// 0: getElementById, 1: querySelector, 2: querySelectorAll, 3: elementFromPoint,
// 4: elementsFromPoint, 5: getElementsByTagName, 6: getElementsByClassName,
// 7: createElement, 8: createElementNS, 9: createTextNode, 10: createComment,
// 11: createDocumentFragment, 12: createEvent, 13: createRange, 14: hasFocus,
// 15: write, 16: writeln, 17: open, 18: close
webidl_cb!(fn cb_iframe_doc_method(scope, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    if (7..=12).contains(&op) {
        iframe_doc_fast::handle_iframe_doc_create_op(scope, this, op, &args, &mut rv);
        return;
    }
    let global = scope.get_current_context().global(scope);

    match op {
        0 => {
            let id = args.get(0).to_rust_string_lossy(scope);
            rv.set_null();
            if id.is_empty() {
                return;
            }
            if let Some(Some(nid)) = iframe_doc_get_element_by_id_nid(scope, this, &id) {
                let top_g = super::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or(global);
                rv.set(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope,
                    top_g,
                    nid.raw() as i32,
                ));
            }
        }
        1 | 2 => {
            let is_all = op == 2;
            let name = if is_all { "querySelectorAll" } else { "querySelector" };
            if args.length() < 1 {
                let msg = format!("Failed to execute '{name}' on 'Document': 1 argument required, but only 0 present.");
                crate::webidl::svg::svg_values::throw_type_in_realm(scope, this, &msg);
                return;
            }
            let Some(sel_s) = args.get(0).to_string(scope) else { return; };
            let Some(root) = iframe_doc_fast::iframe_doc_root_obj_fast(scope, this) else {
                return;
            };
            let sel_str = sel_s.to_rust_string_lossy(scope);
            let top_g = super::iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
            if sel_str.trim() == ":root" {
                if !is_all {
                    rv.set(root.into());
                } else {
                    let arr = v8::Array::new(scope, 1);
                    arr.set_index(scope, 0, root.into());
                    rv_opt(&mut rv, wrap_iframe_nodelist(scope, global, this, top_g, arr));
                }
                return;
            }
            let root_nid = crate::dom_wrapper::dom_node_nid(scope, root);
            let root_matches = iframe_root_matches_fast(scope, root, root_nid, sel_s.into(), &sel_str);
            if !is_all && root_matches {
                rv.set(root.into());
                return;
            }
            let res = if let Some(rnid) = root_nid {
                let rnid_v: Local<v8::Value> = v8::Integer::new(scope, rnid).into();
                if is_all {
                    crate::webidl::dom::domcore_elem_query::query_selector_all_on(scope, top_g, root, rnid_v, sel_s.into())
                } else {
                    crate::webidl::dom::domcore_elem_query::query_selector_on(scope, top_g, root, rnid_v, sel_s.into())
                }
            } else {
                call_method(scope, root, name, &[sel_s.into()])
            };
            if let Some(r) = res {
                if is_all
                    && root_matches
                    && let Some(ro) = as_obj(r)
                    && let Some(nl) = prepend_root_nodelist(scope, global, this, top_g, root, ro)
                {
                    rv.set(nl);
                    return;
                }
                rv.set(r);
            }
        }
        3 | 4 => {
            let mname = if op == 3 {
                "elementFromPoint"
            } else {
                "elementsFromPoint"
            };
            if let Some(dp) = prop_obj(scope, global, "Document")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)
                && let Some(f) = prop_fn(scope, dp, mname) {
                    rv_opt(&mut rv, f.call(scope, this.into(), &[args.get(0), args.get(1)]));
                }
        }
        5 => {
            if let Some(root) = iframe_doc_fast::iframe_doc_root_obj_fast(scope, this) {
                let tag_s = args.get(0).to_rust_string_lossy(scope);
                let include_root = tag_s == "*" || tag_s.eq_ignore_ascii_case("html");
                if let Some(r) = call_method(scope, root, "querySelectorAll", &[args.get(0)]) {
                    if include_root && let Some(ro) = as_obj(r) {
                        let top_g = super::iframe_context::top_global_for_child_global(scope, global)
                            .unwrap_or(global);
                        if let Some(nl) =
                            prepend_root_nodelist(scope, global, this, top_g, root, ro)
                        {
                            rv.set(nl);
                            return;
                        }
                    }
                    rv.set(r);
                }
            }
        }
        6 => {
            if let Some(root) = iframe_doc_fast::iframe_doc_root_obj_fast(scope, this)
                && let Some(r) = call_global(
                    scope,
                    global,
                    "_getElementsByClassName",
                    &[root.into(), args.get(0)],
                ) {
                    rv.set(r);
                }
        }
        7..=12 => {}
        13 => {
            if let Some(rc) = prop_fn(scope, global, "Range")
                && let Some(r) = rc.new_instance(scope, &[]) {
                    set_prop(scope, r, "_sc", this.into());
                    set_prop(scope, r, "_ec", this.into());
                    crate::webidl::dom::range::latch_range_realm_from_doc(
                        scope,
                        global,
                        r,
                        this.into(),
                    );
                    if let Some(win) = crate::dom_wrapper::iframe_fast_doc_win(scope, this)
                        .or_else(|| prop_obj(scope, this, "_win"))
                    {
                        super::iframe_proto::reproto_host_obj_to_iframe(scope, global, win, r);
                    }
                    rv.set(r.into());
                }
        }
        14 => rv.set_bool(super::iframe_origin::iframe_doc_has_focus(scope, global, this)),
        15 => {
            let mut chunk = String::new();
            for i in 0..args.length() {
                chunk.push_str(&args.get(i).to_rust_string_lossy(scope));
            }
            if prop_bool(scope, this, "_writeOpen") {
                super::iframe_write::iframe_doc_write_open(scope, global, this, &chunk);
                return;
            }
            // Nested document.write() during active script execution inserts
            // parsed nodes immediately after `_writeAnchor` (`_currentScript`)
            // and runs inline `<script>`s synchronously while queuing external
            // `<script src>` elements onto `_pendingWrittenScripts`.
            let anchor = get_prop(scope, this, "_writeAnchor")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| {
                    get_prop(scope, this, "_currentScript")
                        .filter(|v| v.is_object() && !v.is_null())
                })
                .and_then(as_obj);
            if let Some(mut cur_anchor) = anchor
                && let (Some(parent), Some(main_doc)) = (
                    prop_obj(scope, cur_anchor, "parentNode"),
                    prop_obj(scope, global, "document"),
                ) {
                    let t_div = v8_str(scope, "div");
                    if let Some(tmp) =
                        call_method(scope, main_doc, "createElement", &[t_div.into()])
                            .and_then(as_obj)
                    {
                        let cs = v8_str(scope, &chunk);
                        crate::webidl::dom::domcore_elem::set_element_inner_html_native(
                            scope, global, tmp, cs,
                        );
                        let rid = super::iframe_proto::doc_realm_id(scope, this);
                        if rid != 0
                            && let Some(tmp_nid) =
                                crate::dom_wrapper::dom_node_nid(scope, tmp).filter(|&n| n >= 0)
                        {
                            crate::dom_wrapper::stamp_subtree_creation_realm(
                                scope, tmp_nid, rid, false,
                            );
                        }
                        let mut inserted_scripts: Vec<Local<v8::Object>> = Vec::new();
                        let sel_s = v8_str(scope, "script");
                        let prev_in_dw = get_prop(scope, this, "_inDocumentWrite")
                            .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
                        set_prop_bool(scope, this, "_inDocumentWrite", true);
                        let mut guard = 0;
                        while guard < 1024 {
                            guard += 1;
                            let Some(child) = get_prop(scope, tmp, "firstChild")
                                .filter(|v| !v.is_null_or_undefined())
                            else {
                                break;
                            };
                            let ref_node = get_prop(scope, cur_anchor, "nextSibling")
                                .unwrap_or_else(|| v8::null(scope).into());
                            let _ = call_method(scope, parent, "insertBefore", &[child, ref_node]);
                            if let Some(ch_obj) = as_obj(child) {
                                cur_anchor = ch_obj;
                                set_prop(scope, this, "_writeAnchor", ch_obj.into());
                                let is_script = get_prop(scope, ch_obj, "tagName")
                                    .filter(|v| v.is_string())
                                    .is_some_and(|v| {
                                        v.to_rust_string_lossy(scope).eq_ignore_ascii_case("script")
                                    });
                                if is_script {
                                    inserted_scripts.push(ch_obj);
                                } else if get_prop(scope, ch_obj, "querySelectorAll")
                                    .is_some_and(|v| v.is_function())
                                    && let Some(found) = call_method(
                                        scope,
                                        ch_obj,
                                        "querySelectorAll",
                                        &[sel_s.into()],
                                    )
                                    .and_then(as_obj)
                                    {
                                        let flen = prop_u32(scope, found, "length").unwrap_or(0);
                                        for k in 0..flen {
                                            if let Some(se) = idx_obj(scope, found, k) {
                                                inserted_scripts.push(se);
                                            }
                                        }
                                    }
                            }
                        }
                        set_prop(scope, this, "_inDocumentWrite", prev_in_dw);
                        if !inserted_scripts.is_empty() {
                            let el = prop_obj(scope, this, "_iframeEl");
                            let win = el
                                .and_then(|e| get_prop(scope, e, "_iframeWin"))
                                .and_then(as_obj);
                            let seq = el
                                .and_then(|e| get_prop(scope, e, "_iframeLoadSeq"))
                                .unwrap_or_else(|| v8::undefined(scope).into());
                            let k_src = v8_str(scope, "src");
                            let k_type = v8_str(scope, "type");
                            for s_el in inserted_scripts {
                                let ty = call_method(scope, s_el, "getAttribute", &[k_type.into()])
                                    .filter(|v| v.boolean_value(scope))
                                    .map(|v| {
                                        v.to_rust_string_lossy(scope).trim().to_ascii_lowercase()
                                    })
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| "text/javascript".to_string());
                                if !matches!(
                                    ty.as_str(),
                                    "text/javascript"
                                        | "application/javascript"
                                        | "application/ecmascript"
                                ) {
                                    continue;
                                }
                                let has_src =
                                    call_method(scope, s_el, "hasAttribute", &[k_src.into()])
                                        .is_some_and(|v| v.boolean_value(scope));
                                if has_src {
                                    let pend = match prop_arr(scope, this, "_pendingWrittenScripts")
                                    {
                                        Some(a) => a,
                                        None => {
                                            let a = v8::Array::new(scope, 0);
                                            set_prop(
                                                scope,
                                                this,
                                                "_pendingWrittenScripts",
                                                a.into(),
                                            );
                                            a
                                        }
                                    };
                                    let idx = pend.length();
                                    pend.set_index(scope, idx, s_el.into());
                                } else if let (Some(e), Some(w)) = (el, win) {
                                    set_prop_bool(scope, s_el, "_ditingIframeScriptStarted", true);
                                    let code =
                                        prop_str(scope, s_el, "textContent").unwrap_or_default();
                                    super::iframe_runner::eval_in_frame(
                                        scope,
                                        global,
                                        e,
                                        this,
                                        w,
                                        seq,
                                        s_el.into(),
                                        &code,
                                        None,
                                    );
                                }
                            }
                        }
                        super::iframe_runner::boot_iframe_parser_images(scope, global, this);
                        return;
                    }
                }
            // HTML §8.4.3: calling `document.write()` with no active insertion point
            // implicitly performs `document.open()` before incrementally parsing the chunk.
            super::iframe_write::iframe_doc_open_init(scope, global, this);
            super::iframe_write::iframe_doc_write_open(scope, global, this, &chunk);
        }
        16 => {
            let mut chunk = String::new();
            for i in 0..args.length() {
                chunk.push_str(&args.get(i).to_rust_string_lossy(scope));
            }
            chunk.push('\n');
            let next = v8_str(scope, &chunk);
            let _ = call_method(scope, this, "write", &[next.into()]);
        }
        17 => {
            // HTML §8.4.2 step 16: `document.open()` aborts any in-flight navigation
            // on the hosting browsing context while preserving its Policy Container.
            if let Some(el) = prop_obj(scope, this, "_iframeEl") {
                let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
                    .and_then(|v| v.number_value(scope))
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .unwrap_or(0.0);
                if cur_seq > 0.0 {
                    let next_seq = v8::Number::new(scope, cur_seq + 1.0);
                    crate::webidl::html::htmlelem_core::def_own_hidden(
                        scope,
                        el,
                        "_iframeLoadSeq",
                        next_seq.into(),
                    );
                }
            }
            super::iframe_write::iframe_doc_open_init(scope, global, this);
            rv.set(this.into());
        }
        18 => {
            super::iframe_write::iframe_doc_close_finish(scope, global, this);
        }
        19 | 20 => {
            // appendChild(node) / insertBefore(node, refChild)
            let Some(node) = as_obj(args.get(0)) else {
                crate::webidl::core::convert::throw_type_error(
                    scope,
                    "Failed to execute node insertion on 'Document': parameter 1 is not of type 'Node'.",
                );
                return;
            };
            let attach_one = |scope: &mut v8::PinScope<'_, '_>,
                              item: Local<'_, v8::Object>|
             -> bool {
                if let Some(p) = prop_obj(scope, item, "parentNode")
                    && !p.strict_equals(this.into()) {
                        let _ = call_method(scope, p, "removeChild", &[item.into()]);
                    }
                let nt = crate::webidl::core::v8_util::prop_i32(scope, item, "nodeType")
                    .unwrap_or(0);
                match nt {
                    10 => {
                        set_prop(scope, this, "_doctype", item.into());
                        crate::webidl::core::v8_util::owner_doc_set(
                            scope,
                            global,
                            item.into(),
                            this.into(),
                        );
                        true
                    }
                    1 => {
                        if let Some(existing) = prop_obj(scope, this, "_root")
                            && !existing.strict_equals(item.into()) {
                                crate::webidl::core::convert::throw_dom_exception(
                                    scope,
                                    "Only one element on document allowed.",
                                    "HierarchyRequestError",
                                );
                                return false;
                            }
                        if let Some(old_doc) =
                            super::iframe_scripts::node_owning_doc(scope, global, item)
                            && !old_doc.strict_equals(this.into())
                        {
                            super::iframe_scripts::mark_subtree_moved_between_docs(
                                scope, global, item, old_doc, this,
                            );
                        }
                        set_prop(scope, this, "_root", item.into());
                        let nl = v8::null(scope);
                        set_prop(scope, this, "_head", nl.into());
                        set_prop(scope, this, "_body", nl.into());
                        crate::dom_wrapper::set_iframe_doc_root_flag(scope, item, true);
                        set_prop(scope, item, "_ownerDoc", this.into());
                        iframe_doc_fast::set_iframe_doc_root_fast(scope, this, item);
                        if let Some(win) = prop_obj(scope, this, "_win") {
                            crate::webidl::core::v8_util::priv_set(
                                scope,
                                item,
                                super::iframe_proto::PRIV_IFRAME_ROOT_WIN,
                                win.into(),
                            );
                        } else {
                            crate::webidl::core::v8_util::priv_delete(
                                scope,
                                item,
                                super::iframe_proto::PRIV_IFRAME_ROOT_WIN,
                            );
                        }
                        crate::webidl::dom::domcore_node::raise_foreign_doc_state(
                            scope,
                            global,
                            crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED,
                        );
                        true
                    }
                    _ => true,
                }
            };
            let nt = crate::webidl::core::v8_util::prop_i32(scope, node, "nodeType").unwrap_or(0);
            if nt == 11 {
                let mut kids = Vec::new();
                if let Some(cn) = prop_obj(scope, node, "childNodes") {
                    let len = prop_u32(scope, cn, "length").unwrap_or(0);
                    for i in 0..len {
                        if let Some(k) = idx_obj(scope, cn, i) {
                            kids.push(k);
                        }
                    }
                }
                for k in kids {
                    if !attach_one(scope, k) {
                        return;
                    }
                }
            } else if !attach_one(scope, node) {
                return;
            }
            rv.set(node.into());
        }
        21 | 22 => {
            let is_replace = op == 22;
            let (new_child, old_child) = if is_replace {
                let (Some(n), Some(o)) = (as_obj(args.get(0)), as_obj(args.get(1))) else {
                    crate::webidl::core::convert::throw_type_error(
                        scope,
                        "Failed to execute 'replaceChild' on 'Node': 2 Node arguments required.",
                    );
                    return;
                };
                (Some(n), o)
            } else {
                let Some(c) = as_obj(args.get(0)) else {
                    crate::webidl::core::convert::throw_type_error(
                        scope,
                        "Failed to execute 'removeChild' on 'Node': parameter 1 is not of type 'Node'.",
                    );
                    return;
                };
                (None, c)
            };
            let nl: Local<v8::Value> = v8::null(scope).into();
            let removed = if iget(scope, this, b"_root")
                .and_then(as_obj)
                .is_some_and(|r| r.strict_equals(old_child.into()))
            {
                set_prop(scope, this, "_root", nl);
                set_prop(scope, this, "_head", nl);
                set_prop(scope, this, "_body", nl);
                crate::dom_wrapper::set_iframe_doc_root_flag(scope, old_child, false);
                true
            } else if iget(scope, this, b"_doctype")
                .and_then(as_obj)
                .is_some_and(|d| d.strict_equals(old_child.into()))
            {
                set_prop(scope, this, "_doctype", nl);
                true
            } else {
                false
            };
            if !removed {
                let msg = if is_replace {
                    "Failed to execute 'replaceChild' on 'Node': The node to be replaced is not a child of this node."
                } else {
                    "Failed to execute 'removeChild' on 'Node': The node to be removed is not a child of this node."
                };
                crate::webidl::core::convert::throw_dom_exception(scope, msg, "NotFoundError");
                return;
            }
            if let Some(nc) = new_child {
                let _ = call_method(scope, this, "appendChild", &[nc.into()]);
            }
            rv.set(old_child.into());
        }
        _ => {}
    }
});

pub(crate) fn install_iframe_doc_and_xo<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let (ctor, proto) = build_iface(
        scope,
        global,
        "_IframeDocument",
        3,
        cb_iframe_doc_ctor,
        None,
    )?;
    // Remove global binding so only hidden export exposes it (build_iface puts it on global)
    let cname = v8_str(scope, "_IframeDocument");
    let _ = global.delete(scope, cname.into());
    // Delete the synthetic `"_IframeDocument"` `[Symbol.toStringTag]` so
    // `Object.prototype.toString.call(iframe.contentDocument)` inherits
    // `"[object HTMLDocument]"` from `HTMLDocument.prototype` (matches Chrome).
    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    let _ = proto.delete(scope, tag_sym.into());

    #[rustfmt::skip]
    let accs: [(&str, i32, Option<i32>); 25] = [
        ("documentElement", 0, None), ("parentNode", 1, None), ("head", 2, None),
        ("body", 3, None), ("title", 4, Some(5)), ("URL", 6, None), ("documentURI", 7, None),
        ("referrer", 28, None), ("baseURI", 17, None), ("domain", 25, Some(26)),
        ("currentScript", 18, None), ("readyState", 19, None), ("doctype", 20, None),
        ("childNodes", 21, None), ("nodeValue", 22, None), ("firstChild", 23, None),
        ("lastChild", 24, None), ("location", 8, Some(27)), ("defaultView", 9, None),
        ("ownerDocument", 10, None), ("compatMode", 11, None), ("activeElement", 12, None),
        ("cookie", 13, Some(14)), ("implementation", 15, None), ("styleSheets", 16, None),
    ];
    for (name, gop, sop) in accs {
        let dv = v8::Integer::new(scope, gop);
        let gn = format!("get {name}");
        if let Some(gf) = make_native_fn(scope, cb_iframe_doc_acc, &gn, 0, Some(dv.into())) {
            let sf = sop.and_then(|so| {
                let sdv = v8::Integer::new(scope, so);
                make_native_fn(
                    scope,
                    cb_iframe_doc_acc,
                    &format!("set {name}"),
                    1,
                    Some(sdv.into()),
                )
            });
            let k: Local<v8::Name> = v8_str(scope, name).into();
            let mut desc = match sf {
                Some(s) => v8::PropertyDescriptor::new_from_get_set(gf.into(), s.into()),
                None => {
                    v8::PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into())
                }
            };
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = proto.define_property(scope, k, &desc);
        }
    }

    let methods: [(&str, i32, i32); 23] = [
        ("getElementById", 1, 0),
        ("querySelector", 1, 1),
        ("querySelectorAll", 1, 2),
        ("elementFromPoint", 2, 3),
        ("elementsFromPoint", 2, 4),
        ("getElementsByTagName", 1, 5),
        ("getElementsByClassName", 1, 6),
        ("createElement", 1, 7),
        ("createElementNS", 2, 8),
        ("createTextNode", 1, 9),
        ("createComment", 1, 10),
        ("createDocumentFragment", 0, 11),
        ("createEvent", 1, 12),
        ("createRange", 0, 13),
        ("hasFocus", 0, 14),
        ("write", 1, 15),
        ("writeln", 1, 16),
        ("open", 0, 17),
        ("close", 0, 18),
        ("appendChild", 1, 19),
        ("insertBefore", 2, 20),
        ("removeChild", 1, 21),
        ("replaceChild", 2, 22),
    ];
    for (name, len, op) in methods {
        let dv = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_iframe_doc_method, name, len, Some(dv.into())) {
            let k = v8_str(scope, name);
            let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }
    seal_iface(scope, ctor, proto);

    priv_set_fn(
        scope,
        global,
        b"diting#g:frameWindowFace",
        "_frameWindowFace",
        1,
        cb_frame_window_face,
    );

    Some((ctor, proto))
}
