//! Worker-Isolate in-place `DedicatedWorkerGlobalScope` dressing & execution (`v0.15.0`).
//!
//! Transforms a fresh `Vm::from_snapshot(SNAPSHOT)` global object into a real
//! `DedicatedWorkerGlobalScope`, handles top-level classic `v8::Script::compile`
//! evaluation, synchronous `importScripts(...)`, inbound `MessageEvent` dispatch,
//! 5-arg `self.onerror` + `ErrorEvent` propagation, and CDP Worker evaluation.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{new_dom_exception, throw_type_error};
use super::finalize_window::make_native_fn;
use super::worker_classic_d1m::{
    define_readonly_self, extract_data_url_mime, format_worker_err_details, make_error_event,
    stamp_worker_priv_state,
};
use super::worker_csp_d1m::{check_worker_csp_rust, install_worker_csp_checker};
use super::worker_d1m::{call_method, log_console_error};
use super::worker_module_d1m::is_worker_js_mime;
use super::worker_net_d1m::{
    attach_worker_extra_surface, attach_worker_network_wrappers, close_worker_owned_ports,
    record_worker_owned_ports, terminate_child_workers,
};
use super::worker_scope_d1m::{ensure_worker_ifaces, WORKER_MAIN_ONLY};
use super::worker_threaded_d1r::{priv_key, snapshot_local_blob_fallback};
use crate::worker_bridge::{
    blob_registry_get_for_context, release_bytes, try_reserve_bytes, with_realm_bridge, RealmWaker,
    WorkerNavigatorInit, WorkerOutboundEvent, MAX_CHANNEL_BYTES,
};
use crate::worker_wire::{deserialize_wire_value, serialize_wire_value, WirePayload};

pub type SyncImportFetcher =
    Arc<dyn Fn(&str, &str) -> Result<(String, String), String> + Send + Sync>;

/// Initialization parameters passed by `diting_js::worker_thread` after fetching
/// the top-level Worker script and restoring `Vm::from_snapshot(SNAPSHOT)`.
pub struct WorkerGlobalInit {
    pub wid: String,
    pub effective_url: String,
    pub name: String,
    pub is_module: bool,
    pub caller_origin: String,
    pub partition_key: String,
    pub parent_time_origin: f64,
    pub parent_is_secure_context: bool,
    pub navigator: WorkerNavigatorInit,
    pub resp_csp: Option<String>,
    pub resp_csp_report_only: Option<String>,
    pub resp_reporting_endpoints: Option<String>,
    pub resp_report_to: Option<String>,
    pub resp_referrer_policy: Option<String>,
    pub nesting_depth: u32,
    pub closing: Arc<AtomicBool>,
    pub terminated: Arc<AtomicBool>,
    pub pending_out_events: Arc<AtomicUsize>,
    pub outbound_bytes: Arc<AtomicUsize>,
    pub outbound_tx: mpsc::SyncSender<WorkerOutboundEvent>,
    pub parent_waker: Option<RealmWaker>,
    pub sync_import_fetcher: SyncImportFetcher,
}

fn define_hidden_overwrite(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = global.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
}

/// Stored in the Worker Isolate's `OpState` so `self.postMessage`, `self.close`,
/// `importScripts`, and uncaught error handlers reach the parent thread cleanly.
pub struct WorkerSelfBridge {
    pub wid: String,
    pub effective_url: String,
    pub worker_origin: String,
    pub is_module: bool,
    pub closing: Arc<AtomicBool>,
    pub terminated: Arc<AtomicBool>,
    pub pending_out_events: Arc<AtomicUsize>,
    pub outbound_bytes: Arc<AtomicUsize>,
    pub outbound_tx: mpsc::SyncSender<WorkerOutboundEvent>,
    pub parent_waker: Option<RealmWaker>,
    pub sync_import_fetcher: SyncImportFetcher,
}

impl WorkerSelfBridge {
    fn send_outbound(&self, ev: WorkerOutboundEvent) {
        if self.terminated.load(Ordering::SeqCst) {
            return;
        }
        let ev_bytes = ev.approx_bytes();
        if !try_reserve_bytes(&self.outbound_bytes, ev_bytes, MAX_CHANNEL_BYTES) {
            return;
        }
        self.pending_out_events.fetch_add(1, Ordering::SeqCst);
        if self.outbound_tx.try_send(ev).is_ok() {
            if let Some(ref w) = self.parent_waker {
                w();
            }
        } else {
            release_bytes(&self.outbound_bytes, ev_bytes);
            let mut cur = self.pending_out_events.load(Ordering::SeqCst);
            while cur > 0 {
                match self.pending_out_events.compare_exchange_weak(
                    cur,
                    cur - 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => break,
                    Err(next) => cur = next,
                }
            }
        }
    }
}

fn with_worker_self_bridge<R>(
    scope: &v8::Isolate,
    f: impl FnOnce(&WorkerSelfBridge) -> R,
) -> Option<R> {
    crate::webidl::with_op_state(scope, |cell| {
        let st = cell.try_borrow().ok()?;
        let b = st.try_borrow::<WorkerSelfBridge>()?;
        Some(f(b))
    })
    .flatten()
}

