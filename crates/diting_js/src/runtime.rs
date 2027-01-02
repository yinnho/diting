use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use diting_env::env_knobs;

/// Engine-agnostic thread-safe termination handle exported to upper layers
/// (`diting_page`, `diting`, `diting-browser`) without leaking `v8::*` types.
pub use crate::engine::TerminationHandle;
use v8::IsolateHandle;

/// Watchdog-fired bit shared with the sync-XHR op. The op is parked in a
/// channel wait, so it cannot see `is_execution_terminating()` (that flag
/// is only true while V8 is unwinding). The watchdog stores `true` here
/// before `terminate_execution()`.
#[derive(Clone)]
pub(crate) struct StaleTerminationFlag(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

use crate::module_loader::DitingModuleLoader;
use crate::ops::{JsState, our_decls};
use diting_runtime::ModuleId;
use diting_runtime::vm::Vm;

// The V8 termination watchdog family (token, stack-dump sampler, spawn) —
// split from the module root (god-file ratchet). Re-exported so the
// historical `diting_js::runtime::spawn_watchdog` path keeps resolving.
mod drop_serialized;
mod heap_guard;
mod pump;
mod shared_scope;
mod watchdog;

pub use crate::worker_thread::WorkerIsolateHook;
pub(crate) use drop_serialized::{ISOLATE_CONSTRUCT_LOCK, SerializedDropRuntime};
use heap_guard::{HeapLimitState, RealmHeapGuard, install_heap_limit_guard_with_cap};
use shared_scope::current_shared_isolate;
pub use shared_scope::{
    SharedIsolateScope, cancel_current_shared_isolate_termination, enter_shared_isolate_scope,
};
pub use watchdog::{
    WatchdogToken, is_zombie_realm, is_zombie_thread, set_zombie_realm_for_test,
    set_zombie_thread_for_test, spawn_watchdog,
};

// Native V8 remote-object inspection, serialization, and eval/call helpers.
mod remote_inspect;
// Expression evaluation and the V8-value-to-JSON conversion.
mod dom_sweep;
mod eval;
pub use eval::{RuntimeReadiness, SettleTimerProbe};

pub(crate) type NativeTimerSlot =
    Option<(tokio::time::Instant, std::pin::Pin<Box<tokio::time::Sleep>>)>;

/// Arm or reset a single reusable Tokio `Sleep` slot for the realm's earliest
/// native timer deadline (`next_ms`). Returns `true` when the caller should
/// immediately run another pass (ready macrotask / due timer).
pub(crate) fn arm_native_timer_slot(
    slot: &mut NativeTimerSlot,
    next_ms: Option<u64>,
    cx: &mut std::task::Context<'_>,
) -> bool {
    use std::future::Future;
    let Some(ms) = next_ms else {
        *slot = None;
        return false;
    };
    if ms == 0 {
        *slot = None;
        return true;
    }
    let target = tokio::time::Instant::now() + std::time::Duration::from_millis(ms.min(86_400_000));
    match slot.as_mut() {
        Some((armed_at, sleep)) => {
            if target < *armed_at
                || target.saturating_duration_since(*armed_at) > std::time::Duration::from_millis(5)
            {
                *armed_at = target;
                sleep.as_mut().reset(target);
            }
        }
        None => {
            *slot = Some((target, Box::pin(tokio::time::sleep_until(target))));
        }
    }
    if let Some((_, sleep)) = slot
        && sleep.as_mut().poll(cx).is_ready()
    {
        *slot = None;
        return true;
    }
    false
}

// The Chrome RemoteObject wire shapes (number spelling, info_from_json/meta
// constructors) — split from the module root (god-file ratchet).
mod remote_eval;
mod remote_object;
pub use remote_eval::{
    BAD_CALL_ARGUMENT, DEFAULT_AWAIT_BUDGET_MS, EvalInput, EvalOutcome, ExceptionInfo,
    NOT_A_FUNCTION, ObjectIdState,
};
pub use remote_object::{RemoteObjectInfo, StackFrame};

// The host→realm wiring setters/drain family — split from the module root
// (god-file ratchet). wiring stays free of script execution.
mod wiring;
mod wiring_nav;
pub use wiring::MarkdownStyle;
// Navigator persona writes enter V8 (UA, fingerprint seed, language, platform).
mod persona;
// ES module fetch and evaluation. The raw script entry stays in this file.
mod module_eval;
// Native V8 parser subresource boot, CSS bg/font demand loader, rendered text,
// media probes, WAI-ARIA accessibility tree, and session interaction executors.
mod a11y;
mod css_bg_load;
mod iframe_collect;
mod interactive_state;
mod media_probe;
mod native_drag;
mod native_drag_mouse;
mod native_input_ops;
mod native_interact;
mod native_keyboard;
mod native_keyboard_edit;
mod native_keyboard_forms;
mod native_mouse;
mod native_mouse_ev;
mod native_mouse_forms;
mod native_touch_wheel;
mod rendered_text;
mod subresource_boot;
pub use a11y::{AX_NO_DOM_HELPER, AxRequest, AxResponse, AxTarget};
pub use iframe_collect::VisibleIframe;
pub use native_drag::NativeDragKind;
pub use native_input_ops::NativeInputOp;
pub use native_keyboard::{NativeKeyEvent, NativeKeyKind, dom_key_code};
pub use native_mouse::{NativeMouseEvent, NativeMouseKind};
pub use native_touch_wheel::{NativeTouchKind, NativeTouchPoint};

mod snapshot_blob {
    include!(concat!(env!("OUT_DIR"), "/snapshot_blob.rs"));
}
use snapshot_blob::SNAPSHOT;

pub(crate) fn snapshot_bytes() -> &'static [u8] {
    SNAPSHOT
}

pub(crate) fn install_worker_heap_guard(
    vm: &mut Vm,
    op_state: &Rc<RefCell<diting_runtime::state::OpState>>,
    isolate_handle: IsolateHandle,
) -> heap_guard::WorkerHeapGuard {
    heap_guard::WorkerHeapGuard::install(vm, op_state, isolate_handle)
}

