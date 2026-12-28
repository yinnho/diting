//! Incremental HTML `document.open()` / `document.write()` / `document.close()`
//! parser & parser-blocking `<script>` scheduler for `<iframe>` subdocuments,
//! plus the shared HTML `<script>` boundary scanner used by main-document
//! `document.write()` (`domcore_doc_ops.rs`).

use v8::Local;

use super::iframe_html::parse_open_tag_attrs;
use super::iframe_runner::{
    begin_srcdoc_inflight, dispatch_script_event, end_srcdoc_inflight, eval_in_frame,
    finish_srcdoc_dcl, is_seq_live,
};
use super::iframe_scripts as isc;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_obj, idx_str, prop_arr, prop_bool, prop_i32, prop_obj,
    prop_str, set_prop_bool, set_prop_str, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

crate::webidl::core::v8_util::ext_refs!(=> cb_iframe_write_script_done,);

/// Result of scanning an HTML chunk for the next `<script>` element boundary.
pub(crate) enum ScriptSplit<'a> {
    Complete {
        before: &'a str,
        open_tag: &'a str,
        script_elem: &'a str,
        after: &'a str,
    },
    Unclosed {
        before: &'a str,
        partial: &'a str,
    },
    None(&'a str),
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn is_tag_delim(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'>' | b'/')
}

/// Scan `html` for the first HTML-namespace `<script ...>...</script>` element
/// outside HTML comments (`<!-- ... -->`) and foreign `<svg>...</svg>` subtrees
/// (splitting an SVG `<script>` out of its enclosing `<svg>` loses the SVG
/// element namespace and XLink attribute namespaces like `xlink:href`).
pub(crate) fn split_at_next_complete_script(html: &str) -> ScriptSplit<'_> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut svg_depth = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if i + 4 <= len && &bytes[i..i + 4] == b"<!--" {
            if let Some(rel) = html[i + 4..].find("-->") {
                i = i + 4 + rel + 3;
                continue;
            }
            return ScriptSplit::None(html);
        }
        if i + 4 <= len
            && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"svg")
            && (i + 4 == len || is_tag_delim(bytes[i + 4]))
        {
            if let Some(open_end) = find_tag_end(bytes, i + 4) {
                let self_closing = open_end > i + 1 && bytes[open_end - 1] == b'/';
                if !self_closing {
                    svg_depth += 1;
                }
                i = open_end + 1;
                continue;
            }
            return ScriptSplit::None(html);
        }
        if i + 5 <= len
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 5].eq_ignore_ascii_case(b"svg")
            && (i + 5 == len || is_tag_delim(bytes[i + 5]))
        {
            if let Some(close_end) = find_tag_end(bytes, i + 5) {
                svg_depth = svg_depth.saturating_sub(1);
                i = close_end + 1;
                continue;
            }
            return ScriptSplit::None(html);
        }
        if svg_depth == 0
            && i + 7 <= len
            && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"script")
            && (i + 7 == len || is_tag_delim(bytes[i + 7]))
        {
            let Some(open_end) = find_tag_end(bytes, i + 7) else {
                return ScriptSplit::Unclosed {
                    before: &html[..i],
                    partial: &html[i..],
                };
            };
            let mut j = open_end + 1;
            while j + 8 <= len {
                if bytes[j] == b'<'
                    && bytes[j + 1] == b'/'
                    && bytes[j + 2..j + 8].eq_ignore_ascii_case(b"script")
                    && (j + 8 == len || is_tag_delim(bytes[j + 8]))
                {
                    if let Some(close_end) = find_tag_end(bytes, j + 8) {
                        return ScriptSplit::Complete {
                            before: &html[..i],
                            open_tag: &html[i..=open_end],
                            script_elem: &html[i..=close_end],
                            after: &html[close_end + 1..],
                        };
                    }
                    return ScriptSplit::Unclosed {
                        before: &html[..i],
                        partial: &html[i..],
                    };
                }
                j += 1;
            }
            return ScriptSplit::Unclosed {
                before: &html[..i],
                partial: &html[i..],
            };
        }
        i += 1;
    }
    ScriptSplit::None(html)
}