fn compute_worker_origin_and_location<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    effective_url: &str,
    caller_origin: &str,
) -> (String, Local<'s, v8::Object>) {
    let wloc_state = v8::Object::new(scope);
    let empty_s = v8_str(scope, "");
    for k in [
        "href", "origin", "protocol", "host", "hostname", "port", "pathname", "search", "hash",
    ] {
        set_prop(scope, wloc_state, k, empty_s.into());
    }
    let href_v = v8_str(scope, effective_url);
    set_prop(scope, wloc_state, "href", href_v.into());
    {
        v8::tc_scope!(let tc, scope);
        if let Some(u_ctor) =
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let uv = v8_str(tc, effective_url);
            if let Some(parsed) = u_ctor.new_instance(tc, &[uv.into()]) {
                for k in [
                    "href", "origin", "protocol", "host", "hostname", "port", "pathname", "search",
                    "hash",
                ] {
                    if let Some(fv) = get_prop(tc, parsed, k) {
                        set_prop(tc, wloc_state, k, fv);
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    let low = effective_url.to_ascii_lowercase();
    let resolved_origin = if low.starts_with("data:") {
        let ns = v8_str(scope, "null");
        set_prop(scope, wloc_state, "origin", ns.into());
        "null".to_string()
    } else if low.starts_with("blob:") {
        let bo = crate::worker_bridge::extract_blob_url_origin(effective_url);
        let eff = if bo == "null" && !caller_origin.is_empty() {
            caller_origin.to_string()
        } else {
            bo
        };
        let ov = v8_str(scope, &eff);
        set_prop(scope, wloc_state, "origin", ov.into());
        eff
    } else {
        get_prop(scope, wloc_state, "origin")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| caller_origin.to_string())
    };
    (resolved_origin, wloc_state)
}

unsafe extern "C" fn cb_dwgs_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let key_name = match kind {
        1 => "diting#dwgs_onmsgerr",
        2 => "diting#dwgs_onerr",
        _ => "diting#dwgs_onmsg",
    };
    let global = scope.get_current_context().global(scope);
    let pk = priv_key(scope, key_name);
    let val = global
        .get_private(scope, pk)
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
}

unsafe extern "C" fn cb_dwgs_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let (key_name, ev_type) = match kind {
        1 => ("diting#dwgs_onmsgerr", Some("messageerror")),
        2 => ("diting#dwgs_onerr", None),
        _ => ("diting#dwgs_onmsg", Some("message")),
    };
    let global = scope.get_current_context().global(scope);
    let raw = args.get(0);
    let stored: Local<v8::Value> = if raw.is_object() {
        raw
    } else {
        v8::null(scope).into()
    };
    let pk = priv_key(scope, key_name);
    let _ = global.set_private(scope, pk, stored);
    if let Some(ev_name) = ev_type {
        let listener_v: Local<v8::Value> = if stored.is_function() {
            stored
        } else {
            v8::null(scope).into()
        };
        crate::native::event_target::sync_on_handler_listener(scope, global, ev_name, listener_v);
    }
}

unsafe extern "C" fn cb_dwgs_post_message(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let tx_opt = (args.length() >= 2).then(|| args.get(1));
    let Some(payload) = serialize_wire_value(scope, global, args.get(0), tx_opt, true, &[]) else {
        return;
    };
    // HTML §10.2.4.1: `self.close()` sets `[[Closing]]` to prevent future queued
    // tasks from running, while synchronous `postMessage(...)` calls in the
    // current execution turn are still queued and delivered to the parent Worker.
    let _ = with_worker_self_bridge(scope, |b| {
        if !b.terminated.load(Ordering::SeqCst) {
            b.send_outbound(WorkerOutboundEvent::Message(payload));
        }
    });
}

unsafe extern "C" fn cb_dwgs_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let _ = with_worker_self_bridge(scope, |b| {
        b.closing.store(true, Ordering::SeqCst);
    });
    let global = scope.get_current_context().global(scope);
    let tv = v8::Boolean::new(scope, true);
    define_hidden_overwrite(scope, global, "_closing", tv.into());
    define_hidden_overwrite(scope, global, "_closed", tv.into());
    close_dedicated_worker_scope_ports_and_children(scope);
}

fn decode_data_script_in_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> Option<String> {
    let dmime = extract_data_url_mime(url);
    if dmime.is_empty() || !is_worker_js_mime(&dmime) {
        return None;
    }
    v8::tc_scope!(let tc, scope);
    let uv = v8_str(tc, url);
    call_global(tc, global, "_decodeDataScriptUrl", &[uv.into()])
        .filter(|v| v.is_string() && !tc.has_caught())
        .map(|v| v.to_rust_string_lossy(tc))
}

fn resolve_worker_import_script_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
    worker_url: &str,
) -> Option<String> {
    let try_parse = |sc: &mut v8::PinScope<'_, '_>, u: &str, b: Option<&str>| -> Option<String> {
        v8::tc_scope!(let tc, sc);
        let u_ctor =
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let uv = v8_str(tc, u);
        let inst = match b {
            Some(base_s) if !base_s.is_empty() => {
                let bv = v8_str(tc, base_s);
                u_ctor.new_instance(tc, &[uv.into(), bv.into()])
            }
            _ => u_ctor.new_instance(tc, &[uv.into()]),
        };
        if tc.has_caught() {
            tc.reset();
            return None;
        }
        inst.and_then(|o| get_prop(tc, o, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
    };
    if let Some(href) = try_parse(scope, raw, Some(worker_url)) {
        return Some(href);
    }
    if raw.starts_with('/') {
        if let Some(rest) = worker_url
            .strip_prefix("blob:")
            .or_else(|| worker_url.strip_prefix("BLOB:"))
        {
            if let Ok(parsed) = url::Url::parse(rest) {
                let origin_base = format!("{}/", parsed.origin().ascii_serialization());
                if let Some(href) = try_parse(scope, raw, Some(&origin_base)) {
                    return Some(href);
                }
            }
        }
    }
    None
}

pub(super) fn stamp_direct_script_err_loc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
    msg_opt: Option<Local<'s, v8::Message>>,
    script_url: &str,
) {
    let Ok(err_obj) = Local::<v8::Object>::try_from(err) else {
        return;
    };
    let fk = priv_key(scope, "diting#err_file");
    if err_obj
        .get_private(scope, fk)
        .is_some_and(|v| v.is_string() && v.boolean_value(scope))
    {
        return;
    }
    let lk = priv_key(scope, "diting#err_line");
    let ck = priv_key(scope, "diting#err_col");
    let msg_resource = msg_opt
        .and_then(|m| m.get_script_resource_name(scope))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "<anonymous>" && s != "undefined");
    let file = msg_resource.as_deref().unwrap_or(script_url);
    if !file.is_empty() {
        let uv = v8_str(scope, file);
        let _ = err_obj.set_private(scope, fk, uv.into());
    }
    if let Some(m) = msg_opt {
        let line = (m.get_line_number(scope).unwrap_or(1) as i32).max(1);
        let col = (m.get_start_column() as i32 + 1).max(1);
        let lv = v8::Integer::new(scope, line);
        let cv = v8::Integer::new(scope, col);
        let _ = err_obj.set_private(scope, lk, lv.into());
        let _ = err_obj.set_private(scope, ck, cv.into());
    }
}