pub struct JsRuntime {
    pub(crate) runtime: SerializedDropRuntime,
    op_state: Rc<RefCell<diting_runtime::state::OpState>>,
    state: Rc<RefCell<JsState>>,
    pub(crate) worker_supervisor: std::sync::Arc<crate::worker_thread::JsWorkerSupervisorHandle>,
    pub(crate) bridge_waker_notify: std::sync::Arc<tokio::sync::Notify>,
    object_store: HashMap<String, String>,
    object_store_fifo: std::collections::VecDeque<String>,
    object_counter: u64,
    /// Which realm this runtime is, as its object ids say — see
    /// [`ObjectIdState::Gone`].
    realm: u64,
    /// Thread-safe handle to this runtime's V8 isolate, captured at
    /// construction. Lets a watchdog be armed from `&self` (the CDP dispatcher
    /// only holds `&Page` on the hot path) and is stable for the isolate's life.
    isolate_handle: IsolateHandle,
    /// Set by the near-heap-limit callback when it had to terminate a script.
    /// The next V8 entry point recovers the isolate (cancel termination,
    /// restore the real limit) before running more JS. Shared across sibling
    /// contexts when backed by a `SharedIsolate`.
    heap_limit_state: std::sync::Arc<HeapLimitState>,
    /// Per-realm heap-guard strike counter and unwind handle (also registered
    /// in this realm's `OpState` so the shared near-heap-limit callback blames
    /// the exact allocating context).
    realm_heap_guard: RealmHeapGuard,
    /// How many times a watchdog had to terminate the isolate. Read before/after
    /// an event-loop pump to detect that a page is storming (a terminated
    /// microtask loop re-queues itself on the next pump, so pumping it again
    /// just re-feeds the storm).
    watchdog_fired_total: std::cell::Cell<u64>,
    /// Per-task V8 watchdog budget for `run_event_loop_bounded` /
    /// `run_event_loop_until_idle`. Defaults to `Self::PUMP_TASK_WATCHDOG_MS`
    /// (5 minutes for interactive sessions); stateless `/fetch` lowers it
    /// (e.g. 8s) so a runaway recursive/allocation loop cannot ignore the
    /// fetch deadline and pin a V8 thread for 5 minutes.
    pump_task_watchdog_ms: std::cell::Cell<u64>,
    /// Per-script synchronous watchdog budget for `execute_script_guarded` and
    /// `execute_classic_script_and_report` (defaults to 5000ms).
    script_timeout_ms: std::cell::Cell<u64>,
    /// When true, watchdog terminations in `execute_script_guarded` /
    /// `execute_classic_script_and_report` return `Err("JS_TIMEOUT: ...")` and
    /// latch `last_script_timed_out` instead of swallowing as `Ok(())`.
    strict_script_timeout: std::cell::Cell<bool>,
    /// Latched when a strict-mode classic/guarded script hits its watchdog.
    last_script_timed_out: std::cell::Cell<bool>,
    /// Optional strict per-isolate V8 heap ceiling (bytes).
    strict_heap_cap_bytes: Option<usize>,
    /// Tracks whether `set_host_wait(true)` is active so `clear_host_wait()`
    /// can reset leaked task-boundary mode after `tokio::select!` cancellation
    /// with zero JS overhead on the common false path.
    host_wait_active: std::cell::Cell<bool>,
    /// #71: when the last #240 stall post-mortem was written, and how many
    /// hits were folded since — the dump is rate-limited per realm.
    stall_log_at: std::cell::Cell<Option<std::time::Instant>>,
    stall_log_folded: std::cell::Cell<u64>,
    /// #66: cumulative wall time actually spent inside `poll_event_loop`
    /// across this realm's life (nanoseconds). Pure execution time — a poll
    /// that finds nothing ready registers the reactor bookkeeping only, so
    /// pages parked waiting on timers barely move it. The idle pump diffs
    /// this over a trailing window to catch burners whose every callback
    /// stays under each watchdog budget (they never fire one, so
    /// `watchdog_fired_total` alone cannot see them).
    v8_active_ns: std::cell::Cell<u64>,
    /// #50: set by the watchdog thread at the moment it calls
    /// `terminate_execution()`. `IsolateHandle::is_execution_terminating()`
    /// only reports an *active* termination (one propagating on the stack);
    /// a fire that lands while the session task is parked leaves the flag
    /// pending and invisible until the next V8 entry — by then it kills the
    /// op-delivery tick and drops the batch. `run_event_loop` consults THIS
    /// flag at every poll boundary and cancels the stale termination. Sync
    /// XHR polls the same flag: it is parked in Rust, so the V8 flag never
    /// flips until the op returns.
    stale_termination: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// #39: set by the `run_event_loop` poll heal whenever it clears a
    /// termination. A terminate_execution unwinds the JS stack without
    /// running finally blocks, so any trampoline bracket open at the fire
    /// leaks — the next loop entry (nothing JS executing then) resets it
    /// via the bootstrap recovery hook.
    termination_unwound: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// #332: set by a WatchdogToken whose cancel ceremony blew
    /// `WATCHDOG_CANCEL_GRACE` (the watchdog thread is wedged inside
    /// terminate_execution, or in its own exit). Flows into every token at
    /// arm time so the orphaned-arm Drop path can report it too; this
    /// struct's Drop reads it to skip the isolate teardown — the wedged
    /// thread holds the rusty_v8 handle mutex that
    /// `IsolateHandle::dispose()` would block on forever.
    watchdog_wedge: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Per-module evaluation outcome cache (upstream 4f6d256): browsers
    /// evaluate a module script exactly once per document. Our module map
    /// treats a second mod_evaluate of the same ModuleId like the spec's
    /// module-map no-op instead of panicking, so a page loading the same
    /// module URL twice (duplicate <script type=module src>, or a root
    /// already evaluated earlier as another graph's dependency) stays
    /// legal without this — the cache keeps the outcome readable too.
    module_evaluations: HashMap<ModuleId, Result<(), String>>,
    /// The ES-module loader this runtime was built with, kept so
    /// `set_http_client` can hand it the context client (the Rc also lives
    /// inside the Vm's module map, which gives nothing back).
    module_loader: Rc<DitingModuleLoader>,
    /// Last native (off-V8-heap) byte estimate reported to V8 via
    /// `adjust_external_memory`, so [`Self::sync_external_memory`] reports
    /// exact signed deltas without underflowing V8's external-memory counter.
    external_memory_bytes: std::cell::Cell<u64>,
    /// Already-demanded CSS `background-image` absolute URLs for this realm.
    #[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
    pub(super) css_bg_seen: std::collections::HashSet<String>,
    /// Cached `(dom_epoch, layout_rev)` stamp of the last native style scan
    /// for screenshot CSS resource demand loading, preventing repeated scans
    /// across `screenshot.rs` + `capture_rgba()` and steady-state polls.
    #[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
    pub(super) css_demand_scan_stamp: Option<(u64, u64)>,
    /// Root (`<html>` / `<body>`) `background-image` URL from the last scan.
    pub(super) css_root_bg_url: Option<String>,
    /// Normalized `font-family` names observed in the last scan.
    pub(super) css_used_families: std::collections::HashSet<String>,
    /// Newly discovered unseen bg URLs queued for the JS/SW `fetch` pass.
    pub(super) css_pending_sw_bg_urls: Vec<String>,
    /// Overflow unseen bg URLs queued for the subresource transport pass.
    pub(super) css_pending_subresource_bg_urls: Vec<String>,
}