/// Returns `true` iff `open_tag` (`<script ...>`) represents a parser-blocking
/// external classic script (has non-empty `src`, no `async`/`defer`/`nomodule`,
/// and empty or classic JavaScript `type`).
pub(crate) fn is_blocking_external_script_open_tag(open_tag: &str) -> bool {
    let attrs = parse_open_tag_attrs(open_tag, "script");
    let mut has_src = false;
    let mut has_async = false;
    let mut has_defer = false;
    let mut has_nomodule = false;
    let mut ty: Option<String> = None;
    for (k, v) in attrs {
        match k.as_str() {
            "src" => {
                if !v.trim().is_empty() {
                    has_src = true;
                }
            }
            "async" => has_async = true,
            "defer" => has_defer = true,
            "nomodule" => has_nomodule = true,
            "type" => ty = Some(v),
            _ => {}
        }
    }
    if !has_src || has_async || has_defer || has_nomodule {
        return false;
    }
    if let Some(raw_ty) = ty {
        let trimmed = raw_ty.trim();
        if !trimmed.is_empty() {
            if trimmed.contains(';') {
                return false;
            }
            return diting_runtime::modules::is_javascript_mime_essence(trimmed);
        }
    }
    true
}

fn node_allowed_in_iframe_head(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
) -> bool {
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    match nt {
        8 => true,
        3 => prop_str(scope, node, "textContent").is_none_or(|s| {
            s.bytes()
                .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C'))
        }),
        1 => prop_str(scope, node, "tagName").is_some_and(|t| {
            matches!(
                t.to_ascii_uppercase().as_str(),
                "BASE"
                    | "BASEFONT"
                    | "BGSOUND"
                    | "LINK"
                    | "META"
                    | "NOFRAMES"
                    | "NOSCRIPT"
                    | "SCRIPT"
                    | "STYLE"
                    | "TEMPLATE"
                    | "TITLE"
            )
        }),
        _ => false,
    }
}

/// Initialize an `_IframeDocument` for incremental `document.open()` writes.
pub(crate) fn iframe_doc_open_init(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    if let Some(old_root) = prop_obj(scope, doc, "_root") {
        crate::dom_wrapper::set_iframe_doc_root_flag(scope, old_root, false);
    }
    let nl = v8::null(scope);
    set_prop(scope, doc, "_doctype", nl.into());
    set_prop_str(scope, doc, "_compatMode", "BackCompat");
    set_prop_str(scope, doc, "_readyState", "loading");
    // HTML §8.4.4 step 12: `document.open()` clears `is initial about:blank`.
    set_prop_bool(scope, doc, "_isInitialAboutBlank", false);
    set_prop_bool(scope, doc, "_writeOpen", true);
    set_prop_bool(scope, doc, "_writeClosed", false);
    set_prop_bool(scope, doc, "_writeBlocking", false);
    set_prop_bool(scope, doc, "_writeInBody", false);
    set_prop_str(scope, doc, "_writeTail", "");
    set_prop_str(scope, doc, "_writePartial", "");
    set_prop_str(scope, doc, "_writeBuf", "");
    let empty_arr = v8::Array::new(scope, 0);
    set_prop(scope, doc, "_pendingWrittenScripts", empty_arr.into());

    let Some(main_doc) = prop_obj(scope, global, "document") else {
        return;
    };
    let t_html = v8_str(scope, "html");
    let t_head = v8_str(scope, "head");
    let t_body = v8_str(scope, "body");
    if let (Some(root), Some(head), Some(body)) = (
        call_method(scope, main_doc, "createElement", &[t_html.into()]).and_then(as_obj),
        call_method(scope, main_doc, "createElement", &[t_head.into()]).and_then(as_obj),
        call_method(scope, main_doc, "createElement", &[t_body.into()]).and_then(as_obj),
    ) {
        crate::webidl::core::v8_util::owner_doc_set(scope, global, root.into(), doc.into());
        crate::webidl::core::v8_util::owner_doc_set(scope, global, head.into(), doc.into());
        crate::webidl::core::v8_util::owner_doc_set(scope, global, body.into(), doc.into());
        set_prop(scope, doc, "_root", root.into());
        set_prop(scope, doc, "_head", head.into());
        set_prop(scope, doc, "_body", body.into());
        let _ = call_method(scope, root, "appendChild", &[head.into()]);
        let _ = call_method(scope, root, "appendChild", &[body.into()]);
        crate::dom_wrapper::set_iframe_doc_root_flag(scope, root, true);
        set_prop(scope, root, "_ownerDoc", doc.into());
        let rid = super::iframe_proto::doc_realm_id(scope, doc);
        if rid != 0 {
            let top_g =
                super::iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
            for el in [root, head, body] {
                if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0) {
                    crate::dom_wrapper::record_node_creation_realm(scope, nid, rid);
                }
                super::iframe_proto::reproto_host_obj_to_realm(scope, top_g, rid, el);
            }
        }
        crate::webidl::dom::domcore_node::raise_foreign_doc_state(
            scope,
            global,
            crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED,
        );
    }
}

