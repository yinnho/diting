//! Native `Document` dynamic markup insertion (`write`, `writeln`,
//! `open`, `close`), `hasFocus`, `execCommand`, Storage Access API,
//! `importNode`/`adoptNode`, `elementFromPoint`/`elementsFromPoint`, and
//! `createAttribute`/`createAttributeNS`.

use crate::webidl::core::v8_util::{
    as_arr, as_obj, priv_call, priv_get, priv_get_i32, priv_set, priv_set_i32, prop_bool, prop_f64,
    prop_fn, prop_i32, prop_obj, prop_str, set_prop_str, webidl_cb,
};

fn priv_get_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<String> {
    priv_get(scope, obj, key)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}
use v8::{FunctionCallbackArguments, Local, Name};

use super::domcore_node::{nid_val, wrap_node};
use crate::layout_host::with_layout_host_ref;
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::html::htmlelem_core::def_own_hidden;
use crate::webidl::svg::svg_values::{svg_dmth, svg_throw_dom};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_doc_write, cb_doc_writeln, cb_doc_open, cb_doc_close, cb_doc_has_focus,
    cb_doc_exec_command, cb_doc_storage_access, cb_doc_import_node, cb_doc_adopt_node,
    cb_doc_elem_from_point, cb_doc_elems_from_point, cb_doc_create_attr, cb_doc_create_attr_ns,
);

// ---------- write / writeln / open / close / execCommand / misc -------------

fn join_write_args(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
    sink_name: &str,
) -> Option<String> {
    let mut out = String::new();
    for i in 0..args.length() {
        let (s, _) = crate::webidl::security::trusted_types::get_trusted_type_compliant_string(
            scope,
            global,
            0,
            args.get(i),
            sink_name,
        )?;
        out.push_str(&s.to_rust_string_lossy(scope));
    }
    Some(out)
}

fn is_head_element(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("HEAD"))
}

/// HTML5 §13.2.6.4.4 ("in head"): metadata elements, comments, and ASCII
/// whitespace stay inside `<head>`; any other element or non-whitespace text
/// closes `<head>` and enters `<body>`.
fn node_allowed_in_head(scope: &mut v8::PinScope<'_, '_>, node: Local<v8::Object>) -> bool {
    let ntype = prop_i32(scope, node, "nodeType").unwrap_or(0);
    match ntype {
        8 => true,
        3 => get_prop(scope, node, "textContent")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| {
                s.to_rust_string_lossy(scope)
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c'))
            }),
        1 => get_prop(scope, node, "tagName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| {
                matches!(
                    s.to_rust_string_lossy(scope).to_ascii_uppercase().as_str(),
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

fn mark_detached_doc_scripts_started(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
) {
    let mut scripts: Vec<Local<v8::Object>> = Vec::new();
    if prop_str(scope, node, "tagName").is_some_and(|t| t.eq_ignore_ascii_case("script")) {
        scripts.push(node);
    } else if get_prop(scope, node, "querySelectorAll").is_some_and(|v| v.is_function()) {
        let sel = v8_str(scope, "script");
        if let Some(found) =
            call_method(scope, node, "querySelectorAll", &[sel.into()]).and_then(as_obj)
        {
            let flen = get_prop(scope, found, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..flen {
                if let Some(s) = found.get_index(scope, i).and_then(as_obj) {
                    scripts.push(s);
                }
            }
        }
    }
    for s in scripts {
        let tv = v8::Boolean::new(scope, true);
        def_own_hidden(scope, s, "_ditingScriptStarted", tv.into());
        if let Some(nid_i) = super::domcore_node::nid_i32(scope, s) {
            let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                c.mark_script_started(dom, nid_i)
            });
        }
    }
}

/// HTML §8.4.3 `document.write()` targeting a detached document without a
/// browsing context (`createHTMLDocument()`): inserts markup into that
/// document's `<head>`/`<body>` and marks all parsed `<script>` elements as
/// already started so moving them into an active document never executes them.
fn write_to_detached_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    html: &str,
) {
    if !prop_bool(scope, doc, "_writeStreamOpen") {
        let _ = call_method(scope, doc, "open", &[]);
    }
    let (Some(head), Some(body)) = (prop_obj(scope, doc, "head"), prop_obj(scope, doc, "body"))
    else {
        return;
    };
    let t_div = v8_str(scope, "div");
    let Some(tmp) = call_method(scope, doc, "createElement", &[t_div.into()]).and_then(as_obj)
    else {
        return;
    };
    let hs = v8_str(scope, html);
    if prop_bool(scope, doc, "_allowDeclarativeShadowRoots") {
        super::domcore_elem::set_element_inner_html_allow_dsd(scope, global, tmp, hs);
    } else {
        super::domcore_elem::set_element_inner_html_native(scope, global, tmp, hs);
    }
    let mut body_has_children =
        get_prop(scope, body, "firstChild").is_some_and(|v| !v.is_null_or_undefined());
    let mut guard = 0;
    while guard < 1024 {
        guard += 1;
        let Some(child) = get_prop(scope, tmp, "firstChild").filter(|v| !v.is_null_or_undefined())
        else {
            break;
        };
        let to_head =
            !body_has_children && as_obj(child).is_some_and(|co| node_allowed_in_head(scope, co));
        if !to_head {
            body_has_children = true;
        }
        if let Some(co) = as_obj(child) {
            mark_detached_doc_scripts_started(scope, co);
        }
        let target = if to_head { head } else { body };
        let _ = call_method(scope, target, "appendChild", &[child]);
    }
}

/// Find the byte offset immediately after the first complete `<script>...</script>`
/// tag in `html` when `html` has trailing content after it or starts a blocking
/// external script, so `DocumentWriteStream` pauses right after a blocking
/// external `</script>` instead of parsing trailing markup/scripts prematurely.
fn find_first_script_split(html: &str) -> Option<usize> {
    use crate::webidl::iframe::iframe_write::{
        ScriptSplit, is_blocking_external_script_open_tag, split_at_next_complete_script,
    };
    match split_at_next_complete_script(html) {
        ScriptSplit::Complete {
            before,
            open_tag,
            script_elem,
            after,
        } => {
            let end = before.len() + script_elem.len();
            if is_blocking_external_script_open_tag(open_tag) || !after.is_empty() {
                if after.is_empty() { None } else { Some(end) }
            } else {
                None
            }
        }
        ScriptSplit::Unclosed { .. } | ScriptSplit::None(_) => None,
    }
}

/// Called right before executing a fetched parser-inserted external script.
/// If it is the active write-blocking script, clears the block and returns any
/// buffered trailing `document.write()` HTML to resume after its `load`/`error`.
pub(crate) fn on_write_blocking_script_begin_exec(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script_nid: i32,
) -> Option<String> {
    if script_nid <= 0
        || priv_get_i32(scope, global, b"diting#g:writeBlockingScript") != Some(script_nid)
    {
        return None;
    }
    priv_set_i32(scope, global, b"diting#g:writeBlockingScript", 0);
    let tail = priv_get_str(scope, global, b"diting#g:writePendingHtml").unwrap_or_default();
    let empty = v8_str(scope, "");
    priv_set(scope, global, b"diting#g:writePendingHtml", empty.into());
    Some(tail)
}

/// Called immediately after a write-blocking external script finishes executing
/// and its `load`/`error` event has been dispatched.
pub(crate) fn on_write_blocking_script_after_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script_nid: i32,
    outer_tail: String,
) {
    if outer_tail.is_empty() {
        return;
    }
    if priv_get_i32(scope, global, b"diting#g:writeBlockingScript").unwrap_or(0) != 0 {
        let cur = priv_get_str(scope, global, b"diting#g:writePendingHtml").unwrap_or_default();
        let next = v8_str(scope, &format!("{cur}{outer_tail}"));
        priv_set(scope, global, b"diting#g:writePendingHtml", next.into());
        return;
    }
    let Some(main_doc) = prop_obj(scope, global, "document") else {
        return;
    };
    let prev_anchor = priv_get_i32(scope, global, b"diting#g:parserWriteAnchor").unwrap_or(0);
    priv_set_i32(scope, global, b"diting#g:parserWriteAnchor", script_nid);
    write_main_doc_html(scope, global, main_doc, &outer_tail);
    priv_set_i32(scope, global, b"diting#g:parserWriteAnchor", prev_anchor);
}

