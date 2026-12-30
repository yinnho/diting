//! Native `DOMParser`.
//!
//! Replaces: `domparser.js`

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_obj, istr, priv_call, priv_get_bool, priv_get_set, priv_key,
    priv_set, prop_fn, prop_i32, prop_obj, prop_str_lossy, prop_u32, set_prop_str, webidl_cb,
};
use v8::{self, Local};

use super::dom_wrap_sel::{mk_ctor, mk_fn};
use super::serializer::{walk_collect_by_name, walk_find_id, walk_find_tag};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_dp_ctor, cb_dp_parse, cb_dp_doc_getter, cb_dp_title_set, cb_dp_doc_method, cb_dp_loc_set,
    cb_dp_ss_helper,
);

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if matches!(ch, '\t' | '\n' | '\x0c' | '\r' | ' ') {
            if !in_ws && !out.is_empty() {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

webidl_cb!(fn cb_dp_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'DOMParser': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let pk_name = istr(scope, b"diting::DOMParser");
    let pk = v8::Private::for_api(scope, Some(pk_name));
    let tv = v8::Boolean::new(scope, true);
    let _ = this.set_private(scope, pk, tv.into());
    let dk = istr(scope, b"document");
    let creator_doc = as_obj(args.data())
        .and_then(|win| win.get(scope, dk.into()))
        .or_else(|| global.get(scope, dk.into()));
    if let Some(cd) = creator_doc {
        let dpk_name = istr(scope, b"diting::DOMParserDoc");
        let dpk = v8::Private::for_api(scope, Some(dpk_name));
        let _ = this.set_private(scope, dpk, cd);
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_dp_loc_set(scope, args) {
    let loc = get_prop(scope, args.this(), "location").unwrap_or_else(|| v8::null(scope).into());
    if let Some(lo) = as_obj(loc) {
        set_prop(scope, lo, "href", args.get(0));
    } else {
        let msg = v8_str(scope, "Cannot set properties of null (setting 'href')");
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
    }
});

// styleSheets helper: kind 0 = item() -> null, kind 1 = iterator() -> { next() { done: true } }, kind 2 = next()
webidl_cb!(pub(crate) fn cb_dp_ss_helper(scope, args, mut rv) {
    if let Some(arr) = as_arr(args.data()) {
        if let Some(idx) = args.get(0).uint32_value(scope)
            && idx < arr.length()
                && let Some(v) = arr.get_index(scope, idx) {
                    rv.set(v);
                    return;
                }
        rv.set_null();
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    match kind {
        0 => rv.set_null(),
        1 => {
            let it = v8::Object::new(scope);
            let k2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
            let next = mk_fn(scope, cb_dp_ss_helper, "next", 0, k2);
            set_prop(scope, it, "next", next.into());
            rv.set(it.into());
        }
        2 => {
            let r = v8::Object::new(scope);
            let undef = v8::undefined(scope);
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, r, "value", undef.into());
            set_prop(scope, r, "done", tv.into());
            rv.set(r.into());
        }
        _ => {}
    }
});

/// Per-document state stored once in `diting#dp_state` on `doc_node`:
/// `[root, isParserError, mimeType]`.
#[inline]
fn dp_doc_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    let pk = priv_key(scope, "diting#dp_state");
    raw.get_private(scope, pk).and_then(as_arr)
}

#[inline]
fn dp_state_is_html(scope: &mut v8::PinScope<'_, '_>, state: Local<'_, v8::Array>) -> bool {
    match state.get_index(scope, 2) {
        Some(v) if v.is_string() => {
            let mut buf = [0u8; 32];
            if let Ok(s) = Local::<v8::String>::try_from(v)
                && let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf)
            {
                return a == "text/html";
            }
            v.to_rust_string_lossy(scope) == "text/html"
        }
        _ => true,
    }
}

fn doc_root_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let rk = istr(scope, b"_root");
    if let Some(rv) = this.get(scope, rk.into()) {
        if rv.is_null() {
            return None;
        }
        if let Some(ro) = as_obj(rv) {
            return Some(ro);
        }
    }
    idx_obj(scope, state, 0)
}

/// O(1) direct-child `<body>`/`<head>` lookup on a detached HTML document's
/// `<html>` root via `DomReadView`, avoiding `<head>` wrapper minting and stack
/// allocation on `DOMParser` body-fragment parses. Returns `None` if a prior
/// sibling has descendants so `walk_find_tag` preserves exact preorder order.
fn fast_find_direct_html_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    want_local: &str,
) -> Option<Option<Local<'s, v8::Object>>> {
    let root_nid = crate::dom_wrapper::dom_node_nid(scope, root).filter(|&n| n >= 0)?;
    let found = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let mut cur = rv
            .get(diting_dom::NodeId::new(root_nid as u32))?
            .first_child;
        while let Some(cid) = cur {
            let n = rv.get(cid)?;
            if let diting_dom::NodeData::Element { name, .. } = &n.data
                && name.local.as_str().eq_ignore_ascii_case(want_local)
            {
                return Some(Some(cid.raw() as i32));
            }
            if n.first_child.is_some() {
                return None;
            }
            cur = n.next_sibling;
        }
        Some(None)
    })??;
    match found {
        Some(nid) => Some(super::dom_wrap_sel::wrap_el_nid_fast(scope, global, nid)),
        None => Some(None),
    }
}

