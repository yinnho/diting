//! Dedicated OS-Thread + Independent `v8::Isolate` parent-realm Worker lifecycle (`v0.15.0`).
//!
//! Covers parent-realm `new Worker(url, opts)`, `worker.postMessage(msg, transfer)`,
//! preemptive `worker.terminate()` (`<= 5ms` via `IsolateHandle::terminate_execution`
//! plus atomic pending-event queue discard for `Worker_terminate_event_queue.htm`),
//! and `poll_realm_worker_bridges(scope)`.

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, priv_delete, priv_get_map, priv_set, prop_arr, prop_bool, prop_f64,
    prop_fn, prop_obj, prop_str, prop_u32, set_prop_bool, set_prop_str, webidl_cb,
};
use std::sync::atomic::Ordering;
use v8::Local;

use super::worker_classic::{dispatch_outer_worker_error, extract_data_url_mime};
use super::worker_core::{call_method, fire_worker_bootstrap_error};
use super::worker_csp::{check_doc_worker_csp, check_worker_csp_rust};
use super::worker_net::{close_worker_owned_ports, terminate_child_workers};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::worker_bridge::{
    SharedBlobEntry, WorkerInboundCmd, WorkerNavigatorInit, WorkerOutboundEvent, WorkerSpawnSpec,
    blob_registry_get_for_context, with_realm_bridge, worker_host_of,
};
use crate::worker_wire::{deserialize_wire_value, serialize_wire_value};
use diting_runtime::modules::is_javascript_mime_essence as is_worker_js_mime;

pub use super::worker_isolate::{
    SyncImportFetcher, WorkerGlobalInit, close_dedicated_worker_scope_ports_and_children,
    dispatch_dedicated_worker_inbound_message, dress_dedicated_worker_global_scope,
    eval_dedicated_classic_top_level, report_dedicated_worker_exception,
    start_dedicated_worker_cdp_eval,
};

pub(crate) use crate::webidl::core::v8_util::priv_key;

pub(crate) const PRIV_WORKER_OWNER_WIN: &[u8] = b"diting#workerOwnerWin";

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
    if let Some(m) = priv_get_map(scope, global, b"diting#g:threadedWorkers") {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, global, b"diting#g:threadedWorkers", m.into());
    m
}