/// Strip structural `<!doctype>`, `<html>`, `<head>`, `<body>` wrapper tags
/// while applying their attributes/doctype/in-body state to `doc`, and return
/// the inner fragment markup to insert into `_head` / `_body`.
fn strip_structural_tags(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    raw: &str,
) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            out.push_str(&raw[start..i]);
            continue;
        }
        if i + 4 <= len && &bytes[i..i + 4] == b"<!--" {
            let end = raw[i + 4..].find("-->").map_or(len, |r| i + 4 + r + 3);
            out.push_str(&raw[i..end]);
            i = end;
            continue;
        }
        let Some(tag_end) = find_tag_end(bytes, i + 1) else {
            out.push_str(&raw[i..]);
            break;
        };
        let tag_slice = &raw[i..=tag_end];
        let inner = raw[i + 1..tag_end].trim_start();
        if inner.len() >= 8 && inner.as_bytes()[..8].eq_ignore_ascii_case(b"!doctype") {
            let name = inner[8..]
                .split_ascii_whitespace()
                .next()
                .unwrap_or("html")
                .to_ascii_lowercase();
            let nv = v8_str(scope, &name);
            let emp = v8_str(scope, "");
            if let Some(nid_i) =
                crate::dom_direct::with_dom_tree_ref(scope, |d| d.create_doctype(&name, "", ""))
                && let Some(dt) = crate::webidl::dom::dom_wrap_sel::mint_doctype(
                    scope,
                    global,
                    nid_i,
                    nv.into(),
                    emp.into(),
                    emp.into(),
                )
            {
                crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, dt);
                crate::webidl::core::v8_util::owner_doc_set(scope, global, dt.into(), doc.into());
                let rid = super::iframe_proto::doc_realm_id(scope, doc);
                if rid != 0 {
                    crate::dom_wrapper::record_node_creation_realm(scope, nid_i, rid);
                    let top_g = super::iframe_context::top_global_for_child_global(scope, global)
                        .unwrap_or(global);
                    super::iframe_proto::reproto_host_obj_to_realm(scope, top_g, rid, dt);
                }
                set_prop(scope, doc, "_doctype", dt.into());
                set_prop_str(scope, doc, "_compatMode", "CSS1Compat");
            }
            i = tag_end + 1;
            continue;
        }
        let is_close = inner.starts_with('/');
        let name_start = if is_close { 1 } else { 0 };
        let name_end = inner[name_start..]
            .find(|c: char| !c.is_ascii_alphanumeric())
            .map_or(inner.len(), |p| name_start + p);
        let tag_name = &inner[name_start..name_end];
        if tag_name.eq_ignore_ascii_case("html") {
            if !is_close && let Some(root) = prop_obj(scope, doc, "_root") {
                for (k, v) in parse_open_tag_attrs(tag_slice, "html") {
                    let kv = v8_str(scope, &k);
                    let vv = v8_str(scope, &v);
                    let _ = call_method(scope, root, "setAttribute", &[kv.into(), vv.into()]);
                }
            }
            i = tag_end + 1;
            continue;
        }
        if tag_name.eq_ignore_ascii_case("head") {
            if is_close {
                set_prop_bool(scope, doc, "_writeInBody", true);
            }
            i = tag_end + 1;
            continue;
        }
        if tag_name.eq_ignore_ascii_case("body") {
            if !is_close {
                set_prop_bool(scope, doc, "_writeInBody", true);
                if let Some(body) = prop_obj(scope, doc, "_body") {
                    for (k, v) in parse_open_tag_attrs(tag_slice, "body") {
                        let kv = v8_str(scope, &k);
                        let vv = v8_str(scope, &v);
                        let _ = call_method(scope, body, "setAttribute", &[kv.into(), vv.into()]);
                    }
                }
            }
            i = tag_end + 1;
            continue;
        }
        out.push_str(tag_slice);
        i = tag_end + 1;
    }
    out
}

