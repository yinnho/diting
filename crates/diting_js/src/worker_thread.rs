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
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::task::Poll;
use std::time::{Duration, Instant};

use diting_net::{CallbackRegistry, CookieJar, HttpClient};
use diting_runtime::vm::{LoopError, Vm};
use diting_webidl::webidl::worker_runtime::{
    WorkerGlobalInit, close_dedicated_worker_scope_ports_and_children,
    dispatch_dedicated_worker_inbound_message, dispatch_shared_worker_connect_port,
    dress_dedicated_worker_global_scope, eval_dedicated_classic_top_level,
    flush_worker_csp_violations, poll_realm_worker_bridges, report_dedicated_worker_exception,
    start_dedicated_worker_cdp_eval,
};
use diting_webidl::worker_bridge::{
    RealmBridgeState, RealmWaker, SharedOriginContext, ThreadedWorkerControl, WorkerHost,
    WorkerHostSlot, WorkerInboundCmd, WorkerOutboundEvent, WorkerSpawnSpec,
};
use v8::IsolateHandle;

use crate::module_loader::{DitingModuleLoader, WorkerModuleConfig};
use crate::ops::{
    FetchSettlements, InterceptedRequest, JsNetworkEvent, JsState, StoredNetworkResponseBody,
    our_decls,
};
use crate::runtime::{
    ISOLATE_CONSTRUCT_LOCK, SerializedDropRuntime, StaleTerminationFlag, install_worker_heap_guard,
    snapshot_bytes,
};
use crate::worker_fetch::{
    build_sync_import_fetcher, resolve_top_level_worker_script_ex, send_worker_top_script_timing,
};
use crate::worker_shared::{
    PendingCdpEval, apply_env_overrides, check_pending_cdp_evals,
    clone_standalone_supervisor_for_shared_worker, compute_worker_coi,
    on_shared_worker_boot_result, on_shared_worker_exit, poll_shared_worker_grace,
};
use crate::worker_telemetry::{
    ACTIVE_PROFILED_WORKERS, LIVE_SUPERVISORS, WORKER_CPU_PROFILER_ACTIVE, WorkerTelemetryInner,
    WorkerTelemetrySink, dec_active_profiled_workers, record_harvested_worker_profile,
    start_worker_v8_profiler, stop_worker_v8_profiler,
};
pub use crate::worker_telemetry::{
    set_worker_cpu_profiler_active, stop_and_harvest_worker_cpu_profiles,
};

// WPT `hr-time/clamped-time-origin.html` spawns 99 sequential Dedicated Workers
// without terminating them; 128 per page / 256 globally keeps WPT green while
// preventing single-page and multi-tab worker fork bombs.
const MAX_LIVE_WORKERS_PER_PAGE: usize = 128;
const MAX_GLOBAL_LIVE_WORKERS: usize = 256;
const MAX_WORKER_NESTING_DEPTH: u32 = 8;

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

struct ManagedWorkerEntry {
    ctrl: Arc<ThreadedWorkerControl>,
    join: Option<std::thread::JoinHandle<()>>,
}

pub(crate) struct JsWorkerSupervisor {
    origin_ctx: SharedOriginContext,
    pub(crate) parent_notify: Arc<tokio::sync::Notify>,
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

