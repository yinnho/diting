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
use super::worker_classic_d1m::{
    attach_worker_timers, cb_worker_proto_get, cb_worker_timer_bridge, define_readonly_self,
    eval_classic_worker_script, report_worker_exception, stamp_err_loc, ClassicEvalResult,
};
use super::worker_loader_d1m::{cb_async_step, cb_worker_helper, worker_source_for};
use super::worker_module_eval_d1m::cb_worker_mod_step;
use super::worker_module_v8_d1m::{start_worker_module, WorkerModKind};
use super::worker_net_d1m::{
    attach_worker_network_wrappers, close_worker_owned_ports, record_worker_owned_ports,
    terminate_child_workers,
};
pub(super) use super::worker_scope_d1m::make_module_reject_import_scripts;
use super::worker_scope_d1m::{
    build_worker_surface, cb_import_scripts_call, cb_mask_toggle, cb_scope_proxy, cb_surface_fn,
    make_import_scripts_fn, mask_main_thread_globals, unmask_main_thread_globals,
    worker_scope_chain, worker_self_proxy,
};
use std::sync::atomic::{AtomicU64, Ordering};

static WORKER_WID_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_worker_wid(prefix: &str) -> String {
    format!(
        "{prefix}_{}",
        WORKER_WID_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(super) struct ParsedWorkerOptions {
    pub(super) name: String,
    pub(super) worker_type: String,
    pub(super) credentials: String,
}

pub(super) fn parse_worker_options(
    scope: &mut v8::PinScope<'_, '_>,
    raw_opt: Option<Local<'_, v8::Value>>,
    allow_string_name: bool,
    iface_name: &str,
) -> Option<ParsedWorkerOptions> {
    let Some(raw) = raw_opt.filter(|v| !v.is_undefined()) else {
        return Some(ParsedWorkerOptions {
            name: String::new(),
            worker_type: "classic".to_string(),
            credentials: "same-origin".to_string(),
        });
    };
    if raw.is_null() {
        return Some(ParsedWorkerOptions {
            name: String::new(),
            worker_type: "classic".to_string(),
            credentials: "same-origin".to_string(),
        });
    }
    if allow_string_name && !raw.is_object() {
        let nm = raw.to_string(scope)?.to_rust_string_lossy(scope);
        return Some(ParsedWorkerOptions {
            name: nm,
            worker_type: "classic".to_string(),
            credentials: "same-origin".to_string(),
        });
    }
    let Ok(obj) = Local::<v8::Object>::try_from(raw) else {
        super::convert::throw_type_error(
            scope,
            &format!(
                "Failed to construct '{iface_name}': parameter 2 ('options') is not an object."
            ),
        );
        return None;
    };
    let k_name = v8_str(scope, "name");
    let nv = obj.get(scope, k_name.into())?;
    let name = if nv.is_undefined() {
        String::new()
    } else {
        nv.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let k_type = v8_str(scope, "type");
    let tv = obj.get(scope, k_type.into())?;
    let worker_type = if tv.is_undefined() {
        "classic".to_string()
    } else {
        let ts = tv.to_string(scope)?.to_rust_string_lossy(scope);
        if ts != "classic" && ts != "module" {
            super::convert::throw_type_error(
                scope,
                &format!(
                    "Failed to construct '{iface_name}': The provided value '{ts}' is not a valid enum value of type WorkerType."
                ),
            );
            return None;
        }
        ts
    };
    let k_creds = v8_str(scope, "credentials");
    let cv = obj.get(scope, k_creds.into())?;
    let credentials = if cv.is_undefined() {
        "same-origin".to_string()
    } else {
        let cs = cv.to_string(scope)?.to_rust_string_lossy(scope);
        if !matches!(cs.as_str(), "omit" | "same-origin" | "include") {
            super::convert::throw_type_error(
                scope,
                &format!(
                    "Failed to construct '{iface_name}': The provided value '{cs}' is not a valid enum value of type RequestCredentials."
                ),
            );
            return None;
        }
        cs
    };
    Some(ParsedWorkerOptions {
        name,
        worker_type,
        credentials,
    })
}

pub(super) fn context_partition_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String) {
    let wp_pk = v8::String::new_from_one_byte(
        scope,
        b"diting:worker_part_key",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let wp_priv = v8::Private::for_api(scope, Some(wp_pk));
    if global.has_private(scope, wp_priv) == Some(true) {
        if let Some(arr) = global
            .get_private(scope, wp_priv)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if let (Some(o), Some(p)) = (arr.get_index(scope, 0), arr.get_index(scope, 1)) {
                return (o.to_rust_string_lossy(scope), p.to_rust_string_lossy(scope));
            }
        }
    }
    let inc = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let win = inc.unwrap_or(global);
    if super::storage_partition_d1p::check_win_storage_access(scope, win).is_err() {
        let pk = v8::String::new_from_one_byte(
            scope,
            b"diting:opaque_ctx_id",
            v8::NewStringType::Internalized,
        )
        .unwrap();
        let priv_k = v8::Private::for_api(scope, Some(pk));
        let id = if win.has_private(scope, priv_k) == Some(true) {
            win.get_private(scope, priv_k)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(1)
        } else {
            let seq_pk = v8::String::new_from_one_byte(
                scope,
                b"diting:opaque_ctx_seq",
                v8::NewStringType::Internalized,
            )
            .unwrap();
            let seq_priv = v8::Private::for_api(scope, Some(seq_pk));
            let seq = global
                .get_private(scope, seq_priv)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                + 1;
            let sv = v8::Integer::new(scope, seq);
            let _ = global.set_private(scope, seq_priv, sv.into());
            let _ = win.set_private(scope, priv_k, sv.into());
            seq
        };
        return ("null".to_string(), format!("opaque:{id}"));
    }
    if let Some((orig, skey)) =
        super::storage_partition_d1p::win_storage_identity(scope, global, win)
    {
        return (orig, skey);
    }
    ("null".to_string(), "top-local".to_string())
}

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

pub(crate) fn worker_d1m_external_refs() -> [RawCb; 12] {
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
        cb_worker_proto_get,
        cb_worker_timer_bridge,
        cb_worker_mod_step,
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

fn try_resolve_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
    base: &str,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let rv = v8_str(tc, raw);
    let bv = v8_str(tc, base);
    get_prop(tc, global, "URL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|u| u.new_instance(tc, &[rv.into(), bv.into()]))
        .and_then(|u| get_prop(tc, u, "href"))
        .map(|v| v.to_rust_string_lossy(tc))
}

pub(super) fn resolve_import_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
    worker: Local<v8::Object>,
) -> String {
    let worker_url = get_prop(scope, worker, "_url")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let page_href = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "https://example.com/".to_string());

    if let Some(ref wu) = worker_url {
        let lower = wu.to_ascii_lowercase();
        if !lower.starts_with("blob:") && !lower.starts_with("data:") {
            if let Some(href) = try_resolve_url(scope, global, raw, wu) {
                return href;
            }
        }
    }
    if let Some(href) = try_resolve_url(scope, global, raw, &page_href) {
        return href;
    }
    if let Some(ref wu) = worker_url {
        if let Some(rest) = wu
            .strip_prefix("blob:")
            .or_else(|| wu.strip_prefix("BLOB:"))
        {
            if let Ok(parsed) = url::Url::parse(rest) {
                let origin_base = format!("{}/", parsed.origin().ascii_serialization());
                if let Some(href) = try_resolve_url(scope, global, raw, &origin_base) {
                    return href;
                }
            }
        }
    }
    raw.to_string()
}

pub(super) fn fire_worker_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    worker: Local<v8::Object>,
    err: Local<v8::Value>,
) {
    let wurl = get_prop(scope, worker, "_url")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let wself_raw =
        get_prop(scope, worker, "_workerRaw").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let wself =
        get_prop(scope, worker, "_workerSelf").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let et_inst =
        get_prop(scope, worker, "_workerEt").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    report_worker_exception(
        scope,
        global,
        wself_raw,
        wself,
        et_inst,
        Some(worker),
        err,
        &wurl,
    );
}

