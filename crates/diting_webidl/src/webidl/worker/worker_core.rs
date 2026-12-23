//! Native WebIDL `worker` implementation.
//! Replaces `crates/diting_js/js/worker.js`.
//!
//! Covers:
//! - `_workerSourceFor`, `_preloadWorkerImports`, `_workerSurfaceCommon`,
//!   `_workerImportScripts`
//! - `globalThis.__ditingWorkerImportUrls`
//! - `globalThis.Worker` (extends `EventTarget`, `__acc` `onmessage`/`onerror`)

use super::worker_classic::{
    attach_worker_timers, cb_worker_proto_get, cb_worker_timer_bridge, define_readonly_self,
    report_worker_exception, stamp_err_loc, ClassicEvalResult,
};
use super::worker_loader::{cb_async_step, cb_worker_helper, worker_source_for};
use super::worker_module_eval::{cb_worker_mod_step, eval_script_in_worker_context};
use super::worker_module_v8::{
    register_worker_classic_context, start_worker_module, WorkerModKind,
};
use super::worker_net::{
    attach_worker_network_wrappers, close_worker_owned_ports, record_worker_owned_ports,
    terminate_child_workers,
};
pub(crate) use super::worker_scope::make_module_reject_import_scripts;
use super::worker_scope::{
    build_worker_surface, cb_import_scripts_call, cb_surface_fn, make_import_scripts_fn,
};
pub(crate) use crate::webidl::core::v8_util::{pack_data, unpack_op, unpack_slot};
use crate::webidl::dom::dom_shims_core::install_hidden_val as def_hidden_prop;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use std::sync::atomic::{AtomicU64, Ordering};

static WORKER_WID_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_worker_wid(prefix: &str) -> String {
    format!(
        "{prefix}_{}",
        WORKER_WID_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, prop_arr, prop_bool, prop_fn, prop_obj, prop_str, set_prop_bool,
    set_prop_str, webidl_cb,
};
use v8::Local;

pub(crate) struct ParsedWorkerOptions {
    pub(crate) name: String,
    pub(crate) worker_type: String,
    pub(crate) credentials: String,
    pub(crate) extended_lifetime: bool,
}

pub(crate) fn parse_worker_options(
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
            extended_lifetime: false,
        });
    };
    if raw.is_null() {
        return Some(ParsedWorkerOptions {
            name: String::new(),
            worker_type: "classic".to_string(),
            credentials: "same-origin".to_string(),
            extended_lifetime: false,
        });
    }
    if allow_string_name && !raw.is_object() {
        let nm = raw.to_string(scope)?.to_rust_string_lossy(scope);
        return Some(ParsedWorkerOptions {
            name: nm,
            worker_type: "classic".to_string(),
            credentials: "same-origin".to_string(),
            extended_lifetime: false,
        });
    }
    let Some(obj) = as_obj(raw) else {
        crate::webidl::core::convert::throw_type_error(
            scope,
            &format!(
                "Failed to construct '{iface_name}': parameter 2 ('options') is not an object."
            ),
        );
        return None;
    };
    let nv = get_prop(scope, obj, "name")?;
    let name = if nv.is_undefined() {
        String::new()
    } else {
        nv.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let tv = get_prop(scope, obj, "type")?;
    let worker_type = if tv.is_undefined() {
        "classic".to_string()
    } else {
        let ts = tv.to_string(scope)?.to_rust_string_lossy(scope);
        if ts != "classic" && ts != "module" {
            crate::webidl::core::convert::throw_type_error(
                scope,
                &format!(
                    "Failed to construct '{iface_name}': The provided value '{ts}' is not a valid enum value of type WorkerType."
                ),
            );
            return None;
        }
        ts
    };
    let cv = get_prop(scope, obj, "credentials")?;
    let credentials = if cv.is_undefined() {
        "same-origin".to_string()
    } else {
        let cs = cv.to_string(scope)?.to_rust_string_lossy(scope);
        if !matches!(cs.as_str(), "omit" | "same-origin" | "include") {
            crate::webidl::core::convert::throw_type_error(
                scope,
                &format!(
                    "Failed to construct '{iface_name}': The provided value '{cs}' is not a valid enum value of type RequestCredentials."
                ),
            );
            return None;
        }
        cs
    };
    let elv = get_prop(scope, obj, "extendedLifetime")?;
    let extended_lifetime = !elv.is_undefined() && elv.boolean_value(scope);
    Some(ParsedWorkerOptions {
        name,
        worker_type,
        credentials,
        extended_lifetime,
    })
}

