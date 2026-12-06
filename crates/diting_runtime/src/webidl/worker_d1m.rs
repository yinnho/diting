//! Native WebIDL `worker` implementation (Phase D1m-2).
//! Replaces `crates/diting_js/js/worker.js`.
//!
//! Covers:
//! - `_workerSourceFor`, `_preloadWorkerImports`, `_workerSurfaceCommon`,
//!   `_workerScopeChain`, `_maskMainThreadGlobals`, `_workerImportScripts`
//! - `globalThis.__ditingWorkerImportUrls`
//! - `globalThis.Worker` (extends `EventTarget`, `__acc` `onmessage`/`onerror`)

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val as def_hidden_prop;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::worker_scope_d1m::{
    build_worker_surface, cb_import_scripts_call, cb_mask_toggle, cb_scope_proxy, cb_surface_fn,
    make_import_scripts_fn, mask_main_thread_globals, unmask_main_thread_globals,
    worker_scope_chain, worker_self_proxy,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(super) fn alloc_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
) -> i32 {
    alloc_patch_slot(scope, global, val)
        .int32_value(scope)
        .unwrap_or(0)
}

pub(super) fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    idx: i32,
) -> Option<Local<'s, v8::Value>> {
    let iv = v8::Integer::new(scope, idx);
    read_patch_slot(scope, iv.into())
}

pub(super) fn mk_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: i32,
) -> Local<'s, v8::Function> {
    let dv = v8::Integer::new(scope, data);
    make_native_fn(scope, cb, name, len, Some(dv.into())).unwrap()
}

pub(super) fn mk_step_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    op: i32,
    payload: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    let pair = v8::Array::new(scope, 2);
    let ov = v8::Integer::new(scope, op);
    pair.set_index(scope, 0, ov.into());
    pair.set_index(scope, 1, payload);
    make_native_fn(scope, cb, name, len, Some(pair.into())).unwrap()
}

pub(super) fn unpack_step_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'s, v8::Value>,
) -> Option<(i32, Local<'s, v8::Value>)> {
    let pair = Local::<v8::Array>::try_from(data).ok()?;
    let op = pair.get_index(scope, 0)?.int32_value(scope)?;
    let payload = pair.get_index(scope, 1)?;
    Some((op, payload))
}

// State array inside slot:
// 0: _mainMaskSaved.list (Array or null)
pub(super) const ST_MASK_SAVED: u32 = 0;

#[inline]
pub(super) fn pack_data(slot: i32, op: i32) -> i32 {
    (slot << 6) | (op & 0x3F)
}

#[inline]
pub(super) fn unpack_slot(packed: i32) -> i32 {
    packed >> 6
}

#[inline]
pub(super) fn unpack_op(packed: i32) -> i32 {
    packed & 0x3F
}

pub(crate) fn worker_d1m_external_refs() -> [RawCb; 9] {
    [
        cb_worker_ctor,
        cb_worker_method,
        cb_worker_helper,
        cb_scope_proxy,
        cb_mask_toggle,
        cb_async_step,
        cb_surface_fn,
        cb_import_scripts_call,
        cb_worker_self_fn,
    ]
}

pub(super) fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, obj, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    f.call(scope, obj.into(), args)
}

pub(super) fn promise_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let pc =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, pc, "resolve", &[val])
}

pub(super) fn promise_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let pc =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, pc, "reject", &[err])
}

/// Pure-Rust scanner matching `/importScripts\s*\(([^)]*)\)/g` + `/(["'])([^"']*)\1/g`.
fn extract_import_urls(src: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let needle = "importScripts";
    let mut pos = 0;
    while let Some(rel) = src[pos..].find(needle) {
        let after = pos + rel + needle.len();
        let rest = &src[after..];
        let trimmed = rest.trim_start();
        if let Some(in_paren) = trimmed.strip_prefix('(') {
            if let Some(close) = in_paren.find(')') {
                let args_str = &in_paren[..close];
                let bytes = args_str.as_bytes();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'"' || bytes[i] == b'\'' {
                        let q = bytes[i];
                        let start = i + 1;
                        i += 1;
                        while i < bytes.len() && bytes[i] != q {
                            i += 1;
                        }
                        if i < bytes.len() {
                            urls.push(args_str[start..i].to_string());
                            i += 1;
                        }
                    } else {
                        i += 1;
                    }
                }
                pos = after + (rest.len() - trimmed.len()) + 1 + close + 1;
                continue;
            }
        }
        pos = after;
    }
    urls
}