fn insert_iframe_write_markup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    raw: &str,
) {
    if raw.is_empty() {
        return;
    }
    let frag = strip_structural_tags(scope, global, doc, raw);
    if frag.is_empty() {
        return;
    }
    let (Some(main_doc), Some(head), Some(body)) = (
        prop_obj(scope, global, "document"),
        prop_obj(scope, doc, "_head"),
        prop_obj(scope, doc, "_body"),
    ) else {
        return;
    };
    let t_div = v8_str(scope, "div");
    let Some(tmp) = call_method(scope, main_doc, "createElement", &[t_div.into()]).and_then(as_obj)
    else {
        return;
    };
    let prev_in_dw = get_prop(scope, doc, "_inDocumentWrite")
        .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    set_prop_bool(scope, doc, "_inDocumentWrite", true);
    let fs = v8_str(scope, &frag);
    crate::webidl::dom::domcore_elem::set_element_inner_html_native(scope, global, tmp, fs);
    let rid = super::iframe_proto::doc_realm_id(scope, doc);
    if rid != 0
        && let Some(tmp_nid) = crate::dom_wrapper::dom_node_nid(scope, tmp).filter(|&n| n >= 0)
    {
        crate::dom_wrapper::stamp_subtree_creation_realm(scope, tmp_nid, rid, false);
    }
    let mut in_body = prop_bool(scope, doc, "_writeInBody");
    let mut guard = 0;
    while guard < 2048 {
        guard += 1;
        let Some(child) = get_prop(scope, tmp, "firstChild").filter(|v| !v.is_null_or_undefined())
        else {
            break;
        };
        let to_head =
            !in_body && as_obj(child).is_some_and(|co| node_allowed_in_iframe_head(scope, co));
        if !to_head {
            in_body = true;
            set_prop_bool(scope, doc, "_writeInBody", true);
        }
        let target = if to_head { head } else { body };
        let _ = call_method(scope, target, "appendChild", &[child]);
        crate::webidl::core::v8_util::owner_doc_set(scope, global, child, doc.into());
    }
    set_prop(scope, doc, "_inDocumentWrite", prev_in_dw);
}

