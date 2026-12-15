//! Dedicated OS-Thread + Independent `v8::Isolate` parent-realm Worker lifecycle (`v0.15.0`).
//!
//! Covers parent-realm `new Worker(url, opts)`, `worker.postMessage(msg, transfer)`,
//! preemptive `worker.terminate()` (`<= 5ms` via `IsolateHandle::terminate_execution`
//! plus atomic pending-event queue discard for `Worker_terminate_event_queue.htm`),
//! and `poll_realm_worker_bridges(scope)`.

use std::sync::atomic::Ordering;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::worker_classic_d1m::{dispatch_outer_worker_error, extract_data_url_mime};
use super::worker_csp_d1m::{check_doc_worker_csp, check_worker_csp_rust};
use super::worker_d1m::{call_method, fire_worker_bootstrap_error};
use super::worker_module_d1m::is_worker_js_mime;
use super::worker_net_d1m::{close_worker_owned_ports, terminate_child_workers};
use crate::worker_bridge::{
    blob_registry_get_for_context, with_realm_bridge, worker_host_of, SharedBlobEntry,
    WorkerInboundCmd, WorkerNavigatorInit, WorkerOutboundEvent, WorkerSpawnSpec,
};
use crate::worker_wire::{deserialize_wire_value, serialize_wire_value};

pub use super::worker_isolate_d1r::{
    close_dedicated_worker_scope_ports_and_children, dispatch_dedicated_worker_inbound_message,
    dress_dedicated_worker_global_scope, eval_dedicated_classic_top_level,
    report_dedicated_worker_exception, start_dedicated_worker_cdp_eval, SyncImportFetcher,
    WorkerGlobalInit, WorkerSelfBridge,
};

pub(super) use super::v8_util::priv_key;

fn threaded_wid_of(
    scope: &mut v8::PinScope<'_, '_>,
    worker: Local<'_, v8::Object>,
) -> Option<String> {
    let pk = priv_key(scope, "diting:threaded_wid");
    if worker.has_private(scope, pk) != Some(true) {
        return None;
    }
    worker
        .get_private(scope, pk)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn ensure_threaded_workers_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) = get_prop(scope, global, "__diting_threadedWorkers")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        return m;
    }
    let m = v8::Map::new(scope);
    install_hidden_val(scope, global, "__diting_threadedWorkers", m.into());
    m
}

fn schedule_macrotask(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "_runAsMacrotask", &[cb.into()]);
    } else {
        let zv = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), zv.into()]);
    }
}

fn schedule_async_bootstrap_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    worker: Local<'_, v8::Object>,
) {
    if let Some(cb) = v8::Function::builder_raw(cb_async_bootstrap_err)
        .data(worker.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        schedule_macrotask(scope, global, cb);
    }
}

unsafe extern "C" fn cb_async_bootstrap_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(worker) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    if get_prop(scope, worker, "_terminated").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    fire_worker_bootstrap_error(scope, global, worker);
}

fn snapshot_navigator_init(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> WorkerNavigatorInit {
    let mut out = WorkerNavigatorInit::default();
    let Some(nav) =
        get_prop(scope, global, "navigator").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return out;
    };
    if let Some(s) = get_prop(scope, nav, "userAgent").filter(|v| v.is_string()) {
        out.user_agent = s.to_rust_string_lossy(scope);
    }
    if let Some(s) = get_prop(scope, nav, "appVersion").filter(|v| v.is_string()) {
        out.app_version = s.to_rust_string_lossy(scope);
    }
    if let Some(s) = get_prop(scope, nav, "platform").filter(|v| v.is_string()) {
        out.platform = s.to_rust_string_lossy(scope);
    }
    if let Some(n) = get_prop(scope, nav, "hardwareConcurrency").and_then(|v| v.uint32_value(scope))
    {
        if n > 0 {
            out.hardware_concurrency = n;
        }
    }
    if let Some(n) = get_prop(scope, nav, "deviceMemory").and_then(|v| v.number_value(scope)) {
        if n.is_finite() && n > 0.0 {
            out.device_memory = n;
        }
    }
    if let Some(s) = get_prop(scope, nav, "language").filter(|v| v.is_string()) {
        out.language = s.to_rust_string_lossy(scope);
    }
    if let Some(arr) =
        get_prop(scope, nav, "languages").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = arr.length().min(256);
        let mut langs = Vec::with_capacity((len as usize).min(32));
        for i in 0..len {
            if scope.is_execution_terminating() {
                break;
            }
            if let Some(item) = arr.get_index(scope, i).filter(|v| v.is_string()) {
                langs.push(item.to_rust_string_lossy(scope));
            }
        }
        if !langs.is_empty() {
            out.languages = langs;
        }
    }
    if let Some(b) = get_prop(scope, nav, "onLine") {
        out.on_line = b.boolean_value(scope);
    }
    out
}