pub(crate) fn context_partition_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String) {
    context_partition_key_for_win(scope, global, None)
}

pub(crate) fn context_partition_key_for_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    explicit_win: Option<Local<'_, v8::Object>>,
) -> (String, String) {
    let wp_pk = v8::String::new_from_one_byte(
        scope,
        b"diting:worker_part_key",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let wp_priv = v8::Private::for_api(scope, Some(wp_pk));
    if explicit_win.is_none() {
        let read_wp = |sc: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>| {
            if obj.has_private(sc, wp_priv) == Some(true) {
                if let Some(arr) = obj.get_private(sc, wp_priv).and_then(as_arr) {
                    if let (Some(o), Some(p)) = (arr.get_index(sc, 0), arr.get_index(sc, 1)) {
                        return Some((o.to_rust_string_lossy(sc), p.to_rust_string_lossy(sc)));
                    }
                }
            }
            None
        };
        if let Some(pair) = read_wp(scope, global) {
            return pair;
        }
        if let Some(ws) = prop_obj(scope, global, "__ditingWinSlot")
            .and_then(|s| prop_obj(scope, s, "self"))
            .filter(|o| !o.strict_equals(global.into()))
        {
            if let Some(pair) = read_wp(scope, ws) {
                return pair;
            }
        }
        let sw_pk = v8::String::new_from_one_byte(
            scope,
            b"diting:active_sw_inst",
            v8::NewStringType::Internalized,
        )
        .unwrap();
        let sw_priv = v8::Private::for_api(scope, Some(sw_pk));
        if let Some(sw_inst) = global.get_private(scope, sw_priv).and_then(as_obj) {
            for k in ["scope", "wself"] {
                if let Some(ws) = prop_obj(scope, sw_inst, k) {
                    if let Some(pair) = read_wp(scope, ws) {
                        return pair;
                    }
                }
            }
        }
    }
    let inc = explicit_win
        .or_else(|| crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global))
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    let win = inc.unwrap_or(global);
    if crate::webidl::storage::storage_partition::check_win_storage_access(scope, win).is_err() {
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
        crate::webidl::storage::storage_partition::win_storage_identity(scope, global, win)
    {
        return (orig, skey);
    }
    ("null".to_string(), "top-local".to_string())
}

pub(crate) use crate::webidl::core::v8_util::mk_i32_fn as mk_fn;

pub(crate) fn mk_step_fn<'s>(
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

pub(crate) fn unpack_step_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'s, v8::Value>,
) -> Option<(i32, Local<'s, v8::Value>)> {
    let pair = as_arr(data)?;
    let op = pair.get_index(scope, 0)?.int32_value(scope)?;
    let payload = pair.get_index(scope, 1)?;
    Some((op, payload))
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_worker_ctor, cb_worker_method, cb_worker_helper,
    cb_async_step, cb_surface_fn, cb_import_scripts_call, cb_worker_self_fn,
    cb_worker_proto_get, cb_worker_timer_bridge, cb_worker_mod_step,
);

pub(crate) use crate::webidl::fetch::blob_form::call_method;

pub(crate) use crate::webidl::core::v8_util::promise_resolve;

pub(crate) use crate::webidl::core::v8_util::promise_reject;

fn try_resolve_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
    base: &str,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let rv = v8_str(tc, raw);
    let bv = v8_str(tc, base);
    prop_fn(tc, global, "URL")
        .and_then(|u| u.new_instance(tc, &[rv.into(), bv.into()]))
        .and_then(|u| get_prop(tc, u, "href"))
        .map(|v| v.to_rust_string_lossy(tc))
}