    pub(crate) fn broadcast_cpu_profiler(&self, active: bool) {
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

    pub(crate) fn request_cpu_profiler_harvest(
        &self,
    ) -> Vec<tokio::sync::oneshot::Receiver<Option<String>>> {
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
            if let Some(mut entry) = g.remove(&wid)
                && let Some(j) = entry.join.take()
            {
                let _ = j.join();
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

    pub(crate) fn push_nested_csp_violations(
        &self,
        parent_wid: &str,
        violations: Vec<crate::security::QueuedCspViolation>,
    ) {
        if violations.is_empty() {
            return;
        }
        if let Ok(mut t) = self.telemetry.lock() {
            let q = t
                .nested_csp_violations
                .entry(parent_wid.to_string())
                .or_default();
            for v in violations {
                if q.len() < 256 {
                    q.push(v);
                }
            }
        }
    }

    pub(crate) fn drain_nested_csp_violations(
        &self,
        wid: &str,
    ) -> Vec<crate::security::QueuedCspViolation> {
        self.telemetry
            .lock()
            .ok()
            .and_then(|mut t| t.nested_csp_violations.remove(wid))
            .unwrap_or_default()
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
            if let Ok(g) = term_slot.lock()
                && let Some(ref h) = *g
            {
                h.terminate_execution();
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

        let is_shared = spec.is_shared;
        let global_slot = if is_shared {
            GlobalWorkerSlotGuard::try_acquire().ok_or_else(|| {
                format!(
                    "Maximum global live dedicated workers ({MAX_GLOBAL_LIVE_WORKERS}) exceeded"
                )
            })?
        } else {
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
                if let Some(mut e) = g.remove(&k)
                    && let Some(j) = e.join.take()
                {
                    let _ = j.join();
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

        let creator_csp_sup = Arc::new(self.clone());
        let sup_handle = if is_shared {
            clone_standalone_supervisor_for_shared_worker(self)
        } else {
            Arc::clone(&creator_csp_sup)
        };
        let thread_ctrl = ctrl.clone();
        let thread_name = format!("diting-worker-{wid}");
        let join = match std::thread::Builder::new()
            .name(thread_name)
            .stack_size(worker_thread_stack_bytes())
            .spawn(move || {
                let _global_slot = global_slot;
                run_dedicated_worker_thread(
                    sup_handle,
                    creator_csp_sup,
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
                if !is_shared && let Ok(mut g) = self.workers.lock() {
                    g.remove(&wid);
                }
                return Err(format!("Failed to spawn dedicated worker OS thread: {e}"));
            }
        };

        if is_shared {
            drop(join);
            return Ok(ctrl);
        }

        let mut registered = false;
        if let Ok(mut g) = self.workers.lock()
            && !self.shutting_down.load(Ordering::SeqCst)
            && let Some(entry) = g.get_mut(&wid)
        {
            entry.join = Some(join);
            registered = true;
        }
        if !registered {
            ctrl.terminate_now();
            return Err("Runtime is shutting down".to_string());
        }
        Ok(ctrl)
    }
}

fn is_worker_turn_quiescent(vm: &mut Vm) -> bool {
    if vm.has_pending_module_evaluation() || vm.has_pending_dynamic_imports() {
        return false;
    }
    vm.settle_quiet(50)
}

#[optimize(size)]
#[allow(clippy::too_many_arguments)]
fn run_dedicated_worker_thread(
    sup: Arc<JsWorkerSupervisorHandle>,
    creator_csp_sup: Arc<JsWorkerSupervisorHandle>,
    mut spec: WorkerSpawnSpec,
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
            let mut top_timing = None;
            let top_script_opt = tokio::select! {
                res = resolve_top_level_worker_script_ex(
                    &sup,
                    &env,
                    &spec,
                    worker_seq_base,
                    &local_net_seq,
                    Some(&mut top_timing),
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
                    on_shared_worker_boot_result(&sup, &spec, false);
                    if !ctrl.terminated.load(Ordering::SeqCst) {
                        if let Some(timing) = top_timing.take() {
                            send_worker_top_script_timing(
                                &ctrl,
                                &evt_tx,
                                &sup,
                                spec.parent_waker.as_ref(),
                                timing,
                            );
                        }
                        if send_bootstrap_error(&ctrl, &evt_tx)
                            && let Some(ref w) = spec.parent_waker
                        {
                            w();
                        }
                    }
                    ctrl.worker_busy.store(false, Ordering::SeqCst);
                    sup.parent_notify.notify_one();
                    return;
                }
            };

            if ctrl.terminated.load(Ordering::SeqCst) {
                on_shared_worker_boot_result(&sup, &spec, false);
                ctrl.worker_busy.store(false, Ordering::SeqCst);
                sup.parent_notify.notify_one();
                return;
            }
            if !spec.is_shared
                && let Some(timing) = top_script.timing.clone().or(top_timing)
            {
                send_worker_top_script_timing(
                    &ctrl,
                    &evt_tx,
                    &sup,
                    spec.parent_waker.as_ref(),
                    timing,
                );
            }

            let mut vm = {
                let _guard = ISOLATE_CONSTRUCT_LOCK
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                crate::runtime::ensure_embedder_initialized();
                match Vm::from_snapshot(snapshot_bytes()) {
                    Ok(v) => v,
                    Err(_) => {
                        on_shared_worker_boot_result(&sup, &spec, false);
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
            if let Some(ref rp) = top_script.resp_referrer_policy {
                js_state.document.set_referrer_policy(rp);
            }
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
            {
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
                let sup_for_csp = creator_csp_sup.clone();
                let parent_wid_for_csp = spec.parent_wid.clone();
                let direct_waker_for_csp = spec.parent_waker.clone();
                let report_creator_violations: Arc<
                    dyn Fn(Vec<crate::security::QueuedCspViolation>) + Send + Sync,
                > = Arc::new(move |vs| {
                    if let Some(ref pwid) = parent_wid_for_csp {
                        sup_for_csp.push_nested_csp_violations(pwid, vs);
                    } else {
                        sup_for_csp.push_creator_csp_violations(vs);
                    }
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
                let credentials = if spec.is_module {
                    spec.credentials.clone()
                } else {
                    "same-origin".to_string()
                };
                module_loader.set_worker_module_config(WorkerModuleConfig {
                    initial_graph: spec.is_module,
                    creator_url: spec.parent_href.clone(),
                    creator_referrer: spec.creator_referrer.clone(),
                    creator_origin,
                    creator_csp,
                    report_creator_violations,
                    credentials,
                    referrer_policy: top_script.resp_referrer_policy.clone().unwrap_or_default(),
                    creator_referrer_policy: spec.creator_referrer_policy.clone(),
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
                crate::worker_telemetry::strip_insecure_worker_crypto_surface(&mut vm);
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
            state_rc.borrow().document.set_url(&effective_url);
            let (resp_csp, resp_csp_ro, resp_ep, resp_rt) =
                crate::worker_telemetry::resolve_effective_worker_csp(
                    &effective_url,
                    &top_script.resp_csp,
                    &top_script.resp_csp_report_only,
                    &top_script.resp_reporting_endpoints,
                    &top_script.resp_report_to,
                    &spec,
                );
            let worker_coi = compute_worker_coi(
                spec.parent_coi,
                &effective_url,
                top_script.resp_coep.as_deref(),
            );
            runtime.with_scope(|scope| {
                dress_dedicated_worker_global_scope(
                    scope,
                    WorkerGlobalInit {
                        wid: spec.wid.clone(),
                        effective_url: effective_url.clone(),
                        name: spec.name.clone(),
                        is_module: spec.is_module,
                        is_shared: spec.is_shared,
                        shared_key: spec.shared_key.clone(),
                        caller_origin: spec.caller_origin.clone(),
                        partition_key: spec.partition_key.clone(),
                        parent_time_origin: spec.parent_time_origin,
                        parent_is_secure_context: spec.parent_is_secure_context,
                        cross_origin_isolated: worker_coi,
                        navigator: spec.navigator.clone(),
                        resp_csp,
                        resp_csp_report_only: resp_csp_ro,
                        resp_reporting_endpoints: resp_ep,
                        resp_report_to: resp_rt,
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
                        let mut eval_fut = std::pin::pin!(runtime.mod_evaluate(mod_id));
                        let mut mod_native_timer: crate::runtime::NativeTimerSlot = None;
                        let mod_outcome = std::future::poll_fn(|cx| {
                            if ctrl.terminated.load(Ordering::SeqCst) {
                                return Poll::Ready(Ok(()));
                            }
                            if let Some((_, ref mut sleep)) = mod_native_timer
                                && sleep.as_mut().poll(cx).is_ready()
                            {
                                mod_native_timer = None;
                            }
                            let _ = runtime.with_scope(poll_realm_worker_bridges);
                            let _ = runtime.poll_event_loop(cx);
                            for v in sup.drain_nested_csp_violations(&spec.wid) {
                                state_rc.borrow().csp.borrow_mut().push_violation(v);
                            }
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
                            // `mod_evaluate` already reported any uncaught JS exception
                            // via `report_module_uncaught_error` (`diting#g:reportUncaughtError`),
                            // so drain the stored handle without reporting a second time.
                            let _ = runtime.take_module_evaluation_exception(mod_id);
                            if let Err(err) = mod_outcome
                                && !matches!(
                                    err,
                                    diting_runtime::ModuleEvalError::Threw(_)
                                        | diting_runtime::ModuleEvalError::Terminated
                                )
                            {
                                let err_msg = err.to_string();
                                runtime.with_scope(|scope| {
                                    let global = scope.get_current_context().global(scope);
                                    if let Some(ms) = v8::String::new(scope, &err_msg) {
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
                if state_rc.borrow().csp.borrow().has_pending_violations() {
                    runtime.with_scope(flush_worker_csp_violations);
                }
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
                on_shared_worker_boot_result(&sup, &spec, false);
                on_shared_worker_exit(&sup, &spec);
                if profiler_running {
                    if let Some(p_json) = stop_worker_v8_profiler(&mut runtime) {
                        record_harvested_worker_profile(p_json);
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
            on_shared_worker_boot_result(&sup, &spec, true);
            if let Some(init_port) = spec.initial_connect_port.take()
                && !ctrl.terminated.load(Ordering::SeqCst)
                && !ctrl.closing.load(Ordering::SeqCst)
            {
                active_js.store(true, Ordering::SeqCst);
                runtime.with_scope(|scope| {
                    dispatch_shared_worker_connect_port(scope, init_port);
                });
                active_js.store(false, Ordering::SeqCst);
                if cdp_terminated.swap(false, Ordering::SeqCst) {
                    runtime.revive();
                }
            }

            let mut pending_cdp_evals: Vec<PendingCdpEval> = Vec::new();
            let mut notified = std::pin::pin!(worker_notify.notified());
            let mut worker_native_timer: crate::runtime::NativeTimerSlot = None;
            let mut shared_grace_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;

            std::future::poll_fn(|cx| {
                loop {
                    if ctrl.terminated.load(Ordering::SeqCst) || ctrl.closing.load(Ordering::SeqCst)
                    {
                        return Poll::Ready(());
                    }
                    if spec.is_shared
                        && poll_shared_worker_grace(&spec, &mut shared_grace_sleep, cx)
                    {
                        return Poll::Ready(());
                    }

                    while matches!(notified.as_mut().poll(cx), Poll::Ready(())) {
                        notified.set(worker_notify.notified());
                    }
                    if let Some((_, ref mut sleep)) = worker_native_timer
                        && sleep.as_mut().poll(cx).is_ready()
                    {
                        worker_native_timer = None;
                    }

                    let mut did_inbound = false;
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        if !matches!(cmd, WorkerInboundCmd::Terminate) {
                            let cmd_bytes = cmd.approx_bytes();
                            ctrl.worker_busy.store(true, Ordering::SeqCst);
                            ctrl.pending_cmds.fetch_sub(1, Ordering::SeqCst);
                            diting_webidl::worker_bridge::release_bytes(
                                &ctrl.inbound_bytes,
                                cmd_bytes,
                            );
                        }
                        match cmd {
                            WorkerInboundCmd::Terminate => {
                                return Poll::Ready(());
                            }
                            WorkerInboundCmd::ConnectPort(ep) => {
                                if ctrl.terminated.load(Ordering::SeqCst)
                                    || ctrl.closing.load(Ordering::SeqCst)
                                {
                                    ep.send_close();
                                    return Poll::Ready(());
                                }
                                did_inbound = true;
                                active_js.store(true, Ordering::SeqCst);
                                runtime.with_scope(|scope| {
                                    dispatch_shared_worker_connect_port(scope, ep);
                                });
                                active_js.store(false, Ordering::SeqCst);
                                if cdp_terminated.swap(false, Ordering::SeqCst) {
                                    runtime.revive();
                                }
                            }
                            WorkerInboundCmd::ClientDisconnected => {
                                did_inbound = true;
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
                                                record_harvested_worker_profile(p_json);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if ctrl.terminated.load(Ordering::SeqCst) || ctrl.closing.load(Ordering::SeqCst)
                    {
                        return Poll::Ready(());
                    }
                    if heap_guard.recover_and_should_terminate(&mut runtime) {
                        ctrl.terminate_now();
                        return Poll::Ready(());
                    }

                    active_js.store(true, Ordering::SeqCst);
                    let bridged = runtime.with_scope(poll_realm_worker_bridges);
                    let poll_res = runtime.poll_event_loop(cx);
                    for v in sup.drain_nested_csp_violations(&spec.wid) {
                        state_rc.borrow().csp.borrow_mut().push_violation(v);
                    }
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

                    if ctrl.terminated.load(Ordering::SeqCst) || ctrl.closing.load(Ordering::SeqCst)
                    {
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
                }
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
            sup.origin_ctx()
                .blobs
                .remove_by_owner(&format!("worker:{}", spec.wid));
            if !ctrl.terminated.load(Ordering::SeqCst) && ctrl.closing.load(Ordering::SeqCst) {
                sup.telemetry_meta
                    .push_cdp_worker_destroyed(&sup.telemetry, &spec.wid);
            }
            drop(pending_cdp_evals);
            if profiler_running {
                if let Some(p_json) = stop_worker_v8_profiler(&mut runtime) {
                    record_harvested_worker_profile(p_json);
                }
                dec_active_profiled_workers();
            }
            sup.telemetry_meta.ingest_from_state(
                &spec.wid,
                &sup.telemetry,
                &mut state_rc.borrow_mut(),
            );
            drop(runtime);
            on_shared_worker_exit(&sup, &spec);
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