fn throw_worker_dom_exception_at_callsite(
    scope: &mut v8::PinScope<'_, '_>,
    message: &str,
    name: &str,
) {
    let exc = new_dom_exception(scope, message, name);
    if let Ok(err_obj) = Local::<v8::Object>::try_from(exc) {
        if let Some(trace) = v8::StackTrace::current_stack_trace(scope, 8) {
            let count = trace.get_frame_count().min(8);
            for i in 0..count {
                let Some(frame) = trace.get_frame(scope, i) else {
                    continue;
                };
                let line = frame.get_line_number() as i32;
                if line <= 0 {
                    continue;
                }
                let script = frame
                    .get_script_name_or_source_url(scope)
                    .or_else(|| frame.get_script_name(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if script.is_empty() || script == "<anonymous>" || script == "undefined" {
                    continue;
                }
                let fk = priv_key(scope, "diting#err_file");
                let lk = priv_key(scope, "diting#err_line");
                let ck = priv_key(scope, "diting#err_col");
                let uv = v8_str(scope, &script);
                let lv = v8::Integer::new(scope, line);
                let cv = v8::Integer::new(scope, (frame.get_column() as i32).max(1));
                let _ = err_obj.set_private(scope, fk, uv.into());
                let _ = err_obj.set_private(scope, lk, lv.into());
                let _ = err_obj.set_private(scope, ck, cv.into());
                break;
            }
        }
    }
    scope.throw_exception(exc);
}

unsafe extern "C" fn cb_threaded_import_scripts(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let meta = with_worker_self_bridge(scope, |b| {
        (
            b.is_module,
            b.effective_url.clone(),
            b.worker_origin.clone(),
            b.sync_import_fetcher.clone(),
        )
    });
    let Some((is_module, worker_url, worker_origin, fetcher)) = meta else {
        return;
    };
    if is_module {
        throw_type_error(
            scope,
            "Failed to execute 'importScripts' on 'WorkerGlobalScope': Module scripts don't support importScripts().",
        );
        return;
    }

    let argc = args.length();
    if argc == 0 {
        return;
    }
    let mut raw_urls = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        let Some(js_s) = args.get(i).to_string(scope) else {
            return;
        };
        raw_urls.push(js_s.to_rust_string_lossy(scope));
    }
    let global = scope.get_current_context().global(scope);
    let mut targets: Vec<(String, String, Option<Option<String>>)> =
        Vec::with_capacity(raw_urls.len());
    for raw in raw_urls {
        let Some(resolved) = resolve_worker_import_script_url(scope, global, &raw, &worker_url)
        else {
            throw_worker_dom_exception_at_callsite(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': The URL '{raw}' is invalid."
                ),
                "SyntaxError",
            );
            return;
        };
        let snap_blob = if resolved.to_ascii_lowercase().starts_with("blob:") {
            let (caller_origin, caller_part) =
                super::worker_d1m::context_partition_key(scope, global);
            let entry = if crate::worker_bridge::has_realm_bridge(scope) {
                blob_registry_get_for_context(scope, &resolved, &caller_origin, &caller_part)
            } else {
                snapshot_local_blob_fallback(scope, global, &resolved)
            };
            let decoded = entry.and_then(|e| {
                if !e.mime.trim().is_empty() && !is_worker_js_mime(&e.mime) {
                    None
                } else {
                    let body = e
                        .bytes
                        .strip_prefix(&[0xEF, 0xBB, 0xBF])
                        .unwrap_or(&e.bytes);
                    Some(String::from_utf8_lossy(body).into_owned())
                }
            });
            Some(decoded)
        } else {
            None
        };
        targets.push((raw, resolved, snap_blob));
    }

    for (raw, resolved, snap_blob) in targets {
        if !check_worker_csp_rust(scope, global, "script-elem", &resolved) {
            throw_worker_dom_exception_at_callsite(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': Refused to load the script '{resolved}' because it violates Content Security Policy."
                ),
                "NetworkError",
            );
            return;
        }
        let low = resolved.to_ascii_lowercase();
        let start_t = get_prop(scope, global, "performance")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|p| call_method(scope, p, "now", &[]))
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let loaded: Option<(String, String)> = match snap_blob {
            Some(opt_src) => opt_src.map(|s| (s, resolved.clone())),
            None if low.starts_with("data:") => {
                decode_data_script_in_realm(scope, global, &resolved).map(|s| (s, resolved.clone()))
            }
            None if low.starts_with("http:") || low.starts_with("https:") => {
                fetcher(&resolved, &worker_origin).ok()
            }
            _ => None,
        };
        let Some((code_src, final_url)) = loaded else {
            throw_worker_dom_exception_at_callsite(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at '{raw}' failed to load."
                ),
                "NetworkError",
            );
            return;
        };
        let low_final = final_url.to_ascii_lowercase();
        if low_final.starts_with("http:") || low_final.starts_with("https:") {
            if let Some(perf) = get_prop(scope, global, "performance")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let end_t = call_method(scope, perf, "now", &[])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(start_t);
                let rec = v8::Object::new(scope);
                let nv = v8_str(scope, &final_url);
                set_prop(scope, rec, "name", nv.into());
                let stv = v8::Number::new(scope, start_t);
                set_prop(scope, rec, "startTime", stv.into());
                let durv = v8::Number::new(scope, (end_t - start_t).max(0.0));
                set_prop(scope, rec, "duration", durv.into());
                let init_s = v8_str(scope, "other");
                set_prop(scope, rec, "initiatorType", init_s.into());
                let sz = v8::Number::new(scope, code_src.len() as f64);
                set_prop(scope, rec, "transferSize", sz.into());
                set_prop(scope, rec, "encodedBodySize", sz.into());
                set_prop(scope, rec, "decodedBodySize", sz.into());
                let stsv = v8::Integer::new(scope, 200);
                set_prop(scope, rec, "responseStatus", stsv.into());
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, perf, "_recordResource", &[rec.into()]);
            }
        }
        let muted_errors = (low_final.starts_with("http:") || low_final.starts_with("https:"))
            && (worker_origin == "null"
                || (!worker_origin.is_empty()
                    && url::Url::parse(&final_url)
                        .ok()
                        .map(|p| p.origin().ascii_serialization())
                        .is_some_and(|fo| fo != worker_origin)));

        let code_v8 = v8_str(scope, &code_src);
        let res_name = v8_str(scope, &final_url);
        let origin = v8::ScriptOrigin::new(
            scope,
            res_name.into(),
            0,
            0,
            !muted_errors,
            0,
            None,
            false,
            false,
            false,
            None,
        );
        let (muted_failed, err_to_throw): (bool, Option<Local<v8::Value>>) = {
            v8::tc_scope!(let tc, scope);
            let compiled = v8::Script::compile(tc, code_v8, Some(&origin));
            if let Some(script) = compiled {
                let _ = script.run(tc);
            }
            if tc.has_terminated() {
                return;
            }
            if compiled.is_none() || tc.has_caught() {
                let ex = tc.exception();
                let msg = tc.message();
                if !muted_errors {
                    if let Some(e) = ex {
                        stamp_direct_script_err_loc(tc, e, msg, &final_url);
                    }
                }
                tc.reset();
                if muted_errors {
                    (true, None)
                } else {
                    (false, ex)
                }
            } else {
                (false, None)
            }
        };
        if muted_failed {
            throw_worker_dom_exception_at_callsite(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at '{raw}' failed to execute."
                ),
                "NetworkError",
            );
            return;
        }
        if let Some(e) = err_to_throw {
            scope.throw_exception(e);
            return;
        }
    }
}