pub(super) fn fire_worker_bootstrap_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Object>,
) {
    if get_prop(scope, target, "_bootstrapErrFired").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, target, "_bootstrapErrFired", tr.into());
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "error");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
            if let Some(st) = crate::native::event::state_of(scope, ev) {
                st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
            }
            let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(super) fn resolve_worker_ctor_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
    iface: &str,
) -> Option<String> {
    let inc = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let base_s = super::iframe_nav_d1n::window_base_url(scope, global, inc);
    let fallback_base = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let base = if base_s.contains(':')
        && !base_s.eq_ignore_ascii_case("about:blank")
        && !base_s.eq_ignore_ascii_case("about:srcdoc")
    {
        base_s.as_str()
    } else {
        fallback_base.as_str()
    };
    let has_doc = get_prop(scope, global, "document").is_some_and(|v| !v.is_null_or_undefined());
    let encoded_raw = if has_doc {
        super::xhr_d1n::xhr_query_in_doc_charset(scope, global, raw)
    } else {
        raw.to_string()
    };
    let resolved = {
        v8::tc_scope!(let tc, scope);
        let u_ctor =
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let rv = v8_str(tc, &encoded_raw);
        let out = u_ctor.and_then(|c| {
            let inst = if base.is_empty() {
                c.new_instance(tc, &[rv.into()])
            } else {
                let bv = v8_str(tc, base);
                c.new_instance(tc, &[rv.into(), bv.into()])
            };
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                inst.and_then(|o| get_prop(tc, o, "href"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
            }
        });
        if tc.has_caught() {
            tc.reset();
        }
        out
    };
    if resolved.is_none() {
        super::convert::throw_dom_exception(
            scope,
            &format!("Failed to construct '{iface}': Script at '{raw}' cannot be parsed as a URL."),
            "SyntaxError",
        );
    }
    resolved
}

pub(super) fn swap_win_slot_self<'s>(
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

pub(super) fn boot_worker<'s>(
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

    let is_mod =
        get_prop(scope, worker, "_type").is_some_and(|v| v.to_rust_string_lossy(scope) == "module");
    let imp_val: Local<v8::Value> = if is_mod {
        make_module_reject_import_scripts(scope)
    } else {
        make_import_scripts_fn(scope, global, slot, worker.into()).into()
    };
    let wurl_opt = get_prop(scope, worker, "_url")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    let wself_raw = build_worker_surface(scope, global, imp_val, "dedicated", wurl_opt.as_deref());
    let wid_s = get_prop(scope, worker, "__diting_wid")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    attach_worker_network_wrappers(scope, global, wself_raw, &wid_s, Some(worker));
    let wname = get_prop(scope, worker, "_name").unwrap_or_else(|| v8_str(scope, "").into());
    set_prop(scope, wself_raw, "name", wname);
    let null_v = v8::null(scope);
    set_prop(scope, wself_raw, "onmessage", null_v.into());
    set_prop(scope, wself_raw, "onmessageerror", null_v.into());
    set_prop(scope, wself_raw, "onerror", null_v.into());
    let et_inst = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    set_prop(scope, worker, "_workerEt", et_inst.into());
    super::worker_csp_d1m::install_worker_csp_checker(
        scope,
        global,
        wself_raw,
        worker,
        Some(et_inst),
    );
    set_prop(scope, worker, "_workerRaw", wself_raw.into());
    let wself = worker_self_proxy(scope, wself_raw);

    let ctx = v8::Array::new(scope, 4);
    let sv = v8::Integer::new(scope, slot);
    ctx.set_index(scope, 0, sv.into());
    ctx.set_index(scope, 1, worker.into());
    ctx.set_index(scope, 2, wself_raw.into());
    ctx.set_index(scope, 3, et_inst.into());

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
        2,
        2,
        ctx.into(),
    );
    let f_cls = mk_step_fn(scope, cb_worker_self_fn, "close", 0, 3, ctx.into());
    let f_dis = mk_step_fn(scope, cb_worker_self_fn, "dispatchEvent", 1, 4, ctx.into());
    set_prop(scope, wself_raw, "postMessage", f_pm.into());
    set_prop(scope, wself_raw, "addEventListener", f_add.into());
    set_prop(scope, wself_raw, "removeEventListener", f_rem.into());
    set_prop(scope, wself_raw, "dispatchEvent", f_dis.into());
    set_prop(scope, wself_raw, "close", f_cls.into());
    define_readonly_self(scope, wself_raw, wself);
    set_prop(scope, wself_raw, "globalThis", wself.into());
    let scope_chain = worker_scope_chain(scope, wself_raw);
    set_prop(scope, worker, "_workerSelf", wself.into());
    set_prop(scope, worker, "_workerScopeChain", scope_chain);
    attach_worker_timers(
        scope,
        global,
        wself_raw,
        worker,
        et_inst,
        Some(worker),
        slot,
    );

    if is_mod {
        let mod_url = get_prop(scope, worker, "_url")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| resolve_import_url(scope, global, "", worker));
        start_worker_module(
            scope,
            global,
            WorkerModKind::Dedicated,
            slot,
            worker,
            worker,
            wself_raw,
            &mod_url,
            &code,
        );
        return true;
    }

    match eval_classic_worker_script(
        scope,
        global,
        slot,
        wself,
        wself_raw,
        scope_chain,
        &code,
        wurl_opt.as_deref(),
        false,
    ) {
        ClassicEvalResult::Ok => true,
        ClassicEvalResult::ParseError(ex_opt) => {
            if let Some(ex) = ex_opt {
                log_console_error(scope, global, ex);
            }
            fire_worker_bootstrap_error(scope, global, worker);
            false
        }
        ClassicEvalResult::RuntimeError(ex_opt) => {
            if let Some(ex) = ex_opt {
                log_console_error(scope, global, ex);
                fire_worker_error(scope, global, worker, ex);
            }
            true
        }
    }
}

