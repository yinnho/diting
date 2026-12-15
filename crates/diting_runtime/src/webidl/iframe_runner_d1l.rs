//! Phase D1l: Native `srcdoc` / fetched `<iframe>` subdocument script runner
//! (`_runSrcdocScripts`, `eval_in_frame`, `finish_srcdoc`), split out of
//! `iframe_registry_d1l.rs`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::iframe_registry_d1l::{attach_frame_to, ir_state};
use super::worker_module_d1m::transform_worker_module_source;

fn is_seq_live(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) -> bool {
    if seq.is_undefined() {
        return true;
    }
    get_prop(scope, el, "_iframeLoadSeq").is_some_and(|v| v.strict_equals(seq))
}

fn adj_inflight_iframes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    delta: i32,
) {
    let cur = get_prop(scope, global, "__diting_inflightIframes")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = (cur + delta).max(0);
    let nv = v8::Integer::new(scope, next);
    set_prop(scope, global, "__diting_inflightIframes", nv.into());
}

fn begin_srcdoc_inflight<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    adj_inflight_iframes(scope, global, 1);
    let g = v8::Array::new(scope, 1);
    let t = v8::Boolean::new(scope, true);
    g.set_index(scope, 0, t.into());
    g
}

fn end_srcdoc_inflight(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    guard: Option<Local<'_, v8::Array>>,
) {
    let Some(guard) = guard else {
        return;
    };
    if guard
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let f = v8::Boolean::new(scope, false);
        guard.set_index(scope, 0, f.into());
        adj_inflight_iframes(scope, global, -1);
    }
}

pub(super) fn dispatch_script_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script_el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, ev_type);
        v8::tc_scope!(let tc, scope);
        if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into()]) {
            let _ = call_method(tc, script_el, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn dispatch_frame_event(
    scope: &mut v8::PinScope<'_, '_>,
    ev_ctor: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    bubbles: bool,
) {
    let ty = v8_str(scope, ev_type);
    let init = v8::Object::new(scope);
    let b = v8::Boolean::new(scope, bubbles);
    let c = v8::Boolean::new(scope, false);
    set_prop(scope, init, "bubbles", b.into());
    set_prop(scope, init, "cancelable", c.into());
    v8::tc_scope!(let tc, scope);
    if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into(), init.into()]) {
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
}

fn finish_srcdoc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) {
    if !is_seq_live(scope, el, seq) {
        return;
    }
    let ev_ctor =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let doc = get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let win = get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let (Some(doc), Some(win), Some(ev_ctor)) = (doc, win, ev_ctor) {
        let saved_inc = super::iframe_nav_d1n::swap_incumbent_window(scope, global, win.into());
        let inter = v8_str(scope, "interactive");
        set_prop(scope, doc, "_readyState", inter.into());
        dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
        if is_seq_live(scope, el, seq) {
            dispatch_frame_event(scope, ev_ctor, doc, "DOMContentLoaded", true);
        }
        if is_seq_live(scope, el, seq) {
            let comp = v8_str(scope, "complete");
            set_prop(scope, doc, "_readyState", comp.into());
            dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
            if get_prop(scope, win, "onload").is_none_or(|v| v.is_null_or_undefined()) {
                let onload_k = v8_str(scope, "onload");
                if let Some(code) = get_prop(scope, doc, "body")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|b| call_method(scope, b, "getAttribute", &[onload_k.into()]))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.trim().is_empty())
                {
                    let nl = v8::null(scope);
                    eval_in_frame(scope, global, el, doc, win, seq, nl.into(), &code);
                }
            }
            if is_seq_live(scope, el, seq) {
                let win_et =
                    super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, win);
                dispatch_frame_event(scope, ev_ctor, win_et, "load", false);
            }
        }
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved_inc);
    }
    if !is_seq_live(scope, el, seq) {
        return;
    }
    if get_prop(scope, global, "__diting_frameEvent").is_some_and(|v| v.is_function()) {
        let nk = v8_str(scope, "navigated");
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__diting_frameEvent", &[nk.into(), el.into()]);
    }
    if let Some(ev_ctor) = ev_ctor {
        dispatch_frame_event(scope, ev_ctor, el, "load", false);
    }
}

const IFRAME_MOD_BINDINGS: &[&str] = &[
    "window",
    "self",
    "globalThis",
    "document",
    "location",
    "frames",
    "parent",
    "top",
    "frameElement",
    "history",
    "localStorage",
    "sessionStorage",
    "addEventListener",
    "removeEventListener",
    "dispatchEvent",
    "postMessage",
    "innerWidth",
    "innerHeight",
    "origin",
    "name",
];