pub(super) fn resolve_import_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
    worker: Local<v8::Object>,
) -> String {
    let base = get_prop(scope, worker, "_url")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| "https://example.com/".to_string());
    v8::tc_scope!(let tc, scope);
    let rv = v8_str(tc, raw);
    let bv = v8_str(tc, &base);
    get_prop(tc, global, "URL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|u| u.new_instance(tc, &[rv.into(), bv.into()]))
        .and_then(|u| get_prop(tc, u, "href"))
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| raw.to_string())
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

fn worker_source_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    url_val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let null_v: Local<v8::Value> = v8::null(scope).into();
    if url_val.is_null_or_undefined() {
        let r = make_source_res(scope, null_v, null_v, null_v);
        return promise_resolve(scope, global, r.into());
    }
    let url_js = url_val.to_string(scope)?;
    let url = url_js.to_rust_string_lossy(scope);
    if let Some(bs) =
        get_prop(scope, global, "__blobStore").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(text) = get_prop(scope, bs, &url) {
            if !text.is_undefined() {
                let r = make_source_res(scope, text, null_v, null_v);
                return promise_resolve(scope, global, r.into());
            }
        }
    }
    if let Some(bo) =
        get_prop(scope, global, "__blobObjs").and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let lower = url.to_ascii_lowercase();
    let has_scheme = lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("blob:")
        || lower.starts_with("data:");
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
    if abs_low.starts_with("http:") || abs_low.starts_with("https:") {
        let av = v8_str(scope, &abs);
        if let Some(fp) = call_global(scope, global, "fetch", &[av.into()]) {
            if let Ok(fpo) = Local::<v8::Object>::try_from(fp) {
                let f_text = mk_step_fn(scope, cb_async_step, "", 1, 1, av.into());
                let f_ok = mk_step_fn(scope, cb_async_step, "", 1, 2, av.into());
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
        if u.starts_with("data:") {
            let decoded = {
                v8::tc_scope!(let tc, scope);
                let uv = v8_str(tc, &u);
                call_global(tc, global, "_decodeDataScriptUrl", &[uv.into()])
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

fn fire_worker_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    worker: Local<v8::Object>,
    err: Local<v8::Value>,
) {
    let msg = if err.is_native_error() {
        if let Ok(eo) = Local::<v8::Object>::try_from(err) {
            get_prop(scope, eo, "message")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, eo, "name"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        } else {
            err.to_rust_string_lossy(scope)
        }
    } else {
        err.to_rust_string_lossy(scope)
    };
    let init = v8::Object::new(scope);
    let mv = v8_str(scope, &msg);
    let empty_s = v8_str(scope, "");
    let zv = v8::Integer::new(scope, 0);
    set_prop(scope, init, "message", mv.into());
    set_prop(scope, init, "filename", empty_s.into());
    set_prop(scope, init, "lineno", zv.into());
    set_prop(scope, init, "colno", zv.into());
    set_prop(scope, init, "error", err);
    if let Some(ee_ctor) =
        get_prop(scope, global, "ErrorEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "error");
        if let Some(ev) = ee_ctor.new_instance(scope, &[ty.into(), init.into()]) {
            let _ = call_method(scope, worker, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn swap_win_slot_self<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    new_self: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Value>)> {
    let ws = get_prop(scope, global, "__ditingWinSlot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let prev = get_prop(scope, ws, "self")?;
    set_prop(scope, ws, "self", new_self);
    Some((ws, prev))
}

fn boot_worker<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    worker: Local<'s, v8::Object>,
) -> bool {
    if get_prop(scope, worker, "_workerSelf")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return true;
    }
    let Some(code_v) = get_prop(scope, worker, "_code").filter(|v| v.is_string()) else {
        return false;
    };
    let code = code_v.to_rust_string_lossy(scope);

    let imp_fn = make_import_scripts_fn(scope, global, slot, worker.into());
    let wself_raw = build_worker_surface(scope, global, imp_fn.into());
    let null_v = v8::null(scope);
    set_prop(scope, wself_raw, "onmessage", null_v.into());
    let wself = worker_self_proxy(scope, wself_raw);

    let ctx = v8::Array::new(scope, 3);
    let sv = v8::Integer::new(scope, slot);
    ctx.set_index(scope, 0, sv.into());
    ctx.set_index(scope, 1, worker.into());
    ctx.set_index(scope, 2, wself_raw.into());

    let f_pm = mk_step_fn(scope, cb_worker_self_fn, "postMessage", 1, 0, ctx.into());
    let f_add = mk_step_fn(
        scope,
        cb_worker_self_fn,
        "addEventListener",
        2,
        1,
        ctx.into(),
    );
    let f_rem = mk_step_fn(
        scope,
        cb_worker_self_fn,
        "removeEventListener",
        0,
        2,
        ctx.into(),
    );
    let f_cls = mk_step_fn(scope, cb_worker_self_fn, "close", 0, 3, ctx.into());
    set_prop(scope, wself_raw, "postMessage", f_pm.into());
    set_prop(scope, wself_raw, "addEventListener", f_add.into());
    set_prop(scope, wself_raw, "removeEventListener", f_rem.into());
    set_prop(scope, wself_raw, "close", f_cls.into());
    set_prop(scope, wself_raw, "self", wself.into());
    set_prop(scope, wself_raw, "globalThis", wself.into());
    let scope_chain = worker_scope_chain(scope, wself_raw);
    set_prop(scope, worker, "_workerSelf", wself.into());
    set_prop(scope, worker, "_workerScopeChain", scope_chain);

    let body = format!("with (__diting_wscope) {{\n{code}\n}}");
    let Some(fn_ctor) =
        get_prop(scope, global, "Function").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let params = [
        "__diting_wscope",
        "self",
        "globalThis",
        "postMessage",
        "addEventListener",
        "removeEventListener",
        "close",
        "window",
        "document",
        "navigator",
        "location",
        "importScripts",
    ];
    let mut fn_args: Vec<Local<v8::Value>> =
        params.iter().map(|p| v8_str(scope, p).into()).collect();
    fn_args.push(v8_str(scope, &body).into());
    let Some(func_obj) = fn_ctor.new_instance(scope, &fn_args) else {
        return false;
    };
    let Ok(func) = Local::<v8::Function>::try_from(Local::<v8::Value>::from(func_obj)) else {
        return false;
    };

    let restore = mask_main_thread_globals(scope, global, slot);
    let prev_self = swap_win_slot_self(scope, global, wself.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let wnav = get_prop(scope, wself_raw, "navigator").unwrap_or(undef);
    let wloc = get_prop(scope, wself_raw, "location").unwrap_or(undef);
    let call_args = [
        scope_chain,
        wself.into(),
        wself.into(),
        f_pm.into(),
        f_add.into(),
        f_rem.into(),
        f_cls.into(),
        undef,
        undef,
        wnav,
        wloc,
        imp_fn.into(),
    ];
    let res = func.call(scope, wself.into(), &call_args);
    if let Some((ws, prev)) = prev_self {
        set_prop(scope, ws, "self", prev);
    }
    let _ = restore.call(scope, global.into(), &[]);
    res.is_some()
}

fn log_console_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    err: Local<v8::Value>,
) {
    let msg = Local::<v8::Object>::try_from(err)
        .ok()
        .and_then(|o| get_prop(scope, o, "message"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(con) =
        get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let prefix = v8_str(scope, "Worker error:");
        let _ = call_method(scope, con, "error", &[prefix.into(), msg]);
    }
}

fn run_worker_message<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    worker: Local<'s, v8::Object>,
    data: Local<'s, v8::Value>,
) {
    let restore = mask_main_thread_globals(scope, global, slot);
    {
        v8::tc_scope!(let tc, scope);
        let booted = boot_worker(tc, global, slot, worker);
        if booted {
            if let Some(wself) = get_prop(tc, worker, "_workerSelf")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(onm) = get_prop(tc, wself, "onmessage")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let prev_self = swap_win_slot_self(tc, global, wself.into());
                    let ev = v8::Object::new(tc);
                    set_prop(tc, ev, "data", data);
                    let _ = onm.call(tc, wself.into(), &[ev.into()]);
                    if let Some((ws, prev)) = prev_self {
                        set_prop(tc, ws, "self", prev);
                    }
                }
            }
        }
        if let Some(exc) = tc.exception() {
            tc.reset();
            log_console_error(tc, global, exc);
            fire_worker_error(tc, global, worker, exc);
        }
    }
    let _ = restore.call(scope, global.into(), &[]);
}

unsafe extern "C" fn cb_worker_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if !args.is_construct_call() {
        let msg = v8_str(
            scope,
            "Failed to construct 'Worker': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return;
    }
    if args.length() < 1 {
        let msg = v8_str(
            scope,
            "Failed to construct 'Worker': 1 argument required, but only 0 present.",
        );
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return;
    }
    let Some(url_str) = args.get(0).to_string(scope) else {
        return;
    };

    // Construct via Reflect.construct(EventTarget, [], newTarget)
    let Some(et) = get_prop(scope, global, "EventTarget") else {
        return;
    };
    let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let nt = if args.new_target().is_object() {
        args.new_target()
    } else {
        get_prop(scope, global, "Worker").unwrap_or(et)
    };
    let empty = v8::Array::new(scope, 0);
    let Some(inst_v) = call_method(scope, refl, "construct", &[et, empty.into(), nt]) else {
        return;
    };
    let Ok(worker) = Local::<v8::Object>::try_from(inst_v) else {
        return;
    };

    let null_v: Local<v8::Value> = v8::null(scope).into();
    let false_v: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    set_prop(scope, worker, "onmessage", null_v);
    set_prop(scope, worker, "onerror", null_v);
    set_prop(scope, worker, "_terminated", false_v);
    set_prop(scope, worker, "_code", null_v);
    set_prop(scope, worker, "_codeReady", false_v);
    set_prop(scope, worker, "_pending", null_v);
    set_prop(scope, worker, "_workerSelf", null_v);

    let wctx = v8::Array::new(scope, 2);
    let sv = v8::Integer::new(scope, slot);
    wctx.set_index(scope, 0, sv.into());
    wctx.set_index(scope, 1, worker.into());

    if let Some(p0) = worker_source_for(scope, global, url_str.into()) {
        if let Ok(p0o) = Local::<v8::Object>::try_from(p0) {
            let f1 = mk_step_fn(scope, cb_async_step, "", 1, 20, wctx.into());
            let f2 = mk_step_fn(scope, cb_async_step, "", 1, 21, wctx.into());
            let f3 = mk_step_fn(scope, cb_async_step, "", 1, 22, wctx.into());
            if let Some(p1) = call_method(scope, p0o, "then", &[f1.into()]) {
                if let Ok(p1o) = Local::<v8::Object>::try_from(p1) {
                    if let Some(p2) = call_method(scope, p1o, "then", &[f2.into()]) {
                        if let Ok(p2o) = Local::<v8::Object>::try_from(p2) {
                            let _ = call_method(scope, p2o, "then", &[f3.into()]);
                        }
                    }
                }
            }
        }
    }

    let _ = call_global(scope, global, "__hideOwn", &[worker.into()]);
    rv.set(worker.into());
}

// Worker.prototype methods:
// 0: postMessage(data)
// 1: terminate()
unsafe extern "C" fn cb_worker_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let worker = args.this();

    if op == 1 {
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, worker, "_terminated", t.into());
        return;
    }

    if get_prop(scope, worker, "_terminated")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let data = args.get(0);
    let msg = v8::Object::new(scope);
    let false_v = v8::Boolean::new(scope, false);
    set_prop(scope, msg, "data", data);
    set_prop(scope, msg, "delivered", false_v.into());

    let ready = get_prop(scope, worker, "_codeReady")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !ready {
        let pend = get_prop(scope, worker, "_pending")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .unwrap_or_else(|| {
                let a = v8::Array::new(scope, 0);
                set_prop(scope, worker, "_pending", a.into());
                a
            });
        let len = pend.length();
        pend.set_index(scope, len, msg.into());
    }

    let now = get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let deadline = now + 10000.0;

    let actx = v8::Array::new(scope, 4);
    let sv = v8::Integer::new(scope, slot);
    let dv = v8::Number::new(scope, deadline);
    actx.set_index(scope, 0, sv.into());
    actx.set_index(scope, 1, worker.into());
    actx.set_index(scope, 2, msg.into());
    actx.set_index(scope, 3, dv.into());
    let attempt = mk_step_fn(scope, cb_async_step, "", 0, 30, actx.into());
    let zv = v8::Integer::new(scope, 0);
    let _ = call_global(scope, global, "setTimeout", &[attempt.into(), zv.into()]);
}

// Exported global helpers:
// 0: _workerSourceFor(url)
// 1: _preloadWorkerImports(worker, code)
// 2: _workerSurfaceCommon(importScripts)
// 3: _workerScopeChain(scope)
// 4: _maskMainThreadGlobals()
// 5: _workerImportScripts(importShim)
// 6: __ditingWorkerImportUrls(src)
unsafe extern "C" fn cb_worker_helper(info: *const FunctionCallbackInfo) {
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
            if let Some(p) = worker_source_for(scope, global, args.get(0)) {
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
            let surf = build_worker_surface(scope, global, args.get(0));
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
unsafe extern "C" fn cb_async_step(info: *const FunctionCallbackInfo) {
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
                if let Some(tp) = call_method(scope, r, "text", &[]) {
                    rv.set(tp);
                }
            }
        }
        2 => {
            let r = make_source_res(scope, args.get(0), payload, null_v);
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
            if let Some(pp) = preload_worker_imports(scope, global, worker, code) {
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
            set_prop(scope, worker, "_code", code);
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, worker, "_codeReady", t.into());
            {
                v8::tc_scope!(let tc, scope);
                let _ = boot_worker(tc, global, slot, worker);
                if let Some(exc) = tc.exception() {
                    tc.reset();
                    log_console_error(tc, global, exc);
                    fire_worker_error(tc, global, worker, exc);
                }
            }
            if let Some(pend) = get_prop(scope, worker, "_pending")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                while pend.length() > 0 {
                    let Some(mv) = call_method(scope, pend.into(), "shift", &[]) else {
                        break;
                    };
                    if let Ok(m) = Local::<v8::Object>::try_from(mv) {
                        if !get_prop(scope, m, "delivered")
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false)
                        {
                            set_prop(scope, m, "delivered", t.into());
                            if code.boolean_value(scope) {
                                let data = get_prop(scope, m, "data")
                                    .unwrap_or_else(|| v8::undefined(scope).into());
                                run_worker_message(scope, global, slot, worker, data);
                            } else {
                                let err = get_prop(scope, worker, "_fetchError")
                                    .filter(|v| v.boolean_value(scope))
                                    .unwrap_or_else(|| {
                                        let ms = v8_str(
                                            scope,
                                            "Worker script failed to load or execute (no message from browser)",
                                        );
                                        v8::Exception::error(scope, ms)
                                    });
                                fire_worker_error(scope, global, worker, err);
                            }
                        }
                    }
                }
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
                .unwrap_or(false);
            let delivered = get_prop(scope, msg, "delivered")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if terminated || delivered {
                return;
            }
            let ready = get_prop(scope, worker, "_codeReady")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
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
                let err = get_prop(scope, worker, "_fetchError")
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| {
                        let ms = v8_str(
                            scope,
                            "Worker script failed to load or execute (no message from browser)",
                        );
                        v8::Exception::error(scope, ms)
                    });
                fire_worker_error(scope, global, worker, err);
                return;
            }
            let data = get_prop(scope, msg, "data").unwrap_or_else(|| v8::undefined(scope).into());
            run_worker_message(scope, global, slot, worker, data);
        }
        _ => {}
    }
}

