//! Phase D1l: Native Chrome 157 sync & streaming HTML insertion (`setHTML`,
//! `appendHTML`, `prependHTML`, `beforeHTML`, `afterHTML`, `replaceWithHTML`,
//! `*Unsafe`, `stream*HTML*`, `Document.parseHTML`) + `TrustedTypePolicy`
//! `createHTML`/`createScript`/`createScriptURL`.
//!
//! Replaces: `html_insert.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::mk_fn;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::RawCb;

pub(crate) fn html_insert_d1l_external_refs() -> [RawCb; 6] {
    [
        cb_html_sync_insert,
        cb_html_stream_open,
        cb_html_stream_write,
        cb_doc_parse_html,
        cb_tt_create,
        cb_tt_to_string,
    ]
}

const BLOCKED_TAGS: &[&str] = &["script", "iframe", "object", "embed", "base", "frame"];
const URL_ATTRS: &[&str] = &["href", "cite", "src", "action", "formaction"];

const SYNC_ENTRIES: &[(&str, &str, bool)] = &[
    ("setHTML", "replace", true),
    ("appendHTML", "append", true),
    ("prependHTML", "prepend", true),
    ("beforeHTML", "before", true),
    ("afterHTML", "after", true),
    ("replaceWithHTML", "replaceWith", true),
    ("appendHTMLUnsafe", "append", false),
    ("prependHTMLUnsafe", "prepend", false),
    ("beforeHTMLUnsafe", "before", false),
    ("afterHTMLUnsafe", "after", false),
    ("replaceWithHTMLUnsafe", "replaceWith", false),
];

const STREAM_ENTRIES: &[(&str, &str, bool)] = &[
    ("streamHTML", "replace", true),
    ("streamHTMLUnsafe", "replace", false),
    ("streamAppendHTML", "append", true),
    ("streamAppendHTMLUnsafe", "append", false),
    ("streamPrependHTML", "prepend", true),
    ("streamPrependHTMLUnsafe", "prepend", false),
    ("streamBeforeHTML", "before", true),
    ("streamBeforeHTMLUnsafe", "before", false),
    ("streamAfterHTML", "after", true),
    ("streamAfterHTMLUnsafe", "after", false),
    ("streamReplaceWithHTML", "replaceWith", true),
    ("streamReplaceWithHTMLUnsafe", "replaceWith", false),
];

const CHARDATA_ORDER: &[&str] = &[
    "data",
    "length",
    "previousElementSibling",
    "nextElementSibling",
    "after",
    "appendData",
    "before",
    "deleteData",
    "insertData",
    "remove",
    "replaceData",
    "replaceWith",
    "substringData",
    "afterHTML",
    "afterHTMLUnsafe",
    "beforeHTML",
    "beforeHTMLUnsafe",
    "replaceWithHTML",
    "replaceWithHTMLUnsafe",
    "streamAfterHTML",
    "streamAfterHTMLUnsafe",
    "streamBeforeHTML",
    "streamBeforeHTMLUnsafe",
    "streamReplaceWithHTML",
    "streamReplaceWithHTMLUnsafe",
    "constructor",
];

fn extract_san_cfg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    san: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let g =
        call_method(scope, san, "get", &[]).and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let out = v8::Object::new(scope);
    for k in ["elements", "attributes", "comments", "dataAttributes"] {
        if let Some(v) = get_prop(scope, g, k) {
            set_prop(scope, out, k, v);
        }
    }
    let pi = get_prop(scope, g, "processingInstructions")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let rep = get_prop(scope, g, "replaceWithChildrenElements")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    set_prop(scope, out, "processingInstructions", pi);
    set_prop(scope, out, "replaced", rep);
    Some(out)
}

fn default_cfg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    dict: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = get_prop(scope, global, "Sanitizer")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let san = match dict {
        Some(d) => ctor.new_instance(scope, &[d])?,
        None => ctor.new_instance(scope, &[])?,
    };
    extract_san_cfg(scope, san)
}