pub(super) fn snapshot_local_blob_fallback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> Option<SharedBlobEntry> {
    let key = match url.find('#') {
        Some(idx) => &url[..idx],
        None => url,
    };
    let bo = get_prop(scope, global, "__blobObjs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| get_prop(scope, m, key))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mime = get_prop(scope, bo, "type")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let bv = get_prop(scope, bo, "_bytes")?;
    let mut raw = Vec::new();
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bv) {
        raw.resize(view.byte_length(), 0);
        view.copy_contents(&mut raw);
    } else if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(bv) {
        let store = ab.get_backing_store();
        raw.resize(store.byte_length(), 0);
        for (i, b) in raw.iter_mut().enumerate() {
            *b = store[i].get();
        }
    }
    Some(SharedBlobEntry {
        bytes: raw.into(),
        mime,
        origin: crate::worker_bridge::extract_blob_url_origin(key),
        partition_key: String::new(),
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_construct_threaded_worker(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    worker: Local<'_, v8::Object>,
    wid: &str,
    resolved_url: &str,
    name: &str,
    worker_type: &str,
    credentials: &str,
) -> bool {
    // Route ES module DedicatedWorkers through `worker_module_v8_d1m.rs` (real
    // isolated `v8::Context`) so static imports enforce creator-document CSP
    // (`worker-src` / `connect-src` for JSON) across redirect hops, dispatch
    // creator-document `securitypolicyviolation` / `ReportingObserver` reports,
    // snapshot `blob:` URLs synchronously, and preserve worker-realm `SyntaxError`.
    if worker_type == "module" {
        return false;
    }
    let Some(host) = worker_host_of(scope) else {
        return false;
    };

    let csp_allowed = check_doc_worker_csp(scope, global, resolved_url)
        && check_worker_csp_rust(scope, global, "worker", resolved_url);

    let (caller_origin, partition_key) = super::worker_d1m::context_partition_key(scope, global);
    let lower = resolved_url.to_ascii_lowercase();

    if !csp_allowed {
        let pk = priv_key(scope, "diting:threaded_wid");
        let wv = v8_str(scope, wid);
        let _ = worker.set_private(scope, pk, wv.into());
        schedule_async_bootstrap_error(scope, global, worker);
        return true;
    }

    let snapshotted_blob = if lower.starts_with("blob:") {
        let blob_origin = crate::worker_bridge::extract_blob_url_origin(resolved_url);
        if !caller_origin.is_empty() && blob_origin != caller_origin {
            let pk = priv_key(scope, "diting:threaded_wid");
            let wv = v8_str(scope, wid);
            let _ = worker.set_private(scope, pk, wv.into());
            schedule_async_bootstrap_error(scope, global, worker);
            return true;
        }
        let entry = if crate::worker_bridge::has_realm_bridge(scope) {
            blob_registry_get_for_context(scope, resolved_url, &caller_origin, &partition_key)
        } else {
            snapshot_local_blob_fallback(scope, global, resolved_url)
        };
        let Some(entry) = entry else {
            let pk = priv_key(scope, "diting:threaded_wid");
            let wv = v8_str(scope, wid);
            let _ = worker.set_private(scope, pk, wv.into());
            schedule_async_bootstrap_error(scope, global, worker);
            return true;
        };
        if !entry.mime.trim().is_empty()
            && worker_type == "module"
            && !is_worker_js_mime(&entry.mime)
        {
            let pk = priv_key(scope, "diting:threaded_wid");
            let wv = v8_str(scope, wid);
            let _ = worker.set_private(scope, pk, wv.into());
            schedule_async_bootstrap_error(scope, global, worker);
            return true;
        }
        Some(entry)
    } else if lower.starts_with("http:") || lower.starts_with("https:") {
        let target_origin = url::Url::parse(resolved_url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        if caller_origin == "null" || (!caller_origin.is_empty() && target_origin != caller_origin)
        {
            let pk = priv_key(scope, "diting:threaded_wid");
            let wv = v8_str(scope, wid);
            let _ = worker.set_private(scope, pk, wv.into());
            schedule_async_bootstrap_error(scope, global, worker);
            return true;
        }
        None
    } else if lower.starts_with("data:") {
        if worker_type == "module" {
            let dmime = extract_data_url_mime(resolved_url);
            if dmime.is_empty() || !is_worker_js_mime(&dmime) {
                let pk = priv_key(scope, "diting:threaded_wid");
                let wv = v8_str(scope, wid);
                let _ = worker.set_private(scope, pk, wv.into());
                schedule_async_bootstrap_error(scope, global, worker);
                return true;
            }
        }
        None
    } else {
        let pk = priv_key(scope, "diting:threaded_wid");
        let wv = v8_str(scope, wid);
        let _ = worker.set_private(scope, pk, wv.into());
        schedule_async_bootstrap_error(scope, global, worker);
        return true;
    };

    let parent_href = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "https://example.com/".to_string());
    let parent_time_origin = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "timeOrigin"))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let parent_is_secure_context = get_prop(scope, global, "isSecureContext")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    let depth_pk = priv_key(scope, "diting:worker_depth");
    let cur_depth = if global.has_private(scope, depth_pk) == Some(true) {
        global
            .get_private(scope, depth_pk)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
    } else {
        0
    };

    let spec = WorkerSpawnSpec {
        wid: wid.to_string(),
        script_url: resolved_url.to_string(),
        name: name.to_string(),
        is_module: worker_type == "module",
        credentials: credentials.to_string(),
        caller_origin,
        partition_key,
        parent_href,
        parent_time_origin,
        parent_is_secure_context,
        csp_blocked: false,
        navigator: snapshot_navigator_init(scope, global),
        snapshotted_blob,
        nesting_depth: cur_depth + 1,
        parent_waker: crate::worker_bridge::realm_waker_of(scope),
    };

    let pk = priv_key(scope, "diting:threaded_wid");
    let wv = v8_str(scope, wid);
    let _ = worker.set_private(scope, pk, wv.into());

    match host.spawn_worker(spec) {
        Ok(ctrl) => {
            let _ = with_realm_bridge(scope, |b| b.register_child_worker(ctrl));
            let map = ensure_threaded_workers_map(scope, global);
            let _ = map.set(scope, wv.into(), worker.into());
        }
        Err(_) => {
            schedule_async_bootstrap_error(scope, global, worker);
        }
    }
    true
}

pub(super) fn try_threaded_worker_post_message<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    worker: Local<'_, v8::Object>,
    data_arg: Local<'s, v8::Value>,
    tx_opt: Option<Local<'s, v8::Value>>,
) -> bool {
    let Some(wid) = threaded_wid_of(scope, worker) else {
        return false;
    };
    let Some(payload) = serialize_wire_value(scope, global, data_arg, tx_opt, true, &[]) else {
        return true;
    };
    let terminated = get_prop(scope, worker, "_terminated").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, worker, "_closing").is_some_and(|v| v.boolean_value(scope));
    if terminated {
        return true;
    }
    if let Some(ctrl) = with_realm_bridge(scope, |b| b.get_child_worker(&wid)).flatten() {
        let _ = ctrl.send_cmd(WorkerInboundCmd::PostMessage(payload));
    }
    true
}