pub(super) fn run_shared_module_worker<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    inst: Local<'s, v8::Object>,
    shim: Local<'s, v8::Object>,
    wscope: Local<'s, v8::Object>,
    code: &str,
) {
    let mod_url = get_prop(scope, shim, "_url")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| resolve_import_url(scope, global, "", shim));
    start_worker_module(
        scope,
        global,
        WorkerModKind::Shared,
        -1,
        inst,
        shim,
        wscope,
        &mod_url,
        code,
    );
}

pub(super) fn drain_worker_pending_messages<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    worker: Local<'s, v8::Object>,
) {
    if get_prop(scope, worker, "_terminated").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, worker, "_closing").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    let code_ok = get_prop(scope, worker, "_code")
        .map(|v| v.is_string())
        .unwrap_or(false);
    if let Some(pend) =
        get_prop(scope, worker, "_pending").and_then(|v| Local::<v8::Array>::try_from(v).ok())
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
                    if code_ok {
                        let data = get_prop(scope, m, "data")
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        let ports = get_prop(scope, m, "ports")
                            .unwrap_or_else(|| v8::Array::new(scope, 0).into());
                        run_worker_message(scope, global, slot, worker, data, ports);
                    } else {
                        fire_worker_bootstrap_error(scope, global, worker);
                    }
                }
            }
        }
    }
}