fn read_cfg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    options: Local<'_, v8::Value>,
    method: &str,
    iface: &str,
) -> Option<Local<'s, v8::Object>> {
    if options.is_null_or_undefined() {
        return default_cfg(scope, global, None);
    }
    let pre = format!("Failed to execute '{method}' on '{iface}': ");
    let Ok(opts) = Local::<v8::Object>::try_from(options) else {
        throw_type_error(
            scope,
            &format!("{pre}The provided value is not of type 'SetHTMLOptions'."),
        );
        return None;
    };
    if opts.is_function() {
        throw_type_error(
            scope,
            &format!("{pre}The provided value is not of type 'SetHTMLOptions'."),
        );
        return None;
    }
    let sk = v8_str(scope, "sanitizer");
    if !opts.has(scope, sk.into()).unwrap_or(false) {
        return default_cfg(scope, global, None);
    }
    let san = opts
        .get(scope, sk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    if san.is_undefined() {
        return default_cfg(scope, global, None);
    }
    if san.is_string() && san.to_rust_string_lossy(scope) == "default" {
        return default_cfg(scope, global, None);
    }
    let is_san = get_prop(scope, global, "Sanitizer")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, san, c));
    if is_san {
        if let Ok(so) = Local::<v8::Object>::try_from(san) {
            return extract_san_cfg(scope, so);
        }
    }
    if san.is_object() && !san.is_function() {
        return default_cfg(scope, global, Some(san));
    }
    let shown = san.to_rust_string_lossy(scope);
    throw_type_error(
        scope,
        &format!(
            "{pre}Failed to read the 'sanitizer' property from 'SetHTMLOptions': The provided value '{shown}' is not a valid enum value of type SanitizerPresets."
        ),
    );
    None
}

fn list_has_name(
    scope: &mut v8::PinScope<'_, '_>,
    list_v: Option<Local<'_, v8::Value>>,
    want: &str,
) -> bool {
    let Some(arr) = list_v.and_then(|v| Local::<v8::Array>::try_from(v).ok()) else {
        return false;
    };
    for i in 0..arr.length() {
        if let Some(item) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, item, "name").is_some_and(|v| v.to_rust_string_lossy(scope) == want)
            {
                return true;
            }
        }
    }
    false
}

fn is_js_url(name: &str, value: &str) -> bool {
    if !URL_ATTRS.contains(&name) {
        return false;
    }
    let t = value.trim_start();
    t.get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("javascript:"))
}

fn attr_ok(
    scope: &mut v8::PinScope<'_, '_>,
    cfg: Local<'_, v8::Object>,
    el_local: &str,
    aname: &str,
    aval: &str,
) -> bool {
    if aname.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("on")) {
        return false;
    }
    let data_attrs = get_prop(scope, cfg, "dataAttributes").is_some_and(|v| v.boolean_value(scope));
    if data_attrs && aname.len() > 5 && aname.starts_with("data-") {
        return true;
    }
    if let Some(elems) =
        get_prop(scope, cfg, "elements").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..elems.length() {
            if let Some(rec) = elems
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if get_prop(scope, rec, "name")
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == el_local)
                {
                    let ea = get_prop(scope, rec, "attributes");
                    if list_has_name(scope, ea, aname) && !is_js_url(aname, aval) {
                        return true;
                    }
                    break;
                }
            }
        }
    }
    let ga = get_prop(scope, cfg, "attributes");
    list_has_name(scope, ga, aname) && !is_js_url(aname, aval)
}

fn snapshot_child_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(cn) =
        get_prop(scope, parent, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return out;
    };
    let len = get_prop(scope, cn, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if let Some(n) = cn
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(n);
        }
    }
    out
}

const MAX_SANITIZE_DEPTH: usize = 256;