fn is_valid_mod_param_ident(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || !(b[0].is_ascii_alphabetic() || b[0] == b'_' || b[0] == b'$') {
        return false;
    }
    if !b[1..]
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$')
    {
        return false;
    }
    !matches!(
        s,
        "await"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "let"
            | "new"
            | "null"
            | "return"
            | "static"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
            | "arguments"
            | "eval"
            | "__import_meta"
            | "__worker_import"
            | "__exports"
    )
}

fn resolve_iframe_module_url(spec: &str, base_url: &str) -> String {
    if spec.starts_with("http://")
        || spec.starts_with("https://")
        || spec.starts_with("data:")
        || spec.starts_with("blob:")
    {
        return spec.to_string();
    }
    url::Url::parse(base_url)
        .ok()
        .and_then(|b| b.join(spec).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| spec.to_string())
}

fn iframe_promise_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, pctor, "reject", &[err])
}

/// Evaluate an ES module (`<script type="module">` inline/external or static/dynamic
/// `import` inside an iframe) inside the iframe's window/document scope with strict
/// mode, `this === undefined`, `document.currentScript === null`, `import.meta`,
/// `export`, and async `import(...)` support (HTML §4.12.1.1).
#[allow(clippy::too_many_arguments)]
pub(super) fn eval_module_in_frame<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    module_url: &str,
    code: &str,
    cache_key: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    if !is_seq_live(scope, el, seq) {
        return None;
    }
    let mod_cache = match get_prop(scope, win, "_iframeModCache")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            set_prop(scope, win, "_iframeModCache", m.into());
            m
        }
    };
    if let Some(ck) = cache_key {
        let ckv = v8_str(scope, ck);
        if mod_cache.has(scope, ckv.into()).unwrap_or(false) {
            return mod_cache.get(scope, ckv.into());
        }
    }

    let (transformed, _) = transform_worker_module_source(code);
    let body = format!("\"use strict\";\n{transformed}\nreturn __exports;");

    let async_ctor = {
        v8::tc_scope!(let tc, scope);
        let expr = v8_str(tc, "(async function(){}).constructor");
        v8::Script::compile(tc, expr, None)
            .and_then(|s| s.run(tc))
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    }?;

    // Collect standard iframe realm bindings plus any user-defined own enumerable
    // JS identifiers on `win` (skipping the ~350 host-mirrored Proxy wrappers so
    // globals set by earlier classic scripts in the iframe are always visible).
    let mut extra_names: Vec<String> = Vec::new();
    let mut extra_vals: Vec<Local<v8::Value>> = Vec::new();
    if let Some(keys) = win.get_own_property_names(
        scope,
        v8::GetPropertyNamesArgsBuilder::new()
            .mode(v8::KeyCollectionMode::OwnOnly)
            .property_filter(v8::PropertyFilter::ONLY_ENUMERABLE | v8::PropertyFilter::SKIP_SYMBOLS)
            .build(),
    ) {
        for ki in 0..keys.length() {
            if extra_names.len() >= 128 {
                break;
            }
            let Some(kv) = keys.get_index(scope, ki) else {
                continue;
            };
            let ks = kv.to_rust_string_lossy(scope);
            if !is_valid_mod_param_ident(&ks) || IFRAME_MOD_BINDINGS.contains(&ks.as_str()) {
                continue;
            }
            let Ok(k_name) = Local::<v8::Name>::try_from(kv) else {
                continue;
            };
            let g_has = global.has_own_property(scope, k_name).unwrap_or(false);
            let Some(wv) = win.get(scope, kv) else {
                continue;
            };
            if g_has {
                if wv.is_proxy() {
                    continue;
                }
                if let Some(gv) = global.get(scope, kv) {
                    if wv.strict_equals(gv) {
                        continue;
                    }
                }
            }
            extra_names.push(ks);
            extra_vals.push(wv);
        }
    }

    let mut param_vals: Vec<Local<v8::Value>> =
        Vec::with_capacity(IFRAME_MOD_BINDINGS.len() + extra_names.len() + 4);
    for &p in IFRAME_MOD_BINDINGS {
        param_vals.push(v8_str(scope, p).into());
    }
    for k in &extra_names {
        param_vals.push(v8_str(scope, k).into());
    }
    param_vals.push(v8_str(scope, "__import_meta").into());
    param_vals.push(v8_str(scope, "__worker_import").into());
    param_vals.push(v8_str(scope, "__exports").into());
    param_vals.push(v8_str(scope, &body).into());

    let compiled = {
        v8::tc_scope!(let tc, scope);
        let fn_obj = async_ctor.new_instance(tc, &param_vals);
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            Err(ex)
        } else {
            Ok(fn_obj
                .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok()))
        }
    };
    let async_fn = match compiled {
        Ok(Some(f)) => f,
        Err(ex) => {
            let p = iframe_promise_reject(scope, global, ex)?;
            if let Some(ck) = cache_key {
                let ckv = v8_str(scope, ck);
                let _ = mod_cache.set(scope, ckv.into(), p);
            }
            return Some(p);
        }
        Ok(None) => return None,
    };

    // Build `import.meta = { url, resolve(spec) }`
    let url_v = v8_str(scope, module_url);
    let import_meta = v8::Object::new(scope);
    set_prop(scope, import_meta, "url", url_v.into());
    let rmeta_ctx = v8::Array::new(scope, 2);
    let k6 = v8::Integer::new(scope, 6);
    rmeta_ctx.set_index(scope, 0, k6.into());
    rmeta_ctx.set_index(scope, 1, url_v.into());
    let resolve_fn = mk_fn(scope, cb_run_srcdoc_cb, "resolve", 1, rmeta_ctx.into());
    set_prop(scope, import_meta, "resolve", resolve_fn.into());

    // Build `__worker_import(specifier)` bound to iframe context:
    // [kind=5, slot, el, seq, doc, win, module_url]
    let imp_ctx = v8::Array::new(scope, 7);
    let k5 = v8::Integer::new(scope, 5);
    let sv = v8::Integer::new(scope, slot);
    imp_ctx.set_index(scope, 0, k5.into());
    imp_ctx.set_index(scope, 1, sv.into());
    imp_ctx.set_index(scope, 2, el.into());
    imp_ctx.set_index(scope, 3, seq);
    imp_ctx.set_index(scope, 4, doc.into());
    imp_ctx.set_index(scope, 5, win.into());
    imp_ctx.set_index(scope, 6, url_v.into());
    let iframe_import_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 1, imp_ctx.into());

    // Prototype-less Module namespace object
    let exports_obj = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|oc| {
            let nv: Local<v8::Value> = v8::null(scope).into();
            call_method(scope, oc, "create", &[nv])
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| v8::Object::new(scope));
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    let mod_tag = v8_str(scope, "Module");
    let mut tag_desc = v8::PropertyDescriptor::new_from_value_writable(mod_tag.into(), false);
    tag_desc.set_enumerable(false);
    tag_desc.set_configurable(false);
    let _ = exports_obj.define_property(scope, sym_tag.into(), &tag_desc);

    let win_view = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, win);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let bind_win_method = |sc: &mut v8::PinScope<'s, '_>, name: &str| -> Local<'s, v8::Value> {
        let Some(v) = get_prop(sc, win, name) else {
            return undef;
        };
        if let Ok(f) = Local::<v8::Function>::try_from(v) {
            let recv: Local<v8::Value> = if matches!(
                name,
                "addEventListener" | "removeEventListener" | "dispatchEvent"
            ) {
                win_view.into()
            } else {
                win.into()
            };
            if let Some(bound) = call_method(sc, f.into(), "bind", &[recv]) {
                return bound;
            }
        }
        v
    };

    let mut call_args: Vec<Local<v8::Value>> =
        Vec::with_capacity(IFRAME_MOD_BINDINGS.len() + extra_names.len() + 3);
    for &p in IFRAME_MOD_BINDINGS {
        let val = match p {
            "window" | "self" | "globalThis" | "frames" => win_view.into(),
            "document" => doc.into(),
            "parent" => get_prop(scope, win, "parent")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| global.into()),
            "top" => global.into(),
            "frameElement" => el.into(),
            "history" => get_prop(scope, win, "history")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, global, "history"))
                .unwrap_or(undef),
            "addEventListener" | "removeEventListener" | "dispatchEvent" | "postMessage" => {
                bind_win_method(scope, p)
            }
            _ => get_prop(scope, win, p).unwrap_or(undef),
        };
        call_args.push(val);
    }
    for v in extra_vals {
        call_args.push(v);
    }
    call_args.push(import_meta.into());
    call_args.push(iframe_import_fn.into());
    call_args.push(exports_obj.into());

    let prev_cs = get_prop(scope, doc, "_currentScript").unwrap_or_else(|| v8::null(scope).into());
    let saved_inc = super::iframe_nav_d1n::swap_incumbent_window(scope, global, win.into());
    let nl: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, doc, "_currentScript", nl);
    if !super::iframe_nav_d1n::is_sandboxed_opaque(scope, el) {
        set_prop(scope, win, "frameElement", el.into());
    }
    let run_promise = {
        v8::tc_scope!(let tc, scope);
        let res = async_fn.call(tc, undef, &call_args);
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or(undef);
            tc.reset();
            iframe_promise_reject(tc, global, ex)
        } else {
            res
        }
    };
    set_prop(scope, doc, "_currentScript", prev_cs);
    super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved_inc);

    if let (Some(p), Some(ck)) = (run_promise, cache_key) {
        let ckv = v8_str(scope, ck);
        let _ = mod_cache.set(scope, ckv.into(), p);
    }
    run_promise
}