fn write_main_doc_html_chunk(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    body: Local<'_, v8::Object>,
    html: &str,
) {
    let placements =
        with_layout_host_ref(scope, |h| h.document_write(Some(html))).unwrap_or_default();

    let script_nid_i = {
        let cs = crate::document::current_script_nid(scope);
        if cs != 0 {
            cs
        } else {
            priv_get_i32(scope, global, b"diting#g:parserWriteAnchor").unwrap_or(0)
        }
    };
    let script_nid = script_nid_i as f64;
    let mut after_opt: Option<Local<v8::Object>> = None;
    if script_nid_i != 0 {
        let same_scr = prop_f64(scope, this, "_writeAnchorScript").is_some_and(|n| n == script_nid);
        let anchor_nid = if same_scr {
            get_prop(scope, this, "_writeAnchorNid")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(script_nid)
        } else {
            script_nid
        };
        let anv = v8::Number::new(scope, anchor_nid);
        if let Some(ao) = as_obj(wrap_node(scope, global, anv.into()))
            && prop_bool(scope, ao, "parentNode")
            && prop_bool(scope, ao, "isConnected")
        {
            after_opt = Some(ao);
        }
        if after_opt.is_none() && anchor_nid != script_nid {
            let snv = v8::Number::new(scope, script_nid);
            if let Some(so) = as_obj(wrap_node(scope, global, snv.into()))
                && prop_bool(scope, so, "parentNode")
                && prop_bool(scope, so, "isConnected")
            {
                after_opt = Some(so);
            }
        }
    }

    for pl in placements {
        let (p_nid, n_nid, flags) = (pl.parent, pl.node, pl.flags);
        let nnv = v8::Integer::new(scope, n_nid);
        let node_v = wrap_node(scope, global, nnv.into());
        let Some(node_o) = as_obj(node_v) else {
            continue;
        };
        if !node_v.boolean_value(scope) {
            continue;
        }
        if flags == 2 {
            let f_v = v8::Boolean::new(scope, false);
            let t_v = v8::Boolean::new(scope, true);
            def_own_hidden(scope, node_o, "_ditingWriteScriptPending", f_v.into());
            def_own_hidden(scope, node_o, "_ditingParserInserted", t_v.into());
            if let Some(ops) = prop_obj(scope, global, "_OPS") {
                let _ = call_method(scope, ops, "op_script_async_clear", &[nnv.into()]);
            }
            if let Some(ref stxt) = pl.script_text {
                let pk = crate::webidl::security::trusted_types::priv_key(
                    scope,
                    crate::webidl::security::trusted_types::PRIV_SCRIPT_TEXT,
                );
                let sv = v8_str(scope, stxt);
                let _ = node_o.set_private(scope, pk, sv.into());
            }
            let _ = call_global(scope, global, "__prepareInsertedScript", &[node_o.into()]);
            continue;
        }
        if flags == 1 {
            let t_v = v8::Boolean::new(scope, true);
            def_own_hidden(scope, node_o, "_ditingWriteScriptPending", t_v.into());
            def_own_hidden(scope, node_o, "_ditingParserInserted", t_v.into());
        } else if flags == 3 {
            let t_v = v8::Boolean::new(scope, true);
            def_own_hidden(scope, node_o, "_ditingParserInserted", t_v.into());
            if let Some(ops) = prop_obj(scope, global, "_OPS") {
                let _ = call_method(scope, ops, "op_script_async_clear", &[nnv.into()]);
            }
            if let Some(ref stxt) = pl.script_text {
                let pk = crate::webidl::security::trusted_types::priv_key(
                    scope,
                    crate::webidl::security::trusted_types::PRIV_SCRIPT_TEXT,
                );
                let sv = v8_str(scope, stxt);
                let _ = node_o.set_private(scope, pk, sv.into());
            }
        } else if flags == 0
            && let Some(tag) = prop_str(scope, node_o, "tagName")
            && (tag.eq_ignore_ascii_case("LINK") || tag.eq_ignore_ascii_case("STYLE"))
        {
            let t_v = v8::Boolean::new(scope, true);
            def_own_hidden(scope, node_o, "_ditingParserInserted", t_v.into());
        }
        if p_nid != 0 {
            let pnv = v8::Integer::new(scope, p_nid);
            if let Some(po) = as_obj(wrap_node(scope, global, pnv.into()))
                && po.boolean_value(scope)
            {
                let _ = call_method(scope, po, "appendChild", &[node_o.into()]);
            }
            continue;
        }
        let mut inserted_after = false;
        if let Some(after) = after_opt
            && let Some(ap) = get_prop(scope, after, "parentNode")
                .filter(|_| prop_bool(scope, after, "isConnected"))
                .and_then(as_obj)
        {
            inserted_after = true;
            let body_nid = nid_val(scope, body).number_value(scope).unwrap_or(0.0);
            if is_head_element(scope, ap) && !node_allowed_in_head(scope, node_o) {
                let head_body_ref = get_prop(scope, this, "_writeHeadBodyAnchorNid")
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| v.number_value(scope))
                    .and_then(|nid| {
                        let nv = v8::Number::new(scope, nid);
                        as_obj(wrap_node(scope, global, nv.into()))
                    })
                    .filter(|ha| {
                        prop_obj(scope, *ha, "parentNode")
                            .and_then(|p| nid_val(scope, p).number_value(scope))
                            .is_some_and(|pn| pn == body_nid && body_nid != 0.0)
                    });
                let ref_node = match head_body_ref {
                    Some(ha) => {
                        get_prop(scope, ha, "nextSibling").unwrap_or_else(|| v8::null(scope).into())
                    }
                    None => get_prop(scope, body, "firstChild")
                        .unwrap_or_else(|| v8::null(scope).into()),
                };
                let _ = call_method(scope, body, "insertBefore", &[node_o.into(), ref_node]);
                let nn = nid_val(scope, node_o);
                def_own_hidden(scope, this, "_writeHeadBodyAnchorNid", nn);
                after_opt = Some(node_o);
            } else {
                let ns =
                    get_prop(scope, after, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
                let _ = call_method(scope, ap, "insertBefore", &[node_o.into(), ns]);
                let after_nid = nid_val(scope, after).number_value(scope).unwrap_or(0.0);
                let ap_nid = nid_val(scope, ap).number_value(scope).unwrap_or(0.0);
                let head_anchor = prop_f64(scope, this, "_writeHeadBodyAnchorNid").unwrap_or(0.0);
                if head_anchor != 0.0
                    && after_nid == head_anchor
                    && ap_nid == body_nid
                    && body_nid != 0.0
                {
                    let nn = nid_val(scope, node_o);
                    def_own_hidden(scope, this, "_writeHeadBodyAnchorNid", nn);
                }
                after_opt = Some(node_o);
            }
        }
        if !inserted_after {
            let _ = call_method(scope, body, "appendChild", &[node_o.into()]);
            after_opt = Some(node_o);
        }
    }
    if script_nid != 0.0
        && let Some(after) = after_opt
    {
        let sv = v8::Number::new(scope, script_nid);
        def_own_hidden(scope, this, "_writeAnchorScript", sv.into());
        let an = nid_val(scope, after);
        def_own_hidden(scope, this, "_writeAnchorNid", an);
    }
}