pub(super) fn try_threaded_worker_terminate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    worker: Local<'_, v8::Object>,
) -> bool {
    let Some(wid) = threaded_wid_of(scope, worker) else {
        return false;
    };
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, worker, "_terminated", tv.into());
    set_prop(scope, worker, "_closing", tv.into());
    if let Some(ctrl) = with_realm_bridge(scope, |b| b.take_child_worker(&wid)).flatten() {
        ctrl.terminate_now();
    }
    if let Some(map) = get_prop(scope, global, "__diting_threadedWorkers")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let wv = v8_str(scope, &wid);
        let _ = map.delete(scope, wv.into());
    }
    terminate_child_workers(scope, worker);
    close_worker_owned_ports(scope, global, worker);
    true
}

unsafe extern "C" fn cb_deliver_threaded_worker_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(wid_v), Some(worker)) = (
        pair.get_index(scope, 0).filter(|v| v.is_string()),
        pair.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    if get_prop(scope, worker, "_terminated").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let wid = wid_v.to_rust_string_lossy(scope);
    let Some(ctrl) = with_realm_bridge(scope, |b| b.get_child_worker(&wid)).flatten() else {
        return;
    };
    if ctrl.terminated.load(Ordering::SeqCst) {
        return;
    }
    let next_ev = match ctrl.parent_staging.lock() {
        Ok(mut q) => q.pop_front(),
        Err(_) => None,
    };
    let Some(ev) = next_ev else {
        return;
    };
    let ev_bytes = ev.approx_bytes();
    ctrl.dec_pending_out_event();
    crate::worker_bridge::release_bytes(&ctrl.outbound_bytes, ev_bytes);
    let global = scope.get_current_context().global(scope);
    match ev {
        WorkerOutboundEvent::Message(payload) => {
            let Some((data, ports_arr)) = deserialize_wire_value(scope, global, payload) else {
                return;
            };
            if get_prop(scope, worker, "_terminated").is_some_and(|v| v.boolean_value(scope))
                || ctrl.terminated.load(Ordering::SeqCst)
            {
                return;
            }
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
            if let Some(msg_ev) = me_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                if let Some(st) = crate::native::event::state_of(scope, msg_ev) {
                    let tv = v8::Boolean::new(scope, true);
                    st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
                }
                let _ = call_method(scope, worker, "dispatchEvent", &[msg_ev.into()]);
            }
        }
        WorkerOutboundEvent::RuntimeError {
            message,
            filename,
            lineno,
            colno,
        } => {
            dispatch_outer_worker_error(
                scope,
                global,
                Some(worker),
                &message,
                &filename,
                lineno,
                colno,
            );
        }
        WorkerOutboundEvent::BootstrapError => {
            fire_worker_bootstrap_error(scope, global, worker);
        }
    }
}