pub(super) fn log_console_error(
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

fn dispatch_worker_self_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    worker: Local<'s, v8::Object>,
    ev: Local<'s, v8::Value>,
) -> bool {
    let wself =
        get_prop(scope, worker, "_workerSelf").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let wself_raw =
        get_prop(scope, worker, "_workerRaw").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let et_inst =
        get_prop(scope, worker, "_workerEt").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let (Some(wself), Some(wself_raw), Some(et_inst)) = (wself, wself_raw, et_inst) else {
        return true;
    };
    let prev_self = swap_win_slot_self(scope, global, wself.into());
    if let Ok(ev_obj) = Local::<v8::Object>::try_from(ev) {
        if let Some(st) = crate::native::event::state_of(scope, ev_obj) {
            st.set_index(scope, crate::native::event::S_TARGET, wself.into());
            st.set_index(scope, crate::native::event::S_CURRENT, wself.into());
        }
        if let Some(ty) = get_prop(scope, ev_obj, "type")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
        {
            if let Some(on_fn) = get_prop(scope, wself_raw, &format!("on{ty}"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = on_fn.call(scope, wself.into(), &[ev]);
            }
        }
    }
    let res = call_method(scope, et_inst, "dispatchEvent", &[ev])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if let Some((ws, prev)) = prev_self {
        set_prop(scope, ws, "self", prev);
    }
    res
}

pub(super) fn run_worker_message<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    worker: Local<'s, v8::Object>,
    data: Local<'s, v8::Value>,
    ports: Local<'s, v8::Value>,
) {
    let me_ctor = get_prop(scope, global, "MessageEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let restore = mask_main_thread_globals(scope, global, slot);
    {
        v8::tc_scope!(let tc, scope);
        let booted = boot_worker(tc, global, slot, worker);
        if booted {
            let ev: Local<v8::Value> = if let Some(ctor) = me_ctor {
                let init = v8::Object::new(tc);
                if data.is_undefined() {
                    let raw_t = v8::Boolean::new(tc, true);
                    set_prop(tc, init, "__rawUndefinedData", raw_t.into());
                }
                set_prop(tc, init, "data", data);
                if ports.is_array() {
                    set_prop(tc, init, "ports", ports);
                }
                let ty = v8_str(tc, "message");
                ctor.new_instance(tc, &[ty.into(), init.into()])
                    .map(|ev_obj| {
                        if let Some(st) = crate::native::event::state_of(tc, ev_obj) {
                            let t = v8::Boolean::new(tc, true);
                            st.set_index(tc, crate::native::event::S_TRUSTED, t.into());
                        }
                        ev_obj.into()
                    })
                    .unwrap_or_else(|| {
                        let o = v8::Object::new(tc);
                        set_prop(tc, o, "type", ty.into());
                        set_prop(tc, o, "data", data);
                        set_prop(tc, o, "ports", ports);
                        o.into()
                    })
            } else {
                let o = v8::Object::new(tc);
                let ty = v8_str(tc, "message");
                set_prop(tc, o, "type", ty.into());
                set_prop(tc, o, "data", data);
                set_prop(tc, o, "ports", ports);
                o.into()
            };
            let _ = dispatch_worker_self_event(tc, global, worker, ev);
        }
        if let Some(exc) = tc.exception() {
            let msg = tc.message();
            let wurl = get_prop(tc, worker, "_url")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc));
            stamp_err_loc(tc, exc, msg, wurl.as_deref());
            tc.reset();
            let _ = restore.call(tc, global.into(), &[]);
            log_console_error(tc, global, exc);
            fire_worker_error(tc, global, worker, exc);
            return;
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
    let opt_arg = (args.length() >= 2).then(|| args.get(1));
    let Some(opts) = super::clone_worker_d1h::parse_worker_options(scope, opt_arg, false, "Worker")
    else {
        return;
    };
    let raw_input_url = url_str.to_rust_string_lossy(scope);
    let Some(resolved_ctor_url) = resolve_worker_ctor_url(scope, global, &raw_input_url, "Worker")
    else {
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
    let mod_ready_v: Local<v8::Value> =
        v8::Boolean::new(scope, opts.worker_type != "module").into();
    let nm_v = v8_str(scope, &opts.name);
    let ty_v = v8_str(scope, &opts.worker_type);
    let cr_v = v8_str(scope, &opts.credentials);
    let init_url_v = v8_str(scope, &resolved_ctor_url);
    set_prop(scope, worker, "onmessage", null_v);
    set_prop(scope, worker, "onmessageerror", null_v);
    set_prop(scope, worker, "onerror", null_v);
    set_prop(scope, worker, "_terminated", false_v);
    set_prop(scope, worker, "_closing", false_v);
    set_prop(scope, worker, "_code", null_v);
    set_prop(scope, worker, "_codeReady", false_v);
    set_prop(scope, worker, "_moduleReady", mod_ready_v);
    set_prop(scope, worker, "_pending", null_v);
    set_prop(scope, worker, "_workerSelf", null_v);
    set_prop(scope, worker, "_name", nm_v.into());
    set_prop(scope, worker, "_type", ty_v.into());
    set_prop(scope, worker, "_credentials", cr_v.into());
    set_prop(scope, worker, "_url", init_url_v.into());
    let wid_s = next_worker_wid("dw");
    let wid_v = v8_str(scope, &wid_s);
    set_prop(scope, worker, "__diting_wid", wid_v.into());

    if super::worker_threaded_d1r::try_construct_threaded_worker(
        scope,
        global,
        worker,
        &wid_s,
        &resolved_ctor_url,
        &opts.name,
        &opts.worker_type,
        &opts.credentials,
    ) {
        let _ = call_global(scope, global, "__hideOwn", &[worker.into()]);
        rv.set(worker.into());
        return;
    }

    let wctx = v8::Array::new(scope, 2);
    let sv = v8::Integer::new(scope, slot);
    wctx.set_index(scope, 0, sv.into());
    wctx.set_index(scope, 1, worker.into());

    let src_opts = v8::Object::new(scope);
    set_prop(scope, src_opts, "workerType", ty_v.into());
    set_prop(scope, src_opts, "credentials", cr_v.into());
    if let Some(p0) = worker_source_for(scope, global, init_url_v.into(), Some(src_opts.into())) {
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
        let global = scope.get_current_context().global(scope);
        if super::worker_threaded_d1r::try_threaded_worker_terminate(scope, global, worker) {
            return;
        }
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, worker, "_terminated", t.into());
        set_prop(scope, worker, "_closing", t.into());
        terminate_child_workers(scope, worker);
        close_worker_owned_ports(scope, global, worker);
        return;
    }

    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'postMessage' on 'Worker': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let tx_opt = (args.length() >= 2).then(|| args.get(1));
    if super::worker_threaded_d1r::try_threaded_worker_post_message(
        scope,
        global,
        worker,
        args.get(0),
        tx_opt,
    ) {
        return;
    }
    let Some((data, tx_ports)) = super::clone_worker_d1h::structured_clone_with_transfer_ports(
        scope,
        global,
        args.get(0),
        tx_opt,
        true,
    ) else {
        return;
    };
    if get_prop(scope, worker, "_terminated")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
        || get_prop(scope, worker, "_closing")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
    {
        return;
    }
    record_worker_owned_ports(scope, worker, tx_ports);
    let msg = v8::Object::new(scope);
    let false_v = v8::Boolean::new(scope, false);
    set_prop(scope, msg, "data", data);
    set_prop(scope, msg, "ports", tx_ports.into());
    set_prop(scope, msg, "delivered", false_v.into());

    let ready = get_prop(scope, worker, "_codeReady")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
        && get_prop(scope, worker, "_moduleReady")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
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
    if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "_runAsMacrotask", &[attempt.into()]);
    } else {
        let zv = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[attempt.into(), zv.into()]);
    }
}