pub(crate) fn write_main_doc_html(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    html: &str,
) {
    let Some(body) = prop_obj(scope, this, "body") else {
        return;
    };
    let mut rem = html;
    let mut steps = 0usize;
    while !rem.is_empty() && steps < 512 {
        steps += 1;
        if priv_get_i32(scope, global, b"diting#g:writeBlockingScript").unwrap_or(0) != 0 {
            let prev =
                priv_get_str(scope, global, b"diting#g:writePendingHtml").unwrap_or_default();
            let next = v8_str(scope, &format!("{prev}{rem}"));
            priv_set(scope, global, b"diting#g:writePendingHtml", next.into());
            return;
        }
        if let Some(cut) = find_first_script_split(rem) {
            let (prefix, rest) = rem.split_at(cut);
            write_main_doc_html_chunk(scope, global, this, body, prefix);
            if priv_get_i32(scope, global, b"diting#g:writeBlockingScript").unwrap_or(0) != 0 {
                let cur =
                    priv_get_str(scope, global, b"diting#g:writePendingHtml").unwrap_or_default();
                let next = v8_str(scope, &format!("{cur}{rest}"));
                priv_set(scope, global, b"diting#g:writePendingHtml", next.into());
                return;
            }
            rem = rest;
        } else {
            write_main_doc_html_chunk(scope, global, this, body, rem);
            return;
        }
    }
}

webidl_cb!(fn cb_doc_write(scope, global, args) -> Option<()> {
    let html = join_write_args(scope, global, &args, "Document write")?;
    if html.is_empty() {
        return None;
    }
    let this = args.this();
    let is_main_doc =
        prop_obj(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()));
    if !is_main_doc {
        write_to_detached_doc(scope, global, this, &html);
        return None;
    }
    let _body = prop_obj(scope, this, "body")?;
    let idw = priv_get_i32(scope, global, b"diting#g:ignoreDestructiveWrites").unwrap_or(0);
    if idw > 0 && !prop_bool(scope, this, "_writeStreamOpen") {
        return None;
    }
    let cur_script = {
        let cs = crate::document::current_script_nid(scope);
        if cs != 0 {
            cs
        } else {
            priv_get_i32(scope, global, b"diting#g:parserWriteAnchor").unwrap_or(0)
        }
    };
    if cur_script == 0
        && !prop_bool(scope, this, "_writeStreamOpen")
        && call_method(scope, this, "open", &[]).is_none()
    {
        return None;
    }
    write_main_doc_html(scope, global, this, &html);
});

webidl_cb!(fn cb_doc_writeln(scope, global, args) {
    let Some(mut html) = join_write_args(scope, global, &args, "Document writeln") else {
        return;
    };
    html.push('\n');
    let hv = v8_str(scope, &html);
    let _ = call_method(scope, args.this(), "write", &[hv.into()]);
});