/// #332 leak-degrade: terminate and bounded-join Dedicated Worker threads up to
/// `150 ms` first, then check whether any watchdog of this realm wedged before
/// `SerializedDropRuntime` drops.
impl Drop for JsRuntime {
    fn drop(&mut self) {
        diting_webidl::webidl::clear_cascade_cache();
        self.worker_supervisor
            .shutdown_all_bounded(std::time::Duration::from_millis(150));
        if self
            .watchdog_wedge
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.runtime.mark_isolate_wedged();
        } else if self.runtime.is_shared_isolate() {
            // Reconcile off-heap memory reported by this realm back to 0 so
            // long-lived shared isolates never accumulate phantom external
            // memory across context churn.
            let tracked = self.external_memory_bytes.replace(0);
            if tracked > 0 && !self.runtime.shared_isolate().borrow().is_wedged() {
                self.runtime.adjust_external_memory(-(tracked as i64));
            }
        }
    }
}

/// Sync callers (tests) have no ambient tokio runtime, but the
/// async op BODIES (op_sleep's Handle::try_current guard, the fetch/ws
/// futures' reactor) need one or they silently no-op. This enters a
/// process-lifetime background runtime; the returned guard must
/// outlive the Vm construction so the first op spawn finds the
/// handle. Delayed tasks keep spawning afterward through the stored
/// `Handle` clone, which stays valid because the runtime never drops.
static BACKGROUND_TOKIO: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();

fn enter_tokio_context() -> Option<tokio::runtime::EnterGuard<'static>> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return None;
    }
    let runtime = BACKGROUND_TOKIO.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("background tokio runtime for V8 platform tasks")
    });
    Some(runtime.enter())
}

/// Default per-isolate V8 heap limits `(initial_bytes, max_bytes)` derived
/// from `DITING_JS_INITIAL_HEAP_MB` / `DITING_JS_HEAP_MB`. Applied via
/// `v8::CreateParams::heap_limits` instead of process-global flags so strict
/// sandbox isolates (e.g. 48 MiB) coexist cleanly with standard 3 GiB isolates.
pub(crate) fn default_js_heap_limits() -> Option<(usize, usize)> {
    let max_bytes = env_knobs::js_heap_mb().saturating_mul(1024 * 1024);
    let mut initial_bytes = env_knobs::js_initial_old_space_mb().saturating_mul(1024 * 1024);
    if max_bytes > 0 && initial_bytes > max_bytes {
        initial_bytes = max_bytes;
    }
    if initial_bytes > 0 || max_bytes > 0 {
        Some((initial_bytes, max_bytes))
    } else {
        None
    }
}

/// V8 flag one-shots that MUST run before the process's first isolate:
/// after V8 initializes, flag writes on frozen flags are a V8_Fatal.
pub(crate) fn v8_flags_before_first_isolate() {
    static V8_STACK_FLAG: std::sync::Once = std::sync::Once::new();
    V8_STACK_FLAG.call_once(|| {
        let kb = env_knobs::js_stack_mb().saturating_sub(2).max(1) * 1024;
        v8::V8::set_flags_from_string("--no-freeze-flags-after-init");
        v8::V8::set_flags_from_string("--js-iterator-sequencing");
        v8::V8::set_flags_from_string("--js-joint-iteration");
        v8::V8::set_flags_from_string(&format!("--stack-size={kb}"));
    });
    static V8_HEAP_FLAG: std::sync::Once = std::sync::Once::new();
    V8_HEAP_FLAG.call_once(|| {
        let (initial_bytes, max_bytes) = default_js_heap_limits().unwrap_or((0, 0));
        diting_runtime::vm::SharedIsolate::set_default_heap_limits(initial_bytes, max_bytes);
        let maglev_count = env_knobs::js_maglev_invocation_count();
        if maglev_count > 0 {
            v8::V8::set_flags_from_string(&format!("--invocation-count-for-maglev={maglev_count}"));
        }
        let max_semi_space_mb = env_knobs::js_max_semi_space_mb();
        if max_semi_space_mb > 0 {
            v8::V8::set_flags_from_string(&format!("--max-semi-space-size={max_semi_space_mb}"));
        }
        v8::V8::set_flags_from_string("--memory-reducer");
        // V8 15.2 isolate-group.cc unconditionally creates a MemoryPool on
        // non-sandbox builds and defaults `memory_pool_share_memory_on_teardown`
        // to true, moving torn-down isolate pages into `shared_pool_` where they
        // stay stranded (~100 MB) when no other isolate exists. Disabling it
        // unmaps pages immediately inside `Isolate::Dispose()`. Also shorten the
        // idle per-isolate pool sweep from 8-16s to 2-4s (never 0: V8 treats 0
        // as disabling the sweep task). Applied before `DITING_V8_FLAGS` so
        // operators can still override either flag explicitly.
        v8::V8::set_flags_from_string("--no-memory-pool-share-memory-on-teardown");
        v8::V8::set_flags_from_string("--memory-pool-timeout=2");
    });
    static V8_EXTRA_FLAG: std::sync::Once = std::sync::Once::new();
    V8_EXTRA_FLAG.call_once(|| {
        let extra = env_knobs::v8_extra_flags();
        if !extra.trim().is_empty() {
            v8::V8::set_flags_from_string(extra.trim());
        }
    });
}

