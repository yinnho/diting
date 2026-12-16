//! Phase D1k: Native `DOMParser`.
//!
//! Replaces: `domparser.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::finalize_window::{make_native_fn, RawCb};

pub(crate) fn domparser_d1k_external_refs() -> [RawCb; 8] {
    [
        cb_dp_ctor,
        cb_dp_parse,
        cb_dp_doc_getter,
        cb_dp_title_set,
        cb_dp_doc_method,
        cb_dp_loc_get,
        cb_dp_loc_set,
        cb_dp_ss_helper,
    ]
}

const MAX_DOMPARSER_WALK_DEPTH: usize = 256;

fn walk_find_tag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    tag: &str,
) -> Option<Local<'s, v8::Object>> {
    walk_find_tag_depth(scope, node, tag, 0)
}

fn walk_find_tag_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    tag: &str,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    if depth >= MAX_DOMPARSER_WALK_DEPTH || scope.is_execution_terminating() {
        return None;
    }
    if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
        && get_prop(scope, node, "tagName").is_some_and(|v| v.to_rust_string_lossy(scope) == tag)
    {
        return Some(node);
    }
    let children =
        get_prop(scope, node, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let len = get_prop(scope, children, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(ch) = children
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(found) = walk_find_tag_depth(scope, ch, tag, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn walk_collect_by_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    needle: &str,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    walk_collect_by_name_depth(scope, node, needle, out, 0);
}

fn walk_collect_by_name_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    needle: &str,
    out: &mut Vec<Local<'s, v8::Object>>,
    depth: usize,
) {
    if depth >= MAX_DOMPARSER_WALK_DEPTH || scope.is_execution_terminating() {
        return;
    }
    if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
        && get_prop(scope, node, "getAttribute").is_some_and(|v| v.is_function())
    {
        let nk = v8_str(scope, "name");
        if call_method(scope, node, "getAttribute", &[nk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == needle)
        {
            out.push(node);
        }
    }
    let Some(children) =
        get_prop(scope, node, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, children, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(ch) = children
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            walk_collect_by_name_depth(scope, ch, needle, out, depth + 1);
        }
    }
}

fn walk_find_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    needle: &str,
) -> Option<Local<'s, v8::Object>> {
    walk_find_id_depth(scope, node, needle, 0)
}

