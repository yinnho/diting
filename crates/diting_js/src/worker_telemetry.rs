//! Bounded console/network/response-body telemetry buffers shared between
//! Dedicated Web Worker threads and their parent [`crate::worker_thread::JsWorkerSupervisor`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ops::{JsNetworkEvent, JsState, StoredNetworkResponseBody};
use crate::runtime::SerializedDropRuntime;
use crate::worker_thread::JsWorkerSupervisor;

pub(crate) const MAX_WORKER_CONSOLE_CALLS: usize = 2048;
const MAX_WORKER_NETWORK_EVENTS: usize = 4096;
const MAX_WORKER_RESPONSE_BODIES: usize = 128;
pub(crate) const MAX_WORKER_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct WorkerTelemetrySink {
    pub(crate) network_epoch: AtomicU64,
}

impl WorkerTelemetrySink {
    pub(crate) fn ingest_from_state(
        &self,
        wid: &str,
        inner: &Mutex<WorkerTelemetryInner>,
        state: &mut JsState,
    ) {
        let has_console = !state.pending_console_calls.is_empty();
        let has_events = !state.js_network_events.is_empty();
        let has_bodies = !state.network_response_bodies.is_empty();
        if !has_console && !has_events && !has_bodies {
            return;
        }
        if has_events {
            self.network_epoch
                .fetch_add(state.js_network_events.len() as u64, Ordering::Relaxed);
        }
        let Ok(mut g) = inner.lock() else {
            return;
        };
        if has_console {
            for (level, msg, _url) in state.pending_console_calls.drain(..) {
                if msg.starts_with('\0') {
                    if msg.starts_with("\0__diting_cdp_ev__:") {
                        g.push_console_call(level, msg, String::new());
                    }
                } else {
                    let ev = serde_json::json!({
                        "method": "__diting_worker_console",
                        "params": {
                            "wid": wid,
                            "level": level,
                            "text": msg,
                        }
                    });
                    g.push_console_call(
                        "debug".to_string(),
                        format!("\0__diting_cdp_ev__:{ev}"),
                        String::new(),
                    );
                }
            }
        }
        if has_events {
            for ev in state.js_network_events.drain(..) {
                g.push_network_event(ev);
            }
        }
        if has_bodies {
            for (k, v) in state.network_response_bodies.drain() {
                g.insert_response_body(k, v.into_stored());
            }
            state.network_response_body_order.clear();
            state.network_response_body_bytes = 0;
        }
    }

    pub(crate) fn push_cdp_worker_destroyed(&self, inner: &Mutex<WorkerTelemetryInner>, wid: &str) {
        if let Ok(mut g) = inner.lock() {
            let msg = format!(
                "\0__diting_cdp_ev__:{{\"method\":\"__diting_worker_destroyed\",\"params\":{{\"wid\":{}}}}}",
                serde_json::to_string(wid).unwrap_or_else(|_| "\"\"".to_string())
            );
            g.push_console_call("debug".to_string(), msg, String::new());
        }
    }
}

#[derive(Default)]
pub(crate) struct WorkerTelemetryInner {
    pub(crate) console_calls: Vec<(String, String, String)>,
    pub(crate) network_events: Vec<JsNetworkEvent>,
    pub(crate) response_bodies: HashMap<String, StoredNetworkResponseBody>,
    pub(crate) response_body_order: VecDeque<String>,
    pub(crate) response_body_bytes: usize,
    pub(crate) nested_csp_violations: HashMap<String, Vec<crate::security::QueuedCspViolation>>,
}

impl WorkerTelemetryInner {
    pub(crate) fn push_console_call(&mut self, level: String, msg: String, url: String) {
        if self.console_calls.len() >= MAX_WORKER_CONSOLE_CALLS {
            let drop_n = self.console_calls.len() - MAX_WORKER_CONSOLE_CALLS + 1;
            self.console_calls.drain(..drop_n);
        }
        self.console_calls.push((level, msg, url));
    }

