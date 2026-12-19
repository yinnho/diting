//! Per-iframe CSP enforcement helpers and iframe script lexical hoisting
//! (`class` / `const` / `let` -> `__win` bindings across sibling `<script>`s).

use std::collections::HashSet;

use crate::webidl::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::finalize::{get_own_desc, obj_helpers};
use crate::webidl::finalize_window::{define_accessor, make_native_fn, RawCb};
use crate::webidl::tail_chrome157::make_ctor;
use crate::webidl::v8_util::{
    as_arr, as_obj, idx_arr, idx_fn, idx_map, idx_obj, object_create, prop_arr, prop_bool, prop_fn,
    prop_obj, set_prop_bool, set_prop_i32, set_prop_str, webidl_cb,
};
use crate::webidl::worker_d1m::call_method;
use v8::{Local, Name, PropertyAttribute};

use super::dom_hook::{copy_str_fields, num_or_default, send_iframe_net_report};
use super::fetch_hook::{
    cb_eval_iframe_csp_action, def_hidden_rw, dispatch_simple_event, elem_attr_str,
    eval_iframe_csp_action, extract_raw_meta_csp, is_http_url, mk_rt_fn, nonce_of, parse_json_obj,
    qsa_objs, resolve_url_str, truthy_str,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum IframeLexDeclKind {
    Class,
    Const,
    Let,
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_js_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_iframe_hoist_reserved(s: &str) -> bool {
    crate::webidl::iframe_runner_d1l::is_js_reserved_word(s)
        || matches!(
            s,
            "window"
                | "document"
                | "self"
                | "location"
                | "frames"
                | "parent"
                | "top"
                | "frameElement"
                | "globalThis"
                | "history"
                | "__scope"
                | "__win"
                | "eval"
                | "arguments"
                | "of"
        )
}

/// Extract top-level `class` / `const` / `let` bindings from an iframe script
/// wrapped by `exec_script_in_iframe_window` and emit `__win` bindings before
/// the `with (__scope)` block closes so subsequent `<script>` blocks in the
/// same iframe realm (e.g. `remote-executor.html` + `dispatcher.js`,
/// `url-hashes/tentative/support/frame.js`) see them instead of leaking to `top`.
pub(crate) fn hoist_iframe_lexical_decls(body: &str) -> Option<String> {
    let (code_start, insert_pos) = if body.starts_with("with (__scope) { (function() {\n") {
        let start = "with (__scope) { (function() {\n".len();
        let end = body.rfind("\n}).call(this); }")?;
        (start, end)
    } else if body.starts_with("with (__scope) {\n") {
        let start = "with (__scope) {\n".len();
        let marker = "\n}\n;";
        let mut found = None;
        let mut search_from = start;
        while let Some(rel) = body[search_from..].find(marker) {
            let pos = search_from + rel;
            let tail = &body[pos + marker.len()..];
            if tail.is_empty() || tail.starts_with("try{if(typeof ") {
                found = Some(pos);
            }
            search_from = pos + marker.len();
        }
        (start, found?)
    } else {
        return None;
    };
    if insert_pos <= code_start {
        return None;
    }
    let src = &body[code_start..insert_pos];
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut tpl_expr_braces: Vec<usize> = Vec::new();
    let mut prev_was_dot = false;
    let mut decls: Vec<(IframeLexDeclKind, String)> = Vec::new();

    let skip_ws_and_comments = |idx: &mut usize| {
        while *idx < len {
            if bytes[*idx].is_ascii_whitespace() {
                *idx += 1;
            } else if *idx + 1 < len && bytes[*idx] == b'/' && bytes[*idx + 1] == b'/' {
                *idx += 2;
                while *idx < len && bytes[*idx] != b'\n' {
                    *idx += 1;
                }
            } else if *idx + 1 < len && bytes[*idx] == b'/' && bytes[*idx + 1] == b'*' {
                *idx += 2;
                while *idx + 1 < len && !(bytes[*idx] == b'*' && bytes[*idx + 1] == b'/') {
                    *idx += 1;
                }
                if *idx + 1 < len {
                    *idx += 2;
                }
            } else {
                break;
            }
        }
    };

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 < len {
                    i += 2;
                }
                continue;
            }
        }
        if b == b'\'' || b == b'"' {
            let q = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            prev_was_dot = false;
            continue;
        }
        if b == b'`' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                    tpl_expr_braces.push(brace_depth);
                    brace_depth += 1;
                    i += 2;
                    break;
                } else if bytes[i] == b'`' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            prev_was_dot = false;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            if tpl_expr_braces.last().copied() == Some(brace_depth) {
                tpl_expr_braces.pop();
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                        tpl_expr_braces.push(brace_depth);
                        brace_depth += 1;
                        i += 2;
                        break;
                    } else if bytes[i] == b'`' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            prev_was_dot = false;
            continue;
        }
        match b {
            b'{' => {
                brace_depth += 1;
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b'.' => {
                prev_was_dot = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        if is_js_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_js_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &src[start..i];
            if !prev_was_dot && brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                let kind_opt = match ident {
                    "class" => Some(IframeLexDeclKind::Class),
                    "const" => Some(IframeLexDeclKind::Const),
                    "let" => Some(IframeLexDeclKind::Let),
                    _ => None,
                };
                if let Some(kind) = kind_opt {
                    let mut j = i;
                    skip_ws_and_comments(&mut j);
                    if j < len && is_js_ident_start(bytes[j]) {
                        let ns = j;
                        j += 1;
                        while j < len && is_js_ident_cont(bytes[j]) {
                            j += 1;
                        }
                        let name = &src[ns..j];
                        if !is_iframe_hoist_reserved(name)
                            && !decls.iter().any(|(_, existing)| existing == name)
                        {
                            decls.push((kind, name.to_string()));
                        }
                    }
                } else if ident == "async" || ident == "function" {
                    let mut j = i;
                    let ok_fn = if ident == "async" {
                        skip_ws_and_comments(&mut j);
                        if j + 8 <= len
                            && &src[j..j + 8] == "function"
                            && (j + 8 == len || !is_js_ident_cont(bytes[j + 8]))
                        {
                            j += 8;
                            skip_ws_and_comments(&mut j);
                            if j < len && bytes[j] == b'*' {
                                j += 1;
                                skip_ws_and_comments(&mut j);
                            }
                            true
                        } else {
                            false
                        }
                    } else {
                        skip_ws_and_comments(&mut j);
                        if j < len && bytes[j] == b'*' {
                            j += 1;
                            skip_ws_and_comments(&mut j);
                            true
                        } else {
                            false
                        }
                    };
                    if ok_fn && j < len && is_js_ident_start(bytes[j]) {
                        let ns = j;
                        j += 1;
                        while j < len && is_js_ident_cont(bytes[j]) {
                            j += 1;
                        }
                        let name = &src[ns..j];
                        if !is_iframe_hoist_reserved(name)
                            && !decls.iter().any(|(_, existing)| existing == name)
                        {
                            decls.push((IframeLexDeclKind::Class, name.to_string()));
                        }
                    }
                }
            }
            prev_was_dot = false;
            continue;
        }
        prev_was_dot = false;
        i += 1;
    }

    if decls.is_empty() {
        return None;
    }
    let mut patch = String::with_capacity(decls.len() * 96 + 8);
    patch.push_str("\n;");
    for (kind, name) in decls {
        match kind {
            IframeLexDeclKind::Class => {
                patch.push_str("try{if(typeof ");
                patch.push_str(&name);
                patch.push_str("==='function')__win.");
                patch.push_str(&name);
                patch.push('=');
                patch.push_str(&name);
                patch.push_str(";}catch(_){}");
            }
            IframeLexDeclKind::Const => {
                patch.push_str("try{if(!Object.prototype.hasOwnProperty.call(__win,'");
                patch.push_str(&name);
                patch.push_str("')){Object.defineProperty(__win,'");
                patch.push_str(&name);
                patch.push_str("',{configurable:true,enumerable:true,get:function(){return ");
                patch.push_str(&name);
                patch.push_str(";}});}}catch(_){}");
            }
            IframeLexDeclKind::Let => {
                patch.push_str("try{if(!Object.prototype.hasOwnProperty.call(__win,'");
                patch.push_str(&name);
                patch.push_str("')){Object.defineProperty(__win,'");
                patch.push_str(&name);
                patch.push_str("',{configurable:true,enumerable:true,get:function(){return ");
                patch.push_str(&name);
                patch.push_str(";},set:function(v){");
                patch.push_str(&name);
                patch.push_str("=v;}});}}catch(_){}");
            }
        }
    }
    let mut out = String::with_capacity(body.len() + patch.len());
    out.push_str(&body[..insert_pos]);
    out.push_str(&patch);
    out.push_str(&body[insert_pos..]);
    Some(out)
}