pub(crate) fn resolve_import_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
    worker: Local<v8::Object>,
) -> String {
    let worker_url = get_prop(scope, worker, "_url")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let page_href = prop_obj(scope, global, "location")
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

pub(crate) fn fire_worker_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    worker: Local<v8::Object>,
    err: Local<v8::Value>,
) {
    let wurl = prop_str(scope, worker, "_url").unwrap_or_default();
    let wself_raw = prop_obj(scope, worker, "_workerRaw");
    let wself = prop_obj(scope, worker, "_workerSelf");
    let et_inst = prop_obj(scope, worker, "_workerEt");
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

pub(crate) fn fire_worker_bootstrap_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Object>,
) {
    if prop_bool(scope, target, "_bootstrapErrFired") {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, target, "_bootstrapErrFired", tr.into());
    if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
        let ty = v8_str(scope, "error");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
            if let Some(st) = crate::native::event::state_of(scope, ev) {
                st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
            }
            let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(crate) fn resolve_worker_ctor_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
    iface: &str,
) -> Option<String> {
    let inc = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    let base_s = crate::webidl::iframe::iframe_nav::window_base_url(scope, global, inc);
    let fallback_base = prop_obj(scope, global, "location")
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
        crate::webidl::fetch::xhr::xhr_query_in_doc_charset(scope, global, raw)
    } else {
        raw.to_string()
    };
    let resolved = {
        v8::tc_scope!(let tc, scope);
        let u_ctor = prop_fn(tc, global, "URL");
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
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            &format!("Failed to construct '{iface}': Script at '{raw}' cannot be parsed as a URL."),
            "SyntaxError",
        );
    }
    resolved
}

pub(crate) fn swap_win_slot_self<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    new_self: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Value>)> {
    let ws = prop_obj(scope, global, "__ditingWinSlot")?;
    let prev = get_prop(scope, ws, "self")?;
    set_prop(scope, ws, "self", new_self);
    Some((ws, prev))
}