// Runtime docNode getters: data = Smi kind; per-doc `[root, isParserError, mime]` in `diting#dp_state`.
webidl_cb!(fn cb_dp_doc_getter(scope, global, args, mut rv) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let state = dp_doc_state(scope, args.this())?;
    let root = doc_root_obj(scope, args.this(), state);
    let is_pe = idx_bool(scope, state, 1);
    match kind {
        // 0: documentElement
        0 => {
            let Some(r) = root else {
                rv.set_null();
                return None;
            };
            if is_pe {
                rv.set(
                    get_prop(scope, r, "firstElementChild")
                        .unwrap_or_else(|| v8::null(scope).into()),
                );
            } else {
                rv.set(r.into());
            }
        }
        // 1: body, 2: head
        1 | 2 => {
            let Some(r) = root else {
                rv.set_null();
                return None;
            };
            let (low, up) = if kind == 1 {
                ("body", "BODY")
            } else {
                ("head", "HEAD")
            };
            let is_html = dp_state_is_html(scope, state);
            let hit = if is_html {
                fast_find_direct_html_child(scope, global, r, low)
                    .unwrap_or_else(|| walk_find_tag(scope, global, r, up, true))
            } else {
                walk_find_tag(scope, global, r, up, false)
            };
            match hit {
                Some(el) => rv.set(el.into()),
                None => rv.set_null(),
            }
        }
        // 3: title
        3 => {
            let Some(r) = root else {
                rv.set(v8_str(scope, "").into());
                return None;
            };
            let is_html = dp_state_is_html(scope, state);
            let txt = walk_find_tag(scope, global, r, "TITLE", is_html)
                .and_then(|t| get_prop(scope, t, "textContent"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| collapse_ws(&v.to_rust_string_lossy(scope)))
                .unwrap_or_default();
            rv.set(v8_str(scope, &txt).into());
        }
        // 4: empty string (referrer, referrerPolicy)
        4 => rv.set(v8_str(scope, "").into()),
        // 5: root (firstChild, lastChild)
        5 => match root {
            Some(r) => rv.set(r.into()),
            None => rv.set_null(),
        },
        // 6: [dt?, root?] (childNodes) / [root?] (children)
        6 => {
            let arr = v8::Array::new(scope, 0);
            let mut idx = 0u32;
            if let Some(dt) = get_prop(scope, args.this(), "_docType").filter(|v| v.is_object()) {
                arr.set_index(scope, idx, dt);
                idx += 1;
            }
            if let Some(r) = root {
                arr.set_index(scope, idx, r.into());
            }
            let nl = priv_call(scope, global, b"diting#g:mkNodeList", &[arr.into()])
                .unwrap_or(arr.into());
            rv.set(nl);
        }
        // 18: children ([root?])
        18 => {
            rv_opt(&mut rv, super::live_collections::get_or_create_live_children(scope, global, args.this()));
        }
        // 7: URL / documentURI / baseURI
        7 => {
            let u = get_prop(scope, args.this(), "_url")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "about:blank").into());
            rv.set(u);
        }
        // 8: compatMode
        8 => {
            let cm = get_prop(scope, args.this(), "_compatMode")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "CSS1Compat").into());
            rv.set(cm);
        }
        // 9: "UTF-8"
        9 => rv.set(v8_str(scope, "UTF-8").into()),
        // 10: "complete"
        10 => rv.set(v8_str(scope, "complete").into()),
        // 11: styleSheets
        11 => {
            rv.set(super::serializer::build_dp_stylesheets(scope, global, root).into());
        }
        // 12: null (defaultView, ownerDocument, currentScript)
        12 => rv.set_null(),
        // 13..=16: scripts / forms / images / links
        13..=16 => {
            let sel = match kind {
                13 => "script",
                14 => "form",
                15 => "img",
                _ => "a[href], area[href]",
            };
            let s = v8_str(scope, sel);
            if let Some(list) = call_method(scope, args.this(), "querySelectorAll", &[s.into()]) {
                rv_opt(&mut rv, priv_call(scope, global, b"diting#g:mkCollection", &[list]));
            }
        }
        // 17: doctype
        17 => {
            rv.set(
                get_prop(scope, args.this(), "_docType").unwrap_or_else(|| v8::null(scope).into()),
            );
        }
        // 19: baseURI
        19 => {
            rv.set(super::domcore_node::compute_doc_base_uri(scope, global, args.this()).into());
        }
        _ => {}
    }
});

webidl_cb!(fn cb_dp_title_set(scope, global, args) -> Option<()> {
    let state = dp_doc_state(scope, args.this())?;
    let root = doc_root_obj(scope, args.this(), state)?;
    let is_html = dp_state_is_html(scope, state);
    let live_doc = prop_obj(scope, global, "document")?;
    let t = match walk_find_tag(scope, global, root, "TITLE", is_html) {
        Some(el) => el,
        None => {
            let head = match walk_find_tag(scope, global, root, "HEAD", is_html) {
                Some(h) => h,
                None => {
                    let hs = v8_str(scope, "head");
                    let h = call_method(scope, live_doc, "createElement", &[hs.into()])
                        .and_then(as_obj)?;
                    let body: Local<v8::Value> = walk_find_tag(scope, global, root, "BODY", is_html)
                        .map(Into::into)
                        .unwrap_or_else(|| v8::null(scope).into());
                    let _ = call_method(scope, root, "insertBefore", &[h.into(), body]);
                    h
                }
            };
            let ts = v8_str(scope, "title");
            let el = call_method(scope, live_doc, "createElement", &[ts.into()]).and_then(as_obj)?;
            let _ = call_method(scope, head, "appendChild", &[el.into()]);
            el
        }
    };
    let val_s = args.get(0).to_rust_string_lossy(scope);
    set_prop_str(scope, t, "textContent", &val_s);
});