fn sanitize_node(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Object>,
    keep_comments: bool,
    depth: usize,
) {
    if depth >= MAX_SANITIZE_DEPTH || scope.is_execution_terminating() {
        // Fail closed for untrusted subtrees deeper than MAX_SANITIZE_DEPTH so
        // unsanitized markup cannot survive beneath the recursion cap.
        let _ = call_method(scope, node, "remove", &[]);
        return;
    }
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 8 {
        let allow_c = get_prop(scope, cfg, "comments").is_some_and(|v| v.boolean_value(scope));
        if !keep_comments && !allow_c {
            let _ = call_method(scope, node, "remove", &[]);
        }
        return;
    }
    if nt != 1 {
        return;
    }
    let ln = get_prop(scope, node, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let blocked = BLOCKED_TAGS.contains(&ln.as_str());
    let rep_list = get_prop(scope, cfg, "replaced");
    if !blocked && list_has_name(scope, rep_list, &ln) {
        let kids = snapshot_child_nodes(scope, node);
        let kid_vals: Vec<Local<v8::Value>> = kids.iter().map(|&k| k.into()).collect();
        let _ = call_method(scope, node, "replaceWith", &kid_vals);
        for kid in kids {
            sanitize_node(scope, kid, cfg, false, depth + 1);
        }
        return;
    }
    let elems = get_prop(scope, cfg, "elements");
    if blocked || !list_has_name(scope, elems, &ln) {
        let _ = call_method(scope, node, "remove", &[]);
        return;
    }
    if let Some(attrs) =
        get_prop(scope, node, "attributes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let alen = get_prop(scope, attrs, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(65_536);
        let mut to_remove = Vec::new();
        for i in 0..alen {
            if let Some(attr) = attrs
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let aname = get_prop(scope, attr, "name")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let aval = get_prop(scope, attr, "value")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if !attr_ok(scope, cfg, &ln, &aname, &aval) {
                    to_remove.push(aname);
                }
            }
        }
        for name in to_remove {
            let ks = v8_str(scope, &name);
            let _ = call_method(scope, node, "removeAttribute", &[ks.into()]);
        }
    }
    sanitize_children_depth(scope, node, cfg, false, depth + 1);
    if ln == "template" {
        if let Some(content) =
            get_prop(scope, node, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            sanitize_children_depth(scope, content, cfg, false, depth + 1);
        }
    }
}

fn sanitize_children(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Object>,
    keep_comments: bool,
) {
    sanitize_children_depth(scope, parent, cfg, keep_comments, 0);
}

fn sanitize_children_depth(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Object>,
    keep_comments: bool,
    depth: usize,
) {
    for child in snapshot_child_nodes(scope, parent) {
        if scope.is_execution_terminating() {
            break;
        }
        sanitize_node(scope, child, cfg, keep_comments, depth);
    }
}

fn parse_html_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    html: &str,
    safe: bool,
    cfg: Option<Local<'_, v8::Object>>,
) -> Vec<Local<'s, v8::Object>> {
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Vec::new();
    };
    let t_tag = v8_str(scope, "template");
    let Some(tpl) = call_method(scope, doc, "createElement", &[t_tag.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Vec::new();
    };
    let Some(content) =
        get_prop(scope, tpl, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Vec::new();
    };
    if let Some(cnid) = get_prop(scope, content, "_nid") {
        let sih = v8_str(
            scope,
            if safe {
                "set_inner_html"
            } else {
                "set_html_unsafe"
            },
        );
        let hv = v8_str(scope, html);
        let _ = call_global(scope, global, "_dom", &[sih.into(), cnid, hv.into()]);
    }
    if safe {
        let c = cfg.or_else(|| default_cfg(scope, global, None));
        if let Some(c) = c {
            sanitize_children(scope, content, c, false);
        }
    }
    snapshot_child_nodes(scope, content)
}

fn iface_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> &'static str {
    let is_sr = get_prop(scope, global, "ShadowRoot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, this.into(), c));
    if is_sr {
        return "ShadowRoot";
    }
    if get_prop(scope, this, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
        "Element"
    } else {
        "CharacterData"
    }
}

fn check_node_this(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    if get_prop(scope, this, "nodeType").is_none_or(|v| !v.is_number()) {
        throw_type_error(scope, "Illegal invocation");
        return false;
    }
    true
}

unsafe extern "C" fn cb_html_sync_insert(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(&(name, how, safe)) = SYNC_ENTRIES.get(idx) else {
        return;
    };
    let this = args.this();
    if !check_node_this(scope, this) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let iface = iface_of(scope, global, this);
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{name}' on '{iface}': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let cfg = if safe {
        let opt = if args.length() > 1 {
            args.get(1)
        } else {
            v8::undefined(scope).into()
        };
        let Some(c) = read_cfg(scope, global, opt, name, iface) else {
            return;
        };
        Some(c)
    } else {
        None
    };
    let Some(html_s) = args.get(0).to_string(scope) else {
        return;
    };
    let html = html_s.to_rust_string_lossy(scope);
    let list = parse_html_nodes(scope, global, &html, safe, cfg);
    if matches!(how, "before" | "after" | "replaceWith")
        && get_prop(scope, this, "parentNode").is_none_or(|v| !v.boolean_value(scope))
    {
        return;
    }
    let vals: Vec<Local<v8::Value>> = list.into_iter().map(Into::into).collect();
    let mname = if how == "replace" {
        "replaceChildren"
    } else {
        how
    };
    let _ = call_method(scope, this, mname, &vals);
}