// Worker self methods:
// 0: postMessage(msg)
// 1: addEventListener(type, fn)
// 2: removeEventListener()
// 3: close()
unsafe extern "C" fn cb_worker_self_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some((op, payload)) = unpack_step_data(scope, args.data()) else {
        return;
    };
    if op == 2 {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(payload) else {
        return;
    };
    let slot = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(worker) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(wself) = ctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    match op {
        0 => {
            let re_mask = unmask_main_thread_globals(scope, global, slot);
            let prev_self = swap_win_slot_self(scope, global, global.into());
            if let Some(me_ctor) = get_prop(scope, global, "MessageEvent")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let init = v8::Object::new(scope);
                set_prop(scope, init, "data", args.get(0));
                let ty = v8_str(scope, "message");
                if let Some(ev) = me_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                    let _ = call_method(scope, worker, "dispatchEvent", &[ev.into()]);
                }
            }
            if let Some((ws, prev)) = prev_self {
                set_prop(scope, ws, "self", prev);
            }
            let _ = re_mask.call(scope, global.into(), &[]);
        }
        1 => {
            let ty = args.get(0).to_rust_string_lossy(scope);
            set_prop(scope, wself, &format!("on{ty}"), args.get(1));
        }
        3 => {
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, worker, "_terminated", t.into());
        }
        _ => {}
    }
}