pub(crate) fn schedule_macrotask(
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

webidl_cb!(fn cb_async_bootstrap_err(scope, args) -> Option<()> {
    let worker = as_obj(args.data())?;
    if prop_bool(scope, worker, "_terminated") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    fire_worker_bootstrap_error(scope, global, worker);
});

pub(crate) fn snapshot_navigator_init(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> WorkerNavigatorInit {
    let mut out = WorkerNavigatorInit {
        fp_seed: get_prop(scope, global, "_fpSeed").and_then(|v| v.int32_value(scope)),
        ..Default::default()
    };
    let Some(nav) = prop_obj(scope, global, "navigator") else {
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
    if let Some(n) = prop_u32(scope, nav, "hardwareConcurrency")
        && n > 0
    {
        out.hardware_concurrency = n;
    }
    if let Some(n) = prop_f64(scope, nav, "deviceMemory")
        && n.is_finite()
        && n > 0.0
    {
        out.device_memory = n;
    }
    if let Some(s) = get_prop(scope, nav, "language").filter(|v| v.is_string()) {
        out.language = s.to_rust_string_lossy(scope);
    }
    if let Some(arr) = prop_arr(scope, nav, "languages") {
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

pub(crate) fn snapshot_local_blob_fallback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> Option<SharedBlobEntry> {
    let key = match url.find('#') {
        Some(idx) => &url[..idx],
        None => url,
    };
    let bo = prop_obj(scope, global, "__blobObjs")
        .and_then(|m| get_prop(scope, m, key))
        .and_then(as_obj)?;
    let mime = prop_str(scope, bo, "type").unwrap_or_default();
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
        owner_id: String::new(),
    })
}

pub(crate) fn snapshot_creator_csp_for_module_worker(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String, String, String, String) {
    let mut csp = String::new();
    let mut csp_ro = String::new();
    let mut ep = String::new();
    let mut rt = String::new();
    if let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global)
        && let Some(parsed) = call_method(scope, ops, "op_csp_get_serialized", &[]).and_then(as_obj)
    {
        csp = prop_str(scope, parsed, "csp").unwrap_or_default();
        csp_ro = prop_str(scope, parsed, "cspRo").unwrap_or_default();
        ep = prop_str(scope, parsed, "ep").unwrap_or_default();
        rt = prop_str(scope, parsed, "rt").unwrap_or_default();
    }
    let mut referrer = String::new();
    if let Some(doc) = prop_obj(scope, global, "document") {
        referrer = prop_str(scope, doc, "referrer").unwrap_or_default();
    }
    (csp, csp_ro, ep, rt, referrer)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_construct_threaded_worker(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    worker: Local<'_, v8::Object>,
    wid: &str,
    resolved_url: &str,
    name: &str,
    worker_type: &str,
    credentials: &str,
) -> bool {
    let Some(host) = worker_host_of(scope) else {
        return false;
    };

    let csp_allowed = check_doc_worker_csp(scope, global, resolved_url)
        && check_worker_csp_rust(scope, global, "worker", resolved_url);

    let (caller_origin, partition_key) = super::worker_core::context_partition_key(scope, global);
    let lower = resolved_url.to_ascii_lowercase();

    if !csp_allowed {
        let pk = priv_key(scope, "diting:threaded_wid");
        let wv = v8_str(scope, wid);
        let _ = worker.set_private(scope, pk, wv.into());
        schedule_async_bootstrap_error(scope, global, worker);
        return true;
    }

    let snapshotted_blob = if lower.starts_with("blob:") || lower.starts_with("filesystem:") {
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

    let parent_href = prop_obj(scope, global, "location")
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "https://example.com/".to_string());
    let parent_time_origin = prop_obj(scope, global, "performance")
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

    let low_url = resolved_url.trim_start().to_ascii_lowercase();
    let is_local_scheme = low_url.starts_with("blob:")
        || low_url.starts_with("data:")
        || low_url.starts_with("filesystem:");
    let (
        creator_csp,
        creator_csp_ro,
        creator_reporting_endpoints,
        creator_report_to,
        creator_referrer,
    ) = if worker_type == "module" || is_local_scheme {
        snapshot_creator_csp_for_module_worker(scope, global)
    } else {
        (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        )
    };

    let creator_referrer_policy = crate::realm_state::realm_from_scope(scope)
        .map(|r| r.document.borrow().referrer_policy())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            prop_obj(scope, global, "document")
                .and_then(|doc| {
                    let sel = v8_str(scope, "meta[name=\"referrer\" i]");
                    call_method(scope, doc, "querySelector", &[sel.into()]).and_then(as_obj)
                })
                .and_then(|meta| {
                    let ck = v8_str(scope, "content");
                    call_method(scope, meta, "getAttribute", &[ck.into()])
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope).trim().to_string())
                })
                .unwrap_or_default()
        });

    let wid_pk = priv_key(scope, "diting:worker_wid");
    let parent_wid = if cur_depth > 0 && global.has_private(scope, wid_pk) == Some(true) {
        global
            .get_private(scope, wid_pk)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
    } else {
        None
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
        parent_coi: prop_bool(scope, global, "crossOriginIsolated"),
        is_shared: false,
        extended_lifetime: false,
        initial_connect_port: None,
        shared_key: None,
        shared_lifecycle: None,
        csp_blocked: false,
        creator_csp,
        creator_csp_ro,
        creator_reporting_endpoints,
        creator_report_to,
        creator_referrer,
        creator_referrer_policy,
        navigator: snapshot_navigator_init(scope, global),
        snapshotted_blob,
        nesting_depth: cur_depth + 1,
        parent_wid,
        parent_waker: crate::worker_bridge::realm_waker_of(scope),
    };

    let pk = priv_key(scope, "diting:threaded_wid");
    let wv = v8_str(scope, wid);
    let _ = worker.set_private(scope, pk, wv.into());
    if let Some(owner_win) =
        crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
            .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
            .or_else(|| crate::webidl::iframe::iframe_context::win_for_child_global(scope, global))
            .map(|w| crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, w))
            .filter(|w| !w.strict_equals(global.into()))
    {
        priv_set(scope, worker, PRIV_WORKER_OWNER_WIN, owner_win.into());
    }

    match host.spawn_worker(spec) {
        Ok(ctrl) => {
            let (registered, reaped) =
                with_realm_bridge(scope, |b| b.register_child_worker_reaping(ctrl.clone()))
                    .unwrap_or((false, Vec::new()));
            let map = ensure_threaded_workers_map(scope, global);
            for old_wid in reaped {
                let old_v = v8_str(scope, &old_wid);
                let _ = map.delete(scope, old_v.into());
            }
            if registered {
                let _ = map.set(scope, wv.into(), worker.into());
            } else {
                ctrl.terminate_now();
                schedule_async_bootstrap_error(scope, global, worker);
            }
        }
        Err(_) => {
            schedule_async_bootstrap_error(scope, global, worker);
        }
    }
    true
}