unsafe extern "C" fn cb_html_stream_write(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    // st: [buf, nodes_arr, mode_str, parent, marker, safe_bool]
    let global = scope.get_current_context().global(scope);
    let prev_buf = st
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let chunk = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let new_buf = format!("{prev_buf}{chunk}");
    let bv = v8_str(scope, &new_buf);
    st.set_index(scope, 0, bv.into());

    if let Some(old_nodes) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..old_nodes.length() {
            if let Some(n) = old_nodes
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, n, "remove", &[]);
            }
        }
    }
    let safe = st
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope));
    let nodes = parse_html_nodes(scope, global, &new_buf, safe, None);
    let new_arr = v8::Array::new(scope, nodes.len() as i32);
    for (i, &n) in nodes.iter().enumerate() {
        new_arr.set_index(scope, i as u32, n.into());
    }
    st.set_index(scope, 1, new_arr.into());

    let Some(parent) = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mode = st
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if mode == "replace" || mode == "append" {
        let vals: Vec<Local<v8::Value>> = nodes.into_iter().map(Into::into).collect();
        let _ = call_method(scope, parent, "append", &vals);
    } else {
        let marker = st
            .get_index(scope, 4)
            .unwrap_or_else(|| v8::null(scope).into());
        for n in nodes {
            let _ = call_method(scope, parent, "insertBefore", &[n.into(), marker]);
        }
    }
}

unsafe extern "C" fn cb_html_stream_open(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(&(_, mode, safe)) = STREAM_ENTRIES.get(idx) else {
        return;
    };
    let anchor = args.this();
    if !check_node_this(scope, anchor) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let st = v8::Array::new(scope, 6);
    let empty_s = v8_str(scope, "");
    let empty_a = v8::Array::new(scope, 0);
    let mode_s = v8_str(scope, mode);
    let nv: Local<v8::Value> = v8::null(scope).into();
    let sb = v8::Boolean::new(scope, safe);
    st.set_index(scope, 0, empty_s.into());
    st.set_index(scope, 1, empty_a.into());
    st.set_index(scope, 2, mode_s.into());
    st.set_index(scope, 3, nv);
    st.set_index(scope, 4, nv);
    st.set_index(scope, 5, sb.into());

    match mode {
        "replace" => {
            let _ = call_method(scope, anchor, "replaceChildren", &[]);
            st.set_index(scope, 3, anchor.into());
        }
        "append" => {
            st.set_index(scope, 3, anchor.into());
        }
        "prepend" => {
            st.set_index(scope, 3, anchor.into());
            let fc = get_prop(scope, anchor, "firstChild").unwrap_or(nv);
            st.set_index(scope, 4, fc);
        }
        _ => {
            if let Some(p) =
                get_prop(scope, anchor, "parentNode").filter(|v| v.boolean_value(scope))
            {
                st.set_index(scope, 3, p);
                let marker = if mode == "before" {
                    anchor.into()
                } else {
                    get_prop(scope, anchor, "nextSibling").unwrap_or(nv)
                };
                st.set_index(scope, 4, marker);
                if mode == "replaceWith" {
                    let _ = call_method(scope, anchor, "remove", &[]);
                }
            }
        }
    }
    let sink = v8::Object::new(scope);
    let wf = mk_fn(scope, cb_html_stream_write, "write", 1, st.into());
    set_prop(scope, sink, "write", wf.into());
    if let Some(ws_ctor) = get_prop(scope, global, "WritableStream")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(ws) = ws_ctor.new_instance(scope, &[sink.into()]) {
            rv.set(ws.into());
        }
    }
}