// Worker self methods:
// 0: postMessage(msg, transferOrOptions)
// 1: addEventListener(type, fn, options)
// 2: removeEventListener(type, fn, options)
// 3: close()
// 4: dispatchEvent(ev)
unsafe extern "C" fn cb_worker_self_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some((op, payload)) = unpack_step_data(scope, args.data()) else {
        return;
    };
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
    let et_inst = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let main_ctx = worker
        .get_creation_context(scope)
        .unwrap_or_else(|| scope.get_current_context());
    v8::scope!(let hs, scope);
    let scope = &mut v8::ContextScope::new(hs, main_ctx);
    let global = main_ctx.global(scope);

    match op {
        0 => {
            if args.length() < 1 {
                super::convert::throw_type_error(
                    scope,
                    "Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': 1 argument required, but only 0 present.",
                );
                return;
            }
            let re_mask = unmask_main_thread_globals(scope, global, slot);
            let prev_self = swap_win_slot_self(scope, global, global.into());
            let tx_opt = (args.length() >= 2).then(|| args.get(1));
            let clone_exc = {
                v8::tc_scope!(let tc, scope);
                let cloned_opt = super::clone_worker_d1h::structured_clone_with_transfer_ports(
                    tc,
                    global,
                    args.get(0),
                    tx_opt,
                    true,
                );
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(cloned_opt)
                }
            };
            if let Ok(Some((cloned, tx_ports))) = clone_exc {
                if let Some(me_ctor) = get_prop(scope, global, "MessageEvent")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    if !get_prop(scope, worker, "_terminated")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
                        let init = v8::Object::new(scope);
                        if cloned.is_undefined() {
                            let raw_t = v8::Boolean::new(scope, true);
                            set_prop(scope, init, "__rawUndefinedData", raw_t.into());
                        }
                        set_prop(scope, init, "data", cloned);
                        set_prop(scope, init, "ports", tx_ports.into());
                        let ty = v8_str(scope, "message");
                        if let Some(ev) = me_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                            if let Some(st) = crate::native::event::state_of(scope, ev) {
                                let t = v8::Boolean::new(scope, true);
                                st.set_index(scope, crate::native::event::S_TRUSTED, t.into());
                            }
                            let dctx = v8::Array::new(scope, 2);
                            dctx.set_index(scope, 0, worker.into());
                            dctx.set_index(scope, 1, ev.into());
                            let deliver = mk_step_fn(scope, cb_async_step, "", 0, 31, dctx.into());
                            if get_prop(scope, global, "_runAsMacrotask")
                                .is_some_and(|v| v.is_function())
                            {
                                let _ = call_global(
                                    scope,
                                    global,
                                    "_runAsMacrotask",
                                    &[deliver.into()],
                                );
                            } else {
                                let zv = v8::Integer::new(scope, 0);
                                let _ = call_global(
                                    scope,
                                    global,
                                    "setTimeout",
                                    &[deliver.into(), zv.into()],
                                );
                            }
                        }
                    }
                }
            }
            if let Some((ws, prev)) = prev_self {
                set_prop(scope, ws, "self", prev);
            }
            let _ = re_mask.call(scope, global.into(), &[]);
            if let Err(Some(ex)) = clone_exc {
                scope.throw_exception(ex);
            }
        }
        1 | 2 => {
            if let Some(et) = et_inst {
                let mname = if op == 1 {
                    "addEventListener"
                } else {
                    "removeEventListener"
                };
                let mut fwd = Vec::with_capacity(args.length() as usize);
                for i in 0..args.length() {
                    fwd.push(args.get(i));
                }
                let _ = call_method(scope, et, mname, &fwd);
            }
        }
        3 => {
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, worker, "_closing", t.into());
            terminate_child_workers(scope, worker);
            close_worker_owned_ports(scope, global, worker);
        }
        4 => {
            if args.length() < 1 {
                super::convert::throw_type_error(
                    scope,
                    "Failed to execute 'dispatchEvent' on 'EventTarget': 1 argument required, but only 0 present.",
                );
                return;
            }
            let ok = dispatch_worker_self_event(scope, global, worker, args.get(0));
            rv.set_bool(ok);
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