fn insert_iframe_written_script<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    script_html: &str,
) -> Option<Local<'s, v8::Object>> {
    let (Some(main_doc), Some(head), Some(body)) = (
        prop_obj(scope, global, "document"),
        prop_obj(scope, doc, "_head"),
        prop_obj(scope, doc, "_body"),
    ) else {
        return None;
    };
    let t_div = v8_str(scope, "div");
    let tmp = call_method(scope, main_doc, "createElement", &[t_div.into()]).and_then(as_obj)?;
    let prev_in_dw = get_prop(scope, doc, "_inDocumentWrite")
        .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    set_prop_bool(scope, doc, "_inDocumentWrite", true);
    let ss = v8_str(scope, script_html);
    crate::webidl::dom::domcore_elem::set_element_inner_html_native(scope, global, tmp, ss);
    let rid = super::iframe_proto::doc_realm_id(scope, doc);
    if rid != 0
        && let Some(tmp_nid) = crate::dom_wrapper::dom_node_nid(scope, tmp).filter(|&n| n >= 0)
    {
        crate::dom_wrapper::stamp_subtree_creation_realm(scope, tmp_nid, rid, false);
    }
    let target = if prop_bool(scope, doc, "_writeInBody") {
        body
    } else {
        head
    };
    let mut script_out = None;
    let mut guard = 0;
    while guard < 16 {
        guard += 1;
        let Some(child) = get_prop(scope, tmp, "firstChild").filter(|v| !v.is_null_or_undefined())
        else {
            break;
        };
        let _ = call_method(scope, target, "appendChild", &[child]);
        crate::webidl::core::v8_util::owner_doc_set(scope, global, child, doc.into());
        if script_out.is_none()
            && let Some(co) = as_obj(child)
            && prop_str(scope, co, "tagName").is_some_and(|t| t.eq_ignore_ascii_case("script"))
        {
            script_out = Some(co);
        }
    }
    set_prop(scope, doc, "_inDocumentWrite", prev_in_dw);
    script_out
}

fn push_pending_written_script(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    s_el: Local<'_, v8::Object>,
) {
    let pend = match prop_arr(scope, doc, "_pendingWrittenScripts") {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, doc, "_pendingWrittenScripts", a.into());
            a
        }
    };
    let idx = pend.length();
    pend.set_index(scope, idx, s_el.into());
}

#[allow(clippy::too_many_arguments)] // Passes V8 scope, iframe realm handles, script element, and resolved URL inputs
fn fetch_blocking_iframe_written_script(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    s_el: Local<'_, v8::Object>,
    raw_src: &str,
    base: &str,
) -> bool {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return false;
    };
    let abs_s = super::iframe_runner::resolve_iframe_module_url(raw_src, base);
    let orig_s = url::Url::parse(base)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let av = v8_str(scope, &abs_s);
    let m = v8_str(scope, "GET");
    let h = v8_str(scope, "{}");
    let b = v8_str(scope, "");
    let ov = v8_str(scope, &orig_s);
    let mode = v8_str(scope, "no-cors");
    let cred = v8_str(scope, "include");
    let refp = v8_str(scope, "\0about:client");
    let Some(fetch_p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            av.into(),
            m.into(),
            h.into(),
            b.into(),
            ov.into(),
            mode.into(),
            cred.into(),
            refp.into(),
        ],
    )
    .and_then(as_obj) else {
        return false;
    };
    let guard = begin_srcdoc_inflight(scope, global);
    let on_ok = mk_write_script_cb(scope, false, doc, el, win, seq, s_el, &abs_s, guard);
    let on_err = mk_write_script_cb(scope, true, doc, el, win, seq, s_el, &abs_s, guard);
    call_method(scope, fetch_p, "then", &[on_ok.into(), on_err.into()]).is_some()
}

#[allow(clippy::too_many_arguments)]
fn mk_write_script_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    is_err: bool,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    s_el: Local<'_, v8::Object>,
    abs_s: &str,
    guard: Local<'_, v8::Array>,
) -> Local<'s, v8::Function> {
    let ctx = v8::Array::new(scope, 8);
    let ev = v8::Boolean::new(scope, is_err);
    let uv = v8_str(scope, abs_s);
    ctx.set_index(scope, 0, ev.into());
    ctx.set_index(scope, 1, doc.into());
    ctx.set_index(scope, 2, el.into());
    ctx.set_index(scope, 3, win.into());
    ctx.set_index(scope, 4, seq);
    ctx.set_index(scope, 5, s_el.into());
    ctx.set_index(scope, 6, uv.into());
    ctx.set_index(scope, 7, guard.into());
    mk_fn(scope, cb_iframe_write_script_done, "", 1, ctx.into())
}