webidl_cb!(fn cb_doc_open(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let emp = v8_str(scope, "");
    let ik: Local<Name> = v8_str(scope, "innerHTML").into();
    for slot_name in ["documentElement", "head", "body"] {
        if let Some(el) = prop_obj(scope, this, slot_name) {
            v8::tc_scope!(let tc, scope);
            if let Some(names) = call_method(tc, el, "getAttributeNames", &[]).and_then(as_arr) {
                let len = names.length();
                for i in 0..len {
                    if let Some(name) = names.get_index(tc, i) {
                        let _ = call_method(tc, el, "removeAttribute", &[name]);
                    }
                }
            }
            if slot_name != "documentElement" {
                let _ = el.set(tc, ik.into(), emp.into());
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let _ = with_layout_host_ref(scope, |h| h.document_write(None))?;
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let fresh_fi = v8::Object::with_prototype_and_properties(scope, null_v, &[], &[]);
    let fik: Local<Name> = v8_str(scope, "_fileInputs").into();
    let _ = global.set(scope, fik.into(), fresh_fi.into());
    let z = v8::Integer::new(scope, 0);
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_writeAnchorScript", z.into());
    def_own_hidden(scope, this, "_writeAnchorNid", z.into());
    def_own_hidden(scope, this, "_writeHeadBodyAnchorNid", z.into());
    def_own_hidden(scope, this, "_writeStreamOpen", bt.into());
    priv_set_i32(scope, global, b"diting#g:writeBlockingScript", 0);
    priv_set(scope, global, b"diting#g:writePendingHtml", emp.into());
    rv.set(this.into());
});

webidl_cb!(fn cb_doc_close(scope, args) {
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, args.this(), "_writeStreamOpen", bf.into());
});

crate::webidl::core::v8_util::webidl_cb!(fn cb_doc_has_focus(_scope, mut rv) {
    rv.set_bool(true);
});

webidl_cb!(fn cb_doc_exec_command(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", "execCommand")
    {
        return None;
    }
    let cmd_arg = args.get(0);
    let cmd = if cmd_arg.boolean_value(scope) {
        let s = cmd_arg.to_string(scope)?;
        s.to_rust_string_lossy(scope).to_ascii_lowercase()
    } else {
        String::new()
    };
    let val = args.get(2);
    let global = scope.get_current_context().global(scope);
    if cmd == "selectall" {
        let this = args.this();
        if let Some(el) = prop_obj(scope, this, "activeElement")
            && call_global(scope, global, "_ns_isTextEntry", &[el.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            let _ = call_method(scope, el, "select", &[]);
            rv.set_bool(true);
            return None;
        }
        let sel = call_method(scope, this, "getSelection", &[])
            .or_else(|| call_global(scope, global, "getSelection", &[]))
            .and_then(as_obj);
        let root = prop_obj(scope, this, "body").or_else(|| prop_obj(scope, this, "documentElement"));
        if let (Some(s), Some(r)) = (sel, root) {
            let _ = call_method(scope, s, "selectAllChildren", &[r.into()]);
            rv.set_bool(true);
            return None;
        }
        rv.set_bool(false);
        return None;
    }
    let mut insert_html_text: Option<String> = None;
    if cmd == "inserthtml" {
        let compliant = crate::webidl::security::trusted_types::get_trusted_type_compliant_string(
            scope,
            global,
            0,
            val,
            "Document execCommand",
        )?;
        let raw_html = compliant.0.to_rust_string_lossy(scope);
        let plain = if raw_html.contains('<') {
            let mut out = String::with_capacity(raw_html.len());
            let mut in_tag = false;
            for ch in raw_html.chars() {
                match ch {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => out.push(ch),
                    _ => {}
                }
            }
            out
        } else {
            raw_html
        };
        insert_html_text = Some(plain);
    }
    if cmd == "delete" || cmd == "forwarddelete" {
        let this = args.this();
        let mut el_opt = prop_obj(scope, this, "activeElement");
        // Walk into shadow trees so focused text controls inside a ShadowRoot
        // are reachable by `document.execCommand("delete")`.
        for _ in 0..32 {
            let Some(cur) = el_opt else { break };
            let next = prop_obj(scope, cur, "_shadowRoot")
                .or_else(|| prop_obj(scope, cur, "shadowRoot"))
                .and_then(|sr| prop_obj(scope, sr, "activeElement"));
            match next {
                Some(n) if !n.strict_equals(cur.into()) => el_opt = Some(n),
                _ => break,
            }
        }
        let Some(el) = el_opt else {
            rv.set_bool(false);
            return None;
        };
        if !call_global(scope, global, "_ns_isTextEntry", &[el.into()])
            .is_some_and(|v| v.boolean_value(scope))
            || prop_bool(scope, el, "disabled")
            || prop_bool(scope, el, "readOnly")
        {
            rv.set_bool(false);
            return None;
        }
        let cur_js = get_prop(scope, el, "value")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let mut u16s = vec![0u16; cur_js.length()];
        cur_js.write_v2(scope, 0, &mut u16s, v8::WriteFlags::empty());
        let mut s_off = super::dom_wrap_sel::sel_start_get(scope, el)
            .map(|u| (u as usize).min(u16s.len()))
            .unwrap_or(u16s.len());
        let mut e_off = super::dom_wrap_sel::sel_end_get(scope, el)
            .map(|u| (u as usize).clamp(s_off, u16s.len()))
            .unwrap_or(u16s.len());
        if s_off == e_off {
            if cmd == "delete" && s_off > 0 {
                s_off -= 1;
            } else if cmd == "forwarddelete" && e_off < u16s.len() {
                e_off += 1;
            }
        }
        if s_off == e_off {
            rv.set_bool(false);
            return None;
        }
        let input_type = if cmd == "forwarddelete" {
            "deleteContentForward"
        } else {
            "deleteContentBackward"
        };
        if let Some(ie_ctor) = prop_fn(scope, global, "InputEvent") {
            let it_s = v8_str(scope, input_type);
            let bi_init = v8::Object::new(scope);
            set_prop(scope, bi_init, "inputType", it_s.into());
            set_bool(scope, bi_init, "bubbles", true);
            set_bool(scope, bi_init, "cancelable", true);
            let bi_t = v8_str(scope, "beforeinput");
            if let Some(bi_raw) = ie_ctor.new_instance(scope, &[bi_t.into(), bi_init.into()]) {
                let bi = crate::webidl::core::v8_util::priv_call(
                    scope,
                    global,
                    b"diting#g:markTrusted",
                    &[bi_raw.into()],
                )
                .unwrap_or_else(|| bi_raw.into());
                if !call_method(scope, el, "dispatchEvent", &[bi])
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    rv.set_bool(true);
                    return None;
                }
            }
        }
        let new_val = format!(
            "{}{}",
            String::from_utf16_lossy(&u16s[..s_off]),
            String::from_utf16_lossy(&u16s[e_off..])
        );
        let nvv = v8_str(scope, &new_val);
        let vk: Local<Name> = v8_str(scope, "value").into();
        let _ = el.set(scope, vk.into(), nvv.into());
        super::dom_wrap_sel::sel_start_set(scope, el, s_off as u32);
        super::dom_wrap_sel::sel_end_set(scope, el, s_off as u32);
        super::dom_wrap_sel::sel_dir_set(scope, el, "none");
        let _ = call_global(scope, global, "_ns_mirrorSelection", &[el.into()]);
        crate::webidl::html::html_controls_sel::queue_text_control_selectionchange(
            scope, global, el,
        );
        if let Some(ie_ctor) = prop_fn(scope, global, "InputEvent") {
            let it_s = v8_str(scope, input_type);
            let in_init = v8::Object::new(scope);
            set_prop(scope, in_init, "inputType", it_s.into());
            set_bool(scope, in_init, "bubbles", true);
            let in_t = v8_str(scope, "input");
            if let Some(in_raw) = ie_ctor.new_instance(scope, &[in_t.into(), in_init.into()]) {
                let in_ev = crate::webidl::core::v8_util::priv_call(
                    scope,
                    global,
                    b"diting#g:markTrusted",
                    &[in_raw.into()],
                )
                .unwrap_or_else(|| in_raw.into());
                let _ = call_method(scope, el, "dispatchEvent", &[in_ev]);
            }
        }
        rv.set_bool(true);
        return None;
    }
    if insert_html_text.is_none() && (cmd != "inserttext" || val.is_null_or_undefined()) {
        rv.set_bool(false);
        return None;
    }
    let this = args.this();
    let Some(el) = prop_obj(scope, this, "activeElement") else {
        rv.set_bool(false);
        return None;
    };
    if !call_global(scope, global, "_ns_isTextEntry", &[el.into()])
        .is_some_and(|v| v.boolean_value(scope))
        || prop_bool(scope, el, "disabled")
        || prop_bool(scope, el, "readOnly")
    {
        rv.set_bool(false);
        return None;
    }
    let txt_rust = if let Some(h) = insert_html_text {
        h
    } else {
        val.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let cur_js = get_prop(scope, el, "value")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .unwrap_or_else(|| v8_str(scope, ""));
    let mut u16s = vec![0u16; cur_js.length()];
    cur_js.write_v2(scope, 0, &mut u16s, v8::WriteFlags::empty());
    let s_off = super::dom_wrap_sel::sel_start_get(scope, el)
        .map(|u| (u as usize).min(u16s.len()))
        .unwrap_or(u16s.len());
    let e_off = super::dom_wrap_sel::sel_end_get(scope, el)
        .map(|u| (u as usize).clamp(s_off, u16s.len()))
        .unwrap_or(u16s.len());
    let mut ins_u16: Vec<u16> = txt_rust.encode_utf16().collect();
    if let Some(max_len) = get_prop(scope, el, "maxLength")
        .and_then(|v| v.int32_value(scope))
        .filter(|&m| m >= 0)
    {
        let kept = u16s.len().saturating_sub(e_off.saturating_sub(s_off));
        let mut avail = (max_len as usize).saturating_sub(kept);
        if avail < ins_u16.len() && avail > 0 {
            let hi = ins_u16[avail - 1];
            let lo = ins_u16[avail];
            if (0xD800..=0xDBFF).contains(&hi) && (0xDC00..=0xDFFF).contains(&lo) {
                avail -= 1;
            }
        }
        ins_u16.truncate(avail);
    }
    let ins_str = String::from_utf16_lossy(&ins_u16);
    let txt_js = v8_str(scope, &ins_str);
    let Some(ie_ctor) = prop_fn(scope, global, "InputEvent") else {
        rv.set_bool(false);
        return None;
    };
    let it_s = v8_str(scope, "insertText");
    let bi_init = v8::Object::new(scope);
    set_prop(scope, bi_init, "inputType", it_s.into());
    set_prop(scope, bi_init, "data", txt_js.into());
    set_bool(scope, bi_init, "bubbles", true);
    set_bool(scope, bi_init, "cancelable", true);
    let bi_t = v8_str(scope, "beforeinput");
    if let Some(bi_raw) = ie_ctor.new_instance(scope, &[bi_t.into(), bi_init.into()]) {
        let bi = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:markTrusted",
            &[bi_raw.into()],
        )
        .unwrap_or_else(|| bi_raw.into());
        if !call_method(scope, el, "dispatchEvent", &[bi]).is_some_and(|v| v.boolean_value(scope)) {
            rv.set_bool(true);
            return None;
        }
    }
    let new_val = format!(
        "{}{}{}",
        String::from_utf16_lossy(&u16s[..s_off]),
        ins_str,
        String::from_utf16_lossy(&u16s[e_off..])
    );
    let nvv = v8_str(scope, &new_val);
    let vk: Local<Name> = v8_str(scope, "value").into();
    let _ = el.set(scope, vk.into(), nvv.into());
    let caret = v8::Integer::new_from_unsigned(scope, (s_off + ins_u16.len()) as u32);
    let _ = call_method(
        scope,
        el,
        "setSelectionRange",
        &[caret.into(), caret.into()],
    );
    let in_init = v8::Object::new(scope);
    set_prop(scope, in_init, "inputType", it_s.into());
    set_prop(scope, in_init, "data", txt_js.into());
    set_bool(scope, in_init, "bubbles", true);
    let in_t = v8_str(scope, "input");
    if let Some(in_raw) = ie_ctor.new_instance(scope, &[in_t.into(), in_init.into()]) {
        let in_ev = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:markTrusted",
            &[in_raw.into()],
        )
        .unwrap_or_else(|| in_raw.into());
        let _ = call_method(scope, el, "dispatchEvent", &[in_ev]);
    }
    rv.set_bool(true);
});

// mode: 0 = hasStorageAccess (-> true), 1 = requestStorageAccess (-> undefined)
webidl_cb!(fn cb_doc_storage_access(scope, args, mut rv) {
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let v: Local<v8::Value> = if args.data().int32_value(scope).unwrap_or(0) == 0 {
            v8::Boolean::new(scope, true).into()
        } else {
            v8::undefined(scope).into()
        };
        let _ = res.resolve(scope, v);
        rv.set(res.get_promise(scope).into());
    }
});