// Runtime docNode methods: data = Smi kind; per-doc `[root, isParserError, mime]` in `diting#dp_state`.
webidl_cb!(fn cb_dp_doc_method(scope, global, args, mut rv) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let state = dp_doc_state(scope, args.this())?;
    let root = doc_root_obj(scope, args.this(), state);
    let is_pe = idx_bool(scope, state, 1);
    let mime = state
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let live_doc = prop_obj(scope, global, "document");

    match kind {
        // 0: createTreeWalker(r, ws, f), 1: createNodeIterator(r, ws, f)
        0 | 1 => {
            let (Some(ld), Some(r)) = (live_doc, root) else {
                return None;
            };
            let r_arg = if args.get(0).boolean_value(scope) {
                args.get(0)
            } else {
                r.into()
            };
            let m = if kind == 0 {
                "createTreeWalker"
            } else {
                "createNodeIterator"
            };
            rv_opt(&mut rv, call_method(scope, ld, m, &[r_arg, args.get(1), args.get(2)]));
        }
        // 2: querySelector(s)
        2 => {
            let sel = super::domcore_elem_query::rewrite_doc_root_pseudo(scope, args.get(0));
            rv_opt(&mut rv, super::domcore_elem_query::frag_query_selector(scope, global, root, sel));
        }
        // 3: querySelectorAll(s)
        3 => {
            let sel = super::domcore_elem_query::rewrite_doc_root_pseudo(scope, args.get(0));
            if let Some(v) = super::domcore_elem_query::frag_query_selector_all(
                scope,
                global,
                root,
                sel,
            ) {
                rv.set(v);
            }
        }
        // 4: getElementsByTagName(t)
        4 => {
            let Some(r) = root else {
                let empty = v8::Array::new(scope, 0);
                rv.set(empty.into());
                return None;
            };
            let ts = args.get(0).to_string(scope)?;
            let want = ts.to_rust_string_lossy(scope);
            let r_ln = prop_str_lossy(scope, r, "localName").unwrap_or_default();
            let _ = is_pe;
            let is_html_doc =
                mime.is_undefined() || mime.to_rust_string_lossy(scope) == "text/html";
            let root_hit = want == "*"
                || if is_html_doc {
                    r_ln.eq_ignore_ascii_case(&want)
                } else {
                    r_ln == want
                };
            let sub = call_method(scope, r, "getElementsByTagName", &[args.get(0)])?;
            if !root_hit {
                rv.set(sub);
                return None;
            };
            let out = v8::Array::new(scope, 0);
            out.set_index(scope, 0, r.into());
            if let Some(so) = as_obj(sub) {
                let len = prop_u32(scope, so, "length").unwrap_or(0);
                for i in 0..len {
                    if let Some(el) = so.get_index(scope, i) {
                        out.set_index(scope, i + 1, el);
                    }
                }
            }
            rv.set(out.into());
        }
        // 5: getElementById(id)
        5 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'getElementById' on 'Document': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let ns = args.get(0).to_string(scope)?;
            let r = root?;
            let needle = ns.to_rust_string_lossy(scope);
            if needle.is_empty() {
                rv.set_null();
                return None;
            }
            match walk_find_id(scope, global, r, &needle) {
                Some(el) => rv.set(el.into()),
                None => rv.set_null(),
            }
        }
        // 6: getElementsByClassName(c)
        6 => {
            let r = root?;
            if let Some(res) = call_global(
                scope,
                global,
                "_getElementsByClassName",
                &[r.into(), args.get(0)],
            ) {
                rv.set(res);
            }
        }
        // 7: getElementsByName(n)
        7 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'getElementsByName' on 'Document': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let ns = args.get(0).to_string(scope)?;
            let r = root?;
            let needle = ns.to_rust_string_lossy(scope);
            let mut hits = Vec::new();
            walk_collect_by_name(scope, global, r, &needle, &mut hits);
            let arr = v8::Array::new(scope, hits.len() as i32);
            for (i, el) in hits.into_iter().enumerate() {
                arr.set_index(scope, i as u32, el.into());
            }
            rv.set(
                priv_call(scope, global, b"diting#g:mkNodeList", &[arr.into()])
                    .unwrap_or(arr.into()),
            );
        }
        // 8: createElement, 9: createElementNS
        8 | 9 => {
            let doc_node: Local<v8::Value> = args.this().into();
            let xml_null_ns = kind == 8
                && args.length() >= 1
                && mime.is_string()
                && !matches!(
                    mime.to_rust_string_lossy(scope).as_str(),
                    "text/html" | "application/xhtml+xml"
                );
            if let Some(dp) = prop_obj(scope, global, "Document")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)
            {
                let m = if kind == 8 && !xml_null_ns {
                    "createElement"
                } else {
                    "createElementNS"
                };
                if let Some(f) = prop_fn(scope, dp, m) {
                    let mut a =
                        Vec::with_capacity(args.length() as usize + usize::from(xml_null_ns));
                    if xml_null_ns {
                        a.push(v8::null(scope).into());
                    }
                    for i in 0..args.length() {
                        a.push(args.get(i));
                    }
                    rv_opt(&mut rv, f.call(scope, doc_node, &a));
                }
            }
        }
        // 10: createTextNode, 11: createComment, 12: createDocumentFragment, 13: createEvent
        10..=13 => {
            let ld = live_doc?;
            let m = match kind {
                10 => "createTextNode",
                11 => "createComment",
                12 => "createDocumentFragment",
                _ => "createEvent",
            };
            let res = if kind == 12 {
                call_method(scope, ld, m, &[])
            } else {
                call_method(scope, ld, m, &[args.get(0)])
            };
            if let Some(r) = res {
                if kind != 13 {
                    crate::webidl::core::v8_util::owner_doc_set(scope, global, r, args.this().into());
                }
                rv.set(r);
            }
        }
        // 14: createRange
        14 => {
            if let Some(rc) = prop_fn(scope, global, "Range")
                && let Some(r) = rc.new_instance(scope, &[]) {
                    super::range::latch_range_realm_from_doc(scope, global, r, args.this().into());
                    rv.set(r.into());
                }
        }
        // 15: createCDATASection
        15 => {
            if mime.is_string() && mime.to_rust_string_lossy(scope) == "text/html" {
                throw_dom_exception(
                    scope,
                    "createCDATASection is not supported in HTML documents",
                    "NotSupportedError",
                );
                return None;
            }
            let s = args.get(0).to_rust_string_lossy(scope);
            if s.contains("]]>") {
                throw_dom_exception(
                    scope,
                    "CDATA section data must not contain ']]>'",
                    "InvalidCharacterError",
                );
                return None;
            }
            if let Some(nid_i) =
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.create_cdata_section(&s))
                && let Some(cd) = super::dom_wrap_sel::mint_cdata(scope, global, nid_i) {
                    let cset = priv_get_set(scope, global, b"diting#g:cdataNids").unwrap_or_else(|| {
                        let s = v8::Set::new(scope);
                        priv_set(scope, global, b"diting#g:cdataNids",
                            s.into(),
                        );
                        s
                    });
                    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
                    let _ = cset.add(scope, nid_v);
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, cd);
                    crate::webidl::core::v8_util::owner_doc_set(scope, global, cd.into(), args.this().into());
                    rv.set(cd.into());
                }
        }
        // 16: createProcessingInstruction
        16 => {
            let (tv, sv) = super::domcore_chardata::validate_pi_args_v8(scope, args.get(0), args.get(1))?;
            let target_s = tv.to_rust_string_lossy(scope);
            let data_s = sv.to_rust_string_lossy(scope);
            if let Some(nid_i) = crate::dom_direct::with_dom_tree_ref(scope, |d| {
                d.create_processing_instruction(&target_s, &data_s)
            })
                && let Some(pi) =
                    super::dom_wrap_sel::mint_pi(scope, global, nid_i, tv.into())
                {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, pi);
                    crate::webidl::core::v8_util::owner_doc_set(scope, global, pi.into(), args.this().into());
                    rv.set(pi.into());
                }
        }
        // 17: adoptNode
        17 => {
            let out = crate::webidl::window::face::adopt_node_impl(scope, global, args.this(), args.get(0));
            rv.set(out);
        }
        // 25: importNode
        25 => {
            if let Some(no) = as_obj(args.get(0)) {
                let deep = v8::Boolean::new(scope, args.get(1).boolean_value(scope));
                if let Some(cl) = call_method(scope, no, "cloneNode", &[deep.into()]) {
                    crate::webidl::core::v8_util::owner_doc_set(scope, global, cl, args.this().into());
                    rv.set(cl);
                    return None;
                }
            }
            rv.set(args.get(0));
        }
        // 18: appendChild, 19: removeChild, 20: insertBefore
        18..=20 => {
            let need = if kind == 20 { 2 } else { 1 };
            let mname = match kind {
                18 => "appendChild",
                19 => "removeChild",
                _ => "insertBefore",
            };
            if args.length() < need {
                let s = if need > 1 { "s" } else { "" };
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{mname}' on 'Node': {need} argument{s} required, but only {} present.",
                        args.length()
                    ),
                );
                return None;
            }
            let n = args.get(0);
            let Some(no) = (!n.is_null_or_undefined()).then(|| as_obj(n)).flatten() else {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{mname}' on 'Node': parameter 1 is not of type 'Node'."
                    ),
                );
                return None;
            };
            let Some(nt) = prop_i32(scope, no, "nodeType") else {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{mname}' on 'Node': parameter 1 is not of type 'Node'."
                    ),
                );
                return None;
            };
            if kind == 19 {
                if let Some(r) = root {
                    if n.strict_equals(r.into()) {
                        let nv = v8::null(scope);
                        state.set_index(scope, 0, nv.into());
                        def_own_null_root(scope, args.this());
                        clear_doc_root_parent(scope, r);
                        rv.set(n);
                        return None;
                    }
                    rv_opt(&mut rv, call_method(scope, r, "removeChild", &[n]));
                    return None;
                }
                throw_dom_exception(
                    scope,
                    "Failed to execute 'removeChild' on 'Node': The node to be removed is not a child of this node.",
                    "NotFoundError",
                );
                return None;
            }
            if n.strict_equals(args.this().into())
                || root.is_some_and(|r| n.strict_equals(r.into()))
            {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{mname}' on 'Node': The new child element contains the parent."),
                    "HierarchyRequestError",
                );
                return None;
            }
            if !matches!(nt, 1 | 7 | 8 | 10 | 11) {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{mname}' on 'Node': Nodes of this type may not be inserted inside nodes of type '#document'."),
                    "HierarchyRequestError",
                );
                return None;
            }
            if nt == 1 && root.is_some() {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{mname}' on 'Node': Only one element on document allowed."),
                    "HierarchyRequestError",
                );
                return None;
            }
            if nt == 1 && root.is_none() {
                state.set_index(scope, 0, n);
                set_prop(scope, args.this(), "_root", n);
                stamp_doc_root_parent(scope, global, no, None, args.this());
                rv.set(n);
                return None;
            }
            if let Some(r) = root {
                let res = if kind == 18 {
                    call_method(scope, r, "appendChild", &[n])
                } else {
                    call_method(scope, r, "insertBefore", &[n, args.get(1)])
                };
                rv_opt(&mut rv, res);
            } else {
                rv.set(n);
            }
        }
        // 21: cloneNode
        21 => {
            let deep = args.get(0).boolean_value(scope);
            if let Some(dp_ctor) = prop_fn(scope, global, "DOMParser")
                && let Some(dp) = dp_ctor.new_instance(scope, &[]) {
                    let oh = if deep {
                        let body_html = root
                            .and_then(|r| get_prop(scope, r, "outerHTML"))
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let prefix = prop_obj(scope, args.this(), "_docType")
                            .and_then(|dt| get_prop(scope, dt, "name"))
                            .map(|n| format!("<!DOCTYPE {}>", n.to_rust_string_lossy(scope)))
                            .unwrap_or_default();
                        v8_str(scope, &format!("{prefix}{body_html}")).into()
                    } else {
                        v8_str(scope, "").into()
                    };
                    if let Some(res) = call_method(scope, dp, "parseFromString", &[oh, mime]) {
                        if let Some(doc_o) = as_obj(res) {
                            super::domcore_node::copy_cloned_doc_base(
                                scope,
                                global,
                                args.this(),
                                doc_o,
                            );
                            if !deep || root.is_none() {
                                if let Some(de) = get_prop(scope, doc_o, "documentElement")
                                    .filter(|v| v.is_object())
                                {
                                    let _ = call_method(scope, doc_o, "removeChild", &[de]);
                                }
                                if !deep {
                                    let nl = v8::null(scope);
                                    set_prop(scope, doc_o, "_docType", nl.into());
                                }
                            }
                        }
                        rv.set(res);
                    }
                }
        }
        // 22: contains
        22 => {
            let ok = root.is_some_and(|r| {
                get_prop(scope, r, "contains").is_some_and(|v| v.is_function())
                    && call_method(scope, r, "contains", &[args.get(0)])
                        .is_some_and(|v| v.boolean_value(scope))
            });
            rv.set_bool(ok);
        }
        // 23: addEventListener / removeEventListener
        23 => {}
        // 24: dispatchEvent
        24 => rv.set_bool(true),
        // 26: replaceChild
        26 => {
            if args.length() < 2 {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'replaceChild' on 'Node': 2 arguments required, but only {} present.",
                        args.length()
                    ),
                );
                return None;
            }
            let new_v = args.get(0);
            let old_v = args.get(1);
            let Some(new_o) = (!new_v.is_null_or_undefined()).then(|| as_obj(new_v)).flatten()
            else {
                throw_type_error(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': parameter 1 is not of type 'Node'.",
                );
                return None;
            };
            let Some(nt) = prop_i32(scope, new_o, "nodeType") else {
                throw_type_error(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': parameter 1 is not of type 'Node'.",
                );
                return None;
            };
            let Some(old_o) = (!old_v.is_null_or_undefined()).then(|| as_obj(old_v)).flatten()
            else {
                throw_type_error(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': parameter 2 is not of type 'Node'.",
                );
                return None;
            };
            if prop_i32(scope, old_o, "nodeType").is_none() {
                throw_type_error(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': parameter 2 is not of type 'Node'.",
                );
                return None;
            }
            let Some(r) = root else {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': The node to be replaced is not a child of this node.",
                    "NotFoundError",
                );
                return None;
            };
            if !old_v.strict_equals(r.into()) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': The node to be replaced is not a child of this node.",
                    "NotFoundError",
                );
                return None;
            }
            if new_v.strict_equals(old_v) {
                rv.set(old_v);
                return None;
            }
            if new_v.strict_equals(args.this().into()) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': The new child element contains the parent.",
                    "HierarchyRequestError",
                );
                return None;
            }
            if !matches!(nt, 1 | 7 | 8 | 10 | 11) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'replaceChild' on 'Node': Nodes of this type may not be inserted inside nodes of type '#document'.",
                    "HierarchyRequestError",
                );
                return None;
            }
            if nt == 1 {
                clear_doc_root_parent(scope, r);
                state.set_index(scope, 0, new_v);
                set_prop(scope, args.this(), "_root", new_v);
                stamp_doc_root_parent(scope, global, new_o, None, args.this());
            } else {
                clear_doc_root_parent(scope, r);
                let nv = v8::null(scope);
                state.set_index(scope, 0, nv.into());
                def_own_null_root(scope, args.this());
            }
            rv.set(old_v);
        }
        _ => {}
    }
});