pub(crate) fn try_threaded_worker_post_message<'s>(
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
    let terminated =
        prop_bool(scope, worker, "_terminated") || prop_bool(scope, worker, "_closing");
    if terminated {
        return true;
    }
    if let Some(ctrl) = with_realm_bridge(scope, |b| b.get_child_worker(&wid)).flatten() {
        let _ = ctrl.send_cmd(WorkerInboundCmd::PostMessage(payload));
    }
    true
}

pub(crate) fn try_threaded_worker_terminate(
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
    priv_delete(scope, worker, PRIV_WORKER_OWNER_WIN);
    if let Some(ctrl) = with_realm_bridge(scope, |b| b.take_child_worker(&wid)).flatten() {
        ctrl.terminate_now();
    }
    let revoked =
        crate::worker_bridge::blob_registry_remove_by_owner(scope, &format!("worker:{wid}"));
    if !revoked.is_empty()
        && let Some(objs) = prop_obj(scope, global, "__blobObjs")
    {
        for u in &revoked {
            let uk = v8_str(scope, u);
            let _ = objs.delete(scope, uk.into());
        }
    }
    if let Some(map) = priv_get_map(scope, global, b"diting#g:threadedWorkers") {
        let wv = v8_str(scope, &wid);
        let _ = map.delete(scope, wv.into());
    }
    terminate_child_workers(scope, worker);
    close_worker_owned_ports(scope, global, worker);
    true
}