webidl_cb!(fn cb_doc_import_node(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", "importNode") {
        return;
    }
    let Some(no) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let fast_nb = crate::dom_wrapper::dom_node_nid_and_brand_fast(no);
    let (src_nid_opt, nt, is_fast_non_sr_frag, is_fast_plain_leaf) = if let Some((snid, brand)) = fast_nb {
        let t = crate::dom_wrapper::dom_brand_to_node_type(brand);
        let non_sr_frag = t == 11 && (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0;
        let plain_leaf = (t == 3 || t == 8) && (brand & crate::dom_wrapper::DOM_BRAND_CDATA) == 0;
        (Some(snid), t, non_sr_frag, plain_leaf)
    } else {
        let sn = crate::dom_wrapper::dom_node_nid(scope, no).filter(|&n| n >= 0);
        let t = if let Some(snid) = sn {
            crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.node_type(snid)).unwrap_or(0)
        } else {
            prop_i32(scope, no, "nodeType").unwrap_or(0)
        };
        let non_sr_frag = t == 11
            && !super::domcore_node::is_native_shadow_root(scope, global, no.into());
        (sn, t, non_sr_frag, false)
    };
    if nt == 9 {
        svg_throw_dom(
            scope,
            "Failed to execute 'importNode' on 'Document': The node provided is a document, which may not be imported.",
            "NotSupportedError",
        );
        return;
    }
    if nt == 2 {
        let name_v = get_prop(scope, no, "name").unwrap_or_else(|| v8_str(scope, "").into());
        let val_v = get_prop(scope, no, "value").unwrap_or_else(|| v8_str(scope, "").into());
        let ns_v = get_prop(scope, no, "namespaceURI").unwrap_or_else(|| v8::null(scope).into());
        let pfx_v = get_prop(scope, no, "prefix").unwrap_or_else(|| v8::null(scope).into());
        let ln_v = get_prop(scope, no, "localName").unwrap_or(name_v);
        if let Some(attr) = priv_call(
            scope,
            global,
            b"diting#g:mkAttr",
            &[name_v, val_v, ns_v, pfx_v],
        ) {
            if let Some(slot_o) =
                crate::webidl::core::v8_util::lift_slot_val(scope, attr)
            {
                set_prop(scope, slot_o, "localName", ln_v);
            }
            crate::webidl::core::v8_util::owner_doc_set(scope, global, attr, args.this().into());
            let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, args.this());
            if rid != 0
                && let Some(a_obj) = as_obj(attr)
            {
                let top_g =
                    crate::webidl::iframe::iframe_context::top_global_for_child_global(
                        scope, global,
                    )
                    .unwrap_or(global);
                crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                    scope, top_g, rid, a_obj,
                );
            }
            rv.set(attr);
            return;
        }
    }
    let deep = args.get(1).boolean_value(scope);
    let this_doc = args.this();
    let is_main_doc = super::dom_wrap_sel::is_main_document_fast(scope, global, this_doc);
    let target_rid = if is_main_doc && !crate::dom_wrapper::has_child_iframes(scope) {
        0
    } else {
        crate::webidl::iframe::iframe_proto::doc_realm_id(scope, this_doc)
    };

    // Single-borrow zero-eager-wrap fast path for non-ShadowRoot DocumentFragments
    // (e.g. `document.importNode(template.content, true)` in Lit & WebComponents)
    // and plain Text/Comment leaves: clones in Rust, collects ONLY custom-element
    // candidate NIDs in the same borrow, wraps ONLY the root, and upgrades directly.
    let scan_ce =
        is_fast_non_sr_frag && deep && super::domcore_scan::ce_ever_fast(scope, global);
    let check_is = scan_ce && super::custom_elements_core::ce_extends_ever(scope, global);
    if (is_fast_non_sr_frag || is_fast_plain_leaf)
        && (is_main_doc || target_rid != 0)
        && let Some(src_nid) = src_nid_opt
        && let Some((cn_nid, ce_nids)) =
            crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
                let cn = c.clone_node(dom, src_nid, deep && is_fast_non_sr_frag);
                if cn < 0 {
                    return (-1, Vec::new());
                }
                let ce_nids = if scan_ce {
                    super::custom_elements_core::ce_collect_candidate_nids_in_dom(
                        dom,
                        c,
                        diting_dom::NodeId::new(cn as u32),
                        false,
                        check_is,
                        true,
                    )
                } else {
                    Vec::new()
                };
                (cn, ce_nids)
            })
            .filter(|(n, _)| *n >= 0)
    {
        if target_rid != 0 {
            crate::dom_wrapper::stamp_subtree_creation_realm(scope, cn_nid, target_rid, true);
        }
        let c = super::domcore_sub::wrap_cloned_frag_or_leaf(
            scope,
            global,
            (!is_main_doc).then_some(this_doc),
            target_rid,
            cn_nid,
            nt,
        );
        if let Some(co) = as_obj(c) {
            if !is_main_doc {
                crate::webidl::core::v8_util::owner_doc_set(
                    scope,
                    global,
                    co.into(),
                    this_doc.into(),
                );
            }
            if !ce_nids.is_empty() {
                let reg_opt = if is_main_doc {
                    super::custom_elements_core::fast_prop(scope, global, b"customElements")
                        .and_then(as_obj)
                } else {
                    super::custom_elements_core::fast_prop(
                        scope,
                        this_doc,
                        b"_customElementRegistry",
                    )
                    .and_then(as_obj)
                };
                if reg_opt.is_some() {
                    super::custom_elements_core::upgrade_ce_nids_direct(
                        scope,
                        global,
                        &ce_nids,
                        reg_opt,
                        (!is_main_doc).then_some(this_doc.into()),
                        true,
                    );
                }
            }
            rv.set(c);
            return;
        }
    }

    let win_opt = if is_main_doc {
        None
    } else {
        prop_obj(scope, this_doc, "_win")
    };

    let dv = v8::Boolean::new(scope, deep);
    let Some(c) = call_method(scope, no, "cloneNode", &[dv.into()]) else {
        return;
    };
    if c.boolean_value(scope) {
        if let Some(co) = as_obj(c)
            && let Some(c_nid) = super::custom_elements_core::fast_nid(scope, co)
        {
            if target_rid != 0 {
                crate::dom_wrapper::stamp_subtree_creation_realm(scope, c_nid, target_rid, true);
            }
            let old_doc = get_prop(scope, co, "ownerDocument")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, global, "document"));
            let same_doc = old_doc.is_some_and(|od| od.strict_equals(this_doc.into()));
            let need_owner_doc = !is_main_doc || !same_doc;
            let need_reproto = target_rid != 0 || win_opt.is_some();
            if need_owner_doc || need_reproto || (!same_doc && super::domcore_scan::ce_ever_fast(scope, global)) {
                let live_wrappers = crate::dom_wrapper::collect_live_subtree_wrappers(scope, c_nid);
                let top_g = if need_reproto {
                    Some(
                        crate::webidl::iframe::iframe_context::top_global_for_child_global(
                            scope, global,
                        )
                        .unwrap_or(global),
                    )
                } else {
                    None
                };
                let mut saw_root = false;
                for cur in &live_wrappers {
                    if cur.strict_equals(co.into()) {
                        saw_root = true;
                    }
                    if need_owner_doc {
                        crate::webidl::core::v8_util::owner_doc_set(
                            scope,
                            global,
                            (*cur).into(),
                            this_doc.into(),
                        );
                    }
                    if let Some(tg) = top_g {
                        if let Some(win) = win_opt {
                            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_iframe(
                                scope, tg, win, *cur,
                            );
                        } else if target_rid != 0 {
                            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                                scope, tg, target_rid, *cur,
                            );
                        }
                    }
                }
                if !saw_root {
                    if need_owner_doc {
                        crate::webidl::core::v8_util::owner_doc_set(
                            scope,
                            global,
                            co.into(),
                            this_doc.into(),
                        );
                    }
                    if let Some(tg) = top_g {
                        if let Some(win) = win_opt {
                            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_iframe(
                                scope, tg, win, co,
                            );
                        } else if target_rid != 0 {
                            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                                scope, tg, target_rid, co,
                            );
                        }
                    }
                }
                if let Some(old_d) = old_doc
                    && !same_doc
                    && super::domcore_scan::ce_ever_fast(scope, global)
                {
                    for el in &live_wrappers {
                        let nid = super::custom_elements_core::fast_nid(scope, *el)
                            .map(i64::from)
                            .unwrap_or(-1);
                        if nid >= 0
                            && super::custom_elements_core::ce_get(scope, global, nid).0
                            && get_prop(scope, *el, "adoptedCallback")
                                .is_some_and(|v| v.is_function())
                        {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, *el, "adoptedCallback", &[old_d, this_doc.into()]);
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                            }
                        }
                    }
                }
            }
            if (!same_doc || nt != 1) && super::domcore_scan::ce_ever_fast(scope, global) {
                let reg_opt = if is_main_doc {
                    super::custom_elements_core::fast_prop(scope, global, b"customElements")
                        .and_then(as_obj)
                } else {
                    super::custom_elements_core::fast_prop(
                        scope,
                        this_doc,
                        b"_customElementRegistry",
                    )
                    .and_then(as_obj)
                };
                if reg_opt.is_some() {
                    let check_is = super::custom_elements_core::ce_extends_ever(scope, global);
                    let ce_nids = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
                        super::custom_elements_core::ce_collect_candidate_nids_in_dom(
                            dom,
                            c,
                            diting_dom::NodeId::new(c_nid as u32),
                            true,
                            check_is,
                            false,
                        )
                    })
                    .unwrap_or_default();
                    if !ce_nids.is_empty() {
                        super::custom_elements_core::upgrade_ce_nids_direct(
                            scope,
                            global,
                            &ce_nids,
                            reg_opt,
                            (!is_main_doc).then_some(this_doc.into()),
                            false,
                        );
                    }
                }
            }
        } else {
            let _ = crate::webidl::window::face::adopt_node_impl(scope, global, this_doc, c);
            if (target_rid != 0 || win_opt.is_some())
                && let Some(co) = as_obj(c)
            {
                let top_g =
                    crate::webidl::iframe::iframe_context::top_global_for_child_global(
                        scope, global,
                    )
                    .unwrap_or(global);
                if let Some(win) = win_opt {
                    crate::webidl::iframe::iframe_proto::reproto_host_obj_to_iframe(
                        scope, top_g, win, co,
                    );
                } else if target_rid != 0 {
                    crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                        scope, top_g, target_rid, co,
                    );
                }
            }
            if super::domcore_scan::ce_ever_fast(scope, global)
                && (is_main_doc
                    || get_prop(scope, this_doc, "_customElementRegistry")
                        .is_some_and(|v| v.is_object() && !v.is_null()))
            {
                let bt = v8::Boolean::new(scope, true);
                let _ = call_global(scope, global, "__upgradeCustomElementsIn", &[c, bt.into()]);
            }
        }
        rv.set(c);
    } else {
        rv.set_null();
    }
});