unsafe extern "C" fn cb_worker_report_uncaught_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let err = args.get(0);
    let fallback_url = with_worker_self_bridge(scope, |b| b.effective_url.clone())
        .or_else(|| {
            args.get(1)
                .is_string()
                .then(|| args.get(1).to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    report_dedicated_worker_exception(scope, global, err, &fallback_url);
}

pub fn report_dedicated_worker_exception(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
    fallback_url: &str,
) {
    let muted_pk = priv_key(scope, "diting#muted_script_err");
    let is_muted = Local::<v8::Object>::try_from(err)
        .ok()
        .and_then(|o| o.get_private(scope, muted_pk))
        .is_some_and(|v| v.boolean_value(scope));
    let (msg, filename, lineno, colno, err_for_ev) = if is_muted {
        (
            "Script error.".to_string(),
            String::new(),
            0,
            0,
            v8::null(scope).into(),
        )
    } else {
        let (m, f, l, c) = format_worker_err_details(scope, err, fallback_url);
        (m, f, l, c, err)
    };

    log_console_error(scope, global, err);

    let in_err_pk = priv_key(scope, "diting#in_w_onerror");
    let already_in = global
        .get_private(scope, in_err_pk)
        .is_some_and(|v| v.boolean_value(scope));
    if already_in {
        let _ = with_worker_self_bridge(scope, |b| {
            b.send_outbound(WorkerOutboundEvent::RuntimeError {
                message: msg,
                filename,
                lineno,
                colno,
            });
        });
        return;
    }

    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    let _ = global.set_private(scope, in_err_pk, tv.into());

    let mut handled = false;
    let mut nested_err: Option<Local<v8::Value>> = None;
    if let Some(ev) = make_error_event(scope, global, &msg, &filename, lineno, colno, err_for_ev) {
        let onerr_pk = priv_key(scope, "diting#dwgs_onerr");
        if let Some(onerr_fn) = global
            .get_private(scope, onerr_pk)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let mv = v8_str(tc, &msg);
            let fn_v = v8_str(tc, &filename);
            let lv = v8::Integer::new(tc, lineno);
            let cv = v8::Integer::new(tc, colno);
            let ret = onerr_fn.call(
                tc,
                global.into(),
                &[mv.into(), fn_v.into(), lv.into(), cv.into(), err_for_ev],
            );
            if ret.is_some_and(|r| r.is_true()) {
                let _ = call_method(tc, ev, "preventDefault", &[]);
            }
            if !tc.has_terminated() && tc.has_caught() {
                let ex = tc.exception();
                let em = tc.message();
                if let Some(e) = ex {
                    stamp_direct_script_err_loc(tc, e, em, &filename);
                }
                tc.reset();
                nested_err = ex;
            }
        }
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
            if !tc.has_terminated() && tc.has_caught() {
                let ex = tc.exception();
                let em = tc.message();
                if let Some(e) = ex {
                    stamp_direct_script_err_loc(tc, e, em, &filename);
                }
                tc.reset();
                if nested_err.is_none() {
                    nested_err = ex;
                }
            }
        }
        handled = get_prop(scope, ev, "defaultPrevented").is_some_and(|v| v.boolean_value(scope));
    }

    let _ = global.set_private(scope, in_err_pk, fv.into());
    if !handled {
        let _ = with_worker_self_bridge(scope, |b| {
            b.send_outbound(WorkerOutboundEvent::RuntimeError {
                message: msg,
                filename: filename.clone(),
                lineno,
                colno,
            });
        });
    }
    if let Some(ne) = nested_err {
        let (nm, nf, nl, nc) = format_worker_err_details(scope, ne, &filename);
        let _ = with_worker_self_bridge(scope, |b| {
            b.send_outbound(WorkerOutboundEvent::RuntimeError {
                message: nm,
                filename: nf,
                lineno: nl,
                colno: nc,
            });
        });
    }
}