// ============================================================================
// Pure-Rust V8 per-iframe `_runSrcdocScripts` wrapper & realm helpers
// ============================================================================

pub(super) const IFRAME_HOOK_REFS: [RawCb; 11] = [
    cb_run_srcdoc_scripts_wrap,
    cb_iframe_doc_parse_html_unsafe,
    cb_iframe_loc_get,
    cb_iframe_loc_set,
    cb_named_frame_get,
    cb_iframe_eval_wrap,
    cb_iframe_websocket,
    cb_flush_iframe_spvs,
    cb_dispatch_iframe_spv,
    cb_dispatch_iframe_spv_microtask,
    cb_queue_iframe_spvs,
];

fn dispatch_iframe_spv(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc_opt: Option<Local<'_, v8::Object>>,
    win_opt: Option<Local<'_, v8::Object>>,
    target_el_opt: Option<Local<'_, v8::Object>>,
    v: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = prop_fn(tc, global, "SecurityPolicyViolationEvent") else {
        return;
    };
    let disp = truthy_str(tc, v, "disposition");
    let init = v8::Object::new(tc);
    set_prop_bool(tc, init, "bubbles", true);
    set_prop_bool(tc, init, "composed", true);
    copy_str_fields(
        tc,
        v,
        init,
        &[
            ("documentURI", "documentURI"),
            ("referrer", "referrer"),
            ("blockedURI", "blockedURI"),
            ("violatedDirective", "violatedDirective"),
            ("effectiveDirective", "effectiveDirective"),
            ("originalPolicy", "originalPolicy"),
            ("sourceFile", "sourceFile"),
            ("sample", "sample"),
        ],
    );
    set_prop_str(
        tc,
        init,
        "disposition",
        if disp.is_empty() { "enforce" } else { &disp },
    );
    for (k, def) in [("statusCode", 200), ("lineNumber", 0), ("columnNumber", 0)] {
        let nv = num_or_default(tc, v, k, def);
        set_prop(tc, init, k, nv);
    }
    let ev_name = v8_str(tc, "securitypolicyviolation");
    if let Some(ev) = ctor.new_instance(tc, &[ev_name.into(), init.into()]) {
        {
            v8::tc_scope!(let itc, tc);
            for k in ["urlHash", "evalHash"] {
                let kk = v8_str(itc, k);
                let val_s = truthy_str(itc, v, k);
                let kv = v8_str(itc, &val_s);
                let _ =
                    ev.define_own_property(itc, kk.into(), kv.into(), PropertyAttribute::READ_ONLY);
            }
            if itc.has_caught() {
                itc.reset();
            }
        }
        let tgt = target_el_opt
            .filter(|o| prop_fn(tc, *o, "dispatchEvent").is_some())
            .or_else(|| doc_opt.filter(|o| prop_fn(tc, *o, "dispatchEvent").is_some()))
            .or(win_opt);
        if let Some(t) = tgt.filter(|o| prop_fn(tc, *o, "dispatchEvent").is_some()) {
            let _ = call_method(tc, t, "dispatchEvent", &[ev.into()]);
        }
        send_iframe_net_report(tc, global, doc_opt, win_opt, v);
    }
    if tc.has_caught() {
        tc.reset();
    }
}

