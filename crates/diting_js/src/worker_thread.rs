//! Dedicated OS-Thread + Independent `v8::Isolate` Web Worker engine (`v0.15.0`).
//!
//! Lazily spawns one real OS thread (`8 MiB` stack) + `current_thread` Tokio
//! reactor + snapshot-restored `Vm` (`SerializedDropRuntime`) per `new Worker(...)`:
//! - Zero threads or Isolates spawned on pages that never construct a `Worker`;
//! - True `<= 5 ms` preemptive `worker.terminate()` via `IsolateHandle::terminate_execution()`;
//! - Atomic pending outbound event queue discard (`Worker_terminate_event_queue.htm`);
//! - Live forwarding of Worker `console.*`, `JsNetworkEvent`s, `StoredNetworkResponseBody`s,
//!   and CDP `Fetch.enable` request interception back to the owning `JsRuntime`;
//! - Bounded `#332` `150 ms` total join deadline on `JsRuntime` drop.

use diting_webidl::VmWebidlExt;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use diting_net::{CallbackRegistry, CookieJar, HttpClient};
use diting_runtime::vm::{LoopError, Vm};
use diting_webidl::webidl::worker_runtime::{
    close_dedicated_worker_scope_ports_and_children, dispatch_dedicated_worker_inbound_message,
    dress_dedicated_worker_global_scope, eval_dedicated_classic_top_level,
    flush_worker_csp_violations, poll_realm_worker_bridges, report_dedicated_worker_exception,
    start_dedicated_worker_cdp_eval, WorkerGlobalInit,
};
use diting_webidl::worker_bridge::{
    RealmBridgeState, RealmWaker, SharedOriginContext, ThreadedWorkerControl, WorkerHost,
    WorkerHostSlot, WorkerInboundCmd, WorkerOutboundEvent, WorkerSpawnSpec,
};
use v8::IsolateHandle;

use crate::module_loader::{DitingModuleLoader, WorkerModuleConfig};
use crate::ops::{
    our_decls, FetchSettlements, InterceptedRequest, JsNetworkEvent, JsState,
    StoredNetworkResponseBody,
};
use crate::runtime::{
    install_worker_heap_guard, snapshot_bytes, SerializedDropRuntime, StaleTerminationFlag,
    ISOLATE_CONSTRUCT_LOCK,
};
use crate::worker_fetch::{build_sync_import_fetcher, resolve_top_level_worker_script};
use crate::worker_telemetry::{WorkerTelemetryInner, WorkerTelemetrySink};

// WPT `hr-time/clamped-time-origin.html` spawns 99 sequential Dedicated Workers
// without terminating them; 128 per page / 256 globally keeps WPT green while
// preventing single-page and multi-tab worker fork bombs.
const MAX_LIVE_WORKERS_PER_PAGE: usize = 128;
const MAX_GLOBAL_LIVE_WORKERS: usize = 256;
const MAX_WORKER_NESTING_DEPTH: u32 = 8;
const MAX_HARVESTED_PROFILES: usize = 128;

/// OS stack size for Dedicated Web Worker threads: MUST match the process-wide
/// `DITING_JS_STACK_MB` ceiling configured for V8 `--stack-size` (2 MiB lower),
/// because V8 15.2's `Isolate::Init` resets `StackGuard` from `v8_flags.stack_size`.
/// Demand-paged on 64-bit OSes so untouched pages cost zero physical RSS.
fn worker_thread_stack_bytes() -> usize {
    diting_env::env_knobs::js_stack_mb() * 1024 * 1024
}

static GLOBAL_LIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);
static WORKER_NET_SEQ: AtomicU64 = AtomicU64::new(1);

struct GlobalWorkerSlotGuard;