webidl_cb!(fn cb_deliver_threaded_worker_event(scope, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let (Some(wid_v), Some(worker)) = (
        pair.get_index(scope, 0).filter(|v| v.is_string()),
        idx_obj(scope, pair, 1),
    ) else {
        return None;
    };
    if prop_bool(scope, worker, "_terminated") {
        return None;
    }
    let wid = wid_v.to_rust_string_lossy(scope);
    let ctrl = with_realm_bridge(scope, |b| b.get_child_worker(&wid)).flatten()?;
    if ctrl.terminated.load(Ordering::SeqCst) {
        return None;
    }
    let next_ev = match ctrl.parent_staging.lock() {
        Ok(mut q) => q.pop_front(),
        Err(_) => None,
    };
    let ev = next_ev?;
    let ev_bytes = ev.approx_bytes();
    ctrl.dec_pending_out_event();
    crate::worker_bridge::release_bytes(&ctrl.outbound_bytes, ev_bytes);
    let global = scope.get_current_context().global(scope);
    match ev {
        WorkerOutboundEvent::Message(payload) => {
            if let Some((data, ports_arr)) = deserialize_wire_value(scope, global, payload)
                && !prop_bool(scope, worker, "_terminated")
                && !ctrl.terminated.load(Ordering::SeqCst)
                && let Some(me_ctor) = prop_fn(scope, global, "MessageEvent")
            {
                let init = v8::Object::new(scope);
                if data.is_undefined() {
                    set_prop_bool(scope, init, "__rawUndefinedData", true);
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
        WorkerOutboundEvent::TopScriptTiming(t) => {
            record_worker_top_script_timing(scope, global, &t);
        }
    }
    if ctrl.is_closed_and_drained() {
        let _ = with_realm_bridge(scope, |b| b.take_child_worker(&wid));
        if !scope.is_execution_terminating() {
            priv_delete(scope, worker, PRIV_WORKER_OWNER_WIN);
            if let Some(map) = priv_get_map(scope, global, b"diting#g:threadedWorkers") {
                let _ = map.delete(scope, wid_v);
            }
        }
    }
});

fn record_worker_top_script_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: &crate::worker_bridge::WorkerTopScriptTiming,
) {
    let time_origin = prop_obj(scope, global, "performance")
        .and_then(|p| get_prop(scope, p, "timeOrigin"))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let t0 = if time_origin > 0.0 && t.start_epoch_ms > 0.0 {
        (t.start_epoch_ms - time_origin).max(0.0)
    } else {
        0.0
    };
    let parsed = v8::Object::new(scope);
    let st_v = v8::Integer::new(scope, i32::from(t.status));
    set_prop(scope, parsed, "status", st_v.into());
    set_prop_str(scope, parsed, "url", &t.final_url);
    set_prop_str(scope, parsed, "final_url", &t.final_url);
    set_prop_str(scope, parsed, "contentType", &t.content_type);
    set_prop_str(scope, parsed, "contentEncoding", &t.content_encoding);
    set_prop_str(scope, parsed, "nextHopProtocol", &t.next_hop_protocol);
    set_prop_bool(scope, parsed, "fromCache", t.from_cache);
    let enc_v = v8::Number::new(scope, t.encoded_body_size as f64);
    let dec_v = v8::Number::new(scope, t.decoded_body_size as f64);
    set_prop(scope, parsed, "encodedBodySize", enc_v.into());
    set_prop(scope, parsed, "decodedBodySize", dec_v.into());
    let hdrs = v8::Object::new(scope);
    for (k, v) in &t.headers {
        set_prop_str(scope, hdrs, k, v);
    }
    set_prop(scope, parsed, "headers", hdrs.into());
    let init_s = if t.is_module { "script" } else { "other" };
    let t0v = v8::Number::new(scope, t0);
    let uv = v8_str(scope, &t.req_url);
    let iv = v8_str(scope, init_s);
    v8::tc_scope!(let tc, scope);
    let _ = call_global(
        tc,
        global,
        "__recordFetchTiming",
        &[t0v.into(), uv.into(), iv.into(), parsed.into()],
    );
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Drain queued CSP violations for the current worker realm (`_OPS.op_csp_take_violations`).
pub fn flush_worker_csp_violations(scope: &mut v8::PinScope<'_, '_>) {
    let global = scope.get_current_context().global(scope);
    crate::webidl::security::csp_report::flush_csp_violations(scope, global);
}

/// Poll cross-thread `MessagePort`s, `BroadcastChannel`s, and outbound child
/// `Worker` events for the current Isolate's default context.
pub fn poll_realm_worker_bridges(scope: &mut v8::PinScope<'_, '_>) -> usize {
    let global = scope.get_current_context().global(scope);
    let mut total = super::worker_port_bc::poll_remote_ports(scope, global);
    total += super::worker_port_bc::poll_remote_broadcasts(scope, global);
    total += crate::webidl::perf::navigator_subs::poll_realm_lock_grants(scope, global);
    total += super::worker_isolate_shared::poll_shared_worker_client_watches(scope, global);

    let children = with_realm_bridge(scope, |b| b.snapshot_child_workers()).unwrap_or_default();
    if children.is_empty() {
        return total;
    }
    let Some(map) = priv_get_map(scope, global, b"diting#g:threadedWorkers") else {
        return total;
    };
    for (wid, ctrl) in children {
        if ctrl.terminated.load(Ordering::SeqCst) {
            let _ = with_realm_bridge(scope, |b| b.take_child_worker(&wid));
            let wid_v = v8_str(scope, &wid);
            let _ = map.delete(scope, wid_v.into());
            continue;
        }
        let mut moved = 0usize;
        let mut disconnected = false;
        let mut staging_empty = false;
        if let Ok(rx) = ctrl.evt_rx.lock()
            && let Ok(mut staging) = ctrl.parent_staging.lock()
        {
            loop {
                match rx.try_recv() {
                    Ok(ev) => {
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
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            staging_empty = staging.is_empty();
        }
        if moved == 0 {
            if disconnected && staging_empty && ctrl.pending_out_events.load(Ordering::SeqCst) == 0
            {
                let _ = with_realm_bridge(scope, |b| b.take_child_worker(&wid));
                let wid_v = v8_str(scope, &wid);
                let _ = map.delete(scope, wid_v.into());
            }
            continue;
        }
        let wid_v = v8_str(scope, &wid);
        let Some(worker) = map
            .get(scope, wid_v.into())
            .filter(|v| v.is_object())
            .and_then(as_obj)
            .filter(|w| !prop_bool(scope, *w, "_terminated"))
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
            if disconnected && ctrl.pending_out_events.load(Ordering::SeqCst) == 0 {
                let _ = with_realm_bridge(scope, |b| b.take_child_worker(&wid));
                let _ = map.delete(scope, wid_v.into());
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