/// Poll cross-thread `MessagePort`s, `BroadcastChannel`s, and outbound child
/// `Worker` events for the current Isolate's default context.
pub fn poll_realm_worker_bridges(scope: &mut v8::PinScope<'_, '_>) -> usize {
    let global = scope.get_current_context().global(scope);
    let mut total = super::worker_port_bc_d1r::poll_remote_ports(scope, global);
    total += super::worker_port_bc_d1r::poll_remote_broadcasts(scope, global);

    let children = with_realm_bridge(scope, |b| b.snapshot_child_workers()).unwrap_or_default();
    if children.is_empty() {
        return total;
    }
    let Some(map) = get_prop(scope, global, "__diting_threadedWorkers")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return total;
    };
    for (wid, ctrl) in children {
        if ctrl.terminated.load(Ordering::SeqCst) {
            continue;
        }
        let mut moved = 0usize;
        if let Ok(rx) = ctrl.evt_rx.lock() {
            if let Ok(mut staging) = ctrl.parent_staging.lock() {
                while let Ok(ev) = rx.try_recv() {
                    if staging.len() < crate::worker_bridge::MAX_PARENT_STAGING {
                        staging.push_back(ev);
                        moved += 1;
                    } else {
                        crate::worker_bridge::release_bytes(
                            &ctrl.outbound_bytes,
                            ev.approx_bytes(),
                        );
                        ctrl.dec_pending_out_event();
                    }
                }
            }
        }
        if moved == 0 {
            continue;
        }
        let wid_v = v8_str(scope, &wid);
        let Some(worker) = map
            .get(scope, wid_v.into())
            .filter(|v| v.is_object())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|w| {
                !get_prop(scope, *w, "_terminated").is_some_and(|v| v.boolean_value(scope))
            })
        else {
            if let Ok(mut staging) = ctrl.parent_staging.lock() {
                for dropped in staging.drain(..) {
                    crate::worker_bridge::release_bytes(
                        &ctrl.outbound_bytes,
                        dropped.approx_bytes(),
                    );
                    ctrl.dec_pending_out_event();
                }
            }
            continue;
        };
        total += moved;
        for _ in 0..moved {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, wid_v.into());
            pair.set_index(scope, 1, worker.into());
            if let Some(cb) = v8::Function::builder_raw(cb_deliver_threaded_worker_event)
                .data(pair.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                schedule_macrotask(scope, global, cb);
            }
        }
    }
    total
}