fn install_worker_string_timer_support(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(fc) =
        get_prop(scope, global, "Function").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let src = r#"
        const origST = globalThis.setTimeout;
        const origSI = globalThis.setInterval;
        const globalEval = globalThis.eval;
        if (typeof origST === 'function') {
            globalThis.setTimeout = function setTimeout(handler, timeout) {
                if (arguments.length < 1) {
                    throw new TypeError("Failed to execute 'setTimeout' on 'WorkerGlobalScope': 1 argument required, but only 0 present.");
                }
                if (typeof handler === 'function') {
                    return origST.apply(globalThis, arguments);
                }
                const code = String(handler);
                return origST.call(globalThis, function () {
                    globalEval(code);
                }, timeout);
            };
        }
        if (typeof origSI === 'function') {
            globalThis.setInterval = function setInterval(handler, timeout) {
                if (arguments.length < 1) {
                    throw new TypeError("Failed to execute 'setInterval' on 'WorkerGlobalScope': 1 argument required, but only 0 present.");
                }
                if (typeof handler === 'function') {
                    return origSI.apply(globalThis, arguments);
                }
                const code = String(handler);
                return origSI.call(globalThis, function () {
                    globalEval(code);
                }, timeout);
            };
        }
    "#;
    let body = v8_str(scope, src);
    if let Some(f) = fc
        .new_instance(scope, &[body.into()])
        .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
    {
        let _ = f.call(scope, global.into(), &[]);
    }
}