pub(super) fn attach_iframe_module_error_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    promise_val: Local<'s, v8::Value>,
    s_el: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Value>> {
    let p_obj = Local::<v8::Object>::try_from(promise_val).ok()?;
    let ok_ctx = v8::Array::new(scope, 2);
    let k8 = v8::Integer::new(scope, 8);
    ok_ctx.set_index(scope, 0, k8.into());
    if let Some(s) = s_el {
        ok_ctx.set_index(scope, 1, s.into());
    }
    let on_ok = mk_fn(scope, cb_run_srcdoc_cb, "", 0, ok_ctx.into());

    let err_ctx = v8::Array::new(scope, 2);
    let k9 = v8::Integer::new(scope, 9);
    err_ctx.set_index(scope, 0, k9.into());
    if let Some(s) = s_el {
        err_ctx.set_index(scope, 1, s.into());
    }
    let on_err = mk_fn(scope, cb_run_srcdoc_cb, "", 1, err_ctx.into());
    call_method(scope, p_obj, "then", &[on_ok.into(), on_err.into()])
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_in_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    current_script: Local<'_, v8::Value>,
    code: &str,
) {
    if !is_seq_live(scope, el, seq) {
        return;
    }
    let prepared = super::iframe_proxy_d1n::prepare_iframe_classic_script(code);
    let code_s = v8_str(scope, &prepared);
    let prev_cs = get_prop(scope, doc, "_currentScript").unwrap_or_else(|| v8::null(scope).into());
    let prev_wa = get_prop(scope, doc, "_writeAnchor").unwrap_or_else(|| v8::null(scope).into());
    let saved_inc = super::iframe_nav_d1n::swap_incumbent_window(scope, global, win.into());
    set_prop(scope, doc, "_currentScript", current_script);
    set_prop(scope, doc, "_writeAnchor", current_script);
    if !super::iframe_nav_d1n::is_sandboxed_opaque(scope, el) {
        set_prop(scope, win, "frameElement", el.into());
    }
    let caught = {
        v8::tc_scope!(let tc, scope);
        let _ = super::iframe_win_d1n::eval_code_in_iframe_window(tc, global, win, code_s.into());
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    set_prop(scope, doc, "_currentScript", prev_cs);
    set_prop(scope, doc, "_writeAnchor", prev_wa);
    super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved_inc);
    if let Some(e) = caught {
        if get_prop(scope, global, "__diting_reportUncaughtError").is_some_and(|v| v.is_function())
        {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[e]);
        }
    }
}

