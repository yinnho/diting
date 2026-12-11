//! Worker script source resolution (`blob:`, `data:`, `http(s):`, relative URL),
//! `importScripts(...)` wave preloader, and async continuation dispatchers for
//! `worker_d1m.rs`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::worker_d1m::{
    boot_worker, call_method, drain_worker_pending_messages, fire_worker_bootstrap_error,
    fire_worker_error, log_console_error, mk_step_fn, promise_resolve, resolve_import_url,
    run_worker_message, unpack_op, unpack_slot, unpack_step_data,
};
pub(super) use super::worker_module_d1m::is_worker_js_mime;
use super::worker_module_d1m::{
    evaluate_worker_module_source, extract_module_import_urls, handle_worker_dynamic_import,
};
use super::worker_scope_d1m::{
    build_worker_surface, make_import_scripts_fn, mask_main_thread_globals, worker_scope_chain,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

/// Pure-Rust scanner extracting only standalone string-literal arguments of
/// `importScripts(...)` so dynamic expressions like `importScripts(base + 'a.js')`
/// are not spuriously preloaded as bogus relative URLs.
pub(super) fn extract_import_urls(src: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let needle = "importScripts";
    let mut pos = 0;
    while let Some(rel) = src[pos..].find(needle) {
        let after = pos + rel + needle.len();
        let rest = &src[after..];
        let trimmed = rest.trim_start();
        if let Some(in_paren) = trimmed.strip_prefix('(') {
            // Find matching closing ')' outside string literals.
            let bytes = in_paren.as_bytes();
            let mut i = 0;
            let mut quote = 0u8;
            let mut depth = 1i32;
            while i < bytes.len() && depth > 0 {
                let b = bytes[i];
                if quote != 0 {
                    if b == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'(' {
                    depth += 1;
                } else if b == b')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            if depth == 0 {
                let args_str = &in_paren[..i];
                for arg in super::css_rules_parse_d1m::split_top(args_str, ',') {
                    let t = arg.trim();
                    if t.len() >= 2 {
                        let first = t.as_bytes()[0];
                        let last = t.as_bytes()[t.len() - 1];
                        if (first == b'"' || first == b'\'') && last == first {
                            let inner = &t[1..t.len() - 1];
                            // Reject expressions like `'a' + 'b'` that start and end with quotes.
                            let mut has_unescaped_quote = false;
                            let mut esc = false;
                            for b in inner.bytes() {
                                if esc {
                                    esc = false;
                                } else if b == b'\\' {
                                    esc = true;
                                } else if b == first {
                                    has_unescaped_quote = true;
                                    break;
                                }
                            }
                            if !has_unescaped_quote {
                                urls.push(inner.to_string());
                            }
                        }
                    }
                }
                pos = after + (rest.len() - trimmed.len()) + 1 + i + 1;
                continue;
            }
        }
        pos = after;
    }
    urls
}

fn make_source_res<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    code: Local<'s, v8::Value>,
    fetch_url: Local<'s, v8::Value>,
    error: Local<'s, v8::Value>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    set_prop(scope, o, "code", code);
    set_prop(scope, o, "fetchUrl", fetch_url);
    set_prop(scope, o, "error", error);
    o
}

pub(super) fn worker_source_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    url_val: Local<'s, v8::Value>,
    opts_val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let null_v: Local<v8::Value> = v8::null(scope).into();
    if url_val.is_null_or_undefined() {
        let r = make_source_res(scope, null_v, null_v, null_v);
        return promise_resolve(scope, global, r.into());
    }
    let opts_obj = opts_val.and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let worker_type = opts_obj
        .and_then(|o| get_prop(scope, o, "workerType"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "classic".to_string());
    let credentials = opts_obj
        .and_then(|o| get_prop(scope, o, "credentials"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "same-origin".to_string());
    let skip_timing = opts_obj
        .and_then(|o| get_prop(scope, o, "skipTiming"))
        .is_some_and(|v| v.boolean_value(scope));
    let url_js = url_val.to_string(scope)?;
    let url = url_js.to_rust_string_lossy(scope);
    let (caller_origin, _) = super::clone_worker_d1h::context_partition_key(scope, global);
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("blob:") {
        if !super::worker_csp_d1m::check_doc_worker_csp(scope, global, &url) {
            let msg = v8_str(
                scope,
                "Refused to create a worker because it violates Content Security Policy",
            );
            let err = v8::Exception::error(scope, msg);
            let r = make_source_res(scope, null_v, null_v, err);
            return promise_resolve(scope, global, r.into());
        }
        let blob_inner = &url[5..];
        let blob_origin = if blob_inner.starts_with("null/") {
            "null".to_string()
        } else {
            url::Url::parse(blob_inner)
                .ok()
                .map(|u| u.origin().ascii_serialization())
                .unwrap_or_default()
        };
        if !caller_origin.is_empty() && caller_origin != "null" && blob_origin != caller_origin {
            let r = make_source_res(scope, null_v, null_v, null_v);
            return promise_resolve(scope, global, r.into());
        }
        if let Some(bs) = get_prop(scope, global, "__blobStore")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(text) = get_prop(scope, bs, &url) {
                if !text.is_undefined() {
                    let r = make_source_res(scope, text, null_v, null_v);
                    return promise_resolve(scope, global, r.into());
                }
            }
        }
        if let Some(bo) = get_prop(scope, global, "__blobObjs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(obj) =
                get_prop(scope, bo, &url).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(tp) = call_method(scope, obj, "text", &[]) {
                    if let Ok(tpo) = Local::<v8::Object>::try_from(tp) {
                        let f = mk_step_fn(scope, cb_async_step, "", 1, 0, null_v);
                        return call_method(scope, tpo, "then", &[f.into()]);
                    }
                }
            }
        }
        let r = make_source_res(scope, null_v, null_v, null_v);
        return promise_resolve(scope, global, r.into());
    }
    let has_scheme = lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("data:")
        || url.find(':').is_some_and(|idx| {
            idx > 0
                && url[..idx]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        });
    let abs = if !has_scheme {
        let base = get_prop(scope, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(scope, l, "href"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "https://example.com/".to_string());
        let resolved = {
            v8::tc_scope!(let tc, scope);
            let uv = v8_str(tc, &url);
            let bv = v8_str(tc, &base);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| u.new_instance(tc, &[uv.into(), bv.into()]))
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc))
        };
        let Some(href) = resolved else {
            let r = make_source_res(scope, null_v, null_v, null_v);
            return promise_resolve(scope, global, r.into());
        };
        href
    } else {
        url
    };

    let abs_low = abs.to_ascii_lowercase();
    if !super::worker_csp_d1m::check_doc_worker_csp(scope, global, &abs) {
        let msg = v8_str(
            scope,
            "Refused to create a worker because it violates Content Security Policy",
        );
        let err = v8::Exception::error(scope, msg);
        let r = make_source_res(scope, null_v, null_v, err);
        return promise_resolve(scope, global, r.into());
    }
    if abs_low.starts_with("data:") {
        let av = v8_str(scope, &abs);
        let decoded = {
            v8::tc_scope!(let tc, scope);
            call_global(tc, global, "_decodeDataScriptUrl", &[av.into()])
        };
        if let Some(text_v) = decoded.filter(|v| v.is_string()) {
            let r = make_source_res(scope, text_v, av.into(), null_v);
            return promise_resolve(scope, global, r.into());
        }
        let err_msg = v8_str(scope, "Invalid data: URL for Worker script");
        let err = v8::Exception::error(scope, err_msg);
        let r = make_source_res(scope, null_v, av.into(), err);
        return promise_resolve(scope, global, r.into());
    }
    if abs_low.starts_with("http:") || abs_low.starts_with("https:") {
        let target_origin = url::Url::parse(&abs)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        if caller_origin == "null" || (!caller_origin.is_empty() && target_origin != caller_origin)
        {
            let r = make_source_res(scope, null_v, null_v, null_v);
            return promise_resolve(scope, global, r.into());
        }
        let av = v8_str(scope, &abs);
        let init_o = v8::Object::new(scope);
        let same_orig_s = v8_str(scope, "same-origin");
        set_prop(scope, init_o, "mode", same_orig_s.into());
        // HTML §10.2.6.4: module workers use WorkerOptions.credentials; classic
        // worker top-level fetches always use "same-origin".
        let eff_creds = if worker_type == "module" {
            credentials.as_str()
        } else {
            "same-origin"
        };
        let creds_v = v8_str(scope, eff_creds);
        set_prop(scope, init_o, "credentials", creds_v.into());
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, init_o, "__diting_skip_doc_csp", tv.into());
        let hdrs_o = v8::Object::new(scope);
        let script_rt = v8_str(scope, "Script");
        set_prop(scope, hdrs_o, "__diting_resource_type", script_rt.into());
        set_prop(scope, init_o, "headers", hdrs_o.into());
        let prev_hint = if skip_timing {
            let p = get_prop(scope, global, "_initiatorHint")
                .unwrap_or_else(|| v8::null(scope).into());
            let sk = v8_str(scope, "__skip__");
            set_prop(scope, global, "_initiatorHint", sk.into());
            Some(p)
        } else {
            None
        };
        let fp_opt = call_global(scope, global, "fetch", &[av.into(), init_o.into()]);
        if let Some(prev) = prev_hint {
            set_prop(scope, global, "_initiatorHint", prev);
        }
        if let Some(fp) = fp_opt {
            if let Ok(fpo) = Local::<v8::Object>::try_from(fp) {
                let res_box = v8::Array::new(scope, 7);
                res_box.set_index(scope, 0, av.into());
                let f_text = mk_step_fn(scope, cb_async_step, "", 1, 1, res_box.into());
                let f_ok = mk_step_fn(scope, cb_async_step, "", 1, 2, res_box.into());
                let f_err = mk_step_fn(scope, cb_async_step, "", 1, 3, av.into());
                if let Some(p1) = call_method(scope, fpo, "then", &[f_text.into()]) {
                    if let Ok(p1o) = Local::<v8::Object>::try_from(p1) {
                        if let Some(p2) = call_method(scope, p1o, "then", &[f_ok.into()]) {
                            if let Ok(p2o) = Local::<v8::Object>::try_from(p2) {
                                return call_method(scope, p2o, "catch", &[f_err.into()]);
                            }
                        }
                    }
                }
            }
        }
    }
    let r = make_source_res(scope, null_v, null_v, null_v);
    promise_resolve(scope, global, r.into())
}