impl GlobalWorkerSlotGuard {
    fn try_acquire() -> Option<Self> {
        GLOBAL_LIVE_WORKERS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                (cur < MAX_GLOBAL_LIVE_WORKERS).then_some(cur + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for GlobalWorkerSlotGuard {
    fn drop(&mut self) {
        GLOBAL_LIVE_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn send_bootstrap_error(
    ctrl: &ThreadedWorkerControl,
    evt_tx: &mpsc::SyncSender<WorkerOutboundEvent>,
) -> bool {
    let ev = WorkerOutboundEvent::BootstrapError;
    let ev_bytes = ev.approx_bytes();
    if !diting_webidl::worker_bridge::try_reserve_bytes(
        &ctrl.outbound_bytes,
        ev_bytes,
        diting_webidl::worker_bridge::MAX_CHANNEL_BYTES,
    ) {
        return false;
    }
    ctrl.pending_out_events.fetch_add(1, Ordering::SeqCst);
    if evt_tx.try_send(ev).is_ok() {
        true
    } else {
        ctrl.dec_pending_out_event();
        diting_webidl::worker_bridge::release_bytes(&ctrl.outbound_bytes, ev_bytes);
        false
    }
}
static WORKER_CPU_PROFILER_ACTIVE: AtomicBool = AtomicBool::new(false);
static ACTIVE_PROFILED_WORKERS: AtomicUsize = AtomicUsize::new(0);
static HARVESTED_WORKER_PROFILES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LIVE_SUPERVISORS: Mutex<Vec<std::sync::Weak<JsWorkerSupervisor>>> = Mutex::new(Vec::new());

/// Hook invoked on Worker Isolate startup (`Some((handle, active_js, cdp_terminated))`)
/// and teardown (`None`) so `diting-browser` can register `<session>#worker:<wid>`
/// in `pause_eval` for CDP `Runtime.terminateExecution`.
pub type WorkerIsolateHook =
    Arc<dyn Fn(&str, Option<(IsolateHandle, Arc<AtomicBool>, Arc<AtomicBool>)>) + Send + Sync>;

#[derive(Clone, Default)]
pub(crate) struct ParentEnvSnapshot {
    pub proxy_url: Option<String>,
    pub http_client: Option<Arc<HttpClient>>,
    pub cookie_jar: Option<Arc<CookieJar>>,
    pub callbacks: Option<Arc<CallbackRegistry>>,
    pub blocked_urls: Vec<String>,
    pub storage_partition: Option<String>,
    pub cache_disabled: bool,
    pub bypass_service_worker: bool,
    pub intercept_tx: Option<tokio::sync::mpsc::Sender<InterceptedRequest>>,
    pub intercept_enabled: bool,
    pub navigator_lang: Option<String>,
    pub timezone: Option<String>,
    pub locale: Option<String>,
}

fn apply_env_overrides(
    vm: &mut Vm,
    navigator_lang: Option<&str>,
    timezone: Option<&str>,
    locale: Option<&str>,
) {
    vm.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        for (key, val) in [
            (&b"diting#g:lang"[..], navigator_lang),
            (&b"diting#g:tz"[..], timezone),
            (&b"diting#g:locale"[..], locale),
        ] {
            match val.filter(|s| !s.is_empty()) {
                Some(s) => {
                    if let Some(v) = v8::String::new(scope, s) {
                        diting_webidl::global_priv_set(scope, g, key, v.into());
                    }
                }
                None => {
                    diting_webidl::global_priv_delete(scope, g, key);
                }
            }
        }
    });
}

fn start_worker_v8_profiler(vm: &mut SerializedDropRuntime) -> bool {
    let _ = vm.inspector_dispatch(1, r#"{"id":1,"method":"Profiler.enable","params":{}}"#);
    let _ = vm.inspector_dispatch(
        2,
        r#"{"id":2,"method":"Profiler.setSamplingInterval","params":{"interval":100}}"#,
    );
    vm.inspector_dispatch(3, r#"{"id":3,"method":"Profiler.start","params":{}}"#)
        .is_ok()
}

fn stop_worker_v8_profiler(vm: &mut SerializedDropRuntime) -> Option<String> {
    vm.revive();
    let _ = vm.take_cdp_terminated();
    vm.inspector_dispatch(4, r#"{"id":4,"method":"Profiler.stop","params":{}}"#)
        .ok()
}

fn dec_active_profiled_workers() {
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
            if let Ok(mut h) = HARVESTED_WORKER_PROFILES.lock() {
                if h.len() < MAX_HARVESTED_PROFILES {
                    h.push(profile_json);
                }
            }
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

struct ManagedWorkerEntry {
    ctrl: Arc<ThreadedWorkerControl>,
    join: Option<std::thread::JoinHandle<()>>,
}

pub(crate) struct JsWorkerSupervisor {
    origin_ctx: SharedOriginContext,
    parent_notify: Arc<tokio::sync::Notify>,
    env: Arc<RwLock<ParentEnvSnapshot>>,
    telemetry_meta: WorkerTelemetrySink,
    telemetry: Mutex<WorkerTelemetryInner>,
    workers: Mutex<HashMap<String, ManagedWorkerEntry>>,
    creator_csp_violations: Mutex<Vec<crate::security::QueuedCspViolation>>,
    isolate_hook: RwLock<Option<WorkerIsolateHook>>,
    shutting_down: AtomicBool,
}

impl JsWorkerSupervisor {
    pub fn new(
        origin_ctx: SharedOriginContext,
        parent_notify: Arc<tokio::sync::Notify>,
        proxy_url: Option<String>,
    ) -> Arc<Self> {
        let env = ParentEnvSnapshot {
            proxy_url,
            ..ParentEnvSnapshot::default()
        };
        let arc = Arc::new(Self {
            origin_ctx,
            parent_notify,
            env: Arc::new(RwLock::new(env)),
            telemetry_meta: WorkerTelemetrySink::default(),
            telemetry: Mutex::new(WorkerTelemetryInner::default()),
            workers: Mutex::new(HashMap::new()),
            creator_csp_violations: Mutex::new(Vec::new()),
            isolate_hook: RwLock::new(None),
            shutting_down: AtomicBool::new(false),
        });
        if let Ok(mut list) = LIVE_SUPERVISORS.lock() {
            list.retain(|w| w.strong_count() > 0);
            list.push(Arc::downgrade(&arc));
        }
        arc
    }

    pub fn new_shared(
        origin_ctx: SharedOriginContext,
        parent_notify: Arc<tokio::sync::Notify>,
        proxy_url: Option<String>,
    ) -> Arc<JsWorkerSupervisorHandle> {
        let inner = Self::new(origin_ctx, parent_notify, proxy_url);
        Arc::new(JsWorkerSupervisorHandle { inner })
    }

    pub(crate) fn origin_ctx(&self) -> &SharedOriginContext {
        &self.origin_ctx
    }

    pub fn update_env(&self, f: impl FnOnce(&mut ParentEnvSnapshot)) {
        if let Ok(mut g) = self.env.write() {
            f(&mut g);
        }
    }

    pub fn snapshot_env(&self) -> ParentEnvSnapshot {
        self.env.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn broadcast_env_overrides(&self) {
        let env = self.snapshot_env();
        let ctrls: Vec<Arc<ThreadedWorkerControl>> = match self.workers.lock() {
            Ok(g) => g.values().map(|e| e.ctrl.clone()).collect(),
            Err(_) => return,
        };
        for ctrl in ctrls {
            if !ctrl.terminated.load(Ordering::SeqCst) {
                let _ = ctrl.send_cmd(WorkerInboundCmd::UpdateEnv {
                    navigator_lang: env.navigator_lang.clone(),
                    timezone: env.timezone.clone(),
                    locale: env.locale.clone(),
                });
            }
        }
    }

    fn broadcast_cpu_profiler(&self, active: bool) {
        let ctrls: Vec<Arc<ThreadedWorkerControl>> = match self.workers.lock() {
            Ok(g) => g.values().map(|e| e.ctrl.clone()).collect(),
            Err(_) => return,
        };
        for ctrl in ctrls {
            if !ctrl.terminated.load(Ordering::SeqCst) {
                let _ = ctrl.send_cmd(WorkerInboundCmd::SetCpuProfiler {
                    active,
                    harvest_reply: None,
                });
            }
        }
    }

    fn request_cpu_profiler_harvest(&self) -> Vec<tokio::sync::oneshot::Receiver<Option<String>>> {
        let ctrls: Vec<Arc<ThreadedWorkerControl>> = match self.workers.lock() {
            Ok(g) => g.values().map(|e| e.ctrl.clone()).collect(),
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for ctrl in ctrls {
            if ctrl.terminated.load(Ordering::SeqCst) {
                continue;
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            if ctrl.send_cmd(WorkerInboundCmd::SetCpuProfiler {
                active: false,
                harvest_reply: Some(Box::new(move |res| {
                    let _ = tx.send(res);
                })),
            }) {
                out.push(rx);
            }
        }
        out
    }

    pub fn set_isolate_hook(&self, hook: Option<WorkerIsolateHook>) {
        if let Ok(mut g) = self.isolate_hook.write() {
            *g = hook;
        }
    }

    fn notify_isolate_hook(
        &self,
        wid: &str,
        state: Option<(IsolateHandle, Arc<AtomicBool>, Arc<AtomicBool>)>,
    ) {
        let hook = self.isolate_hook.read().ok().and_then(|g| g.clone());
        if let Some(h) = hook {
            h(wid, state);
        }
    }

    pub(crate) fn record_script_network_event(
        &self,
        cdp_req: String,
        ev: JsNetworkEvent,
        body_opt: Option<(String, StoredNetworkResponseBody)>,
    ) {
        self.telemetry_meta
            .network_epoch
            .fetch_add(1, Ordering::Relaxed);
        if let Ok(mut g) = self.telemetry.lock() {
            g.push_console_call("debug".to_string(), cdp_req, String::new());
            g.push_network_event(ev);
            if let Some((request_id, stored)) = body_opt {
                g.insert_response_body(request_id, stored);
            }
        }
    }

    pub fn has_active_work(&self) -> bool {
        let Ok(mut g) = self.workers.lock() else {
            return false;
        };
        let finished: Vec<String> = g
            .iter()
            .filter(|(_, e)| {
                e.ctrl.terminated.load(Ordering::SeqCst)
                    && e.join.as_ref().is_some_and(|j| j.is_finished())
            })
            .map(|(k, _)| k.clone())
            .collect();
        for wid in finished {
            if let Some(mut entry) = g.remove(&wid) {
                if let Some(j) = entry.join.take() {
                    let _ = j.join();
                }
            }
        }
        let has_csp_vs = self
            .creator_csp_violations
            .lock()
            .is_ok_and(|v| !v.is_empty());
        has_csp_vs || g.values().any(|e| e.ctrl.is_active())
    }

    pub(crate) fn push_creator_csp_violations(
        &self,
        violations: Vec<crate::security::QueuedCspViolation>,
    ) {
        if violations.is_empty() {
            return;
        }
        if let Ok(mut q) = self.creator_csp_violations.lock() {
            for v in violations {
                if q.len() < 256 {
                    q.push(v);
                }
            }
        }
        self.parent_notify.notify_one();
    }

    pub fn drain_creator_csp_violations(&self) -> Vec<crate::security::QueuedCspViolation> {
        self.creator_csp_violations
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    pub fn network_activity_epoch(&self) -> u64 {
        self.telemetry_meta.network_epoch.load(Ordering::Relaxed)
    }

    pub fn drain_console_calls(&self) -> Vec<(String, String, String)> {
        self.telemetry
            .lock()
            .map(|mut g| std::mem::take(&mut g.console_calls))
            .unwrap_or_default()
    }

    pub fn drain_network_events(&self) -> Vec<JsNetworkEvent> {
        self.telemetry
            .lock()
            .map(|mut g| std::mem::take(&mut g.network_events))
            .unwrap_or_default()
    }

    pub fn get_response_body(&self, request_id: &str) -> Option<StoredNetworkResponseBody> {
        self.telemetry
            .lock()
            .ok()?
            .response_bodies
            .get(request_id)
            .cloned()
    }

    pub fn clear_response_bodies(&self) {
        if let Ok(mut g) = self.telemetry.lock() {
            g.response_bodies.clear();
            g.response_bodies.shrink_to_fit();
            g.response_body_order.clear();
            g.response_body_order.shrink_to_fit();
            g.response_body_bytes = 0;
        }
    }

    pub fn eval_in_worker(
        &self,
        wid: &str,
        expr: String,
        is_call: bool,
        args_json: String,
        await_promise: bool,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<String, String>>, String> {
        let ctrl = self
            .workers
            .lock()
            .ok()
            .and_then(|g| g.get(wid).map(|e| e.ctrl.clone()))
            .ok_or_else(|| "Worker terminated".to_string())?;
        if ctrl.terminated.load(Ordering::SeqCst) {
            return Err("Worker terminated".to_string());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let sent = ctrl.send_cmd(WorkerInboundCmd::CdpEval {
            expr,
            is_call,
            args_json,
            await_promise,
            reply: Box::new(move |res| {
                let _ = tx.send(res);
            }),
        });
        if !sent {
            return Err("Worker terminated".to_string());
        }
        Ok(rx)
    }

    /// Bounded `#332` teardown: preemptively interrupt all live Dedicated Worker
    /// Isolates, join finished OS threads up to a shared `budget` (`150 ms`),
    /// and detach any straggler without blocking page teardown.
    pub fn shutdown_all_bounded(&self, budget: Duration) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let entries: Vec<(String, ManagedWorkerEntry)> = match self.workers.lock() {
            Ok(mut g) => g.drain().collect(),
            Err(_) => return,
        };
        if entries.is_empty() {
            return;
        }
        for (_, entry) in &entries {
            entry.ctrl.terminate_now();
        }
        let deadline = Instant::now() + budget;
        let mut pending_joins: Vec<(String, std::thread::JoinHandle<()>)> = entries
            .into_iter()
            .filter_map(|(wid, mut e)| e.join.take().map(|j| (wid, j)))
            .collect();

        while !pending_joins.is_empty() {
            let mut still_running = Vec::new();
            for (wid, handle) in pending_joins {
                if handle.is_finished() {
                    let _ = handle.join();
                } else {
                    still_running.push((wid, handle));
                }
            }
            if still_running.is_empty() || Instant::now() >= deadline {
                for (wid, _detached) in still_running {
                    tracing::warn!(
                        "#332: detaching dedicated worker thread {wid} after {:?} teardown budget",
                        budget
                    );
                }
                break;
            }
            pending_joins = still_running;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Thin `Arc`-backed handle implementing [`WorkerHost`] so nested Workers can
/// receive a `WorkerHostSlot` (`Arc<dyn WorkerHost>`) pointing back to the same
/// page-level supervisor.
#[derive(Clone)]
pub(crate) struct JsWorkerSupervisorHandle {
    inner: Arc<JsWorkerSupervisor>,
}

impl std::ops::Deref for JsWorkerSupervisorHandle {
    type Target = JsWorkerSupervisor;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl WorkerHost for JsWorkerSupervisorHandle {
    fn spawn_worker(&self, spec: WorkerSpawnSpec) -> Result<Arc<ThreadedWorkerControl>, String> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("Runtime is shutting down".to_string());
        }
        if spec.nesting_depth > MAX_WORKER_NESTING_DEPTH {
            return Err(format!(
                "Maximum worker nesting depth ({MAX_WORKER_NESTING_DEPTH}) exceeded"
            ));
        }

        let wid = spec.wid.clone();
        let terminated = Arc::new(AtomicBool::new(false));
        let closing = Arc::new(AtomicBool::new(false));
        let worker_busy = Arc::new(AtomicBool::new(true));
        let pending_cmds = Arc::new(AtomicUsize::new(0));
        let pending_out_events = Arc::new(AtomicUsize::new(0));
        let inbound_bytes = Arc::new(AtomicUsize::new(0));
        let outbound_bytes = Arc::new(AtomicUsize::new(0));
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WorkerInboundCmd>(
            diting_webidl::worker_bridge::MAX_CHANNEL_MESSAGES,
        );
        let (evt_tx, evt_rx) = mpsc::sync_channel::<WorkerOutboundEvent>(
            diting_webidl::worker_bridge::MAX_CHANNEL_MESSAGES,
        );
        let worker_notify = Arc::new(tokio::sync::Notify::new());
        let isolate_slot: Arc<Mutex<Option<IsolateHandle>>> = Arc::new(Mutex::new(None));
        let stale_term = Arc::new(AtomicBool::new(false));

        let waker_notify = worker_notify.clone();
        let worker_waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            waker_notify.notify_one();
        });

        let term_slot = isolate_slot.clone();
        let term_stale = stale_term.clone();
        let term_notify = worker_notify.clone();
        let terminate_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            term_stale.store(true, Ordering::SeqCst);
            if let Ok(g) = term_slot.lock() {
                if let Some(ref h) = *g {
                    h.terminate_execution();
                }
            }
            term_notify.notify_one();
        });

        let ctrl = Arc::new(ThreadedWorkerControl {
            wid: wid.clone(),
            terminated: terminated.clone(),
            closing: closing.clone(),
            worker_busy: worker_busy.clone(),
            pending_cmds: pending_cmds.clone(),
            pending_out_events: pending_out_events.clone(),
            inbound_bytes,
            outbound_bytes,
            cmd_tx,
            evt_rx: Mutex::new(evt_rx),
            parent_staging: Mutex::new(VecDeque::new()),
            worker_waker,
            terminate_fn,
        });

        let global_slot = {
            let mut g = self
                .workers
                .lock()
                .map_err(|_| "Worker supervisor poisoned".to_string())?;
            if self.shutting_down.load(Ordering::SeqCst) {
                return Err("Runtime is shutting down".to_string());
            }
            let dead: Vec<String> = g
                .iter()
                .filter(|(_, e)| e.join.as_ref().is_some_and(|j| j.is_finished()))
                .map(|(k, _)| k.clone())
                .collect();
            for k in dead {
                if let Some(mut e) = g.remove(&k) {
                    if let Some(j) = e.join.take() {
                        let _ = j.join();
                    }
                }
            }
            if g.len() >= MAX_LIVE_WORKERS_PER_PAGE {
                return Err(format!(
                    "Maximum live dedicated workers per page ({MAX_LIVE_WORKERS_PER_PAGE}) exceeded"
                ));
            }
            let slot = GlobalWorkerSlotGuard::try_acquire().ok_or_else(|| {
                format!(
                    "Maximum global live dedicated workers ({MAX_GLOBAL_LIVE_WORKERS}) exceeded"
                )
            })?;
            g.insert(
                wid.clone(),
                ManagedWorkerEntry {
                    ctrl: ctrl.clone(),
                    join: None,
                },
            );
            slot
        };

        let sup_handle = Arc::new(self.clone());
        let thread_ctrl = ctrl.clone();
        let thread_name = format!("diting-worker-{wid}");
        let join = match std::thread::Builder::new()
            .name(thread_name)
            .stack_size(worker_thread_stack_bytes())
            .spawn(move || {
                let _global_slot = global_slot;
                run_dedicated_worker_thread(
                    sup_handle,
                    spec,
                    thread_ctrl,
                    cmd_rx,
                    evt_tx,
                    worker_notify,
                    isolate_slot,
                    stale_term,
                );
            }) {
            Ok(j) => j,
            Err(e) => {
                if let Ok(mut g) = self.workers.lock() {
                    g.remove(&wid);
                }
                return Err(format!("Failed to spawn dedicated worker OS thread: {e}"));
            }
        };

        let mut registered = false;
        if let Ok(mut g) = self.workers.lock() {
            if !self.shutting_down.load(Ordering::SeqCst) {
                if let Some(entry) = g.get_mut(&wid) {
                    entry.join = Some(join);
                    registered = true;
                }
            }
        }
        if !registered {
            ctrl.terminate_now();
            return Err("Runtime is shutting down".to_string());
        }
        Ok(ctrl)
    }
}

type CdpEvalReply = Box<dyn FnOnce(Result<String, String>) + Send>;

struct PendingCdpEval {
    promise: v8::Global<v8::Promise>,
    reply: Option<CdpEvalReply>,
}

fn check_pending_cdp_evals(vm: &mut Vm, pending: &mut Vec<PendingCdpEval>) {
    if pending.is_empty() {
        return;
    }
    vm.with_scope(|scope| {
        pending.retain_mut(|item| {
            let local_p = v8::Local::new(scope, &item.promise);
            match local_p.state() {
                v8::PromiseState::Pending => true,
                v8::PromiseState::Fulfilled => {
                    let s = local_p.result(scope).to_rust_string_lossy(scope);
                    if let Some(reply) = item.reply.take() {
                        reply(Ok(s));
                    }
                    false
                }
                v8::PromiseState::Rejected => {
                    let s = local_p.result(scope).to_rust_string_lossy(scope);
                    if let Some(reply) = item.reply.take() {
                        reply(Err(s));
                    }
                    false
                }
            }
        });
    });
}

fn is_worker_turn_quiescent(vm: &mut Vm) -> bool {
    if vm.has_pending_module_evaluation() || vm.has_pending_dynamic_imports() {
        return false;
    }
    vm.settle_quiet(50)
}

#[allow(clippy::too_many_arguments)]
fn run_dedicated_worker_thread(
    sup: Arc<JsWorkerSupervisorHandle>,
    spec: WorkerSpawnSpec,
    ctrl: Arc<ThreadedWorkerControl>,
    cmd_rx: mpsc::Receiver<WorkerInboundCmd>,
    evt_tx: mpsc::SyncSender<WorkerOutboundEvent>,
    worker_notify: Arc<tokio::sync::Notify>,
    isolate_slot: Arc<Mutex<Option<IsolateHandle>>>,
    stale_term: Arc<AtomicBool>,
) {
    struct WorkerExitCleanup;
    impl Drop for WorkerExitCleanup {
        fn drop(&mut self) {
            crate::cleanup_worker_thread_exit();
        }
    }
    let _exit_cleanup = WorkerExitCleanup;

    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        send_bootstrap_error(&ctrl, &evt_tx);
        ctrl.worker_busy.store(false, Ordering::SeqCst);
        sup.parent_notify.notify_one();
        return;
    };
    struct WorkerRuntimePoolGuard(tokio::runtime::Id);
    impl Drop for WorkerRuntimePoolGuard {
        fn drop(&mut self) {
            diting_net::flush_runtime_pools(self.0);
        }
    }
    let _rt_pool_guard = WorkerRuntimePoolGuard(rt.handle().id());

    let worker_idx = WORKER_NET_SEQ.fetch_add(1, Ordering::Relaxed);
    let worker_seq_base = worker_idx.saturating_mul(1_000_000_000);
    let local_net_seq = Arc::new(AtomicU64::new(1));

    let local_set = tokio::task::LocalSet::new();
    local_set.block_on(
        &rt,
        Box::pin(async move {
            let env = sup.snapshot_env();
            let top_script_opt = tokio::select! {
                res = resolve_top_level_worker_script(
                    &sup,
                    &env,
                    &spec,
                    worker_seq_base,
                    &local_net_seq,
                ) => Some(res),
                _ = async {
                    loop {
                        if ctrl.terminated.load(Ordering::SeqCst) {
                            break;
                        }
                        worker_notify.notified().await;
                    }
                } => None,
            };
            let Some(top_script_res) = top_script_opt else {
                ctrl.worker_busy.store(false, Ordering::SeqCst);
                sup.parent_notify.notify_one();
                return;
            };
            let top_script = match top_script_res {
                Ok(s) => s,
                Err(_) => {
                    if !ctrl.terminated.load(Ordering::SeqCst)
                        && send_bootstrap_error(&ctrl, &evt_tx)
                    {
                        if let Some(ref w) = spec.parent_waker {
                            w();
                        }
                    }
                    ctrl.worker_busy.store(false, Ordering::SeqCst);
                    sup.parent_notify.notify_one();
                    return;
                }
            };

            if ctrl.terminated.load(Ordering::SeqCst) {
                ctrl.worker_busy.store(false, Ordering::SeqCst);
                sup.parent_notify.notify_one();
                return;
            }

            let mut vm = {
                let _guard = ISOLATE_CONSTRUCT_LOCK
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                crate::runtime::ensure_embedder_initialized();
                match Vm::from_snapshot(snapshot_bytes()) {
                    Ok(v) => v,
                    Err(_) => {
                        send_bootstrap_error(&ctrl, &evt_tx);
                        ctrl.worker_busy.store(false, Ordering::SeqCst);
                        sup.parent_notify.notify_one();
                        return;
                    }
                }
            };

            let (isolate_handle, active_js, cdp_terminated) = vm.isolate_interrupt_state();
            if let Ok(mut g) = isolate_slot.lock() {
                *g = Some(isolate_handle.clone());
            }
            if ctrl.terminated.load(Ordering::SeqCst) {
                let _drop_guard = SerializedDropRuntime::new(vm);
                ctrl.worker_busy.store(false, Ordering::SeqCst);
                sup.parent_notify.notify_one();
                return;
            }

            let mut js_state = JsState::new();
            js_state.document.set_url(&top_script.effective_url);
            js_state.cookie_jar = env.cookie_jar.clone();
            js_state.http_client = env
                .http_client
                .as_ref()
                .map(|hc| Arc::new(hc.clone_fresh_pool()));
            js_state.callbacks = env.callbacks.clone();
            js_state.blocked_urls = env.blocked_urls.clone();
            js_state.storage_partition = env.storage_partition.clone();
            js_state.cache_disabled.set(env.cache_disabled);
            js_state
                .bypass_service_worker
                .set(env.bypass_service_worker);
            js_state.intercept_tx = env.intercept_tx.clone();
            js_state.intercept_enabled = env.intercept_enabled;
            js_state.network_response_body_counter = worker_seq_base + 10_000_000;
            let state_rc = Rc::new(RefCell::new(js_state));

            let module_loader = Rc::new(DitingModuleLoader::with_proxy_and_import_map(
                &top_script.effective_url,
                env.proxy_url.clone(),
                state_rc.borrow().import_map.clone(),
                sup.origin_ctx.blobs.clone(),
            ));
            let worker_blob_part = if top_script
                .effective_url
                .to_ascii_lowercase()
                .starts_with("data:")
            {
                format!("opaque:worker:{}", spec.wid)
            } else {
                spec.partition_key.clone()
            };
            module_loader.set_blob_partition_key(worker_blob_part);
            module_loader.set_blocked_urls(env.blocked_urls.clone());
            module_loader.set_csp_ref(state_rc.borrow().csp.clone());
            module_loader.set_script_ctx_ref(state_rc.borrow().script_ctx.clone());
            if let Some(ref hc) = state_rc.borrow().http_client {
                module_loader.set_http_client(hc.clone());
            }
            if spec.is_module {
                let mut creator_csp = crate::security::CspPolicyList::default();
                if !spec.creator_csp.is_empty() {
                    creator_csp.add_header_value(&spec.creator_csp);
                }
                if !spec.creator_csp_ro.is_empty() {
                    creator_csp.add_report_only_header_value(&spec.creator_csp_ro);
                }
                creator_csp.set_reporting_headers(
                    spec.creator_reporting_endpoints.clone(),
                    spec.creator_report_to.clone(),
                );
                let sup_for_csp = sup.clone();
                let direct_waker_for_csp = spec.parent_waker.clone();
                let report_creator_violations: Arc<
                    dyn Fn(Vec<crate::security::QueuedCspViolation>) + Send + Sync,
                > = Arc::new(move |vs| {
                    sup_for_csp.push_creator_csp_violations(vs);
                    if let Some(ref w) = direct_waker_for_csp {
                        w();
                    }
                });
                let creator_origin = url::Url::parse(&spec.parent_href)
                    .ok()
                    .filter(|u| matches!(u.scheme(), "http" | "https"))
                    .map(|u| u.origin().ascii_serialization())
                    .unwrap_or_else(|| {
                        if spec.caller_origin.is_empty() {
                            "null".to_string()
                        } else {
                            spec.caller_origin.clone()
                        }
                    });
                module_loader.set_worker_module_config(WorkerModuleConfig {
                    initial_graph: true,
                    creator_url: spec.parent_href.clone(),
                    creator_referrer: spec.creator_referrer.clone(),
                    creator_origin,
                    creator_csp,
                    report_creator_violations,
                    credentials: spec.credentials.clone(),
                    referrer_policy: top_script.resp_referrer_policy.clone().unwrap_or_default(),
                    worker_url: top_script.effective_url.clone(),
                    cookie_jar: env.cookie_jar.clone(),
                });
            }

            let op_state = vm.install_ops_private(our_decls());
            {
                let mut ost = op_state.borrow_mut();
                ost.put(state_rc.clone());
                ost.put(FetchSettlements::default());
                ost.put(StaleTerminationFlag(stale_term.clone()));
                ost.put(isolate_handle.clone());

                let realm_bridge = RealmBridgeState::new(sup.origin_ctx.clone());
                let wn = worker_notify.clone();
                realm_bridge.set_waker(Arc::new(move || wn.notify_one()));
                ost.put(realm_bridge);

                let host_slot: WorkerHostSlot = sup.clone();
                ost.put(host_slot);
            }
            diting_webidl::set_dom_core(&mut vm, Rc::clone(&state_rc.borrow().dom_core));
            diting_webidl::set_realm_shared(&mut vm, state_rc.borrow().realm_shared_handles());
            vm.install_modules(module_loader.clone());

            vm.with_scope(|scope| {
                let g = scope.get_current_context().global(scope);
                diting_webidl::webidl::run_diting_init(scope, g, false);
            });

            if !spec.parent_is_secure_context {
                vm.with_scope(|scope| {
                    let g = scope.get_current_context().global(scope);
                    let del =
                        |s: &mut v8::PinScope<'_, '_>, obj: v8::Local<v8::Object>, name: &str| {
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
            if env.navigator_lang.is_some() || env.timezone.is_some() || env.locale.is_some() {
                apply_env_overrides(
                    &mut vm,
                    env.navigator_lang.as_deref(),
                    env.timezone.as_deref(),
                    env.locale.as_deref(),
                );
            }

            let heap_guard = install_worker_heap_guard(&mut vm, &op_state, isolate_handle.clone());
            let mut runtime = SerializedDropRuntime::new(vm);
            let mut profiler_running = false;
            if WORKER_CPU_PROFILER_ACTIVE.load(Ordering::SeqCst)
                && start_worker_v8_profiler(&mut runtime)
            {
                profiler_running = true;
                ACTIVE_PROFILED_WORKERS.fetch_add(1, Ordering::SeqCst);
            }

            sup.notify_isolate_hook(
                &spec.wid,
                Some((
                    isolate_handle.clone(),
                    active_js.clone(),
                    cdp_terminated.clone(),
                )),
            );

            let parent_notify_for_waker = sup.parent_notify.clone();
            let direct_parent_waker = spec.parent_waker.clone();
            let parent_waker: RealmWaker = Arc::new(move || {
                if let Some(ref w) = direct_parent_waker {
                    w();
                }
                parent_notify_for_waker.notify_one();
            });

            let sync_fetcher = build_sync_import_fetcher(
                sup.clone(),
                spec.wid.clone(),
                ctrl.terminated.clone(),
                stale_term.clone(),
                worker_seq_base,
                local_net_seq.clone(),
            );

            let effective_url = top_script.effective_url.clone();
            runtime.with_scope(|scope| {
                dress_dedicated_worker_global_scope(
                    scope,
                    WorkerGlobalInit {
                        wid: spec.wid.clone(),
                        effective_url: effective_url.clone(),
                        name: spec.name.clone(),
                        is_module: spec.is_module,
                        caller_origin: spec.caller_origin.clone(),
                        partition_key: spec.partition_key.clone(),
                        parent_time_origin: spec.parent_time_origin,
                        parent_is_secure_context: spec.parent_is_secure_context,
                        navigator: spec.navigator.clone(),
                        resp_csp: top_script.resp_csp.clone(),
                        resp_csp_report_only: top_script.resp_csp_report_only.clone(),
                        resp_reporting_endpoints: top_script.resp_reporting_endpoints.clone(),
                        resp_report_to: top_script.resp_report_to.clone(),
                        resp_referrer_policy: top_script.resp_referrer_policy.clone(),
                        nesting_depth: spec.nesting_depth,
                        closing: ctrl.closing.clone(),
                        terminated: ctrl.terminated.clone(),
                        pending_out_events: ctrl.pending_out_events.clone(),
                        outbound_bytes: ctrl.outbound_bytes.clone(),
                        outbound_tx: evt_tx.clone(),
                        parent_waker: Some(parent_waker.clone()),
                        sync_import_fetcher: sync_fetcher,
                    },
                );
            });

            let mut boot_failed = false;
            if spec.is_module {
                active_js.store(true, Ordering::SeqCst);
                let load_res = runtime
                    .load_side_es_module_from_code(&effective_url, top_script.code)
                    .await;
                active_js.store(false, Ordering::SeqCst);
                if cdp_terminated.swap(false, Ordering::SeqCst) {
                    runtime.revive();
                }
                match load_res {
                    Ok(mod_id) => {
                        module_loader.finish_worker_initial_graph();
                        active_js.store(true, Ordering::SeqCst);
                        let mut eval_fut = Box::pin(runtime.mod_evaluate(mod_id));
                        let mut mod_native_timer: crate::runtime::NativeTimerSlot = None;
                        let mod_outcome = std::future::poll_fn(|cx| {
                            if ctrl.terminated.load(Ordering::SeqCst) {
                                return Poll::Ready(Ok(()));
                            }
                            if let Some((_, ref mut sleep)) = mod_native_timer {
                                if sleep.as_mut().poll(cx).is_ready() {
                                    mod_native_timer = None;
                                }
                            }
                            let _ = runtime.with_scope(poll_realm_worker_bridges);
                            let _ = runtime.poll_event_loop(cx);
                            if state_rc.borrow().csp.borrow().has_pending_violations() {
                                runtime.with_scope(flush_worker_csp_violations);
                            }
                            match eval_fut.as_mut().poll(cx) {
                                Poll::Ready(r) => Poll::Ready(r),
                                Poll::Pending => {
                                    if crate::runtime::arm_native_timer_slot(
                                        &mut mod_native_timer,
                                        runtime.next_native_timer_delay_ms(),
                                        cx,
                                    ) {
                                        cx.waker().wake_by_ref();
                                    }
                                    Poll::Pending
                                }
                            }
                        })
                        .await;
                        active_js.store(false, Ordering::SeqCst);
                        if cdp_terminated.swap(false, Ordering::SeqCst) {
                            runtime.revive();
                        }
                        if !ctrl.terminated.load(Ordering::SeqCst) {
                            if let Some(exc_g) = runtime.take_module_evaluation_exception(mod_id) {
                                runtime.with_scope(|scope| {
                                    let global = scope.get_current_context().global(scope);
                                    let exc = v8::Local::new(scope, exc_g);
                                    report_dedicated_worker_exception(
                                        scope,
                                        global,
                                        exc,
                                        &effective_url,
                                    );
                                });
                            } else if let Err(err) = mod_outcome {
                                let err_msg = err.to_string();
                                runtime.with_scope(|scope| {
                                    let global = scope.get_current_context().global(scope);
                                    let ms = v8::String::new(scope, &err_msg).or_else(|| {
                                        let mut end = err_msg.len().min(4096);
                                        while end > 0 && !err_msg.is_char_boundary(end) {
                                            end -= 1;
                                        }
                                        v8::String::new(scope, &err_msg[..end])
                                            .or_else(|| v8::String::new(scope, "Worker error"))
                                    });
                                    if let Some(ms) = ms {
                                        let e = v8::Exception::error(scope, ms);
                                        report_dedicated_worker_exception(
                                            scope,
                                            global,
                                            e,
                                            &effective_url,
                                        );
                                    }
                                });
                            }
                        }
                    }
                    Err(_) => {
                        boot_failed = true;
                    }
                }
            } else {
                active_js.store(true, Ordering::SeqCst);
                let compiled_ok = runtime.with_scope(|scope| {
                    eval_dedicated_classic_top_level(scope, &top_script.code, &effective_url)
                });
                active_js.store(false, Ordering::SeqCst);
                if cdp_terminated.swap(false, Ordering::SeqCst) {
                    runtime.revive();
                }
                if !compiled_ok {
                    boot_failed = true;
                }
            }

            if heap_guard.recover_and_should_terminate(&mut runtime) {
                ctrl.terminate_now();
            }
            sup.telemetry_meta.ingest_from_state(
                &spec.wid,
                &sup.telemetry,
                &mut state_rc.borrow_mut(),
            );

            if boot_failed {
                if profiler_running {
                    if let Some(p_json) = stop_worker_v8_profiler(&mut runtime) {
                        if let Ok(mut h) = HARVESTED_WORKER_PROFILES.lock() {
                            if h.len() < MAX_HARVESTED_PROFILES {
                                h.push(p_json);
                            }
                        }
                    }
                    profiler_running = false;
                    dec_active_profiled_workers();
                }
                let _ = profiler_running;
                if !ctrl.terminated.load(Ordering::SeqCst) && send_bootstrap_error(&ctrl, &evt_tx) {
                    parent_waker();
                }
                sup.notify_isolate_hook(&spec.wid, None);
                ctrl.worker_busy.store(false, Ordering::SeqCst);
                sup.parent_notify.notify_one();
                return;
            }

            let mut pending_cdp_evals: Vec<PendingCdpEval> = Vec::new();
            let mut notified: Pin<Box<tokio::sync::futures::Notified<'_>>> =
                Box::pin(worker_notify.notified());
            let mut worker_native_timer: crate::runtime::NativeTimerSlot = None;

            std::future::poll_fn(|cx| loop {
                if ctrl.terminated.load(Ordering::SeqCst) || ctrl.closing.load(Ordering::SeqCst) {
                    return Poll::Ready(());
                }

                while matches!(notified.as_mut().poll(cx), Poll::Ready(())) {
                    notified.set(worker_notify.notified());
                }
                if let Some((_, ref mut sleep)) = worker_native_timer {
                    if sleep.as_mut().poll(cx).is_ready() {
                        worker_native_timer = None;
                    }
                }

                let mut did_inbound = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if !matches!(cmd, WorkerInboundCmd::Terminate) {
                        let cmd_bytes = cmd.approx_bytes();
                        ctrl.worker_busy.store(true, Ordering::SeqCst);
                        ctrl.pending_cmds.fetch_sub(1, Ordering::SeqCst);
                        diting_webidl::worker_bridge::release_bytes(&ctrl.inbound_bytes, cmd_bytes);
                    }
                    match cmd {
                        WorkerInboundCmd::Terminate => {
                            return Poll::Ready(());
                        }
                        WorkerInboundCmd::PostMessage(payload) => {
                            if ctrl.terminated.load(Ordering::SeqCst)
                                || ctrl.closing.load(Ordering::SeqCst)
                            {
                                return Poll::Ready(());
                            }
                            did_inbound = true;
                            active_js.store(true, Ordering::SeqCst);
                            runtime.with_scope(|scope| {
                                dispatch_dedicated_worker_inbound_message(scope, payload);
                            });
                            active_js.store(false, Ordering::SeqCst);
                            if cdp_terminated.swap(false, Ordering::SeqCst) {
                                runtime.revive();
                            }
                        }
                        WorkerInboundCmd::CdpEval {
                            expr,
                            is_call,
                            args_json,
                            await_promise,
                            reply,
                        } => {
                            did_inbound = true;
                            active_js.store(true, Ordering::SeqCst);
                            let eval_res = runtime.with_scope(|scope| {
                                start_dedicated_worker_cdp_eval(
                                    scope,
                                    &expr,
                                    is_call,
                                    &args_json,
                                    await_promise,
                                )
                            });
                            active_js.store(false, Ordering::SeqCst);
                            if cdp_terminated.swap(false, Ordering::SeqCst) {
                                runtime.revive();
                            }
                            match eval_res {
                                Ok(Ok(json_str)) => reply(Ok(json_str)),
                                Ok(Err(promise)) => {
                                    pending_cdp_evals.push(PendingCdpEval {
                                        promise,
                                        reply: Some(reply),
                                    });
                                }
                                Err(err_msg) => reply(Err(err_msg)),
                            }
                        }
                        WorkerInboundCmd::UpdateEnv {
                            navigator_lang,
                            timezone,
                            locale,
                        } => {
                            apply_env_overrides(
                                &mut runtime,
                                navigator_lang.as_deref(),
                                timezone.as_deref(),
                                locale.as_deref(),
                            );
                        }
                        WorkerInboundCmd::SetCpuProfiler {
                            active,
                            harvest_reply,
                        } => {
                            if active {
                                if !profiler_running && start_worker_v8_profiler(&mut runtime) {
                                    profiler_running = true;
                                    ACTIVE_PROFILED_WORKERS.fetch_add(1, Ordering::SeqCst);
                                }
                                if let Some(reply) = harvest_reply {
                                    reply(None);
                                }
                            } else {
                                let out = if profiler_running {
                                    let res = stop_worker_v8_profiler(&mut runtime);
                                    profiler_running = false;
                                    dec_active_profiled_workers();
                                    res
                                } else {
                                    None
                                };
                                match harvest_reply {
                                    Some(reply) => reply(out),
                                    None => {
                                        if let Some(p_json) = out {
                                            if let Ok(mut h) = HARVESTED_WORKER_PROFILES.lock() {
                                                if h.len() < MAX_HARVESTED_PROFILES {
                                                    h.push(p_json);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if ctrl.terminated.load(Ordering::SeqCst) || ctrl.closing.load(Ordering::SeqCst) {
                    return Poll::Ready(());
                }
                if heap_guard.recover_and_should_terminate(&mut runtime) {
                    ctrl.terminate_now();
                    return Poll::Ready(());
                }

                active_js.store(true, Ordering::SeqCst);
                let bridged = runtime.with_scope(poll_realm_worker_bridges);
                let poll_res = runtime.poll_event_loop(cx);
                if state_rc.borrow().csp.borrow().has_pending_violations() {
                    runtime.with_scope(flush_worker_csp_violations);
                }
                active_js.store(false, Ordering::SeqCst);

                if cdp_terminated.swap(false, Ordering::SeqCst) {
                    runtime.revive();
                    stale_term.store(false, Ordering::SeqCst);
                }

                check_pending_cdp_evals(&mut runtime, &mut pending_cdp_evals);
                sup.telemetry_meta.ingest_from_state(
                    &spec.wid,
                    &sup.telemetry,
                    &mut state_rc.borrow_mut(),
                );

                if ctrl.terminated.load(Ordering::SeqCst) || ctrl.closing.load(Ordering::SeqCst) {
                    return Poll::Ready(());
                }

                match poll_res {
                    Err(LoopError::Terminated) => {
                        if ctrl.terminated.load(Ordering::SeqCst)
                            || heap_guard.recover_and_should_terminate(&mut runtime)
                        {
                            ctrl.terminate_now();
                            return Poll::Ready(());
                        }
                        runtime.revive();
                        stale_term.store(false, Ordering::SeqCst);
                    }
                    Err(_) => {}
                    Ok(activity) => {
                        let next_timer_ms = runtime.next_native_timer_delay_ms();
                        if did_inbound
                            || bridged > 0
                            || activity.delivered
                            || crate::runtime::arm_native_timer_slot(
                                &mut worker_native_timer,
                                next_timer_ms,
                                cx,
                            )
                        {
                            continue;
                        }
                        let quiescent = pending_cdp_evals.is_empty()
                            && ((activity.idle() && next_timer_ms.is_none())
                                || is_worker_turn_quiescent(&mut runtime));
                        if quiescent {
                            let was_busy = ctrl.worker_busy.swap(false, Ordering::SeqCst);
                            if was_busy {
                                sup.parent_notify.notify_one();
                            }
                        } else {
                            ctrl.worker_busy.store(true, Ordering::SeqCst);
                        }
                    }
                }

                return Poll::Pending;
            })
            .await;

            sup.notify_isolate_hook(&spec.wid, None);
            if let Ok(mut g) = isolate_slot.lock() {
                *g = None;
            }
            for mut item in pending_cdp_evals.drain(..) {
                if let Some(reply) = item.reply.take() {
                    reply(Err("Worker terminated".to_string()));
                }
            }
            runtime.revive();
            runtime.with_scope(close_dedicated_worker_scope_ports_and_children);
            if !ctrl.terminated.load(Ordering::SeqCst) && ctrl.closing.load(Ordering::SeqCst) {
                sup.telemetry_meta
                    .push_cdp_worker_destroyed(&sup.telemetry, &spec.wid);
            }
            drop(pending_cdp_evals);
            if profiler_running {
                if let Some(p_json) = stop_worker_v8_profiler(&mut runtime) {
                    if let Ok(mut h) = HARVESTED_WORKER_PROFILES.lock() {
                        if h.len() < MAX_HARVESTED_PROFILES {
                            h.push(p_json);
                        }
                    }
                }
                dec_active_profiled_workers();
            }
            sup.telemetry_meta.ingest_from_state(
                &spec.wid,
                &sup.telemetry,
                &mut state_rc.borrow_mut(),
            );
            drop(runtime);
            ctrl.worker_busy.store(false, Ordering::SeqCst);
            ctrl.pending_cmds.store(0, Ordering::SeqCst);
            sup.parent_notify.notify_one();
        }),
    );
    // Avoid blocking the worker thread's exit budget on stray blocking tasks.
    rt.shutdown_background();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker_telemetry::{MAX_WORKER_CONSOLE_CALLS, MAX_WORKER_RESPONSE_BODY_BYTES};

    #[test]
    fn round54_worker_telemetry_caps_console_events_and_body_bytes() {
        let mut inner = WorkerTelemetryInner::default();
        for i in 0..(MAX_WORKER_CONSOLE_CALLS + 100) {
            inner.push_console_call("log".into(), format!("c{i}"), String::new());
        }
        assert_eq!(inner.console_calls.len(), MAX_WORKER_CONSOLE_CALLS);
        assert_eq!(
            inner.console_calls.last().unwrap().1,
            format!("c{}", MAX_WORKER_CONSOLE_CALLS + 99)
        );

        // Single body > 8 MiB is skipped; 2 × 5 MiB evicts the oldest so total stays <= 8 MiB.
        inner.insert_response_body(
            "too-big".into(),
            StoredNetworkResponseBody {
                body: "x".repeat(MAX_WORKER_RESPONSE_BODY_BYTES + 1),
                base64_encoded: false,
            },
        );
        assert!(!inner.response_bodies.contains_key("too-big"));

        let five_mb = "a".repeat(5 * 1024 * 1024);
        inner.insert_response_body(
            "b1".into(),
            StoredNetworkResponseBody {
                body: five_mb.clone(),
                base64_encoded: false,
            },
        );
        inner.insert_response_body(
            "b2".into(),
            StoredNetworkResponseBody {
                body: five_mb,
                base64_encoded: false,
            },
        );
        assert!(!inner.response_bodies.contains_key("b1"));
        assert!(inner.response_bodies.contains_key("b2"));
        assert!(inner.response_body_bytes <= MAX_WORKER_RESPONSE_BODY_BYTES);
    }
}