webidl_cb!(fn cb_doc_adopt_node(scope, global, args, mut rv) {
    let target_doc = args.this();
    let node_arg = args.get(0);
    if let Some(no) = as_obj(node_arg)
        && let Some(old_doc) = crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, no)
            && !old_doc.strict_equals(target_doc.into()) {
                crate::webidl::iframe::iframe_scripts::mark_subtree_moved_between_docs(
                    scope, global, no, old_doc, target_doc,
                );
            }
    let out = crate::webidl::window::face::adopt_node_impl(scope, global, target_doc, node_arg);
    rv.set(out);
});

webidl_cb!(fn cb_doc_elem_from_point(scope, args, mut rv) {
    let this = args.this();
    let Some((x, y)) = super::domhit::validate_point_args(
        scope,
        "elementFromPoint",
        args.length(),
        args.get(0),
        args.get(1),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(hit) = super::domhit::doc_elem_from_point_fast(scope, global, this, x, y) {
        rv.set(hit);
        return;
    }
    let Some(hc_fn) = prop_fn(scope, global, "__ditingHitCandidates") else {
        rv.set_null();
        return;
    };
    let xv = v8::Number::new(scope, x);
    let yv = v8::Number::new(scope, y);
    let Some(cands_v) = hc_fn.call(scope, this.into(), &[xv.into(), yv.into()]) else {
        return;
    };
    if cands_v.is_null() {
        rv.set_null();
        return;
    }
    if let Some(arr) = as_arr(cands_v)
        && arr.length() > 0
        && let Some(c0) = arr.get_index(scope, 0)
    {
        rv.set(c0);
        return;
    }
    let fb = get_prop(scope, this, "body")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, this, "documentElement").filter(|v| v.boolean_value(scope)))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(fb);
});