unsafe extern "C" fn cb_doc_parse_html(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute 'parseHTML' on 'Document': 1 argument required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let opt = if args.length() > 1 {
        args.get(1)
    } else {
        v8::undefined(scope).into()
    };
    let Some(cfg) = read_cfg(scope, global, opt, "parseHTML", "Document") else {
        return;
    };
    let Some(html_s) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(dp_ctor) =
        get_prop(scope, global, "DOMParser").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(dp) = dp_ctor.new_instance(scope, &[]) else {
        return;
    };
    let mime = v8_str(scope, "text/html");
    let Some(doc) = call_method(scope, dp, "parseFromString", &[html_s.into(), mime.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(dt) =
        get_prop(scope, doc, "doctype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, dt, "remove", &[]);
    }
    sanitize_children(scope, doc, cfg, true);
    rv.set(doc.into());
}

fn tt_val_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting.tt.val");
    v8::Private::for_api(scope, Some(k))
}

fn tt_kind_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting.tt.kind");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn read_tt_kind(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let kpriv = tt_kind_priv(scope);
    let v = obj.get_private(scope, kpriv)?;
    if !v.is_int32() {
        return None;
    }
    v.int32_value(scope)
}

pub(crate) fn read_tt_val_v8_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Local<'s, v8::String> {
    let vpriv = tt_val_priv(scope);
    obj.get_private(scope, vpriv)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .unwrap_or_else(|| v8::String::empty(scope))
}

pub(crate) fn read_tt_val_string(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> String {
    read_tt_val_v8_str(scope, obj).to_rust_string_lossy(scope)
}

pub(crate) fn make_trusted_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    kind: i32,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ctor_name = match kind {
        0 => "TrustedHTML",
        1 => "TrustedScript",
        _ => "TrustedScriptURL",
    };
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let c_proto = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))?;
    let trusted = call_method(scope, oc, "create", &[c_proto])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let vpriv = tt_val_priv(scope);
    let kpriv = tt_kind_priv(scope);
    let kv = v8::Integer::new(scope, kind);
    let _ = trusted.set_private(scope, vpriv, val);
    let _ = trusted.set_private(scope, kpriv, kv.into());
    Some(trusted)
}

unsafe extern "C" fn cb_tt_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let d = args.data();
    if d.is_string() {
        rv.set(d);
        return;
    }
    let want_kind = d.int32_value(scope).unwrap_or(-1);
    let this = args.this();
    if read_tt_kind(scope, this) != Some(want_kind) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let vpriv = tt_val_priv(scope);
    let out = this
        .get_private(scope, vpriv)
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(out);
}

fn check_tt_factory(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    let ok = get_prop(scope, global, "TrustedTypePolicyFactory")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, this.into(), c));
    if !ok {
        throw_type_error(scope, "Illegal invocation");
    }
    ok
}

fn is_html_or_default_ns(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    if v.is_undefined() || v.is_null() {
        return true;
    }
    let s = v.to_rust_string_lossy(scope);
    s.is_empty() || s == "http://www.w3.org/1999/xhtml"
}