fn def_own_null_root(scope: &mut v8::PinScope<'_, '_>, doc_node: Local<'_, v8::Object>) {
    let nv = v8::null(scope);
    set_prop(scope, doc_node, "_root", nv.into());
}

fn stamp_doc_root_parent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root_el: Local<'_, v8::Object>,
    known_nid: Option<i32>,
    doc_node: Local<'_, v8::Object>,
) {
    priv_set(
        scope,
        root_el,
        crate::webidl::core::v8_util::PRIV_OWNER_DOC,
        doc_node.into(),
    );
    super::domcore_node::raise_foreign_doc_state(
        scope,
        global,
        super::domcore_node::FOREIGN_DOC_DETACHED,
    );
    super::domcore_node_tree::mark_foreign_doc_active(scope, global);
    let k_ifr: Local<v8::Name> = istr(scope, b"_isIframeDocRoot").into();
    let k_od: Local<v8::Name> = istr(scope, b"_ownerDoc").into();
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let _ = root_el.define_own_property(scope, k_ifr, tv, v8::PropertyAttribute::DONT_ENUM);
    let _ = root_el.define_own_property(
        scope,
        k_od,
        doc_node.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    if let Some(rnid) = known_nid.or_else(|| crate::dom_wrapper::dom_node_nid(scope, root_el)) {
        crate::dom_wrapper::set_doc_root_nid_flag(scope, rnid, true);
    }
}

fn clear_doc_root_parent(scope: &mut v8::PinScope<'_, '_>, root_el: Local<'_, v8::Object>) {
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, root_el, "_isIframeDocRoot", fv);
}