webidl_cb!(fn cb_doc_elems_from_point(scope, args, mut rv) {
    let this = args.this();
    let Some((px, py)) = super::domhit::validate_point_args(
        scope,
        "elementsFromPoint",
        args.length(),
        args.get(0),
        args.get(1),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(hc_fn) = prop_fn(scope, global, "__ditingHitCandidates") else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let xv = v8::Number::new(scope, px);
    let yv = v8::Number::new(scope, py);
    let Some(cands_v) = hc_fn.call(scope, this.into(), &[xv.into(), yv.into()]) else {
        return;
    };
    if cands_v.is_null() {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    }
    let Some(arr) = as_arr(cands_v) else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let body_contains_pt = |sc: &mut v8::PinScope<'_, '_>, b: Local<'_, v8::Object>| -> bool {
        let Some(r) = call_method(sc, b, "getBoundingClientRect", &[]).and_then(as_obj) else {
            return true;
        };
        let rl = prop_f64(sc, r, "left").unwrap_or(0.0);
        let rt = prop_f64(sc, r, "top").unwrap_or(0.0);
        let rr = prop_f64(sc, r, "right").unwrap_or(0.0);
        let rb = prop_f64(sc, r, "bottom").unwrap_or(0.0);
        if rr <= rl || rb <= rt {
            return false;
        }
        px >= rl && px < rr && py >= rt && py < rb
    };
    if let Some(b_v) = get_prop(scope, this, "body").filter(|v| v.boolean_value(scope))
        && let Some(b_o) = as_obj(b_v)
            && body_contains_pt(scope, b_o) {
                let mut present = false;
                for i in 0..arr.length() {
                    if arr
                        .get_index(scope, i)
                        .is_some_and(|v| v.strict_equals(b_v))
                    {
                        present = true;
                        break;
                    }
                }
                if !present {
                    let len = arr.length();
                    arr.set_index(scope, len, b_v);
                }
            }
    if let Some(de) = get_prop(scope, this, "documentElement").filter(|v| v.boolean_value(scope)) {
        let mut present = false;
        for i in 0..arr.length() {
            if arr.get_index(scope, i).is_some_and(|v| v.strict_equals(de)) {
                present = true;
                break;
            }
        }
        if !present {
            let len = arr.length();
            arr.set_index(scope, len, de);
        }
    }
    rv.set(arr.into());
});