unsafe extern "C" fn cb_tt_create(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    // Kinds 10..=18 dispatch `TrustedTypePolicyFactory.prototype` getters & methods
    // without adding new snapshot external_refs entries.
    if kind >= 10 {
        if !check_tt_factory(scope, global, this) {
            return;
        }
        match kind {
            10 | 11 => {
                // emptyHTML (10) / emptyScript (11): cached singleton per realm.
                let slot_name = if kind == 10 {
                    "diting.tt.emptyHTML"
                } else {
                    "diting.tt.emptyScript"
                };
                let sk = v8_str(scope, slot_name);
                let priv_k = v8::Private::for_api(scope, Some(sk));
                if let Some(existing) = global.get_private(scope, priv_k).filter(|v| v.is_object())
                {
                    rv.set(existing);
                    return;
                }
                let emp = v8_str(scope, "");
                if let Some(obj) = make_trusted_value(scope, global, kind - 10, emp.into()) {
                    let _ = global.set_private(scope, priv_k, obj.into());
                    rv.set(obj.into());
                }
                return;
            }
            12 => {
                // defaultPolicy
                let sk = v8_str(scope, "diting.tt.defaultPolicy");
                let priv_k = v8::Private::for_api(scope, Some(sk));
                let out = this
                    .get_private(scope, priv_k)
                    .filter(|v| v.is_object())
                    .unwrap_or_else(|| v8::null(scope).into());
                rv.set(out);
                return;
            }
            13..=15 => {
                // isHTML (13) / isScript (14) / isScriptURL (15): WebIDL requires 1 arg
                let mname = match kind {
                    13 => "isHTML",
                    14 => "isScript",
                    _ => "isScriptURL",
                };
                if args.length() < 1 {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to execute '{mname}' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present."
                        ),
                    );
                    return;
                }
                let want = kind - 13;
                let ok = Local::<v8::Object>::try_from(args.get(0))
                    .ok()
                    .and_then(|o| read_tt_kind(scope, o))
                    .is_some_and(|k| k == want);
                rv.set_bool(ok);
                return;
            }
            16 => {
                // getAttributeType(tagName, attribute, elementNs, attrNs)
                if args.length() < 2 {
                    throw_type_error(
                        scope,
                        "Failed to execute 'getAttributeType' on 'TrustedTypePolicyFactory': 2 arguments required.",
                    );
                    return;
                }
                let elem_ns = if args.length() < 3 || args.get(2).is_null_or_undefined() {
                    None
                } else {
                    Some(args.get(2).to_rust_string_lossy(scope))
                };
                let attr_ns = if args.length() < 4 || args.get(3).is_null_or_undefined() {
                    None
                } else {
                    Some(args.get(3).to_rust_string_lossy(scope))
                };
                let tag = args.get(0).to_rust_string_lossy(scope).to_ascii_lowercase();
                let attr = args.get(1).to_rust_string_lossy(scope).to_ascii_lowercase();
                match super::trusted_types_d2::tt_attr_expected_kind(
                    &tag,
                    &attr,
                    elem_ns.as_deref(),
                    attr_ns.as_deref(),
                ) {
                    Some(k) => {
                        rv.set(v8_str(scope, super::trusted_types_d2::tt_type_name(k)).into())
                    }
                    None => rv.set_null(),
                }
                return;
            }
            17 => {
                // getPropertyType(tagName, property, elementNs)
                if args.length() < 2 {
                    throw_type_error(
                        scope,
                        "Failed to execute 'getPropertyType' on 'TrustedTypePolicyFactory': 2 arguments required.",
                    );
                    return;
                }
                let elem_ns = if args.length() < 3 || args.get(2).is_null_or_undefined() {
                    None
                } else {
                    Some(args.get(2).to_rust_string_lossy(scope))
                };
                let tag = args.get(0).to_rust_string_lossy(scope).to_ascii_lowercase();
                let prop = args.get(1).to_rust_string_lossy(scope);
                match super::trusted_types_d2::tt_prop_expected_kind(
                    &tag,
                    &prop,
                    elem_ns.as_deref(),
                ) {
                    Some(k) => {
                        rv.set(v8_str(scope, super::trusted_types_d2::tt_type_name(k)).into())
                    }
                    None => rv.set_null(),
                }
                return;
            }
            18 => {
                // getTypeMapping(ns)
                let out = v8::Object::new(scope);
                if args.length() == 0 || is_html_or_default_ns(scope, args.get(0)) {
                    let star = v8::Object::new(scope);
                    let star_props = v8::Object::new(scope);
                    let th = v8_str(scope, "TrustedHTML");
                    set_prop(scope, star_props, "innerHTML", th.into());
                    set_prop(scope, star_props, "outerHTML", th.into());
                    set_prop(scope, star, "properties", star_props.into());
                    set_prop(scope, out, "*", star.into());
                }
                rv.set(out.into());
                return;
            }
            _ => return,
        }
    }

    let (method, slot_k) = match kind {
        0 => ("createHTML", "html"),
        1 => ("createScript", "script"),
        _ => ("createScriptURL", "url"),
    };
    let is_pol = get_prop(scope, global, "TrustedTypePolicy")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, this.into(), c));
    if !is_pol {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{method}' on 'TrustedTypePolicy': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let key_s = v8_str(scope, "diting.tt.policy");
    let sym = v8::Symbol::for_key(scope, key_s);
    let rec = this
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let cb = rec
        .and_then(|r| get_prop(scope, r, slot_k))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let Some(cb_fn) = cb else {
        let who = rec
            .and_then(|r| get_prop(scope, r, "name"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{method}' on 'TrustedTypePolicy': Policy {who}'s TrustedTypePolicyOptions did not specify a '{method}' member."
            ),
        );
        return;
    };
    let inp: Local<v8::Value> = if args.get(0).is_null_or_undefined() {
        v8_str(scope, "").into()
    } else {
        let Some(s) = args.get(0).to_string(scope) else {
            return;
        };
        s.into()
    };
    let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(args.length().max(1) as usize);
    call_args.push(inp);
    for i in 1..args.length() {
        call_args.push(args.get(i));
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let Some(raw_out) = cb_fn.call(scope, undef, &call_args) else {
        return;
    };
    let out: Local<v8::Value> = if raw_out.is_null_or_undefined() {
        v8_str(scope, "").into()
    } else if raw_out.is_string() {
        raw_out
    } else {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{method}' on 'TrustedTypePolicy': Policy returned a non-string value."
            ),
        );
        return;
    };
    if let Some(trusted) = make_trusted_value(scope, global, kind, out) {
        rv.set(trusted.into());
    }
}