webidl_cb!(fn cb_dispatch_iframe_spv(scope, global, args) {
    if let Some(v) = as_obj(args.get(3)) {
        dispatch_iframe_spv(
            scope,
            global,
            as_obj(args.get(0)),
            as_obj(args.get(1)),
            as_obj(args.get(2)),
            v,
        );
    }
});

webidl_cb!(fn cb_dispatch_iframe_spv_microtask(scope, global, args) {
    if let Some(arr) = as_arr(args.data()) {
        if let Some(v) = idx_obj(scope, arr, 3) {
            let d0 = idx_obj(scope, arr, 0);
            let w0 = idx_obj(scope, arr, 1);
            let t0 = idx_obj(scope, arr, 2);
            dispatch_iframe_spv(scope, global, d0, w0, t0, v);
        }
    }
});

pub(super) fn queue_iframe_spvs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc_val: Local<'_, v8::Value>,
    win_val: Local<'_, v8::Value>,
    target_val: Local<'_, v8::Value>,
    violations: Local<'_, v8::Array>,
) {
    let eff_tgt = if target_val.boolean_value(scope) {
        target_val
    } else {
        doc_val
    };
    for i in 0..violations.length() {
        if let Some(v) = violations.get_index(scope, i) {
            let pack = v8::Array::new(scope, 4);
            pack.set_index(scope, 0, doc_val);
            pack.set_index(scope, 1, win_val);
            pack.set_index(scope, 2, eff_tgt);
            pack.set_index(scope, 3, v);
            if let Some(cb) = mk_rt_fn(scope, cb_dispatch_iframe_spv_microtask, pack.into(), 0) {
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
        }
    }
}

webidl_cb!(fn cb_queue_iframe_spvs(scope, global, args) {
    if let Some(violations) = as_arr(args.get(3)) {
        queue_iframe_spvs(scope, global, args.get(0), args.get(1), args.get(2), violations);
    }
});

fn join_comma(a: &mut String, b: &str) {
    if !b.is_empty() {
        if !a.is_empty() {
            a.push_str(", ");
        }
        a.push_str(b);
    }
}

webidl_cb!(fn cb_iframe_doc_parse_html_unsafe(scope, global, args, mut rv) {
    if let (Some(doc_ctor), Some(p_fn)) = (
        as_obj(args.data()),
        prop_obj(scope, global, "Document").and_then(|d| prop_fn(scope, d, "parseHTMLUnsafe")),
    ) {
        if let Some(res) = p_fn.call(scope, doc_ctor.into(), &[args.get(0)]) {
            rv.set(res);
        }
    }
});

webidl_cb!(fn cb_iframe_loc_get(scope, args, mut rv) {
    if let Some(loc) = as_arr(args.data()).and_then(|h| h.get_index(scope, 0)) {
        rv.set(loc);
    }
});

webidl_cb!(fn cb_iframe_loc_set(scope, args) {
    let Some(holder) = as_arr(args.data()) else {
        return;
    };
    let v = args.get(0);
    if as_obj(v).is_some_and(|vo| prop_bool(scope, vo, "_iframeEl")) {
        holder.set_index(scope, 0, v);
        return;
    }
    if let Some(loc) = idx_obj(scope, holder, 0) {
        set_prop(scope, loc, "href", v);
    }
});

webidl_cb!(fn cb_named_frame_get(scope, args, mut rv) {
    if let Some(el) = as_obj(args.data()).filter(|e| prop_bool(scope, *e, "isConnected")) {
        if let Some(cw) = get_prop(scope, el, "contentWindow") {
            rv.set(cw);
        }
    }
});

webidl_cb!(fn cb_iframe_eval_wrap(scope, global, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let (Some(orig_eval), Some(ops), Some(iframe_csp), Some(doc), Some(win), Some(el)) = (
        idx_fn(scope, ctx, 0),
        idx_obj(scope, ctx, 1),
        idx_obj(scope, ctx, 2),
        idx_obj(scope, ctx, 3),
        idx_obj(scope, ctx, 4),
        idx_obj(scope, ctx, 5),
    ) else {
        return;
    };
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if crate::webidl::v8_util::priv_get_bool(scope, global, b"diting#g:inJsUrlEval") {
        if let Some(res) = orig_eval.call(scope, args.this().into(), &fwd) {
            rv.set(res);
        }
        return;
    }
    let code_v = args.get(0);
    if code_v.is_string() {
        let payload = v8::Object::new(scope);
        set_prop_str(scope, payload, "kind", "eval");
        set_prop_bool(scope, payload, "isInline", false);
        set_prop(scope, payload, "inlineCode", code_v);
        let ev_res = eval_iframe_csp_action(scope, global, ops, Some(iframe_csp), Some(doc), payload.into());
        queue_iframe_spvs(scope, global, doc.into(), win.into(), doc.into(), ev_res.violations);
        if ev_res.blocked {
            let cw = {
                v8::tc_scope!(let tc, scope);
                let c = prop_obj(tc, el, "contentWindow");
                if tc.has_caught() {
                    tc.reset();
                    win
                } else {
                    c.unwrap_or(win)
                }
            };
            let msg = v8_str(
                scope,
                "Refused to evaluate a string as JavaScript because 'unsafe-eval' is not an allowed source of script in the following Content Security Policy directive.",
            );
            if let Some(ec) = prop_fn(scope, cw, "EvalError").or_else(|| prop_fn(scope, global, "EvalError")) {
                if let Some(err) = ec.new_instance(scope, &[msg.into()]) {
                    let ec_obj: Local<v8::Object> = ec.into();
                    if let Some(ep) = prop_obj(scope, ec_obj, "prototype") {
                        if err.get_prototype(scope).is_none_or(|p| !p.strict_equals(ep.into())) {
                            let _ = err.set_prototype(scope, ep.into());
                        }
                    }
                    if get_prop(scope, err, "constructor").is_none_or(|c| !c.strict_equals(ec_obj.into())) {
                        def_hidden_rw(scope, err, "constructor", ec_obj.into());
                    }
                    scope.throw_exception(err.into());
                    return;
                }
            }
            let e = v8::Exception::error(scope, msg);
            scope.throw_exception(e);
            return;
        }
    }

    let prev = crate::webidl::v8_util::priv_get(scope, global, b"diting#g:inWrappedIframeEval")
        .unwrap_or_else(|| v8::undefined(scope).into());
    crate::webidl::v8_util::priv_set_bool(scope, global, b"diting#g:inWrappedIframeEval", true);
    let (res_opt, exc_opt) = {
        v8::tc_scope!(let tc, scope);
        let r = orig_eval.call(tc, args.this().into(), &fwd);
        if tc.has_caught() {
            let e = tc.exception();
            tc.reset();
            (None, e)
        } else {
            (r, None)
        }
    };
    crate::webidl::v8_util::priv_set(scope, global, b"diting#g:inWrappedIframeEval", prev);
    if let Some(exc) = exc_opt {
        scope.throw_exception(exc);
    } else if let Some(res) = res_opt {
        rv.set(res);
    }
});

webidl_cb!(fn cb_iframe_websocket(scope, global, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(scope, "Failed to construct 'WebSocket': Please use the 'new' operator.");
        return;
    }
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let (Some(orig_ws), Some(ops), Some(iframe_csp), Some(doc), Some(win)) = (
        idx_fn(scope, ctx, 0),
        idx_obj(scope, ctx, 1),
        idx_obj(scope, ctx, 2),
        idx_obj(scope, ctx, 3),
        idx_obj(scope, ctx, 4),
    ) else {
        return;
    };
    let url_arg = args.get(0);
    let raw_url = if url_arg.boolean_value(scope) {
        url_arg.to_string(scope).map(|s| s.to_rust_string_lossy(scope)).unwrap_or_default()
    } else {
        String::new()
    };
    let base = {
        let u = truthy_str(scope, iframe_csp, "docUrl");
        if !u.is_empty() {
            u
        } else {
            prop_obj(scope, global, "location").map(|l| truthy_str(scope, l, "href")).unwrap_or_default()
        }
    };
    let ws_base = if base.len() >= 4 && base.as_bytes()[..4].eq_ignore_ascii_case(b"http") {
        format!("ws{}", &base[4..])
    } else {
        base
    };
    let resolved = resolve_url_str(&raw_url, &ws_base);

    let payload = v8::Object::new(scope);
    set_prop_str(scope, payload, "kind", "connect");
    set_prop_str(scope, payload, "targetUrl", &resolved);
    set_prop_bool(scope, payload, "isInline", false);
    let chk = eval_iframe_csp_action(scope, global, ops, Some(iframe_csp), Some(doc), payload.into());
    queue_iframe_spvs(scope, global, doc.into(), win.into(), doc.into(), chk.violations);
    if chk.blocked {
        throw_dom_exception(
            scope,
            &format!("Refused to connect to '{resolved}' because it violates the document's Content Security Policy."),
            "SecurityError",
        );
        return;
    }
    let inst = if args.length() > 1 {
        orig_ws.new_instance(scope, &[url_arg, args.get(1)])
    } else {
        orig_ws.new_instance(scope, &[url_arg])
    };
    if let Some(obj) = inst {
        rv.set(obj.into());
    }
});