/// Transform a fresh `Vm::from_snapshot(SNAPSHOT)` global object in-place into
/// a genuine `DedicatedWorkerGlobalScope`.
pub fn dress_dedicated_worker_global_scope(
    scope: &mut v8::PinScope<'_, '_>,
    init: WorkerGlobalInit,
) {
    let global = scope.get_current_context().global(scope);

    let saved_crypto =
        get_prop(scope, global, "crypto").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let saved_nav_subs: Vec<(&str, Local<v8::Value>)> = get_prop(scope, global, "navigator")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|gnav| {
            let mut v = Vec::new();
            for prop in [
                "userAgentData",
                "storage",
                "locks",
                "permissions",
                "connection",
            ] {
                if let Some(val) = get_prop(scope, gnav, prop).filter(|x| !x.is_undefined()) {
                    v.push((prop, val));
                }
            }
            v
        })
        .unwrap_or_default();

    let (resolved_origin, wloc_state) =
        compute_worker_origin_and_location(scope, global, &init.effective_url, &init.caller_origin);
    let eff_part_key = if init.effective_url.to_ascii_lowercase().starts_with("data:")
        || (resolved_origin == "null" && init.caller_origin != "null")
    {
        format!("opaque:worker:{}", init.wid)
    } else {
        init.partition_key.clone()
    };

    let _ = crate::webidl::with_op_state(scope, |cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.put(WorkerSelfBridge {
                wid: init.wid.clone(),
                effective_url: init.effective_url.clone(),
                worker_origin: resolved_origin.clone(),
                is_module: init.is_module,
                closing: init.closing.clone(),
                terminated: init.terminated.clone(),
                pending_out_events: init.pending_out_events.clone(),
                outbound_bytes: init.outbound_bytes.clone(),
                outbound_tx: init.outbound_tx.clone(),
                parent_waker: init.parent_waker.clone(),
                sync_import_fetcher: init.sync_import_fetcher.clone(),
            });
        }
    });

    let ifaces = ensure_worker_ifaces(scope, global);
    if let Some(bag) = ifaces {
        if let Some(dwgs_p) = get_prop(scope, bag, "_dwgsProto") {
            let tag_sym: Local<v8::Value> = v8::Symbol::get_to_string_tag(scope).into();
            if let Some(real_global) = global
                .get_prototype(scope)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = real_global.delete(scope, tag_sym);
                let _ = real_global.set_prototype(scope, dwgs_p);
            }
            let _ = global.delete(scope, tag_sym);
            if let Some(obj_ctor) = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, obj_ctor, "setPrototypeOf", &[global.into(), dwgs_p]);
            }
        }
    }

    let win_slot = get_prop(scope, global, "__ditingWinSlot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let hide_tok = get_prop(scope, global, "__ditingWinSlotHide")
        .unwrap_or_else(|| v8::undefined(scope).into());

    for &name in WORKER_MAIN_ONLY {
        let kv = v8_str(scope, name);
        let _ = global.delete(scope, kv.into());
        if let Some(ws) = win_slot {
            set_prop(scope, ws, name, hide_tok);
        }
    }
    for extra in [
        "Window",
        "WindowProperties",
        "HTMLAllCollection",
        "HTMLCollection",
        "HTMLOptionsCollection",
        "HTMLFormControlsCollection",
        "NamedNodeMap",
        "NodeList",
        "NodeIterator",
        "TreeWalker",
        "Range",
        "StaticRange",
        "AbstractRange",
        "Selection",
        "Attr",
        "CharacterData",
        "Text",
        "Comment",
        "CDATASection",
        "ProcessingInstruction",
        "DocumentType",
        "XMLDocument",
        "HTMLDocument",
        "ShadowRoot",
        "CustomElementRegistry",
        "History",
        "Screen",
        "ScreenOrientation",
        "VisualViewport",
        "BarProp",
        "Storage",
        "StorageEvent",
        "SpeechSynthesis",
        "SpeechSynthesisUtterance",
        "SpeechSynthesisEvent",
        "SpeechSynthesisErrorEvent",
        "AudioContext",
        "OfflineAudioContext",
        "BaseAudioContext",
        "MediaError",
        "webkitURL",
        "name",
        "origin",
        "location",
        "navigator",
        "performance",
        "self",
        "onerror",
        "onmessage",
        "onmessageerror",
        "isSecureContext",
        "crypto",
    ] {
        let kv = v8_str(scope, extra);
        let _ = global.delete(scope, kv.into());
        if let Some(ws) = win_slot {
            set_prop(scope, ws, extra, hide_tok);
        }
    }
    if let Some(own_names) = global.get_own_property_names(scope, Default::default()) {
        for i in 0..own_names.length() {
            let Some(kv) = own_names.get_index(scope, i).filter(|v| v.is_string()) else {
                continue;
            };
            let ks = kv.to_rust_string_lossy(scope);
            if (ks.starts_with("HTML") && ks.ends_with("Element"))
                || (ks.starts_with("SVG") && ks != "SVGPathSeg")
            {
                let _ = global.delete(scope, kv);
            }
        }
    }
    if let Some(ws) = win_slot {
        set_prop(scope, ws, "self", global.into());
    }

    {
        let part_arr = v8::Array::new(scope, 2);
        let ov = v8_str(scope, &resolved_origin);
        let pv = v8_str(scope, &eff_part_key);
        part_arr.set_index(scope, 0, ov.into());
        part_arr.set_index(scope, 1, pv.into());
        let wp_pk = v8::String::new_from_one_byte(
            scope,
            b"diting:worker_part_key",
            v8::NewStringType::Internalized,
        )
        .unwrap();
        let wp_priv = v8::Private::for_api(scope, Some(wp_pk));
        let _ = global.set_private(scope, wp_priv, part_arr.into());

        let depth_pk = priv_key(scope, "diting:worker_depth");
        let dv = v8::Integer::new_from_unsigned(scope, init.nesting_depth);
        let _ = global.set_private(scope, depth_pk, dv.into());
    }

    if let Some(bag) = ifaces {
        for ctor_name in [
            "WorkerGlobalScope",
            "DedicatedWorkerGlobalScope",
            "WorkerLocation",
            "WorkerNavigator",
        ] {
            if let Some(c) = get_prop(scope, bag, ctor_name) {
                let k = v8_str(scope, ctor_name);
                let _ =
                    global.define_own_property(scope, k.into(), c, PropertyAttribute::DONT_ENUM);
            }
        }
        if let Some(dwgs_p) =
            get_prop(scope, bag, "_dwgsProto").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for (nm, kind) in [("onmessage", 0i32), ("onmessageerror", 1), ("onerror", 2)] {
                let dv = v8::Integer::new(scope, kind);
                if let (Some(gf), Some(sf)) = (
                    make_native_fn(
                        scope,
                        cb_dwgs_on_get,
                        &format!("get {nm}"),
                        0,
                        Some(dv.into()),
                    ),
                    make_native_fn(
                        scope,
                        cb_dwgs_on_set,
                        &format!("set {nm}"),
                        1,
                        Some(dv.into()),
                    ),
                ) {
                    let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                    desc.set_enumerable(true);
                    desc.set_configurable(true);
                    let k = v8_str(scope, nm);
                    let _ = dwgs_p.define_property(scope, k.into(), &desc);
                }
            }
            if let Some(pm_fn) = make_native_fn(scope, cb_dwgs_post_message, "postMessage", 1, None)
            {
                set_prop(scope, dwgs_p, "postMessage", pm_fn.into());
            }
            if let Some(cl_fn) = make_native_fn(scope, cb_dwgs_close, "close", 0, None) {
                set_prop(scope, dwgs_p, "close", cl_fn.into());
            }
        }
        if let Some(wgs_c) = get_prop(scope, bag, "WorkerGlobalScope")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(wgs_p) = get_prop(scope, wgs_c, "prototype")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(imp_fn) =
                    make_native_fn(scope, cb_threaded_import_scripts, "importScripts", 0, None)
                {
                    set_prop(scope, wgs_p, "importScripts", imp_fn.into());
                }
            }
        }
    }

    define_readonly_self(scope, global, global);
    if let Some(c) = saved_crypto {
        stamp_worker_priv_state(scope, global, "diting#wgs_crypto", c);
    }
    let name_v = v8_str(scope, &init.name);
    set_prop(scope, global, "name", name_v.into());
    let orig_v = v8_str(scope, &resolved_origin);
    set_prop(scope, global, "origin", orig_v.into());
    let sec_v = v8::Boolean::new(scope, init.parent_is_secure_context);
    set_prop(scope, global, "isSecureContext", sec_v.into());
    let url_v = v8_str(scope, &init.effective_url);
    define_hidden_overwrite(scope, global, "_url", url_v.into());

    let wloc = v8::Object::new(scope);
    if let Some(p) = ifaces.and_then(|b| get_prop(scope, b, "_wlocProto")) {
        let _ = wloc.set_prototype(scope, p);
    }
    stamp_worker_priv_state(scope, wloc, "diting#wloc", wloc_state);
    set_prop(scope, global, "location", wloc.into());

    let wnav = v8::Object::new(scope);
    if let Some(p) = ifaces.and_then(|b| get_prop(scope, b, "_wnavProto")) {
        let _ = wnav.set_prototype(scope, p);
    }
    let wnav_state = v8::Object::new(scope);
    let s_moz = v8_str(scope, "Mozilla");
    let s_ns = v8_str(scope, "Netscape");
    let s_gecko = v8_str(scope, "Gecko");
    set_prop(scope, wnav_state, "appCodeName", s_moz.into());
    set_prop(scope, wnav_state, "appName", s_ns.into());
    set_prop(scope, wnav_state, "product", s_gecko.into());
    let ua_v = v8_str(scope, &init.navigator.user_agent);
    define_hidden_overwrite(scope, global, "__diting_ua", ua_v.into());
    let av_v = v8_str(scope, &init.navigator.app_version);
    let pl_v = v8_str(scope, &init.navigator.platform);
    let hc_v = v8::Integer::new_from_unsigned(scope, init.navigator.hardware_concurrency);
    let dm_v = v8::Number::new(scope, init.navigator.device_memory);
    let lg_v = v8_str(scope, &init.navigator.language);
    let langs_els: Vec<Local<v8::Value>> = init
        .navigator
        .languages
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
    let langs_arr = v8::Array::new_with_elements(scope, &langs_els);
    let f_v = v8::Boolean::new(scope, false);
    let ol_v = v8::Boolean::new(scope, init.navigator.on_line);
    set_prop(scope, wnav_state, "userAgent", ua_v.into());
    set_prop(scope, wnav_state, "appVersion", av_v.into());
    set_prop(scope, wnav_state, "platform", pl_v.into());
    set_prop(scope, wnav_state, "hardwareConcurrency", hc_v.into());
    set_prop(scope, wnav_state, "deviceMemory", dm_v.into());
    set_prop(scope, wnav_state, "language", lg_v.into());
    set_prop(scope, wnav_state, "languages", langs_arr.into());
    set_prop(scope, wnav_state, "webdriver", f_v.into());
    set_prop(scope, wnav_state, "onLine", ol_v.into());
    for (prop, val) in saved_nav_subs {
        if prop == "userAgentData" && !init.parent_is_secure_context {
            continue;
        }
        set_prop(scope, wnav_state, prop, val);
    }
    if !init.parent_is_secure_context {
        if let Some(wnav_p) = ifaces
            .and_then(|b| get_prop(scope, b, "_wnavProto"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let uk = v8_str(scope, "userAgentData");
            let _ = wnav_p.delete(scope, uk.into());
        }
        let nak = v8_str(scope, "NavigatorUAData");
        let _ = global.delete(scope, nak.into());
    }
    stamp_worker_priv_state(scope, wnav, "diting#wnav", wnav_state);
    set_prop(scope, global, "navigator", wnav.into());

    let clock_ms = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(scope, ops, "op_clock_ms", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(init.parent_time_origin + 1.0);
    let bucket = (clock_ms * 5.0).floor() / 5.0;
    let worker_to = if bucket <= init.parent_time_origin + 0.15 {
        init.parent_time_origin
    } else {
        bucket
    };
    if let Some(perf_p) = get_prop(scope, global, "Performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for k in ["timing", "navigation"] {
            let ks = v8_str(scope, k);
            let _ = perf_p.delete(scope, ks.into());
        }
    }
    if let Some(perf) = super::perf_api_d1n::create_iframe_performance(scope, global) {
        if let Some(ps) = call_global(scope, global, "__diting_liftSlot", &[perf.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let to_v = v8::Number::new(scope, worker_to);
            set_prop(scope, ps, "_timeOrigin", to_v.into());
        }
        let pk = v8_str(scope, "performance");
        let _ = global.delete(scope, pk.into());
        stamp_worker_priv_state(scope, global, "diting#wgs_performance", perf);
    }

    for (opt_val, key) in [
        (&init.resp_csp, "_respCsp"),
        (&init.resp_csp_report_only, "_respCspReportOnly"),
        (&init.resp_reporting_endpoints, "_respReportingEndpoints"),
        (&init.resp_report_to, "_respReportTo"),
        (&init.resp_referrer_policy, "_respReferrerPolicy"),
    ] {
        if let Some(s) = opt_val.as_deref().filter(|s| !s.is_empty()) {
            let sv = v8_str(scope, s);
            define_hidden_overwrite(scope, global, key, sv.into());
        }
    }
    install_worker_csp_checker(scope, global, global, global, None);
    attach_worker_network_wrappers(scope, global, global, &init.wid, Some(global));
    attach_worker_extra_surface(scope, global, global, "dedicated", &resolved_origin);
    install_worker_string_timer_support(scope, global);

    if let Some(err_fn) = make_native_fn(
        scope,
        cb_worker_report_uncaught_error,
        "__diting_reportUncaughtError",
        2,
        None,
    ) {
        define_hidden_overwrite(scope, global, "__diting_reportUncaughtError", err_fn.into());
    }
}

/// Evaluate a top-level Classic Worker script directly via `v8::Script::compile`.
/// Returns `false` only on a top-level parse/compile failure.
pub fn eval_dedicated_classic_top_level(
    scope: &mut v8::PinScope<'_, '_>,
    source: &str,
    script_url: &str,
) -> bool {
    let global = scope.get_current_context().global(scope);
    let code_v8 = v8_str(scope, source);
    let res_name = v8_str(scope, script_url);
    let origin = v8::ScriptOrigin::new(
        scope,
        res_name.into(),
        0,
        0,
        true,
        0,
        None,
        false,
        false,
        false,
        None,
    );
    let compiled = {
        v8::tc_scope!(let tc, scope);
        let s = v8::Script::compile(tc, code_v8, Some(&origin));
        if s.is_none() || tc.has_caught() {
            if !tc.has_terminated() {
                if let Some(ex) = tc.exception() {
                    log_console_error(tc, global, ex);
                }
            }
            tc.reset();
            None
        } else {
            s
        }
    };
    let Some(script) = compiled else {
        return false;
    };
    let runtime_exc = {
        v8::tc_scope!(let tc, scope);
        let _ = script.run(tc);
        if tc.has_terminated() {
            return true;
        }
        if tc.has_caught() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                stamp_direct_script_err_loc(tc, e, msg, script_url);
            }
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some(ex) = runtime_exc {
        report_dedicated_worker_exception(scope, global, ex, script_url);
    }
    true
}

/// Dispatch an inbound `WorkerInboundCmd::PostMessage` inside the Worker Isolate.
pub fn dispatch_dedicated_worker_inbound_message(
    scope: &mut v8::PinScope<'_, '_>,
    payload: WirePayload,
) {
    let stopped = with_worker_self_bridge(scope, |b| {
        b.closing.load(Ordering::SeqCst) || b.terminated.load(Ordering::SeqCst)
    })
    .unwrap_or(true);
    if stopped {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some((data, ports_arr)) = deserialize_wire_value(scope, global, payload) else {
        if let Some(me_ctor) = get_prop(scope, global, "MessageEvent")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let ty = v8_str(scope, "messageerror");
            if let Some(ev) = me_ctor.new_instance(scope, &[ty.into()]) {
                let _ = call_method(scope, global, "dispatchEvent", &[ev.into()]);
            }
        }
        return;
    };
    record_worker_owned_ports(scope, global, ports_arr);

    let script_url =
        with_worker_self_bridge(scope, |b| b.effective_url.clone()).unwrap_or_default();
    let Some(me_ctor) = get_prop(scope, global, "MessageEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    if data.is_undefined() {
        let raw_t = v8::Boolean::new(scope, true);
        set_prop(scope, init, "__rawUndefinedData", raw_t.into());
    }
    set_prop(scope, init, "data", data);
    set_prop(scope, init, "ports", ports_arr.into());
    let ty = v8_str(scope, "message");
    let Some(ev) = me_ctor.new_instance(scope, &[ty.into(), init.into()]) else {
        return;
    };
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tv = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
    }
    let caught = {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
        if tc.has_terminated() {
            return;
        }
        if tc.has_caught() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                stamp_direct_script_err_loc(tc, e, msg, &script_url);
            }
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some(ex) = caught {
        report_dedicated_worker_exception(scope, global, ex, &script_url);
    }
}