    pub(crate) fn push_network_event(&mut self, ev: JsNetworkEvent) {
        if self.network_events.len() >= MAX_WORKER_NETWORK_EVENTS {
            let drop_n = self.network_events.len() - MAX_WORKER_NETWORK_EVENTS + 1;
            self.network_events.drain(..drop_n);
        }
        self.network_events.push(ev);
    }

    pub(crate) fn insert_response_body(&mut self, k: String, v: StoredNetworkResponseBody) {
        let sz = v.body.len();
        if sz > MAX_WORKER_RESPONSE_BODY_BYTES {
            return;
        }
        if let Some(prev) = self.response_bodies.insert(k.clone(), v) {
            self.response_body_bytes = self.response_body_bytes.saturating_sub(prev.body.len());
        } else {
            self.response_body_order.push_back(k);
        }
        self.response_body_bytes = self.response_body_bytes.saturating_add(sz);
        while self.response_body_order.len() > MAX_WORKER_RESPONSE_BODIES
            || (self.response_body_bytes > MAX_WORKER_RESPONSE_BODY_BYTES
                && self.response_body_order.len() > 1)
        {
            if let Some(old) = self.response_body_order.pop_front() {
                if let Some(rem) = self.response_bodies.remove(&old) {
                    self.response_body_bytes =
                        self.response_body_bytes.saturating_sub(rem.body.len());
                }
            }
        }
    }
}

/// Resolve the effective CSP / Reporting headers for a spawned DedicatedWorker:
/// per CSP3 §4.1.2.1, `blob:` and `data:` workers inherit their creator
/// document's CSP when the worker script response carries no CSP of its own.
pub(crate) fn resolve_effective_worker_csp(
    effective_url: &str,
    resp_csp: &Option<String>,
    resp_csp_ro: &Option<String>,
    resp_ep: &Option<String>,
    resp_rt: &Option<String>,
    spec: &diting_webidl::worker_bridge::WorkerSpawnSpec,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let eff_low = effective_url.trim_start().to_ascii_lowercase();
    let is_local_scheme = eff_low.starts_with("blob:")
        || eff_low.starts_with("data:")
        || eff_low.starts_with("filesystem:");
    let has_resp_csp = resp_csp.as_deref().is_some_and(|s| !s.trim().is_empty())
        || resp_csp_ro.as_deref().is_some_and(|s| !s.trim().is_empty());
    if is_local_scheme && !has_resp_csp {
        let non_empty = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
        (
            non_empty(&spec.creator_csp),
            non_empty(&spec.creator_csp_ro),
            non_empty(&spec.creator_reporting_endpoints),
            non_empty(&spec.creator_report_to),
        )
    } else {
        (
            resp_csp.clone(),
            resp_csp_ro.clone(),
            resp_ep.clone(),
            resp_rt.clone(),
        )
    }
}

/// Remove `SubtleCrypto` / `CryptoKey` / `crypto.subtle` from a worker isolate
/// spawned from a non-secure context (Web Crypto API §11 SecureContext).
pub(crate) fn strip_insecure_worker_crypto_surface(vm: &mut diting_runtime::Vm) {
    vm.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        let del = |s: &mut v8::PinScope<'_, '_>, obj: v8::Local<v8::Object>, name: &str| {
            if let Some(k) = v8::String::new(s, name) {
                let _ = obj.delete(s, k.into());
            }
        };
        del(scope, g, "SubtleCrypto");
        del(scope, g, "CryptoKey");
        if let Some(crypto) = v8::String::new(scope, "crypto")
            .and_then(|k| g.get(scope, k.into()))
            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
        {
            del(scope, crypto, "subtle");
        }
        if let Some(proto) = v8::String::new(scope, "Crypto")
            .and_then(|k| g.get(scope, k.into()))
            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| {
                v8::String::new(scope, "prototype")
                    .and_then(|k| c.get(scope, k.into()))
                    .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            })
        {
            del(scope, proto, "subtle");
        }
    });
}