/// Incrementally parse `html` into an opened `_IframeDocument`, running inline
/// `<script>`s synchronously and pausing on external parser-blocking `<script src>`.
pub(crate) fn drain_iframe_write_html(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    html: &str,
) {
    let mut remaining = html;
    let k_src = v8_str(scope, "src");
    let k_async = v8_str(scope, "async");
    let k_defer = v8_str(scope, "defer");
    let mut steps = 0usize;
    while !remaining.is_empty() && steps < 512 {
        steps += 1;
        match split_at_next_complete_script(remaining) {
            ScriptSplit::None(rest) => {
                insert_iframe_write_markup(scope, global, doc, rest);
                break;
            }
            ScriptSplit::Unclosed { before, partial } => {
                insert_iframe_write_markup(scope, global, doc, before);
                set_prop_str(scope, doc, "_writePartial", partial);
                break;
            }
            ScriptSplit::Complete {
                before,
                open_tag: _,
                script_elem,
                after,
            } => {
                insert_iframe_write_markup(scope, global, doc, before);
                let Some(s_el) = insert_iframe_written_script(scope, global, doc, script_elem)
                else {
                    remaining = after;
                    continue;
                };
                let base = isc::iframe_doc_base_url(scope, global, doc);
                let Some(is_mod) = isc::classify_iframe_script(scope, global, doc, s_el, &base)
                else {
                    remaining = after;
                    continue;
                };
                let src_attr = call_method(scope, s_el, "getAttribute", &[k_src.into()])
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope));
                let has_async = call_method(scope, s_el, "hasAttribute", &[k_async.into()])
                    .is_some_and(|v| v.boolean_value(scope));
                let has_defer = call_method(scope, s_el, "hasAttribute", &[k_defer.into()])
                    .is_some_and(|v| v.boolean_value(scope));
                let el = prop_obj(scope, doc, "_iframeEl");
                let win = el.and_then(|e| prop_obj(scope, e, "_iframeWin"));
                let seq = el
                    .and_then(|e| get_prop(scope, e, "_iframeLoadSeq"))
                    .unwrap_or_else(|| v8::undefined(scope).into());

                if !is_mod && src_attr.is_none() {
                    set_prop_bool(scope, s_el, "_ditingIframeScriptStarted", true);
                    isc::stamp_script_prep_doc(scope, global, s_el, Some(doc));
                    if let (Some(e), Some(w)) = (el, win) {
                        let outer_tail = prop_str(scope, doc, "_writeTail").unwrap_or_default();
                        set_prop_str(scope, doc, "_writeTail", "");
                        let code = prop_str(scope, s_el, "textContent").unwrap_or_default();
                        eval_in_frame(scope, global, e, doc, w, seq, s_el.into(), &code, None);
                        if prop_bool(scope, doc, "_writeBlocking") {
                            let cur_tail = prop_str(scope, doc, "_writeTail").unwrap_or_default();
                            set_prop_str(
                                scope,
                                doc,
                                "_writeTail",
                                &format!("{cur_tail}{after}{outer_tail}"),
                            );
                            return;
                        }
                        if !outer_tail.is_empty() {
                            let cur_tail = prop_str(scope, doc, "_writeTail").unwrap_or_default();
                            set_prop_str(
                                scope,
                                doc,
                                "_writeTail",
                                &format!("{cur_tail}{outer_tail}"),
                            );
                        }
                    }
                    remaining = after;
                    continue;
                }

                if !is_mod && !has_async && !has_defer {
                    if let (Some(raw_src), Some(e), Some(w)) = (src_attr.as_deref(), el, win) {
                        set_prop_bool(scope, s_el, "_ditingIframeScriptStarted", true);
                        isc::stamp_script_prep_doc(scope, global, s_el, Some(doc));
                        let prev_tail = prop_str(scope, doc, "_writeTail").unwrap_or_default();
                        set_prop_str(scope, doc, "_writeTail", &format!("{after}{prev_tail}"));
                        set_prop_bool(scope, doc, "_writeBlocking", true);
                        if fetch_blocking_iframe_written_script(
                            scope, global, doc, e, w, seq, s_el, raw_src, &base,
                        ) {
                            return;
                        }
                        set_prop_bool(scope, doc, "_writeBlocking", false);
                        dispatch_script_event(scope, global, s_el, "error");
                        set_prop_str(scope, doc, "_writeTail", &prev_tail);
                    }
                    remaining = after;
                    continue;
                }

                if is_mod || has_defer {
                    push_pending_written_script(scope, doc, s_el);
                } else {
                    isc::prepare_iframe_dynamic_script(scope, global, s_el);
                }
                remaining = after;
            }
        }
    }
    super::iframe_runner::boot_iframe_parser_images(scope, global, doc);
}