fn walk_find_id_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    needle: &str,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    if depth >= MAX_DOMPARSER_WALK_DEPTH || scope.is_execution_terminating() {
        return None;
    }
    if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
        && get_prop(scope, node, "getAttribute").is_some_and(|v| v.is_function())
    {
        let idk = v8_str(scope, "id");
        if call_method(scope, node, "getAttribute", &[idk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == needle)
        {
            return Some(node);
        }
    }
    let children =
        get_prop(scope, node, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let len = get_prop(scope, children, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(ch) = children
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(found) = walk_find_id_depth(scope, ch, needle, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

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

unsafe extern "C" fn cb_dp_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'DOMParser': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let pk_name = v8_str(scope, "diting::DOMParser");
    let pk = v8::Private::for_api(scope, Some(pk_name));
    let tv = v8::Boolean::new(scope, true);
    let _ = this.set_private(scope, pk, tv.into());
    let creator_doc = Local::<v8::Object>::try_from(args.data())
        .ok()
        .and_then(|win| get_prop(scope, win, "document"))
        .or_else(|| get_prop(scope, global, "document"));
    if let Some(cd) = creator_doc {
        let dpk_name = v8_str(scope, "diting::DOMParserDoc");
        let dpk = v8::Private::for_api(scope, Some(dpk_name));
        let _ = this.set_private(scope, dpk, cd);
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_dp_loc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_dp_loc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let loc = get_prop(scope, args.this(), "location").unwrap_or_else(|| v8::null(scope).into());
    if let Ok(lo) = Local::<v8::Object>::try_from(loc) {
        set_prop(scope, lo, "href", args.get(0));
    } else {
        let msg = v8_str(scope, "Cannot set properties of null (setting 'href')");
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
    }
}

// styleSheets helper: kind 0 = item() -> null, kind 1 = iterator() -> { next() { done: true } }, kind 2 = next()
pub(super) unsafe extern "C" fn cb_dp_ss_helper(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(arr) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(idx) = args.get(0).uint32_value(scope) {
            if idx < arr.length() {
                if let Some(v) = arr.get_index(scope, idx) {
                    rv.set(v);
                    return;
                }
            }
        }
        rv.set(v8::null(scope).into());
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    match kind {
        0 => rv.set(v8::null(scope).into()),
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
}

fn doc_root_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(rv) = get_prop(scope, this, "_root") {
        if rv.is_null() {
            return None;
        }
        if let Ok(ro) = Local::<v8::Object>::try_from(rv) {
            return Some(ro);
        }
    }
    ctx.get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

// Runtime docNode getters: data = Array [kind, root, isParserError, mimeType]
unsafe extern "C" fn cb_dp_doc_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let root = doc_root_obj(scope, args.this(), ctx);
    let is_pe = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    match kind {
        // 0: documentElement
        0 => {
            let Some(r) = root else {
                rv.set(v8::null(scope).into());
                return;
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
        // 1: body
        1 => {
            let Some(r) = root else {
                rv.set(v8::null(scope).into());
                return;
            };
            match walk_find_tag(scope, r, "BODY") {
                Some(b) => rv.set(b.into()),
                None => rv.set(v8::null(scope).into()),
            }
        }
        // 2: head
        2 => {
            let Some(r) = root else {
                rv.set(v8::null(scope).into());
                return;
            };
            match walk_find_tag(scope, r, "HEAD") {
                Some(h) => rv.set(h.into()),
                None => rv.set(v8::null(scope).into()),
            }
        }
        // 3: title
        3 => {
            let Some(r) = root else {
                rv.set(v8_str(scope, "").into());
                return;
            };
            let txt = walk_find_tag(scope, r, "TITLE")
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
            None => rv.set(v8::null(scope).into()),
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
            let nl = call_global(scope, global, "__diting_mkNodeList", &[arr.into()])
                .unwrap_or(arr.into());
            rv.set(nl);
        }
        // 18: children ([root?])
        18 => {
            if let Some(col) =
                super::live_collections::get_or_create_live_children(scope, global, args.this())
            {
                rv.set(col);
            }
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
            rv.set(super::serializer_d1m::build_dp_stylesheets(scope, global, root).into());
        }
        // 12: null (defaultView, ownerDocument, currentScript)
        12 => rv.set(v8::null(scope).into()),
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
                if let Some(col) = call_global(scope, global, "__diting_mkCollection", &[list]) {
                    rv.set(col);
                }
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
            rv.set(super::domcore_node_d2::compute_doc_base_uri(scope, global, args.this()).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_dp_title_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(root) = doc_root_obj(scope, args.this(), ctx) else {
        return;
    };
    let Some(live_doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let t = match walk_find_tag(scope, root, "TITLE") {
        Some(el) => el,
        None => {
            let head = match walk_find_tag(scope, root, "HEAD") {
                Some(h) => h,
                None => {
                    let hs = v8_str(scope, "head");
                    let Some(h) = call_method(scope, live_doc, "createElement", &[hs.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        return;
                    };
                    let body: Local<v8::Value> = walk_find_tag(scope, root, "BODY")
                        .map(Into::into)
                        .unwrap_or_else(|| v8::null(scope).into());
                    let _ = call_method(scope, root, "insertBefore", &[h.into(), body]);
                    h
                }
            };
            let ts = v8_str(scope, "title");
            let Some(el) = call_method(scope, live_doc, "createElement", &[ts.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let _ = call_method(scope, head, "appendChild", &[el.into()]);
            el
        }
    };
    let val_s = args.get(0).to_rust_string_lossy(scope);
    let vv = v8_str(scope, &val_s);
    set_prop(scope, t, "textContent", vv.into());
}

// Runtime docNode methods: data = Array [kind, root, isParserError, mimeType, docNode]
unsafe extern "C" fn cb_dp_doc_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let root = doc_root_obj(scope, args.this(), ctx);
    let is_pe = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let mime = ctx
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let live_doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok());

    match kind {
        // 0: createTreeWalker(r, ws, f), 1: createNodeIterator(r, ws, f)
        0 | 1 => {
            let (Some(ld), Some(r)) = (live_doc, root) else {
                return;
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
            if let Some(res) = call_method(scope, ld, m, &[r_arg, args.get(1), args.get(2)]) {
                rv.set(res);
            }
        }
        // 2: querySelector(s)
        2 => {
            if let Some(v) =
                super::domcore_elem_query_d2::frag_query_selector(scope, global, root, args.get(0))
            {
                rv.set(v);
            }
        }
        // 3: querySelectorAll(s)
        3 => {
            if let Some(v) = super::domcore_elem_query_d2::frag_query_selector_all(
                scope,
                global,
                root,
                args.get(0),
            ) {
                rv.set(v);
            }
        }
        // 4: getElementsByTagName(t)
        4 => {
            let Some(r) = root else {
                let empty = v8::Array::new(scope, 0);
                let hc = call_global(scope, global, "__diting_mkHTMLCollection", &[empty.into()])
                    .unwrap_or(empty.into());
                rv.set(hc);
                return;
            };
            let Some(ts) = args.get(0).to_string(scope) else {
                return;
            };
            let want = ts.to_rust_string_lossy(scope);
            let r_ln = get_prop(scope, r, "localName")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let _ = is_pe;
            let is_html_doc =
                mime.is_undefined() || mime.to_rust_string_lossy(scope) == "text/html";
            let root_hit = want == "*"
                || if is_html_doc {
                    r_ln.eq_ignore_ascii_case(&want)
                } else {
                    r_ln == want
                };
            let Some(sub) = call_method(scope, r, "getElementsByTagName", &[args.get(0)]) else {
                return;
            };
            if !root_hit {
                rv.set(sub);
                return;
            };
            let out = v8::Array::new(scope, 0);
            out.set_index(scope, 0, r.into());
            if let Ok(so) = Local::<v8::Object>::try_from(sub) {
                let len = get_prop(scope, so, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(el) = so.get_index(scope, i) {
                        out.set_index(scope, i + 1, el);
                    }
                }
            }
            let hc = call_global(scope, global, "__diting_mkHTMLCollection", &[out.into()])
                .unwrap_or(out.into());
            rv.set(hc);
        }
        // 5: getElementById(id)
        5 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'getElementById' on 'Document': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            let Some(r) = root else { return };
            let needle = ns.to_rust_string_lossy(scope);
            if needle.is_empty() {
                rv.set(v8::null(scope).into());
                return;
            }
            match walk_find_id(scope, r, &needle) {
                Some(el) => rv.set(el.into()),
                None => rv.set(v8::null(scope).into()),
            }
        }
        // 6: getElementsByClassName(c)
        6 => {
            let Some(r) = root else { return };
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
                return;
            }
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            let Some(r) = root else { return };
            let needle = ns.to_rust_string_lossy(scope);
            let mut hits = Vec::new();
            walk_collect_by_name(scope, r, &needle, &mut hits);
            let arr = v8::Array::new(scope, hits.len() as i32);
            for (i, el) in hits.into_iter().enumerate() {
                arr.set_index(scope, i as u32, el.into());
            }
            if let Some(nl) = call_global(scope, global, "__diting_mkNodeList", &[arr.into()]) {
                rv.set(nl);
            } else {
                rv.set(arr.into());
            }
        }
        // 8: createElement, 9: createElementNS
        8 | 9 => {
            let doc_node = ctx
                .get_index(scope, 4)
                .unwrap_or_else(|| args.this().into());
            let xml_null_ns = kind == 8
                && args.length() >= 1
                && mime.is_string()
                && !matches!(
                    mime.to_rust_string_lossy(scope).as_str(),
                    "text/html" | "application/xhtml+xml"
                );
            if let Some(dp) = get_prop(scope, global, "Document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = if kind == 8 && !xml_null_ns {
                    "createElement"
                } else {
                    "createElementNS"
                };
                if let Some(f) =
                    get_prop(scope, dp, m).and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let mut a =
                        Vec::with_capacity(args.length() as usize + usize::from(xml_null_ns));
                    if xml_null_ns {
                        a.push(v8::null(scope).into());
                    }
                    for i in 0..args.length() {
                        a.push(args.get(i));
                    }
                    if let Some(res) = f.call(scope, doc_node, &a) {
                        rv.set(res);
                    }
                }
            }
        }
        // 10: createTextNode, 11: createComment, 12: createDocumentFragment, 13: createEvent
        10..=13 => {
            let Some(ld) = live_doc else { return };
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
                    if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, od, "set", &[r, args.this().into()]);
                    }
                }
                rv.set(r);
            }
        }
        // 14: createRange
        14 => {
            if let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(r) = rc.new_instance(scope, &[]) {
                    rv.set(r.into());
                }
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
                return;
            }
            let s = args.get(0).to_rust_string_lossy(scope);
            if s.contains("]]>") {
                throw_dom_exception(
                    scope,
                    "CDATA section data must not contain ']]>'",
                    "InvalidCharacterError",
                );
                return;
            }
            if let (Some(ops), Some(ctor)) = (
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, global, "CDATASection")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let sv = v8_str(scope, &s);
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[sv.into()]) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(cd) = ctor.new_instance(scope, &[mint, nid]) {
                        let cset = get_prop(scope, global, "__diting_cdataNids")
                            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                            .unwrap_or_else(|| {
                                let s = v8::Set::new(scope);
                                super::dom_shims_d1c::install_hidden_val(
                                    scope,
                                    global,
                                    "__diting_cdataNids",
                                    s.into(),
                                );
                                s
                            });
                        let _ = cset.add(scope, nid);
                        if let Some(c) = get_prop(scope, global, "_cache")
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                        {
                            let _ = c.set(scope, nid, cd.into());
                        }
                        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let _ = call_method(scope, od, "set", &[cd.into(), args.this().into()]);
                        }
                        rv.set(cd.into());
                    }
                }
            }
        }
        // 16: createProcessingInstruction
        16 => {
            let Some((tv, sv)) =
                super::domcore_chardata_d2::validate_pi_args_v8(scope, args.get(0), args.get(1))
            else {
                return;
            };
            if let (Some(ops), Some(ctor)) = (
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                super::dom_wrap_sel_d1h::intrinsic_dom_ctor(
                    scope,
                    global,
                    2,
                    "ProcessingInstruction",
                ),
            ) {
                if let Some(nid) = call_method(
                    scope,
                    ops,
                    "op_create_processing_instruction",
                    &[tv.into(), sv.into()],
                ) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(pi) = ctor.new_instance(scope, &[mint, nid, tv.into()]) {
                        if let Some(c) = get_prop(scope, global, "_cache")
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                        {
                            let _ = c.set(scope, nid, pi.into());
                        }
                        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let _ = call_method(scope, od, "set", &[pi.into(), args.this().into()]);
                        }
                        rv.set(pi.into());
                    }
                }
            }
        }
        // 17: adoptNode
        17 => {
            let out = super::face_d1q::adopt_node_impl(scope, global, args.this(), args.get(0));
            rv.set(out);
        }
        // 25: importNode
        25 => {
            if let Ok(no) = Local::<v8::Object>::try_from(args.get(0)) {
                let deep = v8::Boolean::new(scope, args.get(1).boolean_value(scope));
                if let Some(cl) = call_method(scope, no, "cloneNode", &[deep.into()]) {
                    if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, od, "set", &[cl, args.this().into()]);
                    }
                    rv.set(cl);
                    return;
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
                return;
            }
            let n = args.get(0);
            let Some(no) = (!n.is_null_or_undefined())
                .then(|| Local::<v8::Object>::try_from(n).ok())
                .flatten()
            else {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{mname}' on 'Node': parameter 1 is not of type 'Node'."
                    ),
                );
                return;
            };
            let Some(nt) = get_prop(scope, no, "nodeType").and_then(|v| v.int32_value(scope))
            else {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{mname}' on 'Node': parameter 1 is not of type 'Node'."
                    ),
                );
                return;
            };
            if kind == 19 {
                if let Some(r) = root {
                    if n.strict_equals(r.into()) {
                        let nv = v8::null(scope);
                        ctx.set_index(scope, 1, nv.into());
                        def_own_null_root(scope, args.this());
                        rv.set(n);
                        return;
                    }
                    if let Some(out) = call_method(scope, r, "removeChild", &[n]) {
                        rv.set(out);
                    }
                    return;
                }
                throw_dom_exception(
                    scope,
                    "Failed to execute 'removeChild' on 'Node': The node to be removed is not a child of this node.",
                    "NotFoundError",
                );
                return;
            }
            if n.strict_equals(args.this().into())
                || root.is_some_and(|r| n.strict_equals(r.into()))
            {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{mname}' on 'Node': The new child element contains the parent."),
                    "HierarchyRequestError",
                );
                return;
            }
            if !matches!(nt, 1 | 7 | 8 | 10 | 11) {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{mname}' on 'Node': Nodes of this type may not be inserted inside nodes of type '#document'."),
                    "HierarchyRequestError",
                );
                return;
            }
            if nt == 1 && root.is_some() {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{mname}' on 'Node': Only one element on document allowed."),
                    "HierarchyRequestError",
                );
                return;
            }
            if nt == 1 && root.is_none() {
                ctx.set_index(scope, 1, n);
                set_prop(scope, args.this(), "_root", n);
                stamp_owner_doc(scope, global, no, args.this());
                rv.set(n);
                return;
            }
            if let Some(r) = root {
                let res = if kind == 18 {
                    call_method(scope, r, "appendChild", &[n])
                } else {
                    call_method(scope, r, "insertBefore", &[n, args.get(1)])
                };
                if let Some(out) = res {
                    rv.set(out);
                }
            } else {
                rv.set(n);
            }
        }
        // 21: cloneNode
        21 => {
            let deep = args.get(0).boolean_value(scope);
            if let Some(dp_ctor) = get_prop(scope, global, "DOMParser")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(dp) = dp_ctor.new_instance(scope, &[]) {
                    let oh = if deep {
                        let body_html = root
                            .and_then(|r| get_prop(scope, r, "outerHTML"))
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let prefix = get_prop(scope, args.this(), "_docType")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|dt| get_prop(scope, dt, "name"))
                            .map(|n| format!("<!DOCTYPE {}>", n.to_rust_string_lossy(scope)))
                            .unwrap_or_default();
                        v8_str(scope, &format!("{prefix}{body_html}")).into()
                    } else {
                        v8_str(scope, "").into()
                    };
                    if let Some(res) = call_method(scope, dp, "parseFromString", &[oh, mime]) {
                        if let Ok(doc_o) = Local::<v8::Object>::try_from(res) {
                            super::domcore_node_d2::copy_cloned_doc_base(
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
        }
        // 22: contains
        22 => {
            let ok = root.is_some_and(|r| {
                get_prop(scope, r, "contains").is_some_and(|v| v.is_function())
                    && call_method(scope, r, "contains", &[args.get(0)])
                        .is_some_and(|v| v.boolean_value(scope))
            });
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        // 23: addEventListener / removeEventListener
        23 => {}
        // 24: dispatchEvent
        24 => rv.set(v8::Boolean::new(scope, true).into()),
        _ => {}
    }
}

fn def_own_null_root(scope: &mut v8::PinScope<'_, '_>, doc_node: Local<'_, v8::Object>) {
    let nv = v8::null(scope);
    set_prop(scope, doc_node, "_root", nv.into());
}

fn stamp_owner_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root_el: Local<'_, v8::Object>,
    doc_node: Local<'_, v8::Object>,
) {
    let od_map = get_prop(scope, global, "__diting_ownerDocs")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            let wm_ctor = get_prop(scope, global, "WeakMap")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let wm = wm_ctor.new_instance(scope, &[])?;
            let k: Local<v8::Name> = v8_str(scope, "__diting_ownerDocs").into();
            let _ =
                global.define_own_property(scope, k, wm.into(), v8::PropertyAttribute::DONT_ENUM);
            Some(wm)
        });
    if let Some(wm) = od_map {
        let _ = call_method(scope, wm, "set", &[root_el.into(), doc_node.into()]);
    }
    super::domcore_node_tree_d2::mark_foreign_doc_active(scope, global);
}