/// Process-wide V8 flags, snapshot external-string table, and native WebIDL
/// embedder registries required before restoring any snapshot-backed isolate.
/// Must be called under `ISOLATE_CONSTRUCT_LOCK`.
pub(crate) fn ensure_embedder_initialized() {
    v8_flags_before_first_isolate();
    diting_runtime::snapshot::ensure_script_consts(&[]);
    diting_webidl::init_runtime();
    diting_webidl::webidl::register_font_metrics_host(diting_webidl::webidl::FontMetricsHost {
        measure: crate::font_metrics::measure_text_host,
    });
    #[cfg(feature = "gpu")]
    diting_webidl::webidl::register_canvas_gpu_host(crate::ops::canvas_gpu_host());
}

impl JsRuntime {
    /// Override the synchronous script watchdog budget (`execute_script_guarded`
    /// and `execute_classic_script_and_report`).
    pub fn set_script_timeout_ms(&self, ms: u64) {
        self.script_timeout_ms.set(ms.clamp(10, 300_000));
    }

    pub fn script_timeout_ms(&self) -> u64 {
        self.script_timeout_ms.get()
    }

    pub fn set_strict_script_timeout(&self, strict: bool) {
        self.strict_script_timeout.set(strict);
    }

    pub fn strict_script_timeout(&self) -> bool {
        self.strict_script_timeout.get()
    }

    pub fn take_script_timed_out(&self) -> bool {
        self.last_script_timed_out.replace(false)
    }

    pub fn strict_heap_cap_bytes(&self) -> Option<usize> {
        self.strict_heap_cap_bytes
    }

    pub(crate) fn on_script_timeout(&self, timeout_ms: u64) -> Result<(), String> {
        if self.strict_script_timeout.get() {
            self.last_script_timed_out.set(true);
            Err(format!(
                "JS_TIMEOUT: script exceeded {}ms limit",
                timeout_ms
            ))
        } else {
            Ok(())
        }
    }

    /// True when this runtime shares its backing V8 Isolate with a
    /// [`SharedIsolateScope`] or sibling contexts.
    pub fn is_shared_isolate(&self) -> bool {
        self.runtime.is_shared_isolate()
    }

    /// #276 idle shrink: flush compiled module source strings, trim idle
    /// fetch/cache buffers, clear stranded `FetchSettlements` when zero fetches
    /// are in flight, and full-GC the realm (delegates to Vm::shrink_heap).
    pub fn shrink_heap(&mut self) {
        self.shrink_heap_with_gc(true);
    }