const MAX_HARVESTED_PROFILES: usize = 128;

pub(crate) static WORKER_CPU_PROFILER_ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) static ACTIVE_PROFILED_WORKERS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static HARVESTED_WORKER_PROFILES: Mutex<Vec<String>> = Mutex::new(Vec::new());
pub(crate) static LIVE_SUPERVISORS: Mutex<Vec<std::sync::Weak<JsWorkerSupervisor>>> =
    Mutex::new(Vec::new());

pub(crate) fn record_harvested_worker_profile(p_json: String) {
    if let Ok(mut h) = HARVESTED_WORKER_PROFILES.lock() {
        if h.len() < MAX_HARVESTED_PROFILES {
            h.push(p_json);
        }
    }
}

pub(crate) fn start_worker_v8_profiler(vm: &mut SerializedDropRuntime) -> bool {
    let _ = vm.inspector_dispatch(1, r#"{"id":1,"method":"Profiler.enable","params":{}}"#);
    let _ = vm.inspector_dispatch(
        2,
        r#"{"id":2,"method":"Profiler.setSamplingInterval","params":{"interval":100}}"#,
    );
    vm.inspector_dispatch(3, r#"{"id":3,"method":"Profiler.start","params":{}}"#)
        .is_ok()
}

pub(crate) fn stop_worker_v8_profiler(vm: &mut SerializedDropRuntime) -> Option<String> {
    vm.revive();
    let _ = vm.take_cdp_terminated();
    vm.inspector_dispatch(4, r#"{"id":4,"method":"Profiler.stop","params":{}}"#)
        .ok()
}

pub(crate) fn dec_active_profiled_workers() {
    let mut cur = ACTIVE_PROFILED_WORKERS.load(Ordering::SeqCst);
    while cur > 0 {
        match ACTIVE_PROFILED_WORKERS.compare_exchange_weak(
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

/// Enable or disable browser-global V8 CPU profiling across all live and newly
/// spawned Dedicated Worker Isolates (`Tracing.start` with `v8.cpu_profiler`).
pub fn set_worker_cpu_profiler_active(active: bool) {
    if let Ok(mut h) = HARVESTED_WORKER_PROFILES.lock() {
        h.clear();
    }
    WORKER_CPU_PROFILER_ACTIVE.store(active, Ordering::SeqCst);
    let sups: Vec<Arc<JsWorkerSupervisor>> = match LIVE_SUPERVISORS.lock() {
        Ok(mut list) => {
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(|w| w.upgrade()).collect()
        }
        Err(_) => Vec::new(),
    };
    for sup in sups {
        sup.broadcast_cpu_profiler(active);
    }
}

/// Stop V8 CPU profiling on all live Dedicated Worker Isolates and return every
/// harvested `Profiler.stop` JSON response (including workers terminated during
/// the active `Tracing` session).
pub async fn stop_and_harvest_worker_cpu_profiles() -> Vec<String> {
    WORKER_CPU_PROFILER_ACTIVE.store(false, Ordering::SeqCst);
    let sups: Vec<Arc<JsWorkerSupervisor>> = match LIVE_SUPERVISORS.lock() {
        Ok(mut list) => {
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(|w| w.upgrade()).collect()
        }
        Err(_) => Vec::new(),
    };
    let mut rxs = Vec::new();
    for sup in sups {
        rxs.extend(sup.request_cpu_profiler_harvest());
    }
    for rx in rxs {
        if let Ok(Ok(Some(profile_json))) =
            tokio::time::timeout(Duration::from_millis(250), rx).await
        {
            record_harvested_worker_profile(profile_json);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    while ACTIVE_PROFILED_WORKERS.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    HARVESTED_WORKER_PROFILES
        .lock()
        .map(|mut h| std::mem::take(&mut *h))
        .unwrap_or_default()
}
