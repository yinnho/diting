//! Threaded `SharedWorker` host support: `SharedWorkerGlobalScope` dressing,
//! `connect` event dispatch, cross-realm `new SharedWorker(...)` wiring, and
//! client bootstrap-error watch polling.
//!
//! Reuses the single-stack threaded worker runtime (`worker_thread.rs` +
//! `worker_isolate.rs`) so `SharedWorker` runs in a real OS thread +
//! independent `v8::Isolate` and shares `SharedOriginContext` across all
//! same-context tabs, popups, and iframes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use v8::{Local, PropertyAttribute};

use super::worker_classic::{extract_data_url_mime, make_error_event};
use super::worker_core::{call_method, context_partition_key, ParsedWorkerOptions};
use super::worker_csp::{check_doc_worker_csp, check_worker_csp_rust};
use super::worker_isolate::{
    cb_dwgs_on_get, cb_dwgs_on_set, cb_threaded_import_scripts,
    close_dedicated_worker_scope_ports_and_children, define_hidden_overwrite,
    report_dedicated_worker_exception, stamp_direct_script_err_loc, with_worker_self_bridge,
};
use super::worker_threaded::{
    priv_key, schedule_macrotask, snapshot_creator_csp_for_module_worker,
    snapshot_local_blob_fallback, snapshot_navigator_init,
};
use crate::shared_worker_registry::{
    next_sw_client_handle_id, SharedWorkerClientWatch, SharedWorkerEntry, SharedWorkerLifecycle,
};
use crate::webidl::core::v8_util::{
    as_obj, priv_get_map, priv_set, prop_bool, prop_fn, prop_obj, webidl_cb,
};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::worker_bridge::{
    blob_registry_get_for_context, with_realm_bridge, worker_host_of, CrossThreadPortEndpoint,
    WorkerInboundCmd, WorkerSpawnSpec,
};
use diting_runtime::modules::is_javascript_mime_essence as is_worker_js_mime;

webidl_cb!(fn cb_swgs_onconnect_get(scope, mut rv) {
    let global = scope.get_current_context().global(scope);
    let pk = priv_key(scope, "diting#swgs_onconnect");
    let val = global
        .get_private(scope, pk)
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(fn cb_swgs_onconnect_set(scope, args) {
    let global = scope.get_current_context().global(scope);
    let raw = args.get(0);
    let stored: Local<v8::Value> = if raw.is_object() {
        raw
    } else {
        v8::null(scope).into()
    };
    let pk = priv_key(scope, "diting#swgs_onconnect");
    let _ = global.set_private(scope, pk, stored);
    let listener_v: Local<v8::Value> = if stored.is_function() {
        stored
    } else {
        v8::null(scope).into()
    };
    crate::native::event_target::sync_on_handler_listener(scope, global, "connect", listener_v);
});

webidl_cb!(fn cb_swgs_close(scope) {
    let remove_info = with_worker_self_bridge(scope, |b| {
        b.closing.store(true, Ordering::SeqCst);
        (b.shared_key.clone(), b.wid.clone())
    });
    if let Some((Some(key), wid)) = remove_info {
        let _ = with_realm_bridge(scope, |rb| {
            rb.origin_ctx.shared_workers.remove_if_wid(&key, &wid);
        });
    }
    let global = scope.get_current_context().global(scope);
    let tv = v8::Boolean::new(scope, true);
    define_hidden_overwrite(scope, global, "_closing", tv.into());
    define_hidden_overwrite(scope, global, "_closed", tv.into());
    close_dedicated_worker_scope_ports_and_children(scope);
});

/// Install `SharedWorkerGlobalScope` constructors, prototype methods (`close`,
/// `onconnect`, `onerror`), and `WorkerGlobalScope.prototype.importScripts`.
pub(crate) fn install_shared_worker_scope_surface(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    for ctor_name in [
        "WorkerGlobalScope",
        "SharedWorkerGlobalScope",
        "WorkerLocation",
        "WorkerNavigator",
    ] {
        if let Some(c) = get_prop(scope, bag, ctor_name) {
            let k = v8_str(scope, ctor_name);
            let _ = global.define_own_property(scope, k.into(), c, PropertyAttribute::DONT_ENUM);
        }
    }
    if let Some(swgs_p) = prop_obj(scope, bag, "_swgsProto") {
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_swgs_onconnect_get, "get onconnect", 0, None),
            make_native_fn(scope, cb_swgs_onconnect_set, "set onconnect", 1, None),
        ) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k = v8_str(scope, "onconnect");
            let _ = swgs_p.define_property(scope, k.into(), &desc);
        }
        let err_kind = v8::Integer::new(scope, 2);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(
                scope,
                cb_dwgs_on_get,
                "get onerror",
                0,
                Some(err_kind.into()),
            ),
            make_native_fn(
                scope,
                cb_dwgs_on_set,
                "set onerror",
                1,
                Some(err_kind.into()),
            ),
        ) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k = v8_str(scope, "onerror");
            let _ = swgs_p.define_property(scope, k.into(), &desc);
        }
        if let Some(cl_fn) = make_native_fn(scope, cb_swgs_close, "close", 0, None) {
            set_prop(scope, swgs_p, "close", cl_fn.into());
        }
    }
    if let Some(wgs_c) = prop_obj(scope, bag, "WorkerGlobalScope") {
        if let Some(wgs_p) = prop_obj(scope, wgs_c, "prototype") {
            if let Some(imp_fn) =
                make_native_fn(scope, cb_threaded_import_scripts, "importScripts", 0, None)
            {
                set_prop(scope, wgs_p, "importScripts", imp_fn.into());
            }
        }
    }
}