const DP_GETTERS: &[(&str, i32)] = &[
    ("documentElement", 0),
    ("body", 1),
    ("head", 2),
    ("referrer", 4),
    ("referrerPolicy", 4),
    ("firstChild", 5),
    ("lastChild", 5),
    ("children", 18),
    ("childNodes", 6),
    ("URL", 7),
    ("documentURI", 7),
    ("baseURI", 19),
    ("compatMode", 8),
    ("characterSet", 9),
    ("charset", 9),
    ("inputEncoding", 9),
    ("readyState", 10),
    ("styleSheets", 11),
    ("defaultView", 12),
    ("ownerDocument", 12),
    ("scripts", 13),
    ("forms", 14),
    ("images", 15),
    ("links", 16),
    ("currentScript", 12),
    ("doctype", 17),
];

const DP_METHODS: &[(&str, i32, i32)] = &[
    ("createTreeWalker", 3, 0),
    ("createNodeIterator", 3, 1),
    ("querySelector", 1, 2),
    ("querySelectorAll", 1, 3),
    ("getElementsByTagName", 1, 4),
    ("getElementById", 1, 5),
    ("getElementsByClassName", 1, 6),
    ("getElementsByName", 1, 7),
    ("createElement", 1, 8),
    ("createElementNS", 2, 9),
    ("createTextNode", 1, 10),
    ("createComment", 1, 11),
    ("createDocumentFragment", 0, 12),
    ("createEvent", 1, 13),
    ("createRange", 0, 14),
    ("createCDATASection", 1, 15),
    ("createProcessingInstruction", 2, 16),
    ("adoptNode", 1, 17),
    ("importNode", 1, 25),
    ("appendChild", 1, 18),
    ("removeChild", 1, 19),
    ("insertBefore", 2, 20),
    ("replaceChild", 2, 26),
    ("cloneNode", 1, 21),
    ("contains", 1, 22),
    ("addEventListener", 0, 23),
    ("removeEventListener", 0, 23),
    ("dispatchEvent", 0, 24),
];