    /// Same per-realm cache trim as [`Self::shrink_heap`], allowing shared
    /// workers to throttle isolate-wide STW `low_memory_notification()` GC
    /// across sibling contexts while still trimming per-realm Rust caches.
    pub fn shrink_heap_with_gc(&mut self, run_gc: bool) {
        self.module_loader.clear_ready_cache();
        let wedged = self.runtime.shared_isolate().borrow().is_wedged();
        if !wedged {
            let inflight_zero = self.runtime.with_scope(|scope| {
                let global = scope.get_current_context().global(scope);
                let Some(key) = v8::String::new(scope, "__inflightFetches") else {
                    return true;
                };
                global
                    .get(scope, key.into())
                    .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok())
                    .is_none_or(|m| m.size() == 0)
            });
            if inflight_zero
                && let Ok(mut ost) = self.op_state.try_borrow_mut()
                && let Some(table) = ost.try_borrow_mut::<crate::ops::FetchSettlements>()
            {
                table.clear_and_shrink();
            }
        }
        {
            let st = self.state.borrow();
            if st.http_client.is_none() {
                st.http_cache.trim_idle(
                    diting_net::cache_fetch::IDLE_FETCH_CACHE_TOTAL_BYTES,
                    diting_net::cache_fetch::IDLE_FETCH_CACHE_ENTRY_BYTES,
                );
            }
        }
        {
            let mut state = self.state.borrow_mut();
            if !state.cdp_network_enabled {
                crate::ops::trim_js_network_response_bodies(
                    &mut state,
                    crate::ops::NON_CDP_JS_BODY_ENTRY_LIMIT,
                    crate::ops::IDLE_NON_CDP_JS_BODY_TOTAL_BYTE_LIMIT,
                );
            }
        }
        if run_gc && !wedged {
            self.runtime.shrink_heap();
        }
    }

    /// Report a signed external-memory delta (in bytes) directly to this realm's
    /// V8 isolate (`v8::Isolate::adjust_amount_of_external_allocated_memory`).
    pub fn adjust_external_memory(&mut self, delta: i64) -> i64 {
        self.runtime.adjust_external_memory(delta)
    }

    /// Estimate native (off-V8-heap) bytes currently retained by `JsState`:
    /// live DOM nodes, retained network response bodies, external stylesheet
    /// text, and (under `screenshot`) fetched image buffers + canvas bitmaps.
    fn estimate_external_bytes(&self) -> u64 {
        const BYTES_PER_DOM_NODE: u64 = 256;
        let Ok(st) = self.state.try_borrow() else {
            return self.external_memory_bytes.get();
        };
        let mut total: u64 = 0;
        if let Some(dom) = st.dom.as_ref() {
            total = total.saturating_add((dom.len() as u64).saturating_mul(BYTES_PER_DOM_NODE));
        }
        total = total.saturating_add(st.network_response_body_bytes as u64);
        if let Ok(sheets) = st.ext_sheets.try_borrow() {
            for (k, v) in sheets.iter() {
                total = total
                    .saturating_add(k.len() as u64)
                    .saturating_add(v.len() as u64);
            }
        }
        #[cfg(feature = "screenshot")]
        {
            if let Ok(images) = st.image_bytes.try_borrow() {
                for (k, v) in images.iter() {
                    total = total
                        .saturating_add(k.len() as u64)
                        .saturating_add(v.len() as u64);
                }
            }
            if let Ok(canvases) = st.canvas_images.try_borrow() {
                for img in canvases.values() {
                    total = total.saturating_add(img.rgba.len() as u64);
                }
            }
            if let Ok(fonts) = st.web_fonts.try_borrow() {
                total = total.saturating_add(fonts.decoded_total_bytes() as u64);
            }
        }
        total
    }

    /// Reconcile native memory held in `JsState` (DOM, network response bodies,
    /// stylesheets, images, canvas bitmaps) with V8's external-memory counter so
    /// V8's GC accounts for off-heap pressure when scheduling major collections.
    pub fn sync_external_memory(&mut self) {
        // Clamp well below V8's 32 GiB `external_memory_max_reasonable_size`
        // CHECK so a single delta can never abort the isolate.
        const MAX_TRACKED_BYTES: u64 = 16 * 1024 * 1024 * 1024;
        let current = self.estimate_external_bytes().min(MAX_TRACKED_BYTES);
        let prev = self.external_memory_bytes.get();
        let delta = current as i64 - prev as i64;
        if delta != 0 {
            self.external_memory_bytes.set(current);
            self.runtime.adjust_external_memory(delta);
        }
    }

    /// Mark the main realm cross-origin-isolated (`COOP: same-origin` +
    /// `COEP: require-corp|credentialless` in a secure context): sets
    /// `globalThis.crossOriginIsolated = true` and restores the stashed
    /// `SharedArrayBuffer` constructor onto `globalThis`.
    pub fn enable_cross_origin_isolated(&mut self) {
        let _ = self.execute_script(
            "<coi>",
            "Object.defineProperty(globalThis,'crossOriginIsolated',{get:function crossOriginIsolated(){if(this!==undefined&&this!==null&&this!==globalThis&&!(this instanceof Window))throw new TypeError('Illegal invocation');return true;},set:undefined,enumerable:true,configurable:true});",
        );
        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            if let Some(sab) = diting_webidl::global_priv_get(scope, global, b"diting#g:origSAB")
                && let Some(k) = v8::String::new(scope, "SharedArrayBuffer")
            {
                let _ = global.define_own_property(
                    scope,
                    k.into(),
                    sab,
                    v8::PropertyAttribute::DONT_ENUM,
                );
            }
        });
    }

    pub fn new() -> Self {
        Self::with_base_url("about:blank")
    }

    pub fn with_base_url(base_url: &str) -> Self {
        Self::with_base_url_and_proxy(base_url, None)
    }

    /// Construct a runtime whose ES-module loader routes dynamic imports
    /// through `proxy_url` (#139).
    pub fn with_base_url_and_proxy(base_url: &str, proxy_url: Option<String>) -> Self {
        Self::with_base_url_proxy_and_origin_ctx(
            base_url,
            proxy_url,
            diting_webidl::worker_bridge::SharedOriginContext::new(),
        )
    }

    /// Construct a runtime bound to a BrowserContext-scoped [`SharedOriginContext`]
    /// so sibling pages, popups, and workers share `SharedBlobRegistry`,
    /// `SharedBroadcastBus`, `SharedOpfsStore`, Web Locks, and `SharedWorker` state.
    pub fn with_base_url_proxy_and_origin_ctx(
        base_url: &str,
        proxy_url: Option<String>,
        origin_ctx: diting_webidl::worker_bridge::SharedOriginContext,
    ) -> Self {
        Self::build_runtime(base_url, proxy_url, origin_ctx, None)
    }

    /// Construct a dedicated standalone (non-pooled) runtime with a strict
    /// per-isolate V8 heap ceiling (in bytes).
    pub fn with_strict_heap_cap(base_url: &str, strict_heap_cap_bytes: usize) -> Self {
        Self::build_runtime(
            base_url,
            None,
            diting_webidl::worker_bridge::SharedOriginContext::new(),
            Some(strict_heap_cap_bytes),
        )
    }

    /// Construct a dedicated standalone (non-pooled) runtime bound to `origin_ctx`
    /// with a strict per-isolate V8 heap ceiling (in bytes).
    pub fn with_base_url_proxy_origin_and_strict_heap_cap(
        base_url: &str,
        proxy_url: Option<String>,
        origin_ctx: diting_webidl::worker_bridge::SharedOriginContext,
        strict_heap_cap_bytes: usize,
    ) -> Self {
        Self::build_runtime(base_url, proxy_url, origin_ctx, Some(strict_heap_cap_bytes))
    }

    fn build_runtime(
        base_url: &str,
        proxy_url: Option<String>,
        origin_ctx: diting_webidl::worker_bridge::SharedOriginContext,
        strict_heap_cap_bytes: Option<usize>,
    ) -> Self {
        let state = Rc::new(RefCell::new(JsState::new()));
        let state_clone = state.clone();
        let import_map = state.borrow().import_map.clone();
        let bridge_waker_notify = std::sync::Arc::new(tokio::sync::Notify::new());
        let worker_supervisor = crate::worker_thread::JsWorkerSupervisor::new_shared(
            origin_ctx.clone(),
            bridge_waker_notify.clone(),
            proxy_url.clone(),
        );

        let module_loader = Rc::new(DitingModuleLoader::with_proxy_and_import_map(
            base_url,
            proxy_url,
            import_map.clone(),
            origin_ctx.blobs.clone(),
        ));
        module_loader.set_csp_ref(state.borrow().csp.clone());
        module_loader.set_script_ctx_ref(state.borrow().script_ctx.clone());
        module_loader.set_pending_async_rt(state.borrow().pending_async_rt.clone());

        let _tokio_context = enter_tokio_context();

        let t_construct = std::time::Instant::now();
        let (mut runtime, lock_ms, restore_ms) = if let Some(cap) = strict_heap_cap_bytes {
            // Strict heap-capped runtimes always run in a dedicated standalone
            // isolate so their tight V8 heap ceiling never affects sibling tabs.
            let t_lock = std::time::Instant::now();
            let _construct_guard = ISOLATE_CONSTRUCT_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let lock_ms = t_lock.elapsed().as_micros();
            let t_restore = std::time::Instant::now();
            ensure_embedder_initialized();
            let v8_max = cap.saturating_sub(8 * 1024 * 1024).max(16 * 1024 * 1024);
            let vm = Vm::from_snapshot_with_heap_limits(SNAPSHOT, Some((0, v8_max)))
                .expect("our snapshot container revives");
            (vm, lock_ms, t_restore.elapsed().as_micros())
        } else if let Some(shared) = current_shared_isolate() {
            // Attaching a new `v8::Context` inside an already-constructed
            // thread-local `SharedIsolate` does not touch V8's process-wide
            // isolate lifecycle, so it bypasses `ISOLATE_CONSTRUCT_LOCK`.
            let t_restore = std::time::Instant::now();
            let vm = Vm::new_in_shared_isolate(shared);
            (vm, 0u128, t_restore.elapsed().as_micros())
        } else {
            let t_lock = std::time::Instant::now();
            let _construct_guard = ISOLATE_CONSTRUCT_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let lock_ms = t_lock.elapsed().as_micros();
            let t_restore = std::time::Instant::now();
            ensure_embedder_initialized();
            let vm = Vm::from_snapshot_with_heap_limits(SNAPSHOT, default_js_heap_limits())
                .expect("our snapshot container revives");
            (vm, lock_ms, t_restore.elapsed().as_micros())
        };
        if env_knobs::realm_heap_stats() {
            let h = runtime.heap_statistics();
            tracing::info!(
                "realm heap [A post-restore]: used {} total {} physical {}",
                h.used_heap_size(),
                h.total_heap_size(),
                h.total_physical_size()
            );
        }

        diting_runtime::register_public_suffix_checker(diting_net::site::is_known_public_suffix);
        diting_runtime::register_registrable_domain_resolver(diting_net::site::registrable_domain);
        let t_ops = std::time::Instant::now();
        let op_state = runtime.install_ops_private(our_decls());
        {
            let mut ost = op_state.borrow_mut();
            ost.put(state_clone);
            ost.put(crate::ops::FetchSettlements::default());
            let realm_bridge = diting_webidl::worker_bridge::RealmBridgeState::new(origin_ctx);
            let notify_cl = bridge_waker_notify.clone();
            realm_bridge.set_waker(std::sync::Arc::new(move || notify_cl.notify_one()));
            ost.put(realm_bridge);
            let host_slot: diting_webidl::worker_bridge::WorkerHostSlot = worker_supervisor.clone();
            ost.put(host_slot);
        }
        diting_webidl::set_dom_core(&mut runtime, Rc::clone(&state.borrow().dom_core));
        diting_webidl::set_realm_shared(&mut runtime, state.borrow().realm_shared_handles());
        diting_webidl::set_layout_host(
            &mut runtime,
            Rc::new(crate::ops::JsLayoutStyleHost::new(state.clone())),
        );

        runtime.install_modules(module_loader.clone());
        let ops_ms = t_ops.elapsed().as_micros();

        let t_init = std::time::Instant::now();
        runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            diting_webidl::webidl::run_diting_init(scope, g, true);
            diting_webidl::webidl::install_wasm_compile_streaming(scope, g);
        });
        let init_ms = t_init.elapsed().as_micros();

        if let Ok(u) = url::Url::parse(base_url)
            && matches!(u.scheme(), "http" | "ws")
        {
            let h = u.host_str().unwrap_or("");
            let trustworthy = h == "localhost"
                || h.ends_with(".localhost")
                || h == "::1"
                || h == "[::1]"
                || h.starts_with("127.");
            if !trustworthy {
                runtime.with_scope(|scope| {
                    let g = scope.get_current_context().global(scope);
                    for k in ["SubtleCrypto", "CryptoKey"] {
                        if let Some(ks) = v8::String::new(scope, k) {
                            let _ = g.delete(scope, ks.into());
                        }
                    }
                    if let (Some(ck), Some(sk)) = (
                        v8::String::new(scope, "crypto"),
                        v8::String::new(scope, "subtle"),
                    ) {
                        if let Some(c) = g
                            .get(scope, ck.into())
                            .and_then(|v| v.try_cast::<v8::Object>().ok())
                        {
                            let _ = c.delete(scope, sk.into());
                        }
                        if let (Some(cck), Some(pk)) = (
                            v8::String::new(scope, "Crypto"),
                            v8::String::new(scope, "prototype"),
                        ) && let Some(cp) = g
                            .get(scope, cck.into())
                            .and_then(|v| v.try_cast::<v8::Object>().ok())
                            .and_then(|c| c.get(scope, pk.into()))
                            .and_then(|v| v.try_cast::<v8::Object>().ok())
                        {
                            let _ = cp.delete(scope, sk.into());
                        }
                    }
                });
            }
        }

        let t_natives = std::time::Instant::now();
        let install_all_err = runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let Some(f) = diting_webidl::global_priv_get(tc, g, b"diting#g:install_all")
                .and_then(|v| v.try_cast::<v8::Function>().ok())
            else {
                return Some("install_all missing".to_string());
            };
            let ok = f.call(tc, g.into(), &[]).is_some();
            let err = if !ok {
                Some(
                    tc.message()
                        .map(|m| m.get(tc).to_rust_string_lossy(tc))
                        .unwrap_or_else(|| "unknown error".to_string()),
                )
            } else {
                None
            };
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            diting_webidl::global_priv_delete(tc, g, b"diting#g:install_all");
            err
        });
        if let Some(e) = install_all_err {
            tracing::warn!("document.all undetectable object not installed: {}", e);
        }
        let natives_ms = t_natives.elapsed().as_micros();

        if env_knobs::realm_heap_stats() {
            let h = runtime.heap_statistics();
            tracing::info!(
                "realm heap [B post-init]: used {} total {} physical {}",
                h.used_heap_size(),
                h.total_heap_size(),
                h.total_physical_size()
            );
        }
        if env_knobs::realm_timing() {
            let h = runtime.heap_statistics();
            tracing::info!(
                "realm timing [{base_url}]: lock {}us restore {}us ops {}us init {}us \
                 natives {}us total {}us | heap used {} physical {} \
                 | live isolates {}",
                lock_ms,
                restore_ms,
                ops_ms,
                init_ms,
                natives_ms,
                t_construct.elapsed().as_micros(),
                h.used_heap_size(),
                h.total_physical_size(),
                diting_runtime::live_isolates(),
            );
        }
        let isolate_handle = runtime.isolate_handle();
        let stale_termination = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let termination_unwound = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let realm_heap_guard = RealmHeapGuard::new(termination_unwound.clone());
        {
            let mut ost = op_state.borrow_mut();
            ost.put(StaleTerminationFlag(stale_termination.clone()));
            ost.put(isolate_handle.clone());
            ost.put(realm_heap_guard.clone());
        }
        let heap_limit_state = install_heap_limit_guard_with_cap(
            &mut runtime,
            isolate_handle.clone(),
            std::sync::Arc::new(HeapLimitState::with_strict_cap(strict_heap_cap_bytes)),
        );

        JsRuntime {
            runtime: SerializedDropRuntime::new(runtime),
            op_state,
            state,
            worker_supervisor,
            bridge_waker_notify,
            object_store: HashMap::new(),
            object_store_fifo: std::collections::VecDeque::new(),
            object_counter: 0,
            realm: remote_eval::take_realm_serial(),
            isolate_handle,
            heap_limit_state,
            realm_heap_guard,
            watchdog_fired_total: std::cell::Cell::new(0),
            pump_task_watchdog_ms: std::cell::Cell::new(Self::PUMP_TASK_WATCHDOG_MS),
            script_timeout_ms: std::cell::Cell::new(5_000),
            strict_script_timeout: std::cell::Cell::new(false),
            last_script_timed_out: std::cell::Cell::new(false),
            strict_heap_cap_bytes,
            host_wait_active: std::cell::Cell::new(false),
            stall_log_at: std::cell::Cell::new(None),
            stall_log_folded: std::cell::Cell::new(0),
            v8_active_ns: std::cell::Cell::new(0),
            stale_termination,
            termination_unwound,
            watchdog_wedge: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            module_evaluations: HashMap::new(),
            module_loader,
            external_memory_bytes: std::cell::Cell::new(0),
            css_bg_seen: std::collections::HashSet::new(),
            css_demand_scan_stamp: None,
            css_root_bg_url: None,
            css_used_families: std::collections::HashSet::new(),
            css_pending_sw_bg_urls: Vec::new(),
            css_pending_subresource_bg_urls: Vec::new(),
        }
    }

    pub fn execute_script(&mut self, name: &str, source: &str) -> Result<(), String> {
        if self.runtime.is_shared_isolate() || self.strict_heap_cap_bytes.is_some() {
            self.recover_heap_limit();
        }
        let script_name = if name.is_empty() || name == "<inline>" {
            "<script>"
        } else {
            name
        };
        self.runtime
            .execute_script(script_name, source)
            .map_err(|e| format!("JS error: {}", e))?;
        Ok(())
    }

    pub async fn run_event_loop(&mut self) -> Result<(), String> {
        self.run_event_loop_checked(None).await.map(|_| ())
    }

    /// [`Self::run_event_loop`] with a host check after EVERY loop pass:
    /// `stop` returning true ends the run (`Ok(true)`).
    pub(crate) async fn run_event_loop_checked(
        &mut self,
        mut stop: Option<&mut dyn FnMut(&mut Self) -> bool>,
    ) -> Result<bool, String> {
        use std::future::Future;
        self.recover_heap_limit();
        self.heal_termination_at_loop_entry();
        let stale = self.stale_termination.clone();
        let unwound_flag = self.termination_unwound.clone();
        let notify = self.bridge_waker_notify.clone();
        let mut notified = std::pin::pin!(notify.notified());
        let mut native_timer: NativeTimerSlot = None;
        let mut stall_checked = false;
        let mut poll_ticks: u32 = 0;
        let mut last_ext_sync = std::time::Instant::now();

        let result: Result<bool, String> = std::future::poll_fn(|cx| {
            while matches!(notified.as_mut().poll(cx), std::task::Poll::Ready(())) {
                notified.set(notify.notified());
            }
            if let Some((_, ref mut sleep)) = native_timer
                && sleep.as_mut().poll(cx).is_ready()
            {
                native_timer = None;
            }
            if stale.swap(false, std::sync::atomic::Ordering::SeqCst) {
                if !self.runtime.shared_isolate().borrow().is_wedged() {
                    self.runtime.revive();
                }
                unwound_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                tracing::warn!("#50: cleared stale V8 termination before event-loop poll");
            }
            let poll_t0 = std::time::Instant::now();
            let _ = self.runtime.with_scope(|scope| {
                let b = diting_webidl::webidl::worker_runtime::poll_realm_worker_bridges(scope);
                let rt = diting_webidl::flush_pending_async_rt(scope);
                b + rt
            });
            let worker_csp_vs = self.worker_supervisor.drain_creator_csp_violations();
            if !worker_csp_vs.is_empty() {
                {
                    let state = self.state.borrow();
                    let mut csp = state.csp.borrow_mut();
                    for v in worker_csp_vs {
                        csp.push_violation(v);
                    }
                }
                self.flush_csp_violations(None, 0, 0);
            }
            let poll_result = self.runtime.poll_event_loop(cx);
            self.v8_active_ns
                .set(self.v8_active_ns.get() + poll_t0.elapsed().as_nanos() as u64);
            poll_ticks = poll_ticks.wrapping_add(1);
            if (poll_ticks & 15) == 0
                || poll_t0.saturating_duration_since(last_ext_sync)
                    >= std::time::Duration::from_millis(200)
            {
                last_ext_sync = poll_t0;
                self.sync_external_memory();
            }
            // Shared-isolate turn safety: if this poll was interrupted by a
            // watchdog (either via `LoopError::Terminated` or a late stale
            // fire), cancel V8's isolate-wide termination BEFORE yielding to
            // `LocalSet` so sibling contexts never inherit it.
            if self.runtime.is_shared_isolate()
                && !self
                    .watchdog_wedge
                    .load(std::sync::atomic::Ordering::SeqCst)
                && !self.runtime.shared_isolate().borrow().is_wedged()
            {
                let was_terminated =
                    matches!(&poll_result, Err(diting_runtime::LoopError::Terminated));
                let was_stale = stale.swap(false, std::sync::atomic::Ordering::SeqCst);
                if was_terminated || was_stale {
                    self.runtime.revive();
                    unwound_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            match poll_result {
                Ok(_) if stop.as_mut().is_some_and(|f| f(self)) => std::task::Poll::Ready(Ok(true)),
                Ok(activity) => {
                    let has_local_csp = self.state.borrow().csp.borrow().has_pending_violations();
                    if has_local_csp {
                        self.flush_csp_violations(None, 0, 0);
                        cx.waker().wake_by_ref();
                        return std::task::Poll::Pending;
                    }
                    if !stall_checked {
                        stall_checked = true;
                        if self.heal_stalled_event_loop() {
                            cx.waker().wake_by_ref();
                            return std::task::Poll::Pending;
                        }
                    }
                    let next_timer_ms = self.runtime.next_native_timer_delay_ms();
                    if arm_native_timer_slot(&mut native_timer, next_timer_ms, cx) {
                        cx.waker().wake_by_ref();
                        return std::task::Poll::Pending;
                    }
                    if next_timer_ms.is_some() {
                        return std::task::Poll::Pending;
                    }
                    if activity.idle() {
                        let late_csp_vs = self.worker_supervisor.drain_creator_csp_violations();
                        let late_csp_count = late_csp_vs.len();
                        if late_csp_count > 0 {
                            {
                                let state = self.state.borrow();
                                let mut csp = state.csp.borrow_mut();
                                for v in late_csp_vs {
                                    csp.push_violation(v);
                                }
                            }
                            self.flush_csp_violations(None, 0, 0);
                        }
                        let late_bridged = self.runtime.with_scope(|scope| {
                            let b =
                                diting_webidl::webidl::worker_runtime::poll_realm_worker_bridges(
                                    scope,
                                );
                            let rt = diting_webidl::flush_pending_async_rt(scope);
                            b + rt
                        });
                        if late_bridged > 0 || late_csp_count > 0 {
                            cx.waker().wake_by_ref();
                            std::task::Poll::Pending
                        } else if self.worker_supervisor.has_active_work() {
                            std::task::Poll::Pending
                        } else {
                            std::task::Poll::Ready(Ok(false))
                        }
                    } else {
                        std::task::Poll::Pending
                    }
                }
                Err(e) => std::task::Poll::Ready(Err(e.to_string())),
            }
        })
        .await;
        if let Err(e) = &result {
            tracing::warn!("event loop error (op results may be lost): {}", e);
        } else {
            self.sync_external_memory();
        }
        result.map_err(|e| format!("Event loop error: {}", e))
    }

    #[cfg(test)]
    pub(crate) fn fetch_settlements_stats(&self) -> (usize, usize) {
        let ost = self.op_state.borrow();
        let table = ost.borrow::<crate::ops::FetchSettlements>();
        (table.len(), table.total_bytes())
    }

    #[cfg(test)]
    #[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
    pub(crate) fn cs_cache_has_elem_nid(&mut self, nid: u32) -> bool {
        self.runtime
            .with_scope(|scope| diting_webidl::webidl::cs_cache_has_elem_nid(scope, nid))
    }

    /// Test-only helper: alias the non-scriptable `v8::Private` `diting#g:ops`
    /// namespace onto `globalThis._OPS` for unit tests that explicitly probe
    /// or mock internal ops from JS.
    #[cfg(test)]
    pub(crate) fn expose_ops_for_test(&mut self) {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if let Some(ops) = diting_webidl::ops_obj(scope, g)
                && let Some(k) = v8::String::new(scope, "_OPS")
            {
                let _ = g.define_own_property(
                    scope,
                    k.into(),
                    ops.into(),
                    v8::PropertyAttribute::DONT_ENUM,
                );
            }
        });
    }

    /// Attach the native V8 Inspector to this realm's isolate and return the
    /// pause bypass channel + paused state flag.
    pub fn attach_inspector(
        &mut self,
        sink: diting_runtime::inspector::NotificationSink,
    ) -> (
        std::sync::mpsc::Sender<diting_runtime::inspector::InspectorCommand>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        self.runtime.attach_inspector(sink)
    }

    /// Dispatch a raw CDP JSON protocol message into the native V8 Inspector.
    pub fn inspector_dispatch(&mut self, call_id: i32, message: &str) -> Result<String, String> {
        self.runtime.inspector_dispatch(call_id, message)
    }

    pub fn inspector_interrupt_handle(
        &self,
    ) -> Option<diting_runtime::inspector::InspectorInterruptHandle> {
        self.runtime.inspector_interrupt_handle()
    }

    pub fn isolate_interrupt_state(
        &mut self,
    ) -> (
        TerminationHandle,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let (handle, active, cdp_terminated) = self.runtime.isolate_interrupt_state();
        (TerminationHandle::from_v8(handle), active, cdp_terminated)
    }
}

pub use diting_runtime::inspector::InspectorInterruptHandle;

impl Default for JsRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