/// Entry point for `_IframeDocument.prototype.write()` while `_writeOpen` is true.
pub(crate) fn iframe_doc_write_open(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    chunk: &str,
) {
    if prop_bool(scope, doc, "_writeBlocking") {
        let prev = prop_str(scope, doc, "_writeTail").unwrap_or_default();
        set_prop_str(scope, doc, "_writeTail", &format!("{prev}{chunk}"));
        return;
    }
    let partial = prop_str(scope, doc, "_writePartial").unwrap_or_default();
    if partial.is_empty() {
        drain_iframe_write_html(scope, global, doc, chunk);
    } else {
        set_prop_str(scope, doc, "_writePartial", "");
        let combined = format!("{partial}{chunk}");
        drain_iframe_write_html(scope, global, doc, &combined);
    }
}

/// Entry point for `_IframeDocument.prototype.close()`.
pub(crate) fn iframe_doc_close_finish(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    let was_open = prop_bool(scope, doc, "_writeOpen");
    set_prop_bool(scope, doc, "_writeOpen", false);
    set_prop_bool(scope, doc, "_writeClosed", true);
    if !was_open {
        return;
    }
    if prop_bool(scope, doc, "_writeBlocking") {
        return;
    }
    let partial = prop_str(scope, doc, "_writePartial").unwrap_or_default();
    if !partial.is_empty() {
        set_prop_str(scope, doc, "_writePartial", "");
        insert_iframe_write_markup(scope, global, doc, &partial);
    }
    if prop_arr(scope, doc, "_pendingWrittenScripts").is_some_and(|a| a.length() > 0)
        && let Some(el) = prop_obj(scope, doc, "_iframeEl")
    {
        let seq =
            get_prop(scope, el, "_iframeLoadSeq").unwrap_or_else(|| v8::undefined(scope).into());
        let _ = call_global(scope, global, "_runSrcdocScripts", &[el.into(), seq]);
        return;
    }
    super::iframe_runner::boot_iframe_parser_images(scope, global, doc);
    boot_iframe_written_nested_frames(scope, global, doc);
    set_prop_str(scope, doc, "_readyState", "complete");
}