unsafe extern "C" fn cb_dp_parse(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let pk_name = v8_str(scope, "diting::DOMParser");
    let pk = v8::Private::for_api(scope, Some(pk_name));
    if !args.this().has_private(scope, pk).unwrap_or(false) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute 'parseFromString' on 'DOMParser': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }

    let Some(src_js) = args.get(0).to_string(scope) else {
        return;
    };
    let html = src_js.to_rust_string_lossy(scope);
    let Some(mime_js) = args.get(1).to_string(scope) else {
        return;
    };
    let mime_v: Local<v8::Value> = mime_js.into();
    let mime_s = mime_js.to_rust_string_lossy(scope);
    if !matches!(
        mime_s.as_str(),
        "text/html" | "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml"
    ) {
        throw_type_error(
            scope,
            "Failed to execute 'parseFromString' on 'DOMParser': The provided value is not a valid enum value of type DOMParserSupportedType.",
        );
        return;
    }
    let is_xml = mime_s != "text/html";
    let mime_str = Some(mime_s);

    let html_v = v8_str(scope, &html);
    let xml_err = if is_xml {
        call_global(scope, global, "_checkXmlWellFormed", &[html_v.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    } else {
        None
    };
    let xml_err_bad = xml_err
        .is_some_and(|e| !get_prop(scope, e, "wellFormed").is_some_and(|v| v.boolean_value(scope)));
    let strict_bad = is_xml
        && !call_global(scope, global, "_xmlWellFormed", &[html_v.into()])
            .is_some_and(|v| v.boolean_value(scope));

    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let xhtml_ns = v8_str(scope, "http://www.w3.org/1999/xhtml");
    let html_tag = v8_str(scope, "html");
    let Some(root_nid_v) = call_method(
        scope,
        ops,
        "op_create_element",
        &[html_tag.into(), xhtml_ns.into()],
    ) else {
        return;
    };
    let Some(mut root) =
        Local::<v8::Object>::try_from(super::domcore_node_d2::wrap_elem(scope, global, root_nid_v))
            .ok()
    else {
        return;
    };
    let built = if is_xml && !xml_err_bad && !strict_bad {
        call_global(scope, global, "_xmlBuildTree", &[html_v.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    } else {
        None
    };

    let mut parsed_dt: Option<Local<v8::Value>> = None;
    let mut is_quirks = false;
    let is_pe = false;
    if let Some(b) = built {
        root = b;
        if let Some((dn, dp, ds)) = super::serializer_d1m::extract_xml_doctype(&html) {
            if let Some(impl_obj) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "implementation"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let n0 = v8_str(scope, &dn);
                let n1 = v8_str(scope, &dp);
                let n2 = v8_str(scope, &ds);
                parsed_dt = call_method(
                    scope,
                    impl_obj,
                    "createDocumentType",
                    &[n0.into(), n1.into(), n2.into()],
                );
            }
        }
    } else if xml_err_bad || is_xml {
        let pe_ns = v8_str(
            scope,
            "http://www.mozilla.org/newlayout/xml/parsererror.xml",
        );
        let pe_tag = v8_str(scope, "parsererror");
        let xmlns_k = v8_str(scope, "xmlns");
        let emp_ns = v8_str(scope, "");
        if let Some(pe_nid_v) = call_method(
            scope,
            ops,
            "op_create_element",
            &[pe_tag.into(), pe_ns.into()],
        ) {
            let _ = call_method(
                scope,
                ops,
                "op_set_attribute",
                &[pe_nid_v, xmlns_k.into(), pe_ns.into(), emp_ns.into()],
            );
            let err_txt = xml_err
                .and_then(|e| get_prop(scope, e, "error"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "error while parsing XML".to_string());
            let ev = v8_str(scope, &err_txt);
            let _ = call_method(scope, ops, "op_set_text_content", &[pe_nid_v, ev.into()]);
            if let Ok(pe_el) = Local::<v8::Object>::try_from(super::domcore_node_d2::wrap_elem(
                scope, global, pe_nid_v,
            )) {
                set_prop(scope, pe_el, "_ns", pe_ns.into());
                set_prop(scope, pe_el, "_lname", pe_tag.into());
                root = pe_el;
            }
        }
    } else {
        let allow_dsd = get_prop(scope, global, "__diting_parseHtmlUnsafe")
            .is_some_and(|v| v.boolean_value(scope));
        let cmd = v8_str(
            scope,
            if allow_dsd {
                "parse_detached_html_unsafe"
            } else {
                "parse_detached_html"
            },
        );
        let meta_v = {
            v8::tc_scope!(let tc, scope);
            let meta_v = call_global(
                tc,
                global,
                "_domParse",
                &[cmd.into(), root_nid_v, html_v.into()],
            );
            if !tc.can_continue() {
                return;
            }
            meta_v
        };
        let dt_v = if let Some(mo) = meta_v.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            is_quirks = get_prop(scope, mo, "quirks").is_some_and(|v| v.boolean_value(scope));
            get_prop(scope, mo, "dt")
        } else {
            meta_v
        };
        if let Some(dt_arr) = dt_v.and_then(|v| Local::<v8::Array>::try_from(v).ok()) {
            if dt_arr.length() >= 3 {
                if let Some(impl_obj) = get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| get_prop(scope, d, "implementation"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let n0 = dt_arr
                        .get_index(scope, 0)
                        .unwrap_or_else(|| v8_str(scope, "html").into());
                    let n1 = dt_arr
                        .get_index(scope, 1)
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let n2 = dt_arr
                        .get_index(scope, 2)
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    parsed_dt = call_method(scope, impl_obj, "createDocumentType", &[n0, n1, n2]);
                }
            }
        }
    }

    let doc_node = v8::Object::new(scope);
    let def_data =
        |sc: &mut v8::PinScope<'_, '_>, name: &str, val: Local<'_, v8::Value>, w: bool| {
            let ks: Local<v8::Name> = v8_str(sc, name).into();
            let attrs = if w {
                v8::PropertyAttribute::DONT_ENUM
            } else {
                v8::PropertyAttribute::DONT_ENUM | v8::PropertyAttribute::READ_ONLY
            };
            let _ = doc_node.define_own_property(sc, ks, val, attrs);
        };

    let nn = v8_str(scope, "#document");
    let nt = v8::Integer::new(scope, 9);
    let ct_s = if is_xml {
        mime_str
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("application/xml")
    } else {
        "text/html"
    };
    let ct = v8_str(scope, ct_s);
    def_data(scope, "nodeName", nn.into(), true);
    def_data(scope, "nodeType", nt.into(), true);
    def_data(scope, "contentType", ct.into(), true);

    let pe_b = v8::Boolean::new(scope, is_pe);
    fn mk_gctx<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        k: i32,
        root: Local<'_, v8::Object>,
        pe_b: Local<'_, v8::Boolean>,
        mime_v: Local<'_, v8::Value>,
    ) -> Local<'s, v8::Value> {
        let a = v8::Array::new(sc, 4);
        let kv = v8::Integer::new(sc, k);
        a.set_index(sc, 0, kv.into());
        a.set_index(sc, 1, root.into());
        a.set_index(sc, 2, pe_b.into());
        a.set_index(sc, 3, mime_v);
        a.into()
    }
    let getters = [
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
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    for (name, k) in getters {
        let gctx = mk_gctx(scope, k, root, pe_b, mime_v);
        let gf = mk_fn(scope, cb_dp_doc_getter, &format!("get {name}"), 0, gctx);
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let ks: Local<v8::Name> = v8_str(scope, name).into();
        let _ = doc_node.define_property(scope, ks, &desc);
    }
    // title getter + setter
    {
        let gctx = mk_gctx(scope, 3, root, pe_b, mime_v);
        let gf = mk_fn(scope, cb_dp_doc_getter, "get title", 0, gctx);
        let sf = mk_fn(scope, cb_dp_title_set, "set title", 1, gctx);
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let ks: Local<v8::Name> = v8_str(scope, "title").into();
        let _ = doc_node.define_property(scope, ks, &desc);
    }

    let methods = [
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
        ("cloneNode", 1, 21),
        ("contains", 1, 22),
        ("addEventListener", 0, 23),
        ("removeEventListener", 0, 23),
        ("dispatchEvent", 0, 24),
    ];
    for (name, len, k) in methods {
        let mctx = v8::Array::new(scope, 5);
        let kv = v8::Integer::new(scope, k);
        mctx.set_index(scope, 0, kv.into());
        mctx.set_index(scope, 1, root.into());
        mctx.set_index(scope, 2, pe_b.into());
        mctx.set_index(scope, 3, mime_v);
        mctx.set_index(scope, 4, doc_node.into());
        let mf = mk_fn(scope, cb_dp_doc_method, name, len, mctx.into());
        def_data(scope, name, mf.into(), true);
    }

    let ctor_name = if is_xml { "Document" } else { "HTMLDocument" };
    if let Some(proto) = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        doc_node.set_prototype(scope, proto);
    }
    super::webmcp_api::stamp_document_brand(scope, doc_node);

    let dpk_name = v8_str(scope, "diting::DOMParserDoc");
    let dpk = v8::Private::for_api(scope, Some(dpk_name));
    let creator_url = args
        .this()
        .get_private(scope, dpk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
        .and_then(|d| get_prop(scope, d, "URL"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "about:blank").into());
    def_data(scope, "_url", creator_url, true);
    let cm_v = v8_str(
        scope,
        if !is_xml && is_quirks {
            "BackCompat"
        } else {
            "CSS1Compat"
        },
    );
    def_data(scope, "_compatMode", cm_v.into(), true);

    let nv = v8::null(scope);
    let dt_val: Local<v8::Value> = parsed_dt.unwrap_or_else(|| nv.into());
    def_data(scope, "_root", root.into(), true);
    def_data(scope, "_docType", dt_val, true);
    if let Ok(dt_obj) = Local::<v8::Object>::try_from(dt_val) {
        stamp_owner_doc(scope, global, dt_obj, doc_node);
    }
    stamp_owner_doc(scope, global, root, doc_node);
    let cd_cmd = v8_str(scope, "create_document");
    let doc_nid = call_global(scope, global, "_dom", &[cd_cmd.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let nid_v = v8::Number::new(scope, doc_nid);
    def_data(scope, "_nid", nid_v.into(), false);

    if get_prop(scope, global, "__diting_ceBind").is_some_and(|v| v.is_function()) {
        let _ = call_global(
            scope,
            global,
            "__diting_ceBind",
            &[doc_node.into(), nv.into()],
        );
    }

    // LegacyUnforgeable `location` (enumerable: true, configurable: false)
    {
        let lg = make_native_fn(scope, cb_dp_loc_get, "get location", 0, None).unwrap();
        let ls = make_native_fn(scope, cb_dp_loc_set, "set location", 1, None).unwrap();
        let mut desc = v8::PropertyDescriptor::new_from_get_set(lg.into(), ls.into());
        desc.set_enumerable(true);
        desc.set_configurable(false);
        let lk: Local<v8::Name> = v8_str(scope, "location").into();
        let _ = doc_node.define_property(scope, lk, &desc);
    }

    rv.set(doc_node.into());
}

pub(super) fn make_iframe_domparser<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'s, v8::Object>,
) -> Local<'s, v8::Function> {
    let ctor = mk_ctor(scope, cb_dp_ctor, "DOMParser", 0, win.into());
    if let Some(proto) = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pfn = make_native_fn(scope, cb_dp_parse, "parseFromString", 2, None).unwrap();
        set_prop(scope, proto, "parseFromString", pfn.into());
    }
    ctor
}

pub fn install_domparser(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let ctor = mk_ctor(scope, cb_dp_ctor, "DOMParser", 0, undef);
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let pfn = make_native_fn(scope, cb_dp_parse, "parseFromString", 2, None).unwrap();
    set_prop(scope, proto, "parseFromString", pfn.into());
    set_prop(scope, global, "DOMParser", ctor.into());
}