webidl_cb!(fn cb_doc_create_attr(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Document",
        "createAttribute",
    ) {
        return None;
    }
    let s = args.get(0).to_string(scope)?;
    let raw = s.to_rust_string_lossy(scope);
    if !super::dom_names::is_valid_attribute_name(&raw) {
        svg_throw_dom(
            scope,
            &format!("The local name provided ('{raw}') contains an invalid character."),
            "InvalidCharacterError",
        );
        return None;
    }
    let name = if super::live_collections::is_html_document(scope, args.this()) {
        raw.to_ascii_lowercase()
    } else {
        raw
    };
    let global = scope.get_current_context().global(scope);
    let nv = v8_str(scope, &name);
    let emp = v8_str(scope, "");
    let nl = v8::null(scope);
    if let Some(attr) = priv_call(
        scope,
        global,
        b"diting#g:mkAttr",
        &[nv.into(), emp.into(), nl.into(), nl.into()],
    ) {
        crate::webidl::core::v8_util::owner_doc_set(scope, global, attr, args.this().into());
        let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, args.this());
        if rid != 0
            && let Some(a_obj) = as_obj(attr)
        {
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or(global);
            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                scope, top_g, rid, a_obj,
            );
        }
        rv.set(attr);
    }
});

webidl_cb!(fn cb_doc_create_attr_ns(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Document",
        "createAttributeNS",
    ) {
        return None;
    }
    let ns_arg = args.get(0);
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let s = ns_arg.to_string(scope)?;
        let rs = s.to_rust_string_lossy(scope);
        if rs.is_empty() {
            None
        } else {
            Some(rs)
        }
    };
    let qs = args.get(1).to_string(scope)?;
    let qn = qs.to_rust_string_lossy(scope);
    let (norm_ns, prefix_opt, local_name) = super::dom_names::validate_and_extract_attr(scope, ns_opt, &qn)?;
    let global = scope.get_current_context().global(scope);
    let ns_v: Local<v8::Value> = match norm_ns.as_deref() {
        Some(n) => v8_str(scope, n).into(),
        None => v8::null(scope).into(),
    };
    let qnv = v8_str(scope, &qn);
    let emp = v8_str(scope, "");
    let pv: Local<v8::Value> = match prefix_opt.as_deref() {
        Some(p) => v8_str(scope, p).into(),
        None => v8::null(scope).into(),
    };
    if let Some(attr) = priv_call(
        scope,
        global,
        b"diting#g:mkAttr",
        &[qnv.into(), emp.into(), ns_v, pv],
    ) {
        if let Some(slot_o) =
            crate::webidl::core::v8_util::lift_slot_val(scope, attr)
        {
            set_prop_str(scope, slot_o, "localName", &local_name);
        }
        crate::webidl::core::v8_util::owner_doc_set(scope, global, attr, args.this().into());
        let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, args.this());
        if rid != 0
            && let Some(a_obj) = as_obj(attr)
        {
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or(global);
            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                scope, top_g, rid, a_obj,
            );
        }
        rv.set(attr);
    }
});

pub(crate) fn install_document_ops(scope: &mut v8::PinScope<'_, '_>, dp: Local<'_, v8::Object>) {
    svg_dmth(scope, dp, "write", 0, cb_doc_write, None);
    svg_dmth(scope, dp, "writeln", 0, cb_doc_writeln, None);
    svg_dmth(scope, dp, "open", 0, cb_doc_open, None);
    svg_dmth(scope, dp, "close", 0, cb_doc_close, None);
    svg_dmth(scope, dp, "hasFocus", 0, cb_doc_has_focus, None);
    svg_dmth(scope, dp, "execCommand", 3, cb_doc_exec_command, None);

    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    svg_dmth(
        scope,
        dp,
        "hasStorageAccess",
        0,
        cb_doc_storage_access,
        Some(i0.into()),
    );
    svg_dmth(
        scope,
        dp,
        "requestStorageAccess",
        0,
        cb_doc_storage_access,
        Some(i1.into()),
    );
    svg_dmth(scope, dp, "importNode", 1, cb_doc_import_node, None);
    svg_dmth(scope, dp, "adoptNode", 1, cb_doc_adopt_node, None);
    svg_dmth(
        scope,
        dp,
        "elementFromPoint",
        2,
        cb_doc_elem_from_point,
        None,
    );
    svg_dmth(
        scope,
        dp,
        "elementsFromPoint",
        2,
        cb_doc_elems_from_point,
        None,
    );
    svg_dmth(scope, dp, "createAttribute", 1, cb_doc_create_attr, None);
    svg_dmth(
        scope,
        dp,
        "createAttributeNS",
        2,
        cb_doc_create_attr_ns,
        None,
    );
}