fn run_srcdoc_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rctx: Local<'_, v8::Array>,
) {
    // rctx: [0: kind, 1: slot, 2: el, 3: seq, 4: doc, 5: win, 6: base_str, 7: scripts_arr, 8: idx, 9: guard]
    let guard = rctx
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let (Some(el), Some(seq), Some(doc), Some(win), Some(scripts)) = (
        rctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 3),
        rctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 5)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 7)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        end_srcdoc_inflight(scope, global, guard);
        return;
    };
    if !is_seq_live(scope, el, seq) {
        end_srcdoc_inflight(scope, global, guard);
        return;
    }
    let slot = rctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let base = rctx
        .get_index(scope, 6)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let mut slen = get_prop(scope, scripts, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut idx = rctx
        .get_index(scope, 8)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);

    let k_type = v8_str(scope, "type");
    let k_nomod = v8_str(scope, "nomodule");
    let k_src = v8_str(scope, "src");

    while idx < slen {
        let cur_idx = idx;
        idx += 1;
        let iv = v8::Integer::new_from_unsigned(scope, idx);
        rctx.set_index(scope, 8, iv.into());
        let Some(s) = scripts
            .get_index(scope, cur_idx)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if get_prop(scope, s, "_ditingIframeScriptStarted").is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let ty = call_method(scope, s, "getAttribute", &[k_type.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "text/javascript".to_string());
        if ty == "importmap" {
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, s, "_ditingIframeScriptStarted", tr.into());
            let tc_str = get_prop(scope, s, "textContent")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            super::iframe_scripts_d1l::register_iframe_import_map(scope, doc, &base, &tc_str);
            continue;
        }
        if !matches!(
            ty.as_str(),
            "text/javascript" | "module" | "application/javascript" | "application/ecmascript"
        ) {
            continue;
        }
        if ty != "module"
            && call_method(scope, s, "hasAttribute", &[k_nomod.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, s, "_ditingIframeScriptStarted", tr.into());
        let is_mod = ty == "module";
        let src_attr = call_method(scope, s, "getAttribute", &[k_src.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v8_str(scope, &v.to_rust_string_lossy(scope)));
        let Some(src_v) = src_attr else {
            let tc_str = get_prop(scope, s, "textContent")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if is_mod {
                if let Some(mod_p) = eval_module_in_frame(
                    scope, global, slot, el, doc, win, seq, &base, &tc_str, None,
                ) {
                    if let Some(settled) = attach_iframe_module_error_handler(scope, mod_p, None)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let sctx = v8::Array::new(scope, 2);
                        let k1 = v8::Integer::new(scope, 1);
                        sctx.set_index(scope, 0, k1.into());
                        sctx.set_index(scope, 1, rctx.into());
                        let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());
                        if call_method(scope, settled, "then", &[step_fn.into()]).is_some() {
                            return;
                        }
                    }
                }
                continue;
            }
            eval_in_frame(scope, global, el, doc, win, seq, s.into(), &tc_str);
            if super::iframe_scripts_d1l::splice_pending_written_scripts(scope, doc, scripts, idx) {
                slen = get_prop(scope, scripts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(slen);
            }
            continue;
        };
        let abs = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[src_v.into(), bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc))
        };
        let Some(abs_s) = abs else {
            dispatch_script_event(scope, global, s, "error");
            continue;
        };
        let p_origin = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "origin"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        if let Some(pctor) =
            get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p0) = call_method(scope, pctor, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let fctx = v8::Array::new(scope, 4);
                let k2 = v8::Integer::new(scope, 2);
                let sv = v8::Integer::new(scope, slot);
                let av = v8_str(scope, &abs_s);
                let ov = v8_str(scope, &p_origin);
                fctx.set_index(scope, 0, k2.into());
                fctx.set_index(scope, 1, sv.into());
                fctx.set_index(scope, 2, av.into());
                fctx.set_index(scope, 3, ov.into());
                let fetch_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());

                let ectx = v8::Array::new(scope, 5);
                let k3 = v8::Integer::new(scope, 3);
                let mv = v8::Boolean::new(scope, is_mod);
                ectx.set_index(scope, 0, k3.into());
                ectx.set_index(scope, 1, rctx.into());
                ectx.set_index(scope, 2, s.into());
                ectx.set_index(scope, 3, mv.into());
                ectx.set_index(scope, 4, av.into());
                let eval_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 1, ectx.into());

                let nctx = v8::Array::new(scope, 3);
                let k4 = v8::Integer::new(scope, 4);
                nctx.set_index(scope, 0, k4.into());
                nctx.set_index(scope, 1, rctx.into());
                nctx.set_index(scope, 2, s.into());
                let noop_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, nctx.into());

                let sctx = v8::Array::new(scope, 2);
                let k1 = v8::Integer::new(scope, 1);
                sctx.set_index(scope, 0, k1.into());
                sctx.set_index(scope, 1, rctx.into());
                let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());

                if let Some(p1) = call_method(scope, p0, "then", &[fetch_fn.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(p2) =
                        call_method(scope, p1, "then", &[eval_fn.into(), noop_fn.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, p2, "then", &[step_fn.into()]);
                    }
                }
            }
        }
        return;
    }
    end_srcdoc_inflight(scope, global, guard);
    finish_srcdoc(scope, global, el, seq);
}