pub fn install_worker(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let st = v8::Array::new(scope, 1);
    let null_v = v8::null(scope);
    st.set_index(scope, ST_MASK_SAVED, null_v.into());
    let slot = alloc_slot(scope, global, st.into());

    // 1. Construct globalThis.Worker extending EventTarget
    let slot_v = v8::Integer::new(scope, slot);
    if let Some(w_ctor) = v8::Function::builder_raw(cb_worker_ctor)
        .data(slot_v.into())
        .length(1)
        .build(scope)
    {
        let wname = v8_str(scope, "Worker");
        w_ctor.set_name(wname);
        if let Some(et) = get_prop(scope, global, "EventTarget")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let (Some(et_proto), Some(w_proto)) = (
                get_prop(scope, et, "prototype"),
                get_prop(scope, w_ctor.into(), "prototype")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                let _ = w_proto.set_prototype(scope, et_proto);
                let _ = w_ctor.set_prototype(scope, et.into());

                let f_pm = mk_fn(
                    scope,
                    cb_worker_method,
                    "postMessage",
                    1,
                    pack_data(slot, 0),
                );
                let f_term = mk_fn(scope, cb_worker_method, "terminate", 0, pack_data(slot, 1));
                for (name, f) in [("postMessage", f_pm), ("terminate", f_term)] {
                    let k = v8_str(scope, name);
                    let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
                    desc.set_configurable(true);
                    desc.set_enumerable(false);
                    let _ = w_proto.define_property(scope, k.into(), &desc);
                }
            }
        }
        set_prop(scope, global, "Worker", w_ctor.into());

        // __acc(globalThis.Worker, ['onmessage', 'onerror'])
        let acc_arr = v8::Array::new(scope, 2);
        let s0 = v8_str(scope, "onmessage");
        let s1 = v8_str(scope, "onerror");
        acc_arr.set_index(scope, 0, s0.into());
        acc_arr.set_index(scope, 1, s1.into());
        let _ = call_global(scope, global, "__acc", &[w_ctor.into(), acc_arr.into()]);
    }

    // 2. Global + hidden exports
    let f_imp_urls = mk_fn(
        scope,
        cb_worker_helper,
        "_workerImportUrls",
        1,
        pack_data(slot, 6),
    );
    set_prop(scope, global, "__ditingWorkerImportUrls", f_imp_urls.into());

    let exports: &[(&str, i32, i32)] = &[
        ("_workerSourceFor", 1, 0),
        ("_preloadWorkerImports", 2, 1),
        ("_workerSurfaceCommon", 1, 2),
        ("_workerScopeChain", 1, 3),
        ("_maskMainThreadGlobals", 0, 4),
        ("_workerImportScripts", 1, 5),
    ];
    for &(name, arity, op) in exports {
        let f = mk_fn(scope, cb_worker_helper, name, arity, pack_data(slot, op));
        def_hidden_prop(scope, global, name, f.into());
    }
}