#[allow(dead_code)]
pub(super) fn preload_worker_module_imports<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    worker: Local<'s, v8::Object>,
    code_val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let imp_map = v8::Object::new(scope);
    set_prop(scope, worker, "_imported", imp_map.into());
    if !code_val.is_string() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    let code = code_val.to_rust_string_lossy(scope);
    let frontier = extract_module_import_urls(&code);
    if frontier.is_empty() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    preload_module_wave(scope, global, worker, frontier, 0)
}

fn preload_module_wave<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    worker: Local<'s, v8::Object>,
    batch: Vec<String>,
    wave: i32,
) -> Option<Local<'s, v8::Value>> {
    if wave >= 4 || batch.is_empty() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    let imp_map =
        get_prop(scope, worker, "_imported").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let next_frontier = v8::Array::new(scope, 0);
    let promises = v8::Array::new(scope, 0);
    let mut pidx = 0u32;

    for raw in batch {
        let u = if raw.starts_with("data:") || raw.starts_with("blob:") {
            raw
        } else {
            resolve_import_url(scope, global, &raw, worker)
        };
        let uk = v8_str(scope, &u);
        if imp_map.has(scope, uk.into()).unwrap_or(false) {
            continue;
        }
        if u.to_ascii_lowercase().starts_with("data:") {
            let decoded = {
                v8::tc_scope!(let tc, scope);
                let uv = v8_str(tc, &u);
                call_global(tc, global, "_decodeDataScriptUrl", &[uv.into()])
            };
            if let Some(text_v) = decoded.filter(|v| v.is_string()) {
                let text = text_v.to_rust_string_lossy(scope);
                set_prop(scope, imp_map, &u, text_v);
                for nested in extract_module_import_urls(&text) {
                    let nv = v8_str(scope, &nested);
                    let len = next_frontier.length();
                    next_frontier.set_index(scope, len, nv.into());
                }
            } else {
                let null_v = v8::null(scope);
                set_prop(scope, imp_map, &u, null_v.into());
            }
        } else if u.to_ascii_lowercase().starts_with("blob:") {
            if let Some(text_v) = get_prop(scope, global, "__blobStore")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|bs| get_prop(scope, bs, &u))
                .filter(|v| v.is_string())
            {
                let text = text_v.to_rust_string_lossy(scope);
                set_prop(scope, imp_map, &u, text_v);
                for nested in extract_module_import_urls(&text) {
                    let nv = v8_str(scope, &nested);
                    let len = next_frontier.length();
                    next_frontier.set_index(scope, len, nv.into());
                }
            }
        } else {
            let ctx = v8::Array::new(scope, 3);
            ctx.set_index(scope, 0, imp_map.into());
            ctx.set_index(scope, 1, uk.into());
            ctx.set_index(scope, 2, next_frontier.into());
            if let Some(fp) = call_global(scope, global, "fetch", &[uk.into()]) {
                if let Ok(fpo) = Local::<v8::Object>::try_from(fp) {
                    let f_chk = mk_step_fn(scope, cb_async_step, "", 1, 14, ctx.into());
                    let f_store = mk_step_fn(scope, cb_async_step, "", 1, 15, ctx.into());
                    let f_fail = mk_step_fn(scope, cb_async_step, "", 1, 12, ctx.into());
                    if let Some(p1) = call_method(scope, fpo, "then", &[f_chk.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if let Some(p2) = call_method(scope, p1, "then", &[f_store.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if let Some(p3) = call_method(scope, p2, "catch", &[f_fail.into()]) {
                                promises.set_index(scope, pidx, p3);
                                pidx += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    let pc =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let all_p = call_method(scope, pc, "all", &[promises.into()])?;
    let all_po = Local::<v8::Object>::try_from(all_p).ok()?;
    let wctx = v8::Array::new(scope, 3);
    wctx.set_index(scope, 0, worker.into());
    wctx.set_index(scope, 1, next_frontier.into());
    let nw = v8::Integer::new(scope, wave + 1);
    wctx.set_index(scope, 2, nw.into());
    let f_next = mk_step_fn(scope, cb_async_step, "", 0, 16, wctx.into());
    call_method(scope, all_po, "then", &[f_next.into()])
}

fn preload_worker_imports<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    worker: Local<'s, v8::Object>,
    code_val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let imp_map = v8::Object::new(scope);
    set_prop(scope, worker, "_imported", imp_map.into());
    if !code_val.is_string() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    let code = code_val.to_rust_string_lossy(scope);
    if !code.contains("importScripts") {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    let frontier = extract_import_urls(&code);
    if frontier.is_empty() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    preload_wave(scope, global, worker, frontier, 0)
}

fn preload_wave<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    worker: Local<'s, v8::Object>,
    batch: Vec<String>,
    wave: i32,
) -> Option<Local<'s, v8::Value>> {
    if wave >= 3 || batch.is_empty() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    let imp_map =
        get_prop(scope, worker, "_imported").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let next_frontier = v8::Array::new(scope, 0);
    let promises = v8::Array::new(scope, 0);
    let mut pidx = 0u32;

    for raw in batch {
        let u = resolve_import_url(scope, global, &raw, worker);
        let uk = v8_str(scope, &u);
        if imp_map.has(scope, uk.into()).unwrap_or(false) {
            continue;
        }
        if u.to_ascii_lowercase().starts_with("data:") {
            let dmime = super::worker_classic_d1m::extract_data_url_mime(&u);
            let decoded = if !dmime.is_empty() && is_worker_js_mime(&dmime) {
                v8::tc_scope!(let tc, scope);
                let uv = v8_str(tc, &u);
                call_global(tc, global, "_decodeDataScriptUrl", &[uv.into()])
            } else {
                None
            };
            let mut stored_data = false;
            if let Some(text_v) = decoded {
                if text_v.is_string() {
                    let text = text_v.to_rust_string_lossy(scope);
                    set_prop(scope, imp_map, &u, text_v);
                    for nested in extract_import_urls(&text) {
                        let nv = v8_str(scope, &nested);
                        let len = next_frontier.length();
                        next_frontier.set_index(scope, len, nv.into());
                    }
                    stored_data = true;
                }
            }
            if !stored_data {
                let null_v = v8::null(scope);
                set_prop(scope, imp_map, &u, null_v.into());
            }
        } else {
            let ctx = v8::Array::new(scope, 3);
            ctx.set_index(scope, 0, imp_map.into());
            ctx.set_index(scope, 1, uk.into());
            ctx.set_index(scope, 2, next_frontier.into());
            if let Some(fp) = call_global(scope, global, "fetch", &[uk.into()]) {
                if let Ok(fpo) = Local::<v8::Object>::try_from(fp) {
                    let f_chk = mk_step_fn(scope, cb_async_step, "", 1, 10, ctx.into());
                    let f_store = mk_step_fn(scope, cb_async_step, "", 1, 11, ctx.into());
                    let f_fail = mk_step_fn(scope, cb_async_step, "", 1, 12, ctx.into());
                    if let Some(p1) = call_method(scope, fpo, "then", &[f_chk.into()]) {
                        if let Ok(p1o) = Local::<v8::Object>::try_from(p1) {
                            if let Some(p2) = call_method(scope, p1o, "then", &[f_store.into()]) {
                                if let Ok(p2o) = Local::<v8::Object>::try_from(p2) {
                                    if let Some(p3) =
                                        call_method(scope, p2o, "catch", &[f_fail.into()])
                                    {
                                        promises.set_index(scope, pidx, p3);
                                        pidx += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let pc =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let all_p = call_method(scope, pc, "all", &[promises.into()])?;
    let all_po = Local::<v8::Object>::try_from(all_p).ok()?;
    let wctx = v8::Array::new(scope, 3);
    wctx.set_index(scope, 0, worker.into());
    wctx.set_index(scope, 1, next_frontier.into());
    let nw = v8::Integer::new(scope, wave + 1);
    wctx.set_index(scope, 2, nw.into());
    let f_next = mk_step_fn(scope, cb_async_step, "", 0, 13, wctx.into());
    call_method(scope, all_po, "then", &[f_next.into()])
}

// Exported global helpers:
// 0: _workerSourceFor(url)
// 1: _preloadWorkerImports(worker, code)
// 2: _workerSurfaceCommon(importScripts)
// 3: _workerScopeChain(scope)
// 4: _maskMainThreadGlobals()
// 5: _workerImportScripts(importShim)
// 6: __ditingWorkerImportUrls(src)
pub(super) unsafe extern "C" fn cb_worker_helper(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);

    match op {
        0 => {
            let opts_arg = (args.length() >= 2).then(|| args.get(1));
            if let Some(p) = worker_source_for(scope, global, args.get(0), opts_arg) {
                rv.set(p);
            }
        }
        1 => {
            if let Ok(w) = Local::<v8::Object>::try_from(args.get(0)) {
                if let Some(p) = preload_worker_imports(scope, global, w, args.get(1)) {
                    rv.set(p);
                }
            }
        }
        2 => {
            let kind_s = args
                .get(1)
                .is_string()
                .then(|| args.get(1).to_rust_string_lossy(scope));
            let url_s = args
                .get(2)
                .is_string()
                .then(|| args.get(2).to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            let surf = build_worker_surface(
                scope,
                global,
                args.get(0),
                kind_s.as_deref().unwrap_or("dedicated"),
                url_s.as_deref(),
            );
            rv.set(surf.into());
        }
        3 => {
            if let Ok(sc) = Local::<v8::Object>::try_from(args.get(0)) {
                let p = worker_scope_chain(scope, sc);
                rv.set(p);
            }
        }
        4 => {
            let restore = mask_main_thread_globals(scope, global, slot);
            rv.set(restore.into());
        }
        5 => {
            let f = make_import_scripts_fn(scope, global, slot, args.get(0));
            rv.set(f.into());
        }
        6 => {
            let src = args.get(0).to_rust_string_lossy(scope);
            let urls = extract_import_urls(&src);
            let arr = v8::Array::new(scope, urls.len() as i32);
            for (i, u) in urls.iter().enumerate() {
                let uv = v8_str(scope, u);
                arr.set_index(scope, i as u32, uv.into());
            }
            rv.set(arr.into());
        }
        _ => {}
    }
}

// Async continuation dispatcher:
//  0: blob.text().then(code => ({ code, fetchUrl: null, error: null }))
//  1: fetch().then(r => r.text())
//  2: .then(code => ({ code, fetchUrl: abs, error: null }))
//  3: .catch(e => ({ code: null, fetchUrl: abs, error: e }))
// 10: preload fetch .then(r => { if (!r.ok) throw ...; return r.text(); })
// 11: preload .then(text => store + collect nested)
// 12: preload .catch(() => store null)
// 13: preload wave continuation
// 20: Worker ctor resolveCode .then(res => ...)
// 21: Worker ctor .then(code => _preloadWorkerImports(w, code).then(() => code))
// 22: Worker ctor .then(code => boot + drain pending)
// 23: preload .then(() => code)
// 30: postMessage timer attempt
pub(super) unsafe extern "C" fn cb_async_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some((op, payload)) = unpack_step_data(scope, args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let null_v: Local<v8::Value> = v8::null(scope).into();

    match op {
        0 => {
            let r = make_source_res(scope, args.get(0), null_v, null_v);
            rv.set(r.into());
        }
        1 => {
            if let Ok(r) = Local::<v8::Object>::try_from(args.get(0)) {
                if let Some(ok_v) = get_prop(scope, r, "ok").filter(|v| !v.is_undefined()) {
                    if !ok_v.boolean_value(scope) {
                        let status = get_prop(scope, r, "status")
                            .and_then(|v| v.int32_value(scope))
                            .unwrap_or(0);
                        let msg = v8_str(scope, &format!("HTTP {status}"));
                        let err = v8::Exception::error(scope, msg);
                        scope.throw_exception(err);
                        return;
                    }
                }
                if let Ok(res_box) = Local::<v8::Array>::try_from(payload) {
                    if let Some(r_url) = get_prop(scope, r, "__diting_raw_url")
                        .filter(|v| v.is_string() && v.boolean_value(scope))
                        .or_else(|| {
                            get_prop(scope, r, "url")
                                .filter(|v| v.is_string() && v.boolean_value(scope))
                        })
                    {
                        let req_u = res_box
                            .get_index(scope, 0)
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let resp_u = r_url.to_rust_string_lossy(scope);
                        let eff_u =
                            super::worker_module_v8_d1m::apply_redirect_fragment(&req_u, &resp_u);
                        let eff_v = v8_str(scope, &eff_u);
                        res_box.set_index(scope, 0, eff_v.into());
                    }
                    if let Some(hdrs) = get_prop(scope, r, "headers")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        for (idx, hname) in [
                            (1u32, "content-type"),
                            (2, "content-security-policy"),
                            (3, "content-security-policy-report-only"),
                            (4, "reporting-endpoints"),
                            (5, "report-to"),
                            (6, "referrer-policy"),
                        ] {
                            let hk = v8_str(scope, hname);
                            if let Some(hv) = call_method(scope, hdrs, "get", &[hk.into()])
                                .filter(|v| v.is_string())
                            {
                                res_box.set_index(scope, idx, hv);
                            }
                        }
                    }
                }
                if let Some(tp) = call_method(scope, r, "text", &[]) {
                    rv.set(tp);
                }
            }
        }
        2 => {
            let (fu, res_box_opt) = if let Ok(res_box) = Local::<v8::Array>::try_from(payload) {
                (res_box.get_index(scope, 0).unwrap_or(null_v), Some(res_box))
            } else {
                (payload, None)
            };
            let r = make_source_res(scope, args.get(0), fu, null_v);
            if let Some(rb) = res_box_opt {
                for (idx, prop_name) in [
                    (1u32, "contentType"),
                    (2, "csp"),
                    (3, "cspReportOnly"),
                    (4, "reportingEndpoints"),
                    (5, "reportTo"),
                    (6, "referrerPolicy"),
                ] {
                    if let Some(v) = rb.get_index(scope, idx).filter(|v| v.is_string()) {
                        set_prop(scope, r, prop_name, v);
                    }
                }
            }
            rv.set(r.into());
        }
        3 => {
            let r = make_source_res(scope, null_v, payload, args.get(0));
            rv.set(r.into());
        }
        10 => {
            let Ok(r) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let ok = get_prop(scope, r, "ok")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                let status = get_prop(scope, r, "status")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let msg = v8_str(scope, &format!("HTTP {status}"));
                let err = v8::Exception::error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            if get_prop(scope, r, "redirected").is_some_and(|v| v.boolean_value(scope)) {
                let msg = v8_str(scope, "Defer redirected importScripts to sync loader");
                let err = v8::Exception::error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            let hdrs =
                get_prop(scope, r, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let ct = hdrs
                .and_then(|h| {
                    let k = v8_str(scope, "content-type");
                    call_method(scope, h, "get", &[k.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let nosniff = hdrs
                .and_then(|h| {
                    let k = v8_str(scope, "x-content-type-options");
                    call_method(scope, h, "get", &[k.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .is_some_and(|s| {
                    s.split(',')
                        .any(|p| p.trim().eq_ignore_ascii_case("nosniff"))
                });
            if (!ct.trim().is_empty() && !is_worker_js_mime(&ct))
                || (nosniff && !is_worker_js_mime(&ct))
            {
                let msg = v8_str(scope, "Invalid classic importScripts MIME type");
                let err = v8::Exception::type_error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            if let Some(tp) = call_method(scope, r, "text", &[]) {
                rv.set(tp);
            }
        }
        11 => {
            let Ok(ctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let (Some(imp_map), Some(uk), Some(nf)) = (
                ctx.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) else {
                return;
            };
            let text_v = args.get(0);
            let _ = imp_map.set(scope, uk, text_v);
            let text = text_v.to_rust_string_lossy(scope);
            for nested in extract_import_urls(&text) {
                let nv = v8_str(scope, &nested);
                let len = nf.length();
                nf.set_index(scope, len, nv.into());
            }
        }
        12 => {
            if let Ok(ctx) = Local::<v8::Array>::try_from(payload) {
                if let (Some(imp_map), Some(uk)) = (
                    ctx.get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ctx.get_index(scope, 1),
                ) {
                    let _ = imp_map.set(scope, uk, null_v);
                }
            }
        }
        13 => {
            let Ok(wctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let (Some(worker), Some(nf)) = (
                wctx.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                wctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) else {
                return;
            };
            let next_wave = wctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(3);
            let mut batch = Vec::with_capacity(nf.length() as usize);
            for i in 0..nf.length() {
                if let Some(v) = nf.get_index(scope, i) {
                    batch.push(v.to_rust_string_lossy(scope));
                }
            }
            if let Some(p) = preload_wave(scope, global, worker, batch, next_wave) {
                rv.set(p);
            }
        }
        14 => {
            let Ok(r) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            if !get_prop(scope, r, "ok").is_some_and(|v| v.boolean_value(scope)) {
                let msg = v8_str(scope, "Module fetch failed");
                let err = v8::Exception::error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            let ct = get_prop(scope, r, "headers")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| {
                    let k = v8_str(scope, "content-type");
                    call_method(scope, h, "get", &[k.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !ct.is_empty() && !is_worker_js_mime(&ct) {
                let msg = v8_str(scope, "Invalid module MIME type");
                let err = v8::Exception::type_error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            if let Some(tp) = call_method(scope, r, "text", &[]) {
                rv.set(tp);
            }
        }
        15 => {
            let Ok(ctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let (Some(imp_map), Some(uk), Some(nf)) = (
                ctx.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) else {
                return;
            };
            let text_v = args.get(0);
            let _ = imp_map.set(scope, uk, text_v);
            let text = text_v.to_rust_string_lossy(scope);
            for nested in extract_module_import_urls(&text) {
                let nv = v8_str(scope, &nested);
                let len = nf.length();
                nf.set_index(scope, len, nv.into());
            }
        }
        16 => {
            let Ok(wctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let (Some(worker), Some(nf)) = (
                wctx.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                wctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) else {
                return;
            };
            let next_wave = wctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(4);
            let mut batch = Vec::with_capacity(nf.length() as usize);
            for i in 0..nf.length() {
                if let Some(v) = nf.get_index(scope, i) {
                    batch.push(v.to_rust_string_lossy(scope));
                }
            }
            if let Some(p) = preload_module_wave(scope, global, worker, batch, next_wave) {
                rv.set(p);
            }
        }
        20 => {
            let Ok(wctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let Some(worker) = wctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let Ok(res) = Local::<v8::Object>::try_from(args.get(0)) {
                super::worker_csp_d1m::copy_response_policy_meta(scope, res, worker);
                if let Some(fu) = get_prop(scope, res, "fetchUrl") {
                    if fu.boolean_value(scope) {
                        set_prop(scope, worker, "_url", fu);
                    }
                }
                if let Some(err) = get_prop(scope, res, "error") {
                    if err.boolean_value(scope) {
                        set_prop(scope, worker, "_fetchError", err);
                    }
                }
                if let Some(ct) = get_prop(scope, res, "contentType")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.is_empty())
                {
                    if !is_worker_js_mime(&ct) {
                        let ms = v8_str(
                            scope,
                            &format!(
                                "Failed to load worker script: unsupported MIME type \"{ct}\"."
                            ),
                        );
                        let err = v8::Exception::type_error(scope, ms);
                        set_prop(scope, worker, "_fetchError", err);
                        rv.set(null_v);
                        return;
                    }
                }
                let code = get_prop(scope, res, "code").unwrap_or(null_v);
                rv.set(code);
            }
        }
        21 => {
            let Ok(wctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let Some(worker) = wctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let code = args.get(0);
            let is_mod = get_prop(scope, worker, "_type")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
            if is_mod {
                if let Some(p) = promise_resolve(scope, global, code) {
                    rv.set(p);
                }
                return;
            }
            let pp_opt = preload_worker_imports(scope, global, worker, code);
            if let Some(pp) = pp_opt {
                if let Ok(ppo) = Local::<v8::Object>::try_from(pp) {
                    let f_ret = mk_step_fn(scope, cb_async_step, "", 0, 23, code);
                    if let Some(p) = call_method(scope, ppo, "then", &[f_ret.into()]) {
                        rv.set(p);
                    }
                }
            }
        }
        22 => {
            let Ok(wctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let slot = wctx
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let Some(worker) = wctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let code = args.get(0);
            if get_prop(scope, worker, "_terminated").is_some_and(|v| v.boolean_value(scope)) {
                return;
            }
            set_prop(scope, worker, "_code", code);
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, worker, "_codeReady", t.into());
            let is_mod = get_prop(scope, worker, "_type")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
            if !code.is_string() {
                set_prop(scope, worker, "_moduleReady", t.into());
                let mut had_pending = false;
                if let Some(pend) = get_prop(scope, worker, "_pending")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    had_pending = pend.length() > 0;
                }
                drain_worker_pending_messages(scope, global, slot, worker);
                if !had_pending {
                    fire_worker_bootstrap_error(scope, global, worker);
                }
                return;
            }
            let booted = {
                v8::tc_scope!(let tc, scope);
                let b = boot_worker(tc, global, slot, worker);
                if let Some(exc) = tc.exception() {
                    tc.reset();
                    log_console_error(tc, global, exc);
                    fire_worker_error(tc, global, worker, exc);
                }
                b
            };
            if (!is_mod && booted)
                || (is_mod
                    && get_prop(scope, worker, "_moduleReady")
                        .is_some_and(|v| v.boolean_value(scope)))
            {
                drain_worker_pending_messages(scope, global, slot, worker);
            }
        }
        23 => {
            rv.set(payload);
        }
        30 => {
            let Ok(actx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let slot = actx
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let (Some(worker), Some(msg)) = (
                actx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                actx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            let deadline = actx
                .get_index(scope, 3)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let terminated = get_prop(scope, worker, "_terminated")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
                || get_prop(scope, worker, "_closing")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
            let delivered = get_prop(scope, msg, "delivered")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if terminated || delivered {
                return;
            }
            let ready = get_prop(scope, worker, "_codeReady")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
                && get_prop(scope, worker, "_moduleReady")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(true);
            if !ready {
                let now = get_prop(scope, global, "Date")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| call_method(scope, d, "now", &[]))
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                if now < deadline {
                    let retry = mk_step_fn(scope, cb_async_step, "", 0, 30, payload);
                    let ms = v8::Integer::new(scope, 8);
                    let _ = call_global(scope, global, "setTimeout", &[retry.into(), ms.into()]);
                }
                return;
            }
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, msg, "delivered", t.into());
            let has_code = get_prop(scope, worker, "_code")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !has_code {
                fire_worker_bootstrap_error(scope, global, worker);
                return;
            }
            let data = get_prop(scope, msg, "data").unwrap_or_else(|| v8::undefined(scope).into());
            let ports =
                get_prop(scope, msg, "ports").unwrap_or_else(|| v8::Array::new(scope, 0).into());
            run_worker_message(scope, global, slot, worker, data, ports);
        }
        31 => {
            // Async delivery of DedicatedWorkerGlobalScope.postMessage() -> worker.onmessage
            let Ok(dctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let (Some(worker), Some(ev)) = (
                dctx.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                dctx.get_index(scope, 1),
            ) else {
                return;
            };
            if get_prop(scope, worker, "_terminated").is_some_and(|v| v.boolean_value(scope)) {
                return;
            }
            let _ = call_method(scope, worker, "dispatchEvent", &[ev]);
        }
        40 => {
            if let Ok(imp_ctx) = Local::<v8::Array>::try_from(payload) {
                if let Some(p) = handle_worker_dynamic_import(scope, global, imp_ctx, args.get(0)) {
                    rv.set(p);
                }
            }
        }
        41 => {
            let base_s = payload.to_rust_string_lossy(scope);
            let Some(spec_js) = args.get(0).to_string(scope) else {
                return;
            };
            let spec_s = spec_js.to_rust_string_lossy(scope);
            if let Some(uct) =
                get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let sv = v8_str(scope, &spec_s);
                let bv = v8_str(scope, &base_s);
                if let Some(u) = uct.new_instance(scope, &[sv.into(), bv.into()]) {
                    if let Some(h) = get_prop(scope, u, "href") {
                        rv.set(h);
                    }
                }
            }
        }
        42 => {
            let Ok(r) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            if !get_prop(scope, r, "ok").is_some_and(|v| v.boolean_value(scope)) {
                let u = payload.to_rust_string_lossy(scope);
                let msg = v8_str(
                    scope,
                    &format!("Failed to fetch dynamically imported module: {u}"),
                );
                let err = v8::Exception::type_error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            let ct = get_prop(scope, r, "headers")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| {
                    let k = v8_str(scope, "content-type");
                    call_method(scope, h, "get", &[k.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !ct.is_empty() && !is_worker_js_mime(&ct) {
                let msg = v8_str(scope, "Invalid module MIME type");
                let err = v8::Exception::type_error(scope, msg);
                scope.throw_exception(err);
                return;
            }
            if let Some(tp) = call_method(scope, r, "text", &[]) {
                rv.set(tp);
            }
        }
        43 => {
            let Ok(ctx) = Local::<v8::Array>::try_from(payload) else {
                return;
            };
            let (Some(shim), Some(wself), Some(wself_raw), Some(uv)) = (
                ctx.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 3),
            ) else {
                return;
            };
            let u = uv.to_rust_string_lossy(scope);
            let code_s = args.get(0).to_rust_string_lossy(scope);
            if let Some(p) =
                evaluate_worker_module_source(scope, global, shim, wself, wself_raw, &u, &code_s)
            {
                rv.set(p);
            }
        }
        44 => {
            if let Ok(wctx) = Local::<v8::Array>::try_from(payload) {
                let slot = wctx
                    .get_index(scope, 0)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if let Some(worker) = wctx
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let t = v8::Boolean::new(scope, true);
                    set_prop(scope, worker, "_moduleReady", t.into());
                    drain_worker_pending_messages(scope, global, slot, worker);
                }
            }
        }
        45 => {
            if let Ok(wctx) = Local::<v8::Array>::try_from(payload) {
                if let Some(worker) = wctx
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let t = v8::Boolean::new(scope, true);
                    set_prop(scope, worker, "_moduleReady", t.into());
                    let err = args.get(0);
                    log_console_error(scope, global, err);
                    fire_worker_error(scope, global, worker, err);
                }
            }
        }
        46 => {
            if let Ok(inst) = Local::<v8::Object>::try_from(payload) {
                super::clone_worker_d1h::sw_drain_pending_ports(scope, global, inst);
            }
        }
        47 => {
            if let Ok(inst) = Local::<v8::Object>::try_from(payload) {
                super::clone_worker_d1h::sw_fire_clients_error(scope, global, inst);
            }
        }
        _ => {}
    }
}