#[allow(clippy::too_many_arguments)]
fn def_method_if_missing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    oc: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    data: i32,
) {
    let ks = v8_str(scope, name);
    if proto.has_own_property(scope, ks.into()).unwrap_or(false) {
        return;
    }
    let dv: Local<v8::Value> = v8::Integer::new(scope, data).into();
    let f = mk_fn(scope, cb, name, len, dv);
    let _ = call_global(scope, global, "_markNative", &[f.into()]);
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "value", f.into());
    set_prop(scope, desc, "writable", tv.into());
    set_prop(scope, desc, "enumerable", tv.into());
    set_prop(scope, desc, "configurable", tv.into());
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), ks.into(), desc.into()],
    );
}

pub fn install_html_insert(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    fn proto_of<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        ctor: &str,
    ) -> Option<Local<'s, v8::Object>> {
        get_prop(sc, global, ctor)
            .filter(|v| v.is_function())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(sc, c, "prototype"))
            .and_then(|p| Local::<v8::Object>::try_from(p).ok())
    }

    let el_p = proto_of(scope, global, "Element");
    let cd_p = proto_of(scope, global, "CharacterData");
    let sr_p = proto_of(scope, global, "ShadowRoot");

    for (idx, &(name, _, _)) in SYNC_ENTRIES.iter().enumerate() {
        if let Some(p) = el_p {
            def_method_if_missing(
                scope,
                global,
                oc,
                p,
                name,
                1,
                cb_html_sync_insert,
                idx as i32,
            );
        }
        if let Some(p) = cd_p {
            if name.starts_with("before")
                || name.starts_with("after")
                || name.starts_with("replaceWith")
            {
                def_method_if_missing(
                    scope,
                    global,
                    oc,
                    p,
                    name,
                    1,
                    cb_html_sync_insert,
                    idx as i32,
                );
            }
        }
        if let Some(p) = sr_p {
            if name.starts_with("set") || name.starts_with("append") || name.starts_with("prepend")
            {
                def_method_if_missing(
                    scope,
                    global,
                    oc,
                    p,
                    name,
                    1,
                    cb_html_sync_insert,
                    idx as i32,
                );
            }
        }
    }

    if get_prop(scope, global, "WritableStream").is_some_and(|v| v.is_function()) {
        for (idx, &(name, _, _)) in STREAM_ENTRIES.iter().enumerate() {
            if let Some(p) = el_p {
                def_method_if_missing(
                    scope,
                    global,
                    oc,
                    p,
                    name,
                    0,
                    cb_html_stream_open,
                    idx as i32,
                );
            }
            if let Some(p) = cd_p {
                if name.contains("Before") || name.contains("After") || name.contains("Replace") {
                    def_method_if_missing(
                        scope,
                        global,
                        oc,
                        p,
                        name,
                        0,
                        cb_html_stream_open,
                        idx as i32,
                    );
                }
            }
            if let Some(p) = sr_p {
                if name.contains("HTML")
                    && !name.contains("Before")
                    && !name.contains("After")
                    && !name.contains("Replace")
                {
                    def_method_if_missing(
                        scope,
                        global,
                        oc,
                        p,
                        name,
                        0,
                        cb_html_stream_open,
                        idx as i32,
                    );
                }
            }
        }
        if let Some(p) = cd_p {
            for &name in CHARDATA_ORDER {
                let ks = v8_str(scope, name);
                if let Some(d) = call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[p.into(), ks.into()],
                )
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_prop(scope, d, "configurable").is_some_and(|v| v.boolean_value(scope)) {
                        let _ = p.delete(scope, ks.into());
                        let _ = call_method(
                            scope,
                            oc,
                            "defineProperty",
                            &[p.into(), ks.into(), d.into()],
                        );
                    }
                }
            }
        }
    }

    if let Some(doc_c) = get_prop(scope, global, "Document")
        .filter(|v| v.is_function())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !get_prop(scope, doc_c, "parseHTML").is_some_and(|v| v.is_function()) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let f = mk_fn(scope, cb_doc_parse_html, "parseHTML", 1, undef);
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", tv.into());
            set_prop(scope, desc, "configurable", tv.into());
            let ks = v8_str(scope, "parseHTML");
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[doc_c.into(), ks.into(), desc.into()],
            );
        }
    }

    if let Some(pp) = proto_of(scope, global, "TrustedTypePolicy") {
        for (kind, method, ctor_name) in [
            (0i32, "createHTML", "TrustedHTML"),
            (1, "createScript", "TrustedScript"),
            (2, "createScriptURL", "TrustedScriptURL"),
        ] {
            if !get_prop(scope, global, ctor_name).is_some_and(|v| v.is_function()) {
                continue;
            }
            let ks = v8_str(scope, method);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[pp.into(), ks.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                continue;
            };
            if !get_prop(scope, prev, "configurable").is_some_and(|v| v.boolean_value(scope)) {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let f = mk_fn(scope, cb_tt_create, method, 1, dv);
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[pp.into(), ks.into(), desc.into()],
            );
        }
    }

    // Wire `TrustedHTML`/`TrustedScript`/`TrustedScriptURL` prototype `toString` & `toJSON`.
    for (kind, ctor_name) in [
        (0i32, "TrustedHTML"),
        (1, "TrustedScript"),
        (2, "TrustedScriptURL"),
    ] {
        let Some(tp) = proto_of(scope, global, ctor_name) else {
            continue;
        };
        for mname in ["toString", "toJSON"] {
            let ks = v8_str(scope, mname);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[tp.into(), ks.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                continue;
            };
            if !get_prop(scope, prev, "configurable").is_some_and(|v| v.boolean_value(scope)) {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let f = mk_fn(scope, cb_tt_to_string, mname, 0, dv);
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[tp.into(), ks.into(), desc.into()],
            );
        }
    }

    // Wire `TrustedTypePolicyFactory.prototype` getters (`emptyHTML`, `emptyScript`,
    // `defaultPolicy`) and methods (`isHTML`, `isScript`, `isScriptURL`,
    // `getAttributeType`, `getPropertyType`, `getTypeMapping`).
    if let Some(fp) = proto_of(scope, global, "TrustedTypePolicyFactory") {
        for (kind, name) in [
            (10i32, "emptyHTML"),
            (11, "emptyScript"),
            (12, "defaultPolicy"),
        ] {
            let ks = v8_str(scope, name);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[fp.into(), ks.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                continue;
            };
            if !get_prop(scope, prev, "configurable").is_some_and(|v| v.boolean_value(scope)) {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let gname = format!("get {name}");
            let gf = mk_fn(scope, cb_tt_create, &gname, 0, dv);
            let _ = call_global(scope, global, "_markNative", &[gf.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "get", gf.into());
            set_prop(scope, desc, "set", v8::undefined(scope).into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[fp.into(), ks.into(), desc.into()],
            );
        }
        for (kind, name, arity) in [
            (13i32, "isHTML", 1),
            (14, "isScript", 1),
            (15, "isScriptURL", 1),
            (16, "getAttributeType", 2),
            (17, "getPropertyType", 2),
            (18, "getTypeMapping", 0),
        ] {
            let ks = v8_str(scope, name);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[fp.into(), ks.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                continue;
            };
            if !get_prop(scope, prev, "configurable").is_some_and(|v| v.boolean_value(scope)) {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let f = mk_fn(scope, cb_tt_create, name, arity, dv);
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[fp.into(), ks.into(), desc.into()],
            );
        }
    }
    super::csp_report_d2::install_csp_report(scope, global);
    super::trusted_types_sinks_d2::install_trusted_types_sinks(scope, global);
}