webidl_cb!(fn cb_flush_iframe_spvs(scope, global, args) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let (doc, win) = (idx_obj(scope, pack, 0), idx_obj(scope, pack, 1));
    if let Some(errs) = idx_arr(scope, pack, 2) {
        for i in 0..errs.length() {
            if let Some(s) = idx_obj(scope, errs, i) {
                dispatch_simple_event(scope, global, s, "error");
            }
        }
    }
    if let Some(spvs) = idx_arr(scope, pack, 3) {
        for i in 0..spvs.length() {
            if let Some(pair) = idx_arr(scope, spvs, i) {
                if let Some(v) = idx_obj(scope, pair, 1) {
                    let tgt = idx_obj(scope, pair, 0);
                    dispatch_iframe_spv(scope, global, doc, win, tgt, v);
                }
            }
        }
    }
});

fn push_deferred_spvs(
    scope: &mut v8::PinScope<'_, '_>,
    deferred: Local<'_, v8::Array>,
    target: Local<'_, v8::Object>,
    violations: Local<'_, v8::Array>,
) {
    for vi in 0..violations.length() {
        if let Some(v) = violations.get_index(scope, vi) {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, target.into());
            pair.set_index(scope, 1, v);
            let dl = deferred.length();
            deferred.set_index(scope, dl, pair.into());
        }
    }
}