/// Build & cache all 58 `DOMParser` document getter/setter/method `v8::Function`s
/// ONCE per realm on `global` (`diting#dp_fns`), eliminating 58 function and 55
/// context-array allocations on every `parseFromString()` call.
fn get_or_init_dp_fns<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let pk = priv_key(scope, "diting#dp_fns");
    if let Some(arr) = global.get_private(scope, pk).and_then(as_arr) {
        return arr;
    }
    let total = (DP_GETTERS.len() + 2 + DP_METHODS.len() + 2) as i32;
    let arr = v8::Array::new(scope, total);
    let mut idx = 0u32;
    for &(name, k) in DP_GETTERS {
        let kv: Local<v8::Value> = v8::Integer::new(scope, k).into();
        let gf = mk_fn(scope, cb_dp_doc_getter, &format!("get {name}"), 0, kv);
        arr.set_index(scope, idx, gf.into());
        idx += 1;
    }
    let title_kv: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    let title_g = mk_fn(scope, cb_dp_doc_getter, "get title", 0, title_kv);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let title_s = mk_fn(scope, cb_dp_title_set, "set title", 1, undef);
    arr.set_index(scope, idx, title_g.into());
    idx += 1;
    arr.set_index(scope, idx, title_s.into());
    idx += 1;
    for &(name, arity, k) in DP_METHODS {
        let kv: Local<v8::Value> = v8::Integer::new(scope, k).into();
        let mf = mk_fn(scope, cb_dp_doc_method, name, arity, kv);
        arr.set_index(scope, idx, mf.into());
        idx += 1;
    }
    let lg = make_native_fn(
        scope,
        crate::webidl::core::v8_util::cb_ret_null,
        "get location",
        0,
        None,
    )
    .unwrap();
    let ls = make_native_fn(scope, cb_dp_loc_set, "set location", 1, None).unwrap();
    arr.set_index(scope, idx, lg.into());
    idx += 1;
    arr.set_index(scope, idx, ls.into());
    let _ = global.set_private(scope, pk, arr.into());
    arr
}

fn get_or_build_dp_doc_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    is_xml: bool,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    let slot = usize::from(is_xml);
    if let Some(cached) = crate::dom_wrapper::cached_dp_doc_template(scope, slot) {
        return Some(cached);
    }
    if !crate::layout_host::has_layout_host(scope) {
        return None;
    }
    let ctor_name = if is_xml { "Document" } else { "HTMLDocument" };
    let proto = prop_obj(scope, global, ctor_name)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let tmpl = v8::FunctionTemplate::builder_raw(crate::dom_wrapper::cb_dom_alloc).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(crate::dom_wrapper::DOM_PACKED_FIELD_COUNT);

    let make_ft = |sc: &mut v8::PinScope<'s, '_>,
                   cb: crate::webidl::finalize::finalize_window::RawCb,
                   label: &str,
                   arity: i32,
                   data: Option<Local<'s, v8::Value>>| {
        let mut b = v8::FunctionTemplate::builder_raw(cb)
            .length(arity)
            .constructor_behavior(v8::ConstructorBehavior::Throw);
        if let Some(d) = data {
            b = b.data(d);
        }
        let ft = b.build(sc);
        ft.remove_prototype();
        let lbl = v8_str(sc, label);
        ft.set_class_name(lbl);
        ft
    };

    for &(name, k) in DP_GETTERS {
        let kv: Local<v8::Value> = v8::Integer::new(scope, k).into();
        let g = make_ft(scope, cb_dp_doc_getter, &format!("get {name}"), 0, Some(kv));
        let ks: Local<v8::Name> = istr(scope, name.as_bytes()).into();
        inst.set_accessor_property(ks, Some(g), None, v8::PropertyAttribute::DONT_ENUM);
    }
    let title_kv: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    let title_g = make_ft(scope, cb_dp_doc_getter, "get title", 0, Some(title_kv));
    let title_s = make_ft(scope, cb_dp_title_set, "set title", 1, None);
    let tk: Local<v8::Name> = istr(scope, b"title").into();
    inst.set_accessor_property(
        tk,
        Some(title_g),
        Some(title_s),
        v8::PropertyAttribute::DONT_ENUM,
    );
    for &(name, arity, k) in DP_METHODS {
        let kv: Local<v8::Value> = v8::Integer::new(scope, k).into();
        let m = make_ft(scope, cb_dp_doc_method, name, arity, Some(kv));
        let ks: Local<v8::Name> = istr(scope, name.as_bytes()).into();
        inst.set_with_attr(ks, m.into(), v8::PropertyAttribute::DONT_ENUM);
    }
    let loc_g = make_ft(
        scope,
        crate::webidl::core::v8_util::cb_ret_null,
        "get location",
        0,
        None,
    );
    let loc_s = make_ft(scope, cb_dp_loc_set, "set location", 1, None);
    let lk: Local<v8::Name> = istr(scope, b"location").into();
    inst.set_accessor_property(
        lk,
        Some(loc_g),
        Some(loc_s),
        v8::PropertyAttribute::DONT_DELETE,
    );
    let nv: Local<v8::Data> = v8::null(scope).into();
    for (k, v) in [
        (b"nodeName".as_slice(), istr(scope, b"#document").into()),
        (b"nodeType", v8::Integer::new(scope, 9).into()),
        (b"_customElementRegistry", nv),
        (b"_url", istr(scope, b"about:blank").into()),
        (b"_compatMode", istr(scope, b"CSS1Compat").into()),
        (b"_root", nv),
        (b"_docType", nv),
    ] {
        let ks: Local<v8::Name> = istr(scope, k).into();
        inst.set_with_attr(ks, v, v8::PropertyAttribute::DONT_ENUM);
    }
    if !is_xml {
        let ct_k: Local<v8::Name> = istr(scope, b"contentType").into();
        let ct_v = istr(scope, b"text/html");
        inst.set_with_attr(ct_k, ct_v.into(), v8::PropertyAttribute::DONT_ENUM);
    }

    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    crate::dom_wrapper::store_dp_doc_template(scope, slot, inst, alloc_fn);
    Some(inst)
}

fn make_dp_doctype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    [dn, dp, ds]: [String; 3],
) -> Option<Local<'s, v8::Value>> {
    let impl_obj = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "implementation"))
        .and_then(as_obj)?;
    let (n0, n1, n2) = (v8_str(scope, &dn), v8_str(scope, &dp), v8_str(scope, &ds));
    call_method(
        scope,
        impl_obj,
        "createDocumentType",
        &[n0.into(), n1.into(), n2.into()],
    )
}

fn stamp_owner_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root_el: Local<'_, v8::Object>,
    doc_node: Local<'_, v8::Object>,
) {
    crate::webidl::core::v8_util::owner_doc_set(scope, global, root_el.into(), doc_node.into());
    super::domcore_node_tree::mark_foreign_doc_active(scope, global);
}