pub(crate) fn boot_worker<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    worker: Local<'s, v8::Object>,
) -> bool {
    if prop_bool(scope, worker, "_workerSelf") {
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
    let wurl_opt = prop_str(scope, worker, "_url").filter(|s| !s.is_empty());
    let wself_raw = build_worker_surface(scope, global, imp_val, "dedicated", wurl_opt.as_deref());
    let wid_s = prop_str(scope, worker, "__diting_wid").unwrap_or_default();
    attach_worker_network_wrappers(scope, global, wself_raw, &wid_s, Some(worker));
    let wname = get_prop(scope, worker, "_name").unwrap_or_else(|| v8_str(scope, "").into());
    set_prop(scope, wself_raw, "name", wname);
    let null_v = v8::null(scope);
    set_prop(scope, wself_raw, "onmessage", null_v.into());
    set_prop(scope, wself_raw, "onmessageerror", null_v.into());
    set_prop(scope, wself_raw, "onerror", null_v.into());
    let et_inst = prop_fn(scope, global, "EventTarget")
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    set_prop(scope, worker, "_workerEt", et_inst.into());
    super::worker_csp::install_worker_csp_checker(scope, global, wself_raw, worker, Some(et_inst));
    set_prop(scope, worker, "_workerRaw", wself_raw.into());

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
    define_readonly_self(scope, wself_raw, wself_raw);
    set_prop(scope, wself_raw, "globalThis", wself_raw.into());
    set_prop(scope, worker, "_workerSelf", wself_raw.into());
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
        let mod_url = prop_str(scope, worker, "_url")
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

    let script_url = wurl_opt.as_deref().unwrap_or("");
    let Some(wglobal) = register_worker_classic_context(
        scope,
        global,
        WorkerModKind::Dedicated,
        worker,
        worker,
        wself_raw,
        script_url,
    ) else {
        fire_worker_bootstrap_error(scope, global, worker);
        return false;
    };

    match eval_script_in_worker_context(scope, global, wglobal, &code, wurl_opt.as_deref(), false) {
        Some(ClassicEvalResult::Ok) => true,
        Some(ClassicEvalResult::ParseError(ex_opt)) => {
            if let Some(ex) = ex_opt {
                log_console_error(scope, global, ex);
            }
            fire_worker_bootstrap_error(scope, global, worker);
            false
        }
        Some(ClassicEvalResult::RuntimeError(ex_opt)) => {
            if let Some(ex) = ex_opt {
                log_console_error(scope, global, ex);
                fire_worker_error(scope, global, worker, ex);
            }
            true
        }
        None => {
            fire_worker_bootstrap_error(scope, global, worker);
            false
        }
    }
}

pub(crate) fn run_shared_module_worker<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    inst: Local<'s, v8::Object>,
    shim: Local<'s, v8::Object>,
    wscope: Local<'s, v8::Object>,
    code: &str,
) {
    let mod_url = prop_str(scope, shim, "_url")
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

pub(crate) fn drain_worker_pending_messages<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    worker: Local<'s, v8::Object>,
) {
    if prop_bool(scope, worker, "_terminated") || prop_bool(scope, worker, "_closing") {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    let code_ok = get_prop(scope, worker, "_code")
        .map(|v| v.is_string())
        .unwrap_or(false);
    if let Some(pend) = prop_arr(scope, worker, "_pending") {
        while pend.length() > 0 {
            let Some(mv) = call_method(scope, pend.into(), "shift", &[]) else {
                break;
            };
            if let Some(m) = as_obj(mv) {
                if !prop_bool(scope, m, "delivered") {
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

pub(crate) fn log_console_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    err: Local<v8::Value>,
) {
    let msg = as_obj(err)
        .and_then(|o| get_prop(scope, o, "message"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(con) = prop_obj(scope, global, "console") {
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
    let wself = prop_obj(scope, worker, "_workerSelf");
    let wself_raw = prop_obj(scope, worker, "_workerRaw");
    let et_inst = prop_obj(scope, worker, "_workerEt");
    let (Some(wself), Some(wself_raw), Some(et_inst)) = (wself, wself_raw, et_inst) else {
        return true;
    };
    let prev_self = swap_win_slot_self(scope, global, wself.into());
    if let Some(ev_obj) = as_obj(ev) {
        if let Some(st) = crate::native::event::state_of(scope, ev_obj) {
            st.set_index(scope, crate::native::event::S_TARGET, wself.into());
            st.set_index(scope, crate::native::event::S_CURRENT, wself.into());
        }
        if let Some(ty) = prop_str(scope, ev_obj, "type") {
            if let Some(on_fn) = prop_fn(scope, wself_raw, &format!("on{ty}")) {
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

pub(crate) fn run_worker_message<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    worker: Local<'s, v8::Object>,
    data: Local<'s, v8::Value>,
    ports: Local<'s, v8::Value>,
) {
    let me_ctor = prop_fn(scope, global, "MessageEvent");
    {
        v8::tc_scope!(let tc, scope);
        let booted = boot_worker(tc, global, slot, worker);
        if booted {
            let ev: Local<v8::Value> = if let Some(ctor) = me_ctor {
                let init = v8::Object::new(tc);
                if data.is_undefined() {
                    set_prop_bool(tc, init, "__rawUndefinedData", true);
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
                set_prop_str(tc, o, "type", "message");
                set_prop(tc, o, "data", data);
                set_prop(tc, o, "ports", ports);
                o.into()
            };
            let _ = dispatch_worker_self_event(tc, global, worker, ev);
        }
        if let Some(exc) = tc.exception() {
            let msg = tc.message();
            let wurl = prop_str(tc, worker, "_url");
            stamp_err_loc(tc, exc, msg, wurl.as_deref());
            tc.reset();
            log_console_error(tc, global, exc);
            fire_worker_error(tc, global, worker, exc);
        }
    }
}

webidl_cb!(fn cb_worker_ctor(scope, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if !args.is_construct_call() {
        let msg = v8_str(
            scope,
            "Failed to construct 'Worker': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return None;
    }
    if args.length() < 1 {
        let msg = v8_str(
            scope,
            "Failed to construct 'Worker': 1 argument required, but only 0 present.",
        );
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return None;
    }
    let (url_str, _) = crate::webidl::security::trusted_types::get_trusted_type_compliant_string(
        scope,
        global,
        2,
        args.get(0),
        "Worker constructor",
    )?;
    let opt_arg = (args.length() >= 2).then(|| args.get(1));
    let opts = super::clone_worker::parse_worker_options(scope, opt_arg, false, "Worker")?;
    let raw_input_url = url_str.to_rust_string_lossy(scope);
    let resolved_ctor_url = resolve_worker_ctor_url(scope, global, &raw_input_url, "Worker")?;

    // Construct via Reflect.construct(EventTarget, [], newTarget)
    let et = get_prop(scope, global, "EventTarget")?;
    let refl = prop_obj(scope, global, "Reflect")?;
    let nt = if args.new_target().is_object() {
        args.new_target()
    } else {
        get_prop(scope, global, "Worker").unwrap_or(et)
    };
    let empty = v8::Array::new(scope, 0);
    let inst_v = call_method(scope, refl, "construct", &[et, empty.into(), nt])?;
    let worker = as_obj(inst_v)?;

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
    set_prop_str(scope, worker, "__diting_wid", &wid_s);

    let sw_controlled =
        super::service_worker_fetch::sw_entry_for_element_or_incumbent(scope, global, None)
            .is_some();
    if !sw_controlled
        && super::worker_threaded::try_construct_threaded_worker(
            scope,
            global,
            worker,
            &wid_s,
            &resolved_ctor_url,
            &opts.name,
            &opts.worker_type,
            &opts.credentials,
        )
    {
        let _ = call_global(scope, global, "__hideOwn", &[worker.into()]);
        rv.set(worker.into());
        return None;
    }

    let wctx = v8::Array::new(scope, 2);
    let sv = v8::Integer::new(scope, slot);
    wctx.set_index(scope, 0, sv.into());
    wctx.set_index(scope, 1, worker.into());

    let src_opts = v8::Object::new(scope);
    set_prop(scope, src_opts, "workerType", ty_v.into());
    set_prop(scope, src_opts, "credentials", cr_v.into());
    set_prop_str(scope, src_opts, "destination", "worker");
    if let Some(p0) = worker_source_for(scope, global, init_url_v.into(), Some(src_opts.into())) {
        if let Some(p0o) = as_obj(p0) {
            let f1 = mk_step_fn(scope, cb_async_step, "", 1, 20, wctx.into());
            let f2 = mk_step_fn(scope, cb_async_step, "", 1, 21, wctx.into());
            let f3 = mk_step_fn(scope, cb_async_step, "", 1, 22, wctx.into());
            if let Some(p1) = call_method(scope, p0o, "then", &[f1.into()]) {
                if let Some(p1o) = as_obj(p1) {
                    if let Some(p2) = call_method(scope, p1o, "then", &[f2.into()]) {
                        if let Some(p2o) = as_obj(p2) {
                            let _ = call_method(scope, p2o, "then", &[f3.into()]);
                        }
                    }
                }
            }
        }
    }

    let _ = call_global(scope, global, "__hideOwn", &[worker.into()]);
    rv.set(worker.into());
});

// Worker.prototype methods:
// 0: postMessage(data)
// 1: terminate()
webidl_cb!(fn cb_worker_method(scope, args) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let worker = args.this();

    if op == 1 {
        let global = scope.get_current_context().global(scope);
        if super::worker_threaded::try_threaded_worker_terminate(scope, global, worker) {
            return None;
        }
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, worker, "_terminated", t.into());
        set_prop(scope, worker, "_closing", t.into());
        terminate_child_workers(scope, worker);
        close_worker_owned_ports(scope, global, worker);
        super::worker_module_v8::dispose_for_owner(scope, worker);
        return None;
    }

    if args.length() < 1 {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to execute 'postMessage' on 'Worker': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let tx_opt = (args.length() >= 2).then(|| args.get(1));
    if super::worker_threaded::try_threaded_worker_post_message(
        scope,
        global,
        worker,
        args.get(0),
        tx_opt,
    ) {
        return None;
    }
    let (data, tx_ports) = super::clone_worker::structured_clone_with_transfer_ports(
        scope,
        global,
        args.get(0),
        tx_opt,
        true,
    )?;
    if prop_bool(scope, worker, "_terminated") || prop_bool(scope, worker, "_closing") {
        return None;
    }
    record_worker_owned_ports(scope, worker, tx_ports);
    let msg = v8::Object::new(scope);
    let false_v = v8::Boolean::new(scope, false);
    set_prop(scope, msg, "data", data);
    set_prop(scope, msg, "ports", tx_ports.into());
    set_prop(scope, msg, "delivered", false_v.into());

    let ready = prop_bool(scope, worker, "_codeReady")
        && get_prop(scope, worker, "_moduleReady")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
    if !ready {
        let pend = prop_arr(scope, worker, "_pending").unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, worker, "_pending", a.into());
            a
        });
        let len = pend.length();
        pend.set_index(scope, len, msg.into());
    }

    let now = prop_obj(scope, global, "Date")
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
});

// Worker self methods:
// 0: postMessage(msg, transferOrOptions)
// 1: addEventListener(type, fn, options)
// 2: removeEventListener(type, fn, options)
// 3: close()
// 4: dispatchEvent(ev)
webidl_cb!(fn cb_worker_self_fn(scope, args, mut rv) -> Option<()> {
    let (op, payload) = unpack_step_data(scope, args.data())?;
    let ctx = as_arr(payload)?;
    let worker = idx_obj(scope, ctx, 1)?;
    let et_inst = idx_obj(scope, ctx, 3);
    let main_ctx = worker
        .get_creation_context(scope)
        .unwrap_or_else(|| scope.get_current_context());
    v8::scope!(let hs, scope);
    let scope = &mut v8::ContextScope::new(hs, main_ctx);
    let global = main_ctx.global(scope);

    match op {
        0 => {
            if args.length() < 1 {
                crate::webidl::core::convert::throw_type_error(
                    scope,
                    "Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let prev_self = swap_win_slot_self(scope, global, global.into());
            let tx_opt = (args.length() >= 2).then(|| args.get(1));
            let clone_exc = {
                v8::tc_scope!(let tc, scope);
                let cloned_opt = super::clone_worker::structured_clone_with_transfer_ports(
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
                if let Some(me_ctor) = prop_fn(scope, global, "MessageEvent") {
                    if !prop_bool(scope, worker, "_terminated") {
                        let init = v8::Object::new(scope);
                        if cloned.is_undefined() {
                            set_prop_bool(scope, init, "__rawUndefinedData", true);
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
            set_prop_bool(scope, worker, "_closing", true);
            terminate_child_workers(scope, worker);
            close_worker_owned_ports(scope, global, worker);
            super::worker_module_v8::dispose_for_owner(scope, worker);
        }
        4 => {
            if args.length() < 1 {
                crate::webidl::core::convert::throw_type_error(
                    scope,
                    "Failed to execute 'dispatchEvent' on 'EventTarget': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let ok = dispatch_worker_self_event(scope, global, worker, args.get(0));
            rv.set_bool(ok);
        }
        _ => {}
    }
});

pub fn install_worker(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let slot = 0;

    // 1. Construct globalThis.Worker extending EventTarget
    let slot_v = v8::Integer::new(scope, slot);
    if let Some(w_ctor) = v8::Function::builder_raw(cb_worker_ctor)
        .data(slot_v.into())
        .length(1)
        .build(scope)
    {
        let wname = v8_str(scope, "Worker");
        w_ctor.set_name(wname);
        if let Some(et) = prop_obj(scope, global, "EventTarget") {
            if let (Some(et_proto), Some(w_proto)) = (
                get_prop(scope, et, "prototype"),
                prop_obj(scope, w_ctor.into(), "prototype"),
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
        ("_workerImportScripts", 1, 5),
    ];
    for &(name, arity, op) in exports {
        let f = mk_fn(scope, cb_worker_helper, name, arity, pack_data(slot, op));
        def_hidden_prop(scope, global, name, f.into());
    }
}