/// Tear down any nested child workers and entangled `MessagePort`s owned by this
/// Dedicated Worker Isolate.
pub fn close_dedicated_worker_scope_ports_and_children(scope: &mut v8::PinScope<'_, '_>) {
    let global = scope.get_current_context().global(scope);
    let _ = with_realm_bridge(scope, |b| {
        b.terminate_all_children();
        b.close_all_remote_ports();
    });
    terminate_child_workers(scope, global);
    close_worker_owned_ports(scope, global, global);
}

/// Execute a CDP `Runtime.evaluate` / `Runtime.callFunctionOn` expression directly
/// inside the Dedicated Worker Isolate.
pub fn start_dedicated_worker_cdp_eval(
    scope: &mut v8::PinScope<'_, '_>,
    expr: &str,
    is_call: bool,
    args_json: &str,
    await_promise: bool,
) -> Result<Result<String, v8::Global<v8::Promise>>, String> {
    let global = scope.get_current_context().global(scope);
    let runner_src = r#"(function(expr, isCall, argsJson, awaitPromise) {
        const logs = [];
        const origConsole = globalThis.console || {};
        const capture = (type) => function() {
            const arr = [];
            for (let i = 0; i < arguments.length; i++) arr.push(arguments[i]);
            logs.push({ type, args: arr });
        };
        const saved = {
            log: origConsole.log,
            info: origConsole.info,
            warn: origConsole.warn,
            error: origConsole.error,
            debug: origConsole.debug,
        };
        origConsole.log = capture('log');
        origConsole.info = capture('info');
        origConsole.warn = capture('warning');
        origConsole.error = capture('error');
        origConsole.debug = capture('debug');
        const restore = () => {
            origConsole.log = saved.log;
            origConsole.info = saved.info;
            origConsole.warn = saved.warn;
            origConsole.error = saved.error;
            origConsole.debug = saved.debug;
        };
        const pack = (val) => {
            restore();
            if (val === undefined) return JSON.stringify({ ok: true, isUndefined: true, logs });
            return JSON.stringify({ ok: true, isUndefined: false, value: val, logs });
        };
        const packErr = (err) => {
            restore();
            const msg = (err && err.message) ? String(err.message) : String(err);
            return JSON.stringify({ ok: false, error: msg, logs });
        };
        try {
            let res;
            if (isCall) {
                const parsedArgs = JSON.parse(argsJson || '[]');
                const fn = (0, eval)('(' + expr + ')');
                res = fn.apply(self, parsedArgs);
            } else {
                res = (0, eval)(expr);
            }
            if (awaitPromise && res && typeof res.then === 'function') {
                return Promise.resolve(res).then(pack, packErr);
            }
            return pack(res);
        } catch (err) {
            return packErr(err);
        }
    })"#;

    v8::tc_scope!(let tc, scope);
    let src_v8 = v8_str(tc, runner_src);
    let Some(script) = v8::Script::compile(tc, src_v8, None) else {
        tc.reset();
        return Err("Failed to compile CDP worker runner".to_string());
    };
    let Some(runner_val) = script.run(tc) else {
        let term = tc.has_terminated();
        tc.reset();
        return Err(if term {
            "Execution was terminated".to_string()
        } else {
            "Failed to initialize CDP worker runner".to_string()
        });
    };
    let Ok(runner_fn) = Local::<v8::Function>::try_from(runner_val) else {
        return Err("CDP worker runner is not a function".to_string());
    };
    let expr_v = v8_str(tc, expr);
    let call_v = v8::Boolean::new(tc, is_call);
    let args_v = v8_str(tc, args_json);
    let await_v = v8::Boolean::new(tc, await_promise);
    let out_opt = runner_fn.call(
        tc,
        global.into(),
        &[expr_v.into(), call_v.into(), args_v.into(), await_v.into()],
    );
    if tc.has_terminated() {
        tc.reset();
        return Err("Execution was terminated".to_string());
    }
    let Some(out) = out_opt else {
        let msg = tc
            .exception()
            .map(|e| e.to_rust_string_lossy(tc))
            .unwrap_or_else(|| "Error".to_string());
        tc.reset();
        return Err(msg);
    };
    if let Ok(prom) = Local::<v8::Promise>::try_from(out) {
        return Ok(Err(v8::Global::new(tc, prom)));
    }
    Ok(Ok(out.to_rust_string_lossy(tc)))
}