/// Dispatch a trusted `MessageEvent("connect", { ports: [port], source: port })`
/// inside a threaded `SharedWorkerGlobalScope` Isolate.
pub fn dispatch_shared_worker_connect_port(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Arc<CrossThreadPortEndpoint>,
) {
    let stopped = with_worker_self_bridge(scope, |b| {
        b.closing.load(Ordering::SeqCst) || b.terminated.load(Ordering::SeqCst)
    })
    .unwrap_or(true);
    if stopped {
        ep.send_close();
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(worker_port) = super::worker_port_bc::materialize_cross_thread_port(scope, global, ep)
    else {
        return;
    };
    let Some(me_ctor) = prop_fn(scope, global, "MessageEvent") else {
        return;
    };
    let ports = v8::Array::new(scope, 1);
    ports.set_index(scope, 0, worker_port.into());
    let init = v8::Object::new(scope);
    let empty_s = v8_str(scope, "");
    set_prop(scope, init, "data", empty_s.into());
    set_prop(scope, init, "origin", empty_s.into());
    set_prop(scope, init, "lastEventId", empty_s.into());
    set_prop(scope, init, "source", worker_port.into());
    set_prop(scope, init, "ports", ports.into());
    let ty = v8_str(scope, "connect");
    let Some(ev) = me_ctor.new_instance(scope, &[ty.into(), init.into()]) else {
        return;
    };
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tv = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
    }
    let script_url =
        with_worker_self_bridge(scope, |b| b.effective_url.clone()).unwrap_or_default();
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

fn ensure_sw_client_handles_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) = priv_get_map(scope, global, b"diting#g:swClientHandles") {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, global, b"diting#g:swClientHandles", m.into());
    m
}

webidl_cb!(fn cb_sw_async_err(scope, args) -> Option<()> {
    let target = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let ev = prop_fn(scope, global, "Event").and_then(|c| {
        let ty = v8_str(scope, "error");
        let e = c.new_instance(scope, &[ty.into()])?;
        if let Some(st) = crate::native::event::state_of(scope, e) {
            let tr = v8::Boolean::new(scope, true);
            st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
        }
        Some(e)
    });
    if let Some(ev) = ev {
        let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
    } else {
        let nl = v8::null(scope);
        if let Some(ev) = make_error_event(scope, global, "", "", 0, 0, nl.into()) {
            let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
        }
    }
});

fn schedule_sw_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    if let Some(cb) = v8::Function::builder_raw(cb_sw_async_err)
        .data(target.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        schedule_macrotask(scope, global, cb);
    }
}

fn register_client_watch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sw_obj: Local<'_, v8::Object>,
    lifecycle: Arc<SharedWorkerLifecycle>,
) {
    let handle_id = next_sw_client_handle_id();
    let watch = Arc::new(SharedWorkerClientWatch {
        handle_id,
        lifecycle,
        delivered: AtomicBool::new(false),
    });
    let _ = with_realm_bridge(scope, |b| b.register_sw_watch(watch));
    let map = ensure_sw_client_handles_map(scope, global);
    let k = v8::Number::new(scope, handle_id as f64);
    let _ = map.set(scope, k.into(), sw_obj.into());
}