fn boot_iframe_written_nested_frames(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    let Some(root) = prop_obj(scope, doc, "_root") else {
        return;
    };
    let Some(win) = prop_obj(scope, doc, "_win").or_else(|| {
        prop_obj(scope, doc, "_iframeEl").and_then(|el| prop_obj(scope, el, "_iframeWin"))
    }) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let sel = v8_str(tc, "iframe,frame");
    let Some(list) = call_method(tc, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    };
    let len = crate::webidl::core::v8_util::prop_u32(tc, list, "length").unwrap_or(0);
    let sk_srcdoc = v8_str(tc, "srcdoc");
    let sk_src = v8_str(tc, "src");
    for i in 0..len {
        let Some(nf) = idx_obj(tc, list, i) else {
            continue;
        };
        if prop_bool(tc, nf, "_iframeRegistered") {
            continue;
        }
        crate::webidl::core::v8_util::owner_doc_set(tc, global, nf.into(), doc.into());
        let _ = call_global(tc, global, "_registerIframe", &[nf.into(), win.into()]);
        if call_method(tc, nf, "hasAttribute", &[sk_srcdoc.into()])
            .is_some_and(|v| v.boolean_value(tc))
        {
            let sd_u = v8_str(tc, "about:srcdoc");
            let _ = crate::webidl::core::v8_util::priv_call(
                tc,
                global,
                b"diting#g:loadIframeSrc",
                &[nf.into(), sd_u.into()],
            );
        } else if let Some(src_v) = call_method(tc, nf, "getAttribute", &[sk_src.into()])
            .filter(|v| v.is_string() && v.boolean_value(tc))
        {
            let _ = crate::webidl::core::v8_util::priv_call(
                tc,
                global,
                b"diting#g:loadIframeSrc",
                &[nf.into(), src_v],
            );
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

webidl_cb!(fn cb_iframe_write_script_done(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let is_err = idx_bool(scope, ctx, 0);
    let doc = idx_obj(scope, ctx, 1)?;
    let el = idx_obj(scope, ctx, 2)?;
    let win = idx_obj(scope, ctx, 3)?;
    let seq = ctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let s_el = idx_obj(scope, ctx, 5)?;
    let abs_url = idx_str(scope, ctx, 6).unwrap_or_default();
    let guard = idx_arr(scope, ctx, 7);

    if !is_seq_live(scope, el, seq) {
        end_srcdoc_inflight(scope, global, guard);
        return None;
    }

    let outer_tail = prop_str(scope, doc, "_writeTail").unwrap_or_default();
    set_prop_str(scope, doc, "_writeTail", "");
    set_prop_bool(scope, doc, "_writeBlocking", false);

    let fetched = if is_err {
        None
    } else {
        crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0)).and_then(|p| {
            let st = prop_i32(scope, p, "status").unwrap_or(0);
            if (200..=299).contains(&st) {
                let body = prop_str(scope, p, "body")?;
                let final_u = prop_str(scope, p, "url")
                    .filter(|u| !u.is_empty())
                    .unwrap_or_else(|| abs_url.clone());
                Some((body, final_u))
            } else {
                None
            }
        })
    };

    if !isc::is_script_moved_from_prep_doc(scope, global, s_el, Some(doc)) {
        if let Some((body, final_u)) = fetched {
            let post_wa = eval_in_frame(
                scope,
                global,
                el,
                doc,
                win,
                seq,
                s_el.into(),
                &body,
                Some(&final_u),
            );
            let prev_wa = get_prop(scope, doc, "_writeAnchor")
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, doc, "_writeAnchor", post_wa.unwrap_or_else(|| s_el.into()));
            dispatch_script_event(scope, global, s_el, "load");
            set_prop(scope, doc, "_writeAnchor", prev_wa);
        } else {
            let prev_wa = get_prop(scope, doc, "_writeAnchor")
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, doc, "_writeAnchor", s_el.into());
            dispatch_script_event(scope, global, s_el, "error");
            set_prop(scope, doc, "_writeAnchor", prev_wa);
        }
    }

    if prop_bool(scope, doc, "_writeBlocking") {
        let cur_tail = prop_str(scope, doc, "_writeTail").unwrap_or_default();
        set_prop_str(scope, doc, "_writeTail", &format!("{cur_tail}{outer_tail}"));
        end_srcdoc_inflight(scope, global, guard);
        return None;
    }

    if !outer_tail.is_empty() {
        drain_iframe_write_html(scope, global, doc, &outer_tail);
    }

    if !prop_bool(scope, doc, "_writeBlocking") && prop_bool(scope, doc, "_writeClosed") {
        let partial = prop_str(scope, doc, "_writePartial").unwrap_or_default();
        if !partial.is_empty() {
            set_prop_str(scope, doc, "_writePartial", "");
            insert_iframe_write_markup(scope, global, doc, &partial);
        }
        if prop_arr(scope, doc, "_pendingWrittenScripts").is_some_and(|a| a.length() > 0) {
            end_srcdoc_inflight(scope, global, guard);
            let _ = call_global(scope, global, "_runSrcdocScripts", &[el.into(), seq]);
            return None;
        }
        finish_srcdoc_dcl(scope, global, el, seq, guard);
        return None;
    }

    end_srcdoc_inflight(scope, global, guard);
});