pub(super) unsafe extern "C" fn cb_run_srcdoc_cb(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    // Entry point: _runSrcdocScripts(el, seq) carries Smi slot in data
    if args.data().is_int32() {
        let slot = args.data().int32_value(scope).unwrap_or(-1);
        let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
            return;
        };
        let seq = args.get(1);
        let guard = begin_srcdoc_inflight(scope, global);
        let doc =
            get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let win =
            get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let (Some(doc), Some(win)) = (doc, win) else {
            let mut scheduled = false;
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = call_method(scope, pctor, "resolve", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let fctx = v8::Array::new(scope, 4);
                    let k0 = v8::Integer::new(scope, 0);
                    fctx.set_index(scope, 0, k0.into());
                    fctx.set_index(scope, 1, el.into());
                    fctx.set_index(scope, 2, seq);
                    fctx.set_index(scope, 3, guard.into());
                    let f = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());
                    scheduled = call_method(scope, p, "then", &[f.into()]).is_some();
                }
            }
            if !scheduled {
                end_srcdoc_inflight(scope, global, Some(guard));
            }
            return;
        };
        let loading_s = v8_str(scope, "loading");
        set_prop(scope, doc, "_readyState", loading_s.into());
        let base = get_prop(scope, doc, "baseURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s.contains("://"))
            .unwrap_or_else(|| {
                let doc_url = get_prop(scope, doc, "_url")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if doc_url == "about:srcdoc" || doc_url == "about:blank" || !doc_url.contains("://")
                {
                    call_global(scope, global, "_docBase", &[])
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    doc_url
                }
            });
        if let Some(root) =
            get_prop(scope, doc, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let mut roots_to_scan = vec![root];
            let mut r_idx = 0usize;
            let frame_sel = v8_str(tc, "iframe, frame");
            let all_sel = v8_str(tc, "*");
            while r_idx < roots_to_scan.len() && roots_to_scan.len() <= 64 {
                let cur_root = roots_to_scan[r_idx];
                r_idx += 1;
                if let Some(nested) =
                    call_method(tc, cur_root, "querySelectorAll", &[frame_sel.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nlen = get_prop(tc, nested, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..nlen {
                        if let Some(nf) = nested
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            attach_frame_to(tc, global, slot, nf, win);
                        }
                    }
                }
                if let Some(all_els) =
                    call_method(tc, cur_root, "querySelectorAll", &[all_sel.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let alen = get_prop(tc, all_els, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..alen {
                        if let Some(sr) = all_els
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|e| {
                                get_prop(tc, e, "_shadowRoot")
                                    .filter(|v| v.is_object() && !v.is_null())
                                    .or_else(|| {
                                        get_prop(tc, e, "shadowRoot")
                                            .filter(|v| v.is_object() && !v.is_null())
                                    })
                            })
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            roots_to_scan.push(sr);
                        }
                    }
                }
            }
        }
        let raw_scripts: Local<v8::Value> = get_prop(scope, doc, "_root")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|r| {
                let sel = v8_str(scope, "script");
                call_method(scope, r, "querySelectorAll", &[sel.into()])
            })
            .unwrap_or_else(|| v8::Array::new(scope, 0).into());
        let scripts: Local<v8::Value> =
            super::iframe_scripts_d1l::order_iframe_scripts(scope, raw_scripts).into();

        let rctx = v8::Array::new(scope, 10);
        let k1 = v8::Integer::new(scope, 1);
        let sv = v8::Integer::new(scope, slot);
        let bv = v8_str(scope, &base);
        let z = v8::Integer::new(scope, 0);
        rctx.set_index(scope, 0, k1.into());
        rctx.set_index(scope, 1, sv.into());
        rctx.set_index(scope, 2, el.into());
        rctx.set_index(scope, 3, seq);
        rctx.set_index(scope, 4, doc.into());
        rctx.set_index(scope, 5, win.into());
        rctx.set_index(scope, 6, bv.into());
        rctx.set_index(scope, 7, scripts);
        rctx.set_index(scope, 8, z.into());
        rctx.set_index(scope, 9, guard.into());

        let sctx = v8::Array::new(scope, 2);
        sctx.set_index(scope, 0, k1.into());
        sctx.set_index(scope, 1, rctx.into());
        let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());
        let mut scheduled = false;
        if let Some(pctor) =
            get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = call_method(scope, pctor, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                scheduled = call_method(scope, p, "then", &[step_fn.into()]).is_some();
            }
        }
        if !scheduled {
            end_srcdoc_inflight(scope, global, Some(guard));
        }
        return;
    }

    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        // 0: finish()
        0 => {
            let guard = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            end_srcdoc_inflight(scope, global, guard);
            if let (Some(el), Some(seq)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2),
            ) {
                finish_srcdoc(scope, global, el, seq);
            }
        }
        // 1: step()
        1 => {
            if let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                run_srcdoc_step(scope, global, rctx);
            }
        }
        // 2: op_fetch_url(...)
        2 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(abs), Some(orig)) = (ctx.get_index(scope, 2), ctx.get_index(scope, 3)) else {
                return;
            };
            if let Some(ops) = ir_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 3))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = v8_str(scope, "GET");
                let h = v8_str(scope, "{}");
                let b = v8_str(scope, "");
                let mode = v8_str(scope, "no-cors");
                let cred = v8_str(scope, "include");
                let refp = v8_str(scope, "\0about:client");
                if let Some(res) = call_method(
                    scope,
                    ops,
                    "op_fetch_url",
                    &[
                        abs,
                        m.into(),
                        h.into(),
                        b.into(),
                        orig,
                        mode.into(),
                        cred.into(),
                        refp.into(),
                    ],
                ) {
                    rv.set(res);
                }
            }
        }
        // 3: parse fetched script body and evalInFrame
        3 => {
            let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let s_el = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let is_mod = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            let (Some(el), Some(seq), Some(doc), Some(win)) = (
                rctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 3),
                rctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            if !is_seq_live(scope, el, seq) {
                return;
            }
            let abs_url = ctx
                .get_index(scope, 4)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let slot = rctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let fetched_pair = {
                v8::tc_scope!(let tc, scope);
                args.get(0)
                    .to_string(tc)
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|p| {
                        let st = get_prop(tc, p, "status")
                            .and_then(|v| v.int32_value(tc))
                            .unwrap_or(0);
                        if (200..=299).contains(&st) {
                            let body = get_prop(tc, p, "body")
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(tc))?;
                            let final_u = get_prop(tc, p, "url")
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(tc))
                                .filter(|u| !u.is_empty())
                                .unwrap_or_else(|| abs_url.clone());
                            Some((body, final_u))
                        } else {
                            None
                        }
                    })
            };
            if let Some((body, final_u)) = fetched_pair {
                if is_mod {
                    let mod_url = if final_u.is_empty() {
                        rctx.get_index(scope, 6)
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default()
                    } else {
                        final_u
                    };
                    if let Some(mod_p) = eval_module_in_frame(
                        scope,
                        global,
                        slot,
                        el,
                        doc,
                        win,
                        seq,
                        &mod_url,
                        &body,
                        Some(&mod_url),
                    ) {
                        if let Some(settled) =
                            attach_iframe_module_error_handler(scope, mod_p, s_el)
                        {
                            rv.set(settled);
                        }
                    } else if let Some(s) = s_el {
                        dispatch_script_event(scope, global, s, "load");
                    }
                } else {
                    let cs: Local<v8::Value> = match s_el {
                        Some(s) => s.into(),
                        None => v8::null(scope).into(),
                    };
                    eval_in_frame(scope, global, el, doc, win, seq, cs, &body);
                    if let Some(s) = s_el {
                        dispatch_script_event(scope, global, s, "load");
                    }
                }
            } else if let Some(s) = s_el {
                dispatch_script_event(scope, global, s, "error");
            }
        }
        // 4: fetch rejection -> dispatch 'error' on script element
        4 => {
            let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(s_el) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let (Some(el), Some(seq)) = (
                rctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 3),
            ) {
                if is_seq_live(scope, el, seq) {
                    dispatch_script_event(scope, global, s_el, "error");
                }
            }
        }
        // 5: iframe module static/dynamic `__worker_import(specifier)`
        5 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(el), Some(seq), Some(doc), Some(win), Some(base_v)) = (
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 6),
            ) else {
                return;
            };
            let raw_spec = args
                .get(0)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let base_u = base_v.to_rust_string_lossy(scope);
            let resolved = super::iframe_scripts_d1l::resolve_iframe_import_map_spec(
                scope, doc, &raw_spec, &base_u,
            )
            .unwrap_or_else(|| resolve_iframe_module_url(&raw_spec, &base_u));
            if let Some(mc) = get_prop(scope, win, "_iframeModCache")
                .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                let rk = v8_str(scope, &resolved);
                if mc.has(scope, rk.into()).unwrap_or(false) {
                    if let Some(cached) = mc.get(scope, rk.into()) {
                        rv.set(cached);
                        return;
                    }
                }
            }
            if resolved.to_ascii_lowercase().starts_with("data:") {
                let rv_s = v8_str(scope, &resolved);
                let decoded = {
                    v8::tc_scope!(let tc, scope);
                    call_global(tc, global, "_decodeDataScriptUrl", &[rv_s.into()])
                };
                if let Some(tv) = decoded.filter(|v| v.is_string()) {
                    let code_s = tv.to_rust_string_lossy(scope);
                    if let Some(p) = eval_module_in_frame(
                        scope,
                        global,
                        slot,
                        el,
                        doc,
                        win,
                        seq,
                        &resolved,
                        &code_s,
                        Some(&resolved),
                    ) {
                        rv.set(p);
                        return;
                    }
                }
                let msg = v8_str(scope, &format!("Failed to load iframe module: {resolved}"));
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = iframe_promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            if resolved.to_ascii_lowercase().starts_with("blob:") {
                let (caller_origin, caller_part) =
                    super::worker_d1m::context_partition_key(scope, global);
                let code_opt = crate::worker_bridge::blob_registry_get_for_context(
                    scope,
                    &resolved,
                    &caller_origin,
                    &caller_part,
                )
                .map(|e| String::from_utf8_lossy(&e.bytes).into_owned())
                .or_else(|| {
                    let bo = get_prop(scope, global, "__blobObjs")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|m| get_prop(scope, m, &resolved))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let bv = get_prop(scope, bo, "_bytes")?;
                    let view = Local::<v8::ArrayBufferView>::try_from(bv).ok()?;
                    let mut raw = vec![0u8; view.byte_length()];
                    view.copy_contents(&mut raw);
                    Some(String::from_utf8_lossy(&raw).into_owned())
                });
                if let Some(code_s) = code_opt {
                    if let Some(p) = eval_module_in_frame(
                        scope,
                        global,
                        slot,
                        el,
                        doc,
                        win,
                        seq,
                        &resolved,
                        &code_s,
                        Some(&resolved),
                    ) {
                        rv.set(p);
                        return;
                    }
                }
            }
            let Some(ops) = ir_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 3))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                let msg = v8_str(scope, &format!("Failed to load iframe module: {resolved}"));
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = iframe_promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            };
            let orig_s = url::Url::parse(&base_u)
                .ok()
                .map(|u| u.origin().ascii_serialization())
                .unwrap_or_default();
            let abs_v = v8_str(scope, &resolved);
            let m = v8_str(scope, "GET");
            let h = v8_str(scope, "{}");
            let b = v8_str(scope, "");
            let orig_v = v8_str(scope, &orig_s);
            let mode = v8_str(scope, "no-cors");
            let cred = v8_str(scope, "include");
            let refp = v8_str(scope, "\0about:client");
            let Some(fetch_p) = call_method(
                scope,
                ops,
                "op_fetch_url",
                &[
                    abs_v.into(),
                    m.into(),
                    h.into(),
                    b.into(),
                    orig_v.into(),
                    mode.into(),
                    cred.into(),
                    refp.into(),
                ],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                let msg = v8_str(scope, &format!("Failed to fetch iframe module: {resolved}"));
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = iframe_promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            };
            let dctx = v8::Array::new(scope, 7);
            let k7 = v8::Integer::new(scope, 7);
            let sv = v8::Integer::new(scope, slot);
            dctx.set_index(scope, 0, k7.into());
            dctx.set_index(scope, 1, sv.into());
            dctx.set_index(scope, 2, el.into());
            dctx.set_index(scope, 3, seq);
            dctx.set_index(scope, 4, doc.into());
            dctx.set_index(scope, 5, win.into());
            dctx.set_index(scope, 6, abs_v.into());
            let then_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 1, dctx.into());
            if let Some(mod_p) = call_method(scope, fetch_p, "then", &[then_fn.into()]) {
                if let Some(mc) = get_prop(scope, win, "_iframeModCache")
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                {
                    let _ = mc.set(scope, abs_v.into(), mod_p);
                }
                rv.set(mod_p);
            }
        }
        // 6: `import.meta.resolve(specifier)` inside iframe module
        6 => {
            let base_u = ctx
                .get_index(scope, 1)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let raw_spec = args
                .get(0)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let resolved = resolve_iframe_module_url(&raw_spec, &base_u);
            rv.set(v8_str(scope, &resolved).into());
        }
        // 7: fetched dependency module body -> evaluate in iframe module scope
        7 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(el), Some(seq), Some(doc), Some(win), Some(url_v)) = (
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 6),
            ) else {
                return;
            };
            let req_url = url_v.to_rust_string_lossy(scope);
            let fetched = {
                v8::tc_scope!(let tc, scope);
                args.get(0)
                    .to_string(tc)
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|p| {
                        let st = get_prop(tc, p, "status")
                            .and_then(|v| v.int32_value(tc))
                            .unwrap_or(0);
                        if (200..=299).contains(&st) {
                            let body = get_prop(tc, p, "body")
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(tc))?;
                            let final_u = get_prop(tc, p, "url")
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(tc))
                                .filter(|u| !u.is_empty())
                                .unwrap_or_else(|| req_url.clone());
                            Some((body, final_u))
                        } else {
                            None
                        }
                    })
            };
            if let Some((body, final_u)) = fetched {
                if let Some(p) = eval_module_in_frame(
                    scope, global, slot, el, doc, win, seq, &final_u, &body, None,
                ) {
                    rv.set(p);
                    return;
                }
            }
            let msg = v8_str(scope, &format!("Failed to load iframe module: {req_url}"));
            let err = v8::Exception::type_error(scope, msg);
            if let Some(p) = iframe_promise_reject(scope, global, err) {
                rv.set(p);
            }
        }
        // 8: iframe `<script type="module">` settled successfully -> fire 'load'
        8 => {
            if let Some(s) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                dispatch_script_event(scope, global, s, "load");
            }
        }
        // 9: iframe `<script type="module">` rejected -> report uncaught error & fire 'load'
        9 => {
            let err = args.get(0);
            if get_prop(scope, global, "__diting_reportUncaughtError")
                .is_some_and(|v| v.is_function())
            {
                let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
            }
            if let Some(s) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                dispatch_script_event(scope, global, s, "load");
            }
        }
        // 10/11: dynamic iframe `<script src>` fetch resolved / failed
        10 | 11 => {
            super::iframe_scripts_d1l::handle_dyn_iframe_script_fetch(
                scope,
                global,
                ctx,
                args.get(0),
                kind == 11,
            );
        }
        _ => {}
    }
}