/// Poll client-side `SharedWorker` handles for bootstrap errors emitted by
/// their remote SharedWorker thread.
pub(crate) fn poll_shared_worker_client_watches(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> usize {
    let watches = with_realm_bridge(scope, |b| b.snapshot_sw_watches()).unwrap_or_default();
    if watches.is_empty() {
        return 0;
    }
    let map = priv_get_map(scope, global, b"diting#g:swClientHandles");
    let mut fired = 0usize;
    for w in watches {
        if !w.lifecycle.bootstrap_settled.load(Ordering::SeqCst) {
            continue;
        }
        let k = v8::Number::new(scope, w.handle_id as f64);
        let target_opt = map.and_then(|m| m.get(scope, k.into()).and_then(as_obj));
        if let Some(m) = map {
            let _ = m.delete(scope, k.into());
        }
        let _ = with_realm_bridge(scope, |b| b.remove_sw_watch(w.handle_id));
        if w.lifecycle.bootstrap_failed.load(Ordering::SeqCst)
            && !w.delivered.swap(true, Ordering::SeqCst)
        {
            if let Some(target) = target_opt {
                schedule_sw_error(scope, global, target);
                fired += 1;
            }
        }
    }
    fired
}

/// Construct or connect to a real threaded `SharedWorker` registered in
/// `SharedOriginContext::shared_workers`. Returns `false` only when no
/// `WorkerHostSlot` is attached (bare unit-test VMs fall back to in-process).
pub(crate) fn try_construct_threaded_shared_worker(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    abs_url: &str,
    opts: &ParsedWorkerOptions,
) -> bool {
    let Some(host) = worker_host_of(scope) else {
        return false;
    };
    let Some((realm_id, shared_workers, waker)) = with_realm_bridge(scope, |b| {
        (
            b.client_id.clone(),
            b.origin_ctx.shared_workers.clone(),
            b.current_waker(),
        )
    }) else {
        return false;
    };

    let (caller_origin, part_key) = context_partition_key(scope, global);
    let key = format!("{part_key}\0{abs_url}\0{}", opts.name);
    let owner_id = crate::webidl::perf::navigator_subs::lock_client_id_for_context(scope, global);

    let Some(page_port) = crate::webidl::streams::message_port::mp_mint_fresh_port(scope, global)
    else {
        return false;
    };
    let slot = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this);
    set_prop(scope, slot, "port", page_port.into());

    // Enforce `worker-src` / `child-src` / `default-src` CSP BEFORE checking
    // `shared_workers.lookup_live(&key)` so a document with `worker-src 'none'`
    // cannot attach to an already-running SharedWorker from a sibling tab.
    let csp_allowed = check_doc_worker_csp(scope, global, abs_url)
        && check_worker_csp_rust(scope, global, "worker", abs_url);
    if !csp_allowed {
        schedule_sw_error(scope, global, this);
        return true;
    }

    // HTML §10.2.6.4 step 11: check for an existing matching SharedWorker
    // BEFORE fetching the script (so `extendedLifetime` Blob URL SharedWorkers
    // reconnect even after the creator popup revoked the blob URL on unload).
    if let Some(existing) = shared_workers.lookup_live(&key) {
        if existing.worker_type != opts.worker_type
            || existing.credentials != opts.credentials
            || existing.extended_lifetime != opts.extended_lifetime
        {
            schedule_sw_error(scope, global, this);
            return true;
        }
        let wid_v = v8_str(scope, &existing.wid);
        crate::webidl::dom::dom_shims_core::install_hidden_val(
            scope,
            this,
            "__diting_wid",
            wid_v.into(),
        );
        let (client_ep, worker_ep) = CrossThreadPortEndpoint::new_entangled_pair();
        let _ = super::worker_port_bc::attach_endpoint_to_port(scope, global, page_port, client_ep);
        existing
            .lifecycle
            .add_owner(&owner_id, &realm_id, waker.clone());
        register_client_watch(scope, global, this, existing.lifecycle.clone());
        if !existing
            .ctrl
            .send_cmd(WorkerInboundCmd::ConnectPort(worker_ep))
        {
            schedule_sw_error(scope, global, this);
        }
        return true;
    }

    let lower = abs_url.to_ascii_lowercase();
    let snapshotted_blob = if lower.starts_with("blob:") || lower.starts_with("filesystem:") {
        let blob_origin = crate::worker_bridge::extract_blob_url_origin(abs_url);
        if !caller_origin.is_empty() && blob_origin != caller_origin {
            schedule_sw_error(scope, global, this);
            return true;
        }
        let entry = if crate::worker_bridge::has_realm_bridge(scope) {
            blob_registry_get_for_context(scope, abs_url, &caller_origin, &part_key)
        } else {
            snapshot_local_blob_fallback(scope, global, abs_url)
        };
        let Some(entry) = entry else {
            schedule_sw_error(scope, global, this);
            return true;
        };
        if !entry.mime.trim().is_empty()
            && opts.worker_type == "module"
            && !is_worker_js_mime(&entry.mime)
        {
            schedule_sw_error(scope, global, this);
            return true;
        }
        Some(entry)
    } else if lower.starts_with("http:") || lower.starts_with("https:") {
        let target_origin = url::Url::parse(abs_url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        if caller_origin == "null" || (!caller_origin.is_empty() && target_origin != caller_origin)
        {
            schedule_sw_error(scope, global, this);
            return true;
        }
        None
    } else if lower.starts_with("data:") {
        if opts.worker_type == "module" {
            let dmime = extract_data_url_mime(abs_url);
            if dmime.is_empty() || !is_worker_js_mime(&dmime) {
                schedule_sw_error(scope, global, this);
                return true;
            }
        }
        None
    } else {
        schedule_sw_error(scope, global, this);
        return true;
    };

    let wid_s = super::worker_core::next_worker_wid("sw");
    let wid_v = v8_str(scope, &wid_s);
    crate::webidl::dom::dom_shims_core::install_hidden_val(
        scope,
        this,
        "__diting_wid",
        wid_v.into(),
    );

    let (client_ep, worker_ep) = CrossThreadPortEndpoint::new_entangled_pair();
    let _ = super::worker_port_bc::attach_endpoint_to_port(scope, global, page_port, client_ep);

    let lifecycle = Arc::new(SharedWorkerLifecycle::new(opts.extended_lifetime));
    lifecycle.add_owner(&owner_id, &realm_id, waker.clone());
    register_client_watch(scope, global, this, lifecycle.clone());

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
        .unwrap_or(false);
    let parent_coi = prop_bool(scope, global, "crossOriginIsolated");

    let is_local_scheme = lower.starts_with("blob:")
        || lower.starts_with("data:")
        || lower.starts_with("filesystem:");
    let (
        creator_csp,
        creator_csp_ro,
        creator_reporting_endpoints,
        creator_report_to,
        creator_referrer,
    ) = if opts.worker_type == "module" || is_local_scheme {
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
        .unwrap_or_default();

    let spec = WorkerSpawnSpec {
        wid: wid_s.clone(),
        script_url: abs_url.to_string(),
        name: opts.name.clone(),
        is_module: opts.worker_type == "module",
        credentials: opts.credentials.clone(),
        caller_origin,
        partition_key: part_key,
        parent_href,
        parent_time_origin,
        parent_is_secure_context,
        parent_coi,
        is_shared: true,
        extended_lifetime: opts.extended_lifetime,
        initial_connect_port: Some(worker_ep),
        shared_key: Some(key.clone()),
        shared_lifecycle: Some(lifecycle.clone()),
        csp_blocked: false,
        creator_csp,
        creator_csp_ro,
        creator_reporting_endpoints,
        creator_report_to,
        creator_referrer,
        creator_referrer_policy,
        navigator: snapshot_navigator_init(scope, global),
        snapshotted_blob,
        nesting_depth: 1,
        parent_wid: None,
        parent_waker: waker.clone(),
    };

    match host.spawn_worker(spec) {
        Ok(ctrl) => {
            match shared_workers.insert_or_get_existing(SharedWorkerEntry {
                key,
                wid: wid_s,
                worker_type: opts.worker_type.clone(),
                credentials: opts.credentials.clone(),
                extended_lifetime: opts.extended_lifetime,
                ctrl: ctrl.clone(),
                lifecycle: lifecycle.clone(),
            }) {
                crate::shared_worker_registry::SharedWorkerInsertOutcome::Inserted => {}
                crate::shared_worker_registry::SharedWorkerInsertOutcome::Existing(winner) => {
                    // A concurrent tab won the race to spawn this SharedWorker key:
                    // terminate our duplicate worker cleanly and attach our port to the winner.
                    ctrl.terminate_now();
                    lifecycle.mark_bootstrap_failed();
                    if winner.worker_type != opts.worker_type
                        || winner.credentials != opts.credentials
                        || winner.extended_lifetime != opts.extended_lifetime
                    {
                        schedule_sw_error(scope, global, this);
                        return true;
                    }
                    let wid_v = v8_str(scope, &winner.wid);
                    crate::webidl::dom::dom_shims_core::install_hidden_val(
                        scope,
                        this,
                        "__diting_wid",
                        wid_v.into(),
                    );
                    let (client_ep2, worker_ep2) = CrossThreadPortEndpoint::new_entangled_pair();
                    let _ = super::worker_port_bc::attach_endpoint_to_port(
                        scope, global, page_port, client_ep2,
                    );
                    winner
                        .lifecycle
                        .add_owner(&owner_id, &realm_id, waker.clone());
                    register_client_watch(scope, global, this, winner.lifecycle.clone());
                    if !winner
                        .ctrl
                        .send_cmd(WorkerInboundCmd::ConnectPort(worker_ep2))
                    {
                        schedule_sw_error(scope, global, this);
                    }
                }
                crate::shared_worker_registry::SharedWorkerInsertOutcome::CapacityFull => {
                    ctrl.terminate_now();
                    lifecycle.mark_bootstrap_failed();
                    schedule_sw_error(scope, global, this);
                }
            }
        }
        Err(_) => {
            lifecycle.mark_bootstrap_failed();
        }
    }
    true
}