fn setup_iframe_csp_on_srcdoc<'s>(
    tc: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    iframe_resp_headers: Local<'_, v8::Map>,
    el: Local<'s, v8::Object>,
) {
    let (Some(doc), Some(win)) = (
        prop_obj(tc, el, "_iframeDoc"),
        prop_obj(tc, el, "_iframeWin"),
    ) else {
        return;
    };
    let doc_url = [truthy_str(tc, doc, "_url"), truthy_str(tc, doc, "URL")]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let is_local = doc_url.is_empty()
        || doc_url == "about:blank"
        || doc_url == "about:srcdoc"
        || doc_url.starts_with("blob:")
        || doc_url.starts_with("data:");
    let rec = (!doc_url.is_empty())
        .then(|| {
            let dk = v8_str(tc, &doc_url);
            iframe_resp_headers.get(tc, dk.into()).and_then(as_obj)
        })
        .flatten();

    let mut csp = rec.map(|r| truthy_str(tc, r, "csp")).unwrap_or_default();
    let mut csp_ro = rec.map(|r| truthy_str(tc, r, "cspRo")).unwrap_or_default();
    let mut required_csp = rec
        .map(|r| truthy_str(tc, r, "requiredCsp"))
        .unwrap_or_default();
    let mut ep = rec.map(|r| truthy_str(tc, r, "ep")).unwrap_or_default();
    let mut rt = rec.map(|r| truthy_str(tc, r, "rt")).unwrap_or_default();
    let ip_enf = rec.map(|r| truthy_str(tc, r, "ipEnf")).unwrap_or_default();
    let ip_ro = rec.map(|r| truthy_str(tc, r, "ipRo")).unwrap_or_default();

    let mut effective_doc_url = doc_url.clone();
    if is_local {
        let pcsp =
            prop_obj(tc, el, "_parentWin").and_then(|p| prop_obj(tc, p, "__diting_iframeCsp"));
        if let Some(pdu) = pcsp
            .map(|pc| truthy_str(tc, pc, "docUrl"))
            .filter(|u| is_http_url(u))
        {
            effective_doc_url = pdu;
        } else if let Some(h) = prop_obj(tc, global, "location")
            .map(|l| truthy_str(tc, l, "href"))
            .filter(|h| is_http_url(h))
        {
            effective_doc_url = h;
        }
        if let Some(pc) = pcsp {
            join_comma(&mut csp, &truthy_str(tc, pc, "csp"));
            join_comma(&mut csp_ro, &truthy_str(tc, pc, "cspRo"));
            if required_csp.is_empty() {
                required_csp = truthy_str(tc, pc, "requiredCsp");
            }
            if ep.is_empty() {
                ep = truthy_str(tc, pc, "ep");
            }
            if rt.is_empty() {
                rt = truthy_str(tc, pc, "rt");
            }
        } else if let Some(top_raw) = prop_fn(tc, ops, "op_csp_get_serialized")
            .and_then(|f| f.call(tc, ops.into(), &[]))
            .filter(|v| v.boolean_value(tc))
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc))
            .filter(|s| !s.is_empty())
        {
            if let Some(to) = parse_json_obj(tc, &top_raw) {
                join_comma(&mut csp, &truthy_str(tc, to, "csp"));
                join_comma(&mut csp_ro, &truthy_str(tc, to, "cspRo"));
                if ep.is_empty() {
                    ep = truthy_str(tc, to, "ep");
                }
                if rt.is_empty() {
                    rt = truthy_str(tc, to, "rt");
                }
            } else {
                join_comma(&mut csp, &top_raw);
            }
        }
        let active_req = truthy_str(tc, el, "__diting_activeRequiredCsp");
        if !active_req.is_empty() {
            join_comma(&mut csp, &active_req);
            if required_csp.is_empty() {
                required_csp = active_req;
            }
        }
    }

    let mut meta_policies: Vec<String> = Vec::new();
    let mut seen_meta: HashSet<String> = HashSet::new();
    let mut push_meta = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && seen_meta.insert(t.to_string()) {
            meta_policies.push(t.to_string());
        }
    };
    if let Some(rm) = rec.and_then(|r| prop_arr(tc, r, "rawMetaPolicies")) {
        for i in 0..rm.length() {
            if let Some(s) = rm
                .get_index(tc, i)
                .filter(|v| v.boolean_value(tc))
                .and_then(|v| v.to_string(tc))
            {
                push_meta(&s.to_rust_string_lossy(tc));
            }
        }
    }
    if doc_url == "about:srcdoc"
        && crate::webidl::v8_util::priv_get_fn(tc, global, b"diting#g:parseRawMetaCsp").is_some()
    {
        for mp in extract_raw_meta_csp(&elem_attr_str(tc, el, "srcdoc")) {
            push_meta(&mp);
        }
    }
    let root = prop_obj(tc, doc, "_root");
    if let Some(r) = root.filter(|r| prop_fn(tc, *r, "querySelectorAll").is_some()) {
        for m in qsa_objs(tc, r, "meta") {
            if elem_attr_str(tc, m, "http-equiv")
                .trim()
                .eq_ignore_ascii_case("content-security-policy")
            {
                push_meta(&elem_attr_str(tc, m, "content"));
            }
        }
    }

    let mp_arr = v8::Array::new(tc, meta_policies.len() as i32);
    for (idx, mp) in meta_policies.iter().enumerate() {
        let sv = v8_str(tc, mp);
        mp_arr.set_index(tc, idx as u32, sv.into());
    }
    let final_doc_url = [
        effective_doc_url,
        doc_url.clone(),
        prop_obj(tc, global, "location")
            .map(|l| truthy_str(tc, l, "href"))
            .unwrap_or_default(),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();

    let iframe_csp = v8::Object::new(tc);
    set_prop_str(tc, iframe_csp, "docUrl", &final_doc_url);
    set_prop_bool(tc, iframe_csp, "isLocal", is_local);
    set_prop_str(tc, iframe_csp, "csp", &csp);
    set_prop_str(tc, iframe_csp, "cspRo", &csp_ro);
    set_prop(tc, iframe_csp, "metaPolicies", mp_arr.into());
    set_prop_str(tc, iframe_csp, "requiredCsp", &required_csp);
    set_prop_str(tc, iframe_csp, "ep", &ep);
    set_prop_str(tc, iframe_csp, "rt", &rt);
    set_prop_str(tc, iframe_csp, "ipEnf", &ip_enf);
    set_prop_str(tc, iframe_csp, "ipRo", &ip_ro);
    {
        v8::tc_scope!(let itc, tc);
        def_hidden_rw(itc, doc, "__diting_iframeCsp", iframe_csp.into());
        def_hidden_rw(itc, win, "__diting_iframeCsp", iframe_csp.into());
        if itc.has_caught() {
            itc.reset();
            set_prop(itc, doc, "__diting_iframeCsp", iframe_csp.into());
            set_prop(itc, win, "__diting_iframeCsp", iframe_csp.into());
        }
    }

    // Per-iframe `Document` metadata + `parseHTMLUnsafe`.
    {
        v8::tc_scope!(let itc, tc);
        if let Some(g_doc) = prop_fn(itc, global, "Document") {
            let g_obj: Local<v8::Object> = g_doc.into();
            let cur_wdoc = prop_obj(itc, win, "Document");
            let doc_ctor = match cur_wdoc {
                Some(wd) if !wd.strict_equals(g_obj.into()) => Some(wd),
                _ => object_create(itc, g_obj),
            };
            if let Some(dc) = doc_ctor {
                def_hidden_rw(itc, dc, "__diting_iframeCsp", iframe_csp.into());
                def_hidden_rw(itc, dc, "__diting_iframeDoc", doc.into());
                def_hidden_rw(itc, dc, "__diting_iframeWin", win.into());
                if let Some(phu) = make_native_fn(
                    itc,
                    cb_iframe_doc_parse_html_unsafe,
                    "parseHTMLUnsafe",
                    1,
                    Some(dc.into()),
                ) {
                    def_hidden_rw(itc, dc, "parseHTMLUnsafe", phu.into());
                }
                if cur_wdoc.is_none_or(|wd| !wd.strict_equals(dc.into())) {
                    v8::tc_scope!(let d2, itc);
                    def_hidden_rw(d2, win, "Document", dc.into());
                    if d2.has_caught() {
                        d2.reset();
                        set_prop(d2, win, "Document", dc.into());
                    }
                }
            }
        }
        if itc.has_caught() {
            itc.reset();
        }
    }

    // Non-configurable `win.name`, `win.location` setter, named-frame getter on `pwin`.
    {
        v8::tc_scope!(let itc, tc);
        if let Some(h) = obj_helpers(itc, global) {
            let fname = elem_attr_str(itc, el, "name");
            let name_k: Local<Name> = v8_str(itc, "name").into();
            let nd = get_own_desc(itc, &h, win, name_k);
            if nd.is_none_or(|d| prop_bool(itc, d, "configurable")) {
                let wname = truthy_str(itc, win, "name");
                let nv = v8_str(itc, if !wname.is_empty() { &wname } else { &fname });
                let _ =
                    win.define_own_property(itc, name_k, nv.into(), PropertyAttribute::DONT_DELETE);
            }
            let loc_k: Local<Name> = v8_str(itc, "location").into();
            if let Some(ld) = get_own_desc(itc, &h, win, loc_k) {
                let vk = v8_str(itc, "value");
                if prop_bool(itc, ld, "configurable") && ld.has(itc, vk.into()) == Some(true) {
                    if let Some(loc_obj) = prop_obj(itc, ld, "value") {
                        let holder = v8::Array::new(itc, 1);
                        holder.set_index(itc, 0, loc_obj.into());
                        let gf = make_native_fn(
                            itc,
                            cb_iframe_loc_get,
                            "get location",
                            0,
                            Some(holder.into()),
                        );
                        let sf = make_native_fn(
                            itc,
                            cb_iframe_loc_set,
                            "set location",
                            1,
                            Some(holder.into()),
                        );
                        define_accessor(itc, &h, win, loc_k, gf, sf, true, true);
                    }
                }
            }
            if !fname.is_empty() {
                let pwin = prop_obj(itc, el, "_parentWin").unwrap_or(global);
                let fk: Local<Name> = v8_str(itc, &fname).into();
                let pd = get_own_desc(itc, &h, pwin, fk);
                let can_def = pd.is_none_or(|d| {
                    prop_bool(itc, d, "configurable")
                        && prop_obj(itc, d, "get")
                            .is_some_and(|g| prop_bool(itc, g, "_ditingNamedFrame"))
                });
                if can_def {
                    if let Some(g) = make_native_fn(itc, cb_named_frame_get, "", 0, Some(el.into()))
                    {
                        set_prop_bool(itc, g.into(), "_ditingNamedFrame", true);
                        define_accessor(itc, &h, pwin, fk, Some(g), None, false, true);
                    }
                }
            }
        }
        if itc.has_caught() {
            itc.reset();
        }
    }

    // Stamp iframe CSP metadata onto isolated TrustedTypePolicyFactory.
    {
        v8::tc_scope!(let itc, tc);
        if let Some(ftt) = prop_obj(itc, win, "trustedTypes") {
            if !get_prop(itc, global, "trustedTypes").is_some_and(|gtt| ftt.strict_equals(gtt)) {
                def_hidden_rw(itc, ftt, "__diting_iframeCsp", iframe_csp.into());
                def_hidden_rw(itc, ftt, "__diting_iframeDoc", doc.into());
                def_hidden_rw(itc, ftt, "__diting_iframeWin", win.into());
            }
        }
        if itc.has_caught() {
            itc.reset();
        }
    }

    if !doc_url.is_empty() && !is_local {
        let dk = v8_str(tc, &doc_url);
        if !iframe_resp_headers.has(tc, dk.into()).unwrap_or(false) {
            let _ = iframe_resp_headers.set(tc, dk.into(), iframe_csp.into());
        }
    }
    if csp.is_empty() && csp_ro.is_empty() && meta_policies.is_empty() {
        return;
    }

    // Wrap iframe `win.eval`.
    if let Some(orig_eval) =
        prop_fn(tc, win, "eval").filter(|f| !prop_bool(tc, (*f).into(), "__ditingCspWrapped"))
    {
        let ctx = v8::Array::new(tc, 6);
        ctx.set_index(tc, 0, orig_eval.into());
        ctx.set_index(tc, 1, ops.into());
        ctx.set_index(tc, 2, iframe_csp.into());
        ctx.set_index(tc, 3, doc.into());
        ctx.set_index(tc, 4, win.into());
        ctx.set_index(tc, 5, el.into());
        if let Some(we) = make_native_fn(tc, cb_iframe_eval_wrap, "eval", 1, Some(ctx.into())) {
            set_prop_bool(tc, we.into(), "__ditingCspWrapped", true);
            v8::tc_scope!(let itc, tc);
            set_prop(itc, win, "eval", we.into());
            if itc.has_caught() {
                itc.reset();
            }
        }
    }

    // Wrap iframe `win.WebSocket`.
    if let Some(g_ws) = prop_fn(tc, global, "WebSocket") {
        let win_ws = prop_fn(tc, win, "WebSocket");
        if !win_ws.is_some_and(|w| prop_bool(tc, w.into(), "__ditingCspWrapped")) {
            let orig_ws = win_ws.unwrap_or(g_ws);
            let ctx = v8::Array::new(tc, 5);
            ctx.set_index(tc, 0, orig_ws.into());
            ctx.set_index(tc, 1, ops.into());
            ctx.set_index(tc, 2, iframe_csp.into());
            ctx.set_index(tc, 3, doc.into());
            ctx.set_index(tc, 4, win.into());
            if let Some(wws) = make_ctor(tc, cb_iframe_websocket, "WebSocket", 2, Some(ctx.into()))
            {
                let wws_obj: Local<v8::Object> = wws.into();
                if let Some(proto) = get_prop(tc, orig_ws.into(), "prototype") {
                    set_prop(tc, wws_obj, "prototype", proto);
                }
                for (k, v) in [
                    ("CONNECTING", 0),
                    ("OPEN", 1),
                    ("CLOSING", 2),
                    ("CLOSED", 3),
                ] {
                    set_prop_i32(tc, wws_obj, k, v);
                }
                set_prop_bool(tc, wws_obj, "__ditingCspWrapped", true);
                v8::tc_scope!(let itc, tc);
                set_prop(itc, win, "WebSocket", wws_obj.into());
                if itc.has_caught() {
                    itc.reset();
                }
            }
        }
    }

    // Enforce HTTP CSP `sandbox` without `allow-scripts`.
    let sandbox_blocks = !csp.is_empty() && {
        let p = v8::Object::new(tc);
        set_prop_str(tc, p, "kind", "sandbox-check");
        eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into()).blocked
    };
    if sandbox_blocks {
        if let Some(r) = root.filter(|r| prop_fn(tc, *r, "querySelectorAll").is_some()) {
            for s in qsa_objs(tc, r, "script") {
                set_prop_bool(tc, s, "_ditingIframeScriptStarted", true);
            }
        }
    }

    // Enforce CSP on parser-inserted `<script>` and `<style>` elements in the iframe.
    let deferred_spvs = v8::Array::new(tc, 0);
    let deferred_errs = v8::Array::new(tc, 0);
    let db = truthy_str(tc, doc, "baseURI");
    let base_uri = if is_http_url(&db) {
        db
    } else if !final_doc_url.is_empty() {
        final_doc_url
    } else {
        prop_obj(tc, global, "location")
            .map(|l| truthy_str(tc, l, "href"))
            .unwrap_or_default()
    };

    if !sandbox_blocks {
        if let Some(r) = root.filter(|r| prop_fn(tc, *r, "querySelectorAll").is_some()) {
            for s in qsa_objs(tc, r, "script") {
                if prop_bool(tc, s, "_ditingIframeScriptStarted") {
                    continue;
                }
                let ty = elem_attr_str(tc, s, "type").trim().to_ascii_lowercase();
                if !ty.is_empty()
                    && !matches!(
                        ty.as_str(),
                        "text/javascript"
                            | "module"
                            | "application/javascript"
                            | "application/ecmascript"
                            | "importmap"
                    )
                {
                    continue;
                }
                let raw_src_attr = [elem_attr_str(tc, s, "src"), elem_attr_str(tc, s, "href")]
                    .into_iter()
                    .find(|x| !x.is_empty())
                    .unwrap_or_else(|| {
                        let (ns, hk) = (
                            v8_str(tc, "http://www.w3.org/1999/xlink"),
                            v8_str(tc, "href"),
                        );
                        call_method(tc, s, "getAttributeNS", &[ns.into(), hk.into()])
                            .filter(|v| v.boolean_value(tc))
                            .and_then(|v| v.to_string(tc))
                            .map(|v| v.to_rust_string_lossy(tc))
                            .unwrap_or_default()
                    });
                let (raw_trimmed, nonce) = (raw_src_attr.trim(), nonce_of(tc, s));
                if !raw_trimmed.is_empty() {
                    let p = v8::Object::new(tc);
                    set_prop_str(tc, p, "kind", "script");
                    set_prop_str(tc, p, "targetUrl", &resolve_url_str(raw_trimmed, &base_uri));
                    set_prop_str(tc, p, "rawSrc", &raw_src_attr);
                    set_prop_str(tc, p, "nonce", &nonce);
                    let integ = elem_attr_str(tc, s, "integrity");
                    set_prop_str(tc, p, "integrity", &integ);
                    set_prop_bool(tc, p, "isInline", false);
                    let chk = eval_iframe_csp_action(
                        tc,
                        global,
                        ops,
                        Some(iframe_csp),
                        Some(doc),
                        p.into(),
                    );
                    push_deferred_spvs(tc, deferred_spvs, s, chk.violations);
                    if chk.blocked {
                        set_prop_bool(tc, s, "_ditingIframeScriptStarted", true);
                        let el_len = deferred_errs.length();
                        deferred_errs.set_index(tc, el_len, s.into());
                    }
                } else {
                    let txt = truthy_str(tc, s, "textContent");
                    if txt.is_empty() {
                        continue;
                    }
                    let p = v8::Object::new(tc);
                    set_prop_str(tc, p, "kind", "script");
                    set_prop_bool(tc, p, "isInline", true);
                    set_prop_str(tc, p, "inlineCode", &txt);
                    set_prop_str(tc, p, "nonce", &nonce);
                    let chk = eval_iframe_csp_action(
                        tc,
                        global,
                        ops,
                        Some(iframe_csp),
                        Some(doc),
                        p.into(),
                    );
                    push_deferred_spvs(tc, deferred_spvs, s, chk.violations);
                    if chk.blocked {
                        set_prop_bool(tc, s, "_ditingIframeScriptStarted", true);
                    }
                }
            }
            for st in qsa_objs(tc, r, "style") {
                let txt = truthy_str(tc, st, "textContent");
                if txt.is_empty() {
                    continue;
                }
                let p = v8::Object::new(tc);
                set_prop_str(tc, p, "kind", "style");
                set_prop_bool(tc, p, "isInline", true);
                set_prop_str(tc, p, "inlineCode", &txt);
                let st_nonce = nonce_of(tc, st);
                set_prop_str(tc, p, "nonce", &st_nonce);
                let chk =
                    eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into());
                push_deferred_spvs(tc, deferred_spvs, st, chk.violations);
                if chk.blocked {
                    v8::tc_scope!(let itc, tc);
                    set_prop_str(itc, st, "textContent", "");
                    if itc.has_caught() {
                        itc.reset();
                    }
                }
            }
        }
    }

    for i in 0..deferred_spvs.length() {
        if let Some(v) = idx_arr(tc, deferred_spvs, i).and_then(|p| idx_obj(tc, p, 1)) {
            send_iframe_net_report(tc, global, Some(doc), Some(win), v);
        }
    }
    if (deferred_spvs.length() > 0 || deferred_errs.length() > 0)
        && prop_fn(tc, doc, "addEventListener").is_some()
    {
        let pack = v8::Array::new(tc, 4);
        pack.set_index(tc, 0, doc.into());
        pack.set_index(tc, 1, win.into());
        pack.set_index(tc, 2, deferred_errs.into());
        pack.set_index(tc, 3, deferred_spvs.into());
        if let Some(cb) = make_native_fn(
            tc,
            cb_flush_iframe_spvs,
            "_ditingFlushIframeSpvs",
            0,
            Some(pack.into()),
        ) {
            let opts = v8::Object::new(tc);
            set_prop_bool(tc, opts, "once", true);
            let ev_n = v8_str(tc, "DOMContentLoaded");
            let _ = call_method(
                tc,
                doc,
                "addEventListener",
                &[ev_n.into(), cb.into(), opts.into()],
            );
        }
    }
}