webidl_cb!(fn cb_dp_parse(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "DOMParser",
        "parseFromString",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let dpk = v8::Private::for_api(scope, Some(istr(scope, b"diting::DOMParserDoc")));
    let creator_doc = args.this().get_private(scope, dpk).and_then(as_obj);
    if creator_doc.is_none() {
        let pk_name = istr(scope, b"diting::DOMParser");
        let pk = v8::Private::for_api(scope, Some(pk_name));
        if !args.this().has_private(scope, pk).unwrap_or(false) {
            throw_type_error(scope, "Illegal invocation");
            return;
        }
    }

    let Some(src_js) = args.get(0).to_string(scope) else {
        return;
    };
    let html = crate::dom_wrapper::PooledV8Str::read(scope, src_js);
    let Some(mime_js) = args.get(1).to_string(scope) else {
        return;
    };
    let mime_v: Local<v8::Value> = mime_js.into();
    let mut mime_buf = [0u8; 32];
    let mime_owned: Option<String>;
    let mime_ref = match crate::dom_wrapper::v8_str_ascii_fast(scope, mime_js, &mut mime_buf) {
        Some(fast) => fast,
        None => {
            mime_owned = Some(mime_js.to_rust_string_lossy(scope));
            mime_owned.as_deref().unwrap_or("")
        }
    };
    if !matches!(
        mime_ref,
        "text/html" | "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml"
    ) {
        throw_type_error(
            scope,
            "Failed to execute 'parseFromString' on 'DOMParser': The provided value is not a valid enum value of type DOMParserSupportedType.",
        );
        return;
    }
    let is_xml = mime_ref != "text/html";
    let mime_str = is_xml.then(|| mime_ref.to_string());

    let mut parsed_dt: Option<Local<v8::Value>> = None;
    let mut is_quirks = false;
    let mut has_details = false;
    let mut pre_doc_nid: Option<i32> = None;
    let mut known_root_nid: Option<i32> = None;
    let is_pe = false;
    let root: Local<v8::Object> = if is_xml {
        match crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            c.parse_detached_xml(dom, &html)
        }) {
            Some(Ok(res)) => {
                let root_nid_v: Local<v8::Value> = v8::Integer::new(scope, res.root_id).into();
                let Some(wrapped) =
                    as_obj(super::domcore_node::wrap_elem(scope, global, root_nid_v))
                else {
                    return;
                };
                if let Some(dt) = res.dt {
                    parsed_dt = make_dp_doctype(scope, global, dt);
                }
                wrapped
            }
            Some(Err(err_txt)) => {
                let pe_ns_str = diting_dom::XML_PARSERERROR_NS;
                let pe_ns = v8_str(scope, pe_ns_str);
                let pe_tag = v8_str(scope, "parsererror");
                let Some(pe_nid_i) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
                    let id =
                        crate::dom_direct::DirectDom(dom).create_element("parsererror", pe_ns_str);
                    let _ = c.set_attribute(dom, h, id, "xmlns", pe_ns_str, "");
                    let _ = c.set_text_content(dom, h, id, &err_txt);
                    id
                }) else {
                    return;
                };
                let pe_nid_v: Local<v8::Value> = v8::Integer::new(scope, pe_nid_i).into();
                let Some(pe_el) = as_obj(super::domcore_node::wrap_elem(scope, global, pe_nid_v))
                else {
                    return;
                };
                set_prop(scope, pe_el, "_ns", pe_ns.into());
                set_prop(scope, pe_el, "_lname", pe_tag.into());
                pe_el
            }
            None => return,
        }
    } else {
        let allow_dsd = priv_get_bool(scope, global, b"diting#g:parseHtmlUnsafe");
        let Some((root_nid_i, meta_opt, created_doc_nid)) =
            crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                let ddom = crate::dom_direct::DirectDom(dom);
                let rnid = ddom.create_known_html_element(23);
                let meta = c.parse_detached_html(dom, rnid, &html, allow_dsd);
                let dnid = ddom.create_document();
                (rnid, meta, dnid)
            })
        else {
            return;
        };
        known_root_nid = Some(root_nid_i);
        pre_doc_nid = Some(created_doc_nid);
        let html_tag_v = istr(scope, b"html");
        let Some(html_root) = as_obj(super::dom_wrap_sel::wrap_new_html_elem_direct(
            scope,
            global,
            root_nid_i,
            "html",
            html_tag_v,
        )) else {
            return;
        };
        if let Some(meta) = meta_opt {
            if !meta.detached.is_empty() {
                crate::dom_wrapper::wrapper_demote_and_queue_gc(scope, &meta.detached);
            }
            is_quirks = meta.quirks;
            has_details = meta.has_details;
            if let Some(dt) = meta.dt {
                parsed_dt = make_dp_doctype(scope, global, dt);
            }
        }
        html_root
    };

    let doc_nid = pre_doc_nid
        .or_else(|| crate::dom_direct::with_dom_tree_ref(scope, |h| h.create_document()))
        .filter(|&id| id >= 0)
        .unwrap_or(0);
    let tmpl_minted = get_or_build_dp_doc_template(scope, global, is_xml).and_then(|tmpl| {
        let obj = crate::dom_wrapper::alloc_dom_node_from_template(
            scope,
            tmpl,
            doc_nid,
            crate::dom_wrapper::DOM_BRAND_DOCUMENT,
        )?;
        super::webmcp_api::stamp_document_brand(scope, obj);
        Some(obj)
    });
    let from_dp_tmpl = tmpl_minted.is_some();
    let (was_minted, doc_node) = if let Some(obj) = tmpl_minted {
        (true, obj)
    } else {
        let minted = if is_xml {
            super::dom_wrap_sel::mint_doc(scope, global, doc_nid)
        } else {
            super::dom_wrap_sel::mint_html_doc(scope, global, doc_nid)
        };
        let wm = minted.is_some();
        (wm, minted.unwrap_or_else(|| v8::Object::new(scope)))
    };
    // Register `doc_nid` weakly so V8 GC recycles the detached Document slot
    // via `drain_pending_gc` instead of leaking one DomTree slot per parse.
    if doc_nid > 0 {
        crate::dom_wrapper::wrapper_insert_weak(scope, doc_nid, doc_node);
    }
    let def_data =
        |sc: &mut v8::PinScope<'_, '_>, name: &str, val: Local<'_, v8::Value>, w: bool| {
            let ks: Local<v8::Name> = istr(sc, name.as_bytes()).into();
            let attrs = if w {
                v8::PropertyAttribute::DONT_ENUM
            } else {
                v8::PropertyAttribute::DONT_ENUM | v8::PropertyAttribute::READ_ONLY
            };
            let _ = doc_node.define_own_property(sc, ks, val, attrs);
        };

    let pe_b = v8::Boolean::new(scope, is_pe);
    let dp_state = v8::Array::new_with_elements(scope, &[root.into(), pe_b.into(), mime_v]);
    let state_pk = priv_key(scope, "diting#dp_state");
    let _ = doc_node.set_private(scope, state_pk, dp_state.into());

    if from_dp_tmpl {
        if is_xml {
            let ct_s = mime_str
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("application/xml");
            let ct = istr(scope, ct_s.as_bytes());
            def_data(scope, "contentType", ct.into(), true);
        }
    } else {
        let nn = istr(scope, b"#document");
        let nt = v8::Integer::new(scope, 9);
        let ct_s = if is_xml {
            mime_str
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("application/xml")
        } else {
            "text/html"
        };
        let ct = istr(scope, ct_s.as_bytes());
        def_data(scope, "nodeName", nn.into(), true);
        def_data(scope, "nodeType", nt.into(), true);
        def_data(scope, "contentType", ct.into(), true);

        let fns = get_or_init_dp_fns(scope, global);
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut fi = 0u32;
        for &(name, _) in DP_GETTERS {
            if let Some(gf) = fns.get_index(scope, fi) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(gf, undef);
                desc.set_enumerable(false);
                desc.set_configurable(true);
                let ks: Local<v8::Name> = istr(scope, name.as_bytes()).into();
                let _ = doc_node.define_property(scope, ks, &desc);
            }
            fi += 1;
        }
        // title getter + setter
        if let (Some(gf), Some(sf)) = (fns.get_index(scope, fi), fns.get_index(scope, fi + 1)) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf, sf);
            desc.set_enumerable(false);
            desc.set_configurable(true);
            let ks: Local<v8::Name> = istr(scope, b"title").into();
            let _ = doc_node.define_property(scope, ks, &desc);
        }
        fi += 2;
        for &(name, _, _) in DP_METHODS {
            if let Some(mf) = fns.get_index(scope, fi) {
                def_data(scope, name, mf, true);
            }
            fi += 1;
        }
        if !was_minted {
            let ctor_name = if is_xml { "Document" } else { "HTMLDocument" };
            if let Some(proto) =
                prop_obj(scope, global, ctor_name).and_then(|c| get_prop(scope, c, "prototype"))
            {
                doc_node.set_prototype(scope, proto);
            }
            super::webmcp_api::stamp_document_brand(scope, doc_node);
        }
        // LegacyUnforgeable `location` (enumerable: true, configurable: false)
        if let (Some(lg), Some(ls)) = (fns.get_index(scope, fi), fns.get_index(scope, fi + 1)) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(lg, ls);
            desc.set_enumerable(true);
            desc.set_configurable(false);
            let lk: Local<v8::Name> = istr(scope, b"location").into();
            let _ = doc_node.define_property(scope, lk, &desc);
        }
        let nv = v8::null(scope);
        def_data(scope, "_customElementRegistry", nv.into(), true);
    }

    let uk = istr(scope, b"URL");
    let creator_url = creator_doc
        .or_else(|| {
            let dk = istr(scope, b"document");
            global.get(scope, dk.into()).and_then(as_obj)
        })
        .and_then(|d| d.get(scope, uk.into()))
        .filter(|v| v.is_string() && v.boolean_value(scope));
    let set_slot = |sc: &mut v8::PinScope<'_, '_>, k: &[u8], val: Local<'_, v8::Value>| {
        if from_dp_tmpl {
            let ks = istr(sc, k);
            let _ = doc_node.set(sc, ks.into(), val);
        } else {
            let ks: Local<v8::Name> = istr(sc, k).into();
            let _ = doc_node.define_own_property(sc, ks, val, v8::PropertyAttribute::DONT_ENUM);
        }
    };
    if let Some(cu) = creator_url {
        set_slot(scope, b"_url", cu);
    } else if !from_dp_tmpl {
        set_slot(scope, b"_url", istr(scope, b"about:blank").into());
    }
    if !is_xml && is_quirks {
        set_slot(scope, b"_compatMode", istr(scope, b"BackCompat").into());
    } else if !from_dp_tmpl {
        set_slot(scope, b"_compatMode", istr(scope, b"CSS1Compat").into());
    }
    set_slot(scope, b"_root", root.into());
    if let Some(dt_v) = parsed_dt {
        set_slot(scope, b"_docType", dt_v);
        if let Some(dt_obj) = as_obj(dt_v) {
            stamp_owner_doc(scope, global, dt_obj, doc_node);
        }
    } else if !from_dp_tmpl {
        set_slot(scope, b"_docType", v8::null(scope).into());
    }
    stamp_doc_root_parent(scope, global, root, known_root_nid, doc_node);

    if !is_xml && has_details {
        super::dom_shims_events::on_details_inserted_subtree(scope, global, root, true);
    }

    rv.set(doc_node.into());
});

pub(crate) fn make_iframe_domparser<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'s, v8::Object>,
) -> Local<'s, v8::Function> {
    let ctor = mk_ctor(scope, cb_dp_ctor, "DOMParser", 0, win.into());
    if let Some(proto) = prop_obj(scope, ctor.into(), "prototype") {
        let pfn = make_native_fn(scope, cb_dp_parse, "parseFromString", 2, None).unwrap();
        set_prop(scope, proto, "parseFromString", pfn.into());
    }
    ctor
}

pub fn install_domparser(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let ctor = mk_ctor(scope, cb_dp_ctor, "DOMParser", 0, undef);
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
    let pfn = make_native_fn(scope, cb_dp_parse, "parseFromString", 2, None).unwrap();
    set_prop(scope, proto, "parseFromString", pfn.into());
    set_prop(scope, global, "DOMParser", ctor.into());
}