webidl_cb!(fn cb_run_srcdoc_scripts_wrap(scope, global, args, mut rv) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let (Some(orig_run), Some(ops), Some(iframe_resp_headers)) = (
        idx_fn(scope, cfg, 0),
        idx_obj(scope, cfg, 1),
        idx_map(scope, cfg, 2),
    ) else {
        return;
    };
    if let Some(el) = as_obj(args.get(0)) {
        v8::tc_scope!(let tc, scope);
        setup_iframe_csp_on_srcdoc(tc, global, ops, iframe_resp_headers, el);
        if tc.has_caught() {
            tc.reset();
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = orig_run.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
});

pub(super) fn install_iframe_csp_hooks<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'s, v8::Object>,
    iframe_resp_headers: Local<'s, v8::Map>,
) {
    if let Some(f) = make_native_fn(scope, cb_dispatch_iframe_spv, "dispatchIframeSpv", 4, None) {
        crate::webidl::v8_util::priv_set(scope, global, b"diting#g:dispatchIframeSpv", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_queue_iframe_spvs, "queueIframeSpvs", 4, None) {
        crate::webidl::v8_util::priv_set(scope, global, b"diting#g:queueIframeSpvs", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_eval_iframe_csp_action,
        "evalIframeCspAction",
        5,
        Some(ops.into()),
    ) {
        crate::webidl::v8_util::priv_set(scope, global, b"diting#g:evalIframeCspAction", f.into());
    }
    if let Some(orig_run) = prop_fn(scope, global, "_runSrcdocScripts")
        .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspWrapped"))
    {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, orig_run.into());
        cfg.set_index(scope, 1, ops.into());
        cfg.set_index(scope, 2, iframe_resp_headers.into());
        if let Some(w) = make_native_fn(
            scope,
            cb_run_srcdoc_scripts_wrap,
            "_runSrcdocScripts",
            2,
            Some(cfg.into()),
        ) {
            set_prop_bool(scope, w.into(), "__ditingCspWrapped", true);
            set_prop(scope, global, "_runSrcdocScripts", w.into());
        }
    }
}
