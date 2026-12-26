use super::JsRuntime;
use diting_runtime::vm::Vm;
use std::cell::RefCell;
use std::rc::Rc;
use v8::IsolateHandle;

/// Maximum near-heap-limit termination strikes a Dedicated Web Worker may
/// survive before exiting cleanly (matches session actor's 3-strike policy).
pub(crate) const WORKER_HEAP_GUARD_MAX_STRIKES: usize = 3;

/// How much the near-heap-limit callback raises the limit so V8 can unwind
/// the terminated script instead of aborting the process.
pub(super) const HEAP_LIMIT_RECOVERY_HEADROOM_BYTES: usize = 64 * 1024 * 1024;

/// Unwind headroom granted on the first (and immediate) termination trip when
/// a strict per-isolate heap cap is active (small enough to hold RSS tight
/// while still giving V8 space to unwind without `FatalProcessOutOfMemory`).
pub(super) const STRICT_HEAP_UNWIND_HEADROOM_BYTES: usize = 8 * 1024 * 1024;

/// #224: the first near-limit trip gets a wide recovery window and a
/// pressure GC instead of a kill — Chrome asks the GC for help before it
/// beheads anything. Only a page that climbs the ceiling AGAIN inside this
/// window is terminated (the old behavior, one GC later).
pub(super) const HEAP_PRESSURE_HEADROOM_BYTES: usize = 512 * 1024 * 1024;

#[derive(Default)]
pub(super) struct HeapLimitState {
    // pub(super): the runtime tests drive the strike counter by hand.
    pub(super) tripped: std::sync::atomic::AtomicBool,
    pub(super) restore_limit: std::sync::atomic::AtomicUsize,
    /// Set by the first near-limit trip, cleared by the safe-point recovery
    /// in `recover_heap_limit`. While set, the next trip terminates.
    pub(super) pressured: std::sync::atomic::AtomicBool,
    /// True when the near-heap-limit callback already resolved the active
    /// realm's [`RealmHeapGuard`] via `with_op_state` and credited its strike
    /// and unwind flag directly (preventing double-counting or blaming an
    /// innocent sibling realm on a `SharedIsolate`).
    tripped_credited_to_realm: std::sync::atomic::AtomicBool,
    /// Optional strict per-isolate cap (bytes): terminates on the FIRST
    /// near-heap-limit trip with only [`STRICT_HEAP_UNWIND_HEADROOM_BYTES`]
    /// unwind headroom instead of lending 512 MiB pressure headroom.
    pub(super) strict_cap_bytes: Option<usize>,
}

impl HeapLimitState {
    pub(super) fn with_strict_cap(strict_cap_bytes: Option<usize>) -> Self {
        Self {
            strict_cap_bytes,
            ..Self::default()
        }
    }
}

/// Isolate slot storing the single [`HeapLimitState`] shared by all contexts
/// attached to one [`diting_runtime::SharedIsolate`].
struct SharedHeapStateSlot(std::sync::Arc<HeapLimitState>);

/// Per-realm heap-guard accounting stored on [`JsRuntime`] AND inserted into
/// that realm's `OpState` so the isolate-wide near-heap-limit callback can
/// credit termination strikes and stack-unwind flags to the exact context that
/// was executing when the heap limit tripped.
#[derive(Clone)]
pub(super) struct RealmHeapGuard {
    /// Terminations this realm has survived (hosted-incident 10-14): the
    /// pre-teardown guard terminated the current task, canceled, and let
    /// the session climb the wall again — one heavy SPA per realm rode that
    /// loop for hours and 7GB of RSS. The session actor polls
    /// [`JsRuntime::heap_guard_strikes`] and drops the realm on the third.
    strikes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    termination_unwound: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl RealmHeapGuard {
    pub(super) fn new(termination_unwound: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self {
            strikes: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            termination_unwound,
        }
    }
}

/// V8's default response to hitting the heap limit is to abort the whole
/// process — with many sessions in one server, one page's allocation loop
/// would kill every session. Escalation, Chrome-shaped (#224):
///
/// 1. First trip: lend `HEAP_PRESSURE_HEADROOM_BYTES` and flag pressure —
///    no termination. The GC runs at the next safe point (isolate thread).
/// 2. Second trip before the safe point recovered: terminate the current
///    script (the pre-#224 behavior) and lend the smaller unwind headroom.
///
/// The closure V8's near-heap-limit callback resolves to. deno_core kept
/// the box in JsRuntimeState (its `allocations`); our Vm has no such annex,
/// so the box lives in an isolate slot — dropped with the isolate, and
/// re-installation takes the old one out only after the raw callback was
/// unregistered (the address is not guaranteed stable across a same-type
/// slot replace). Thunk shape verbatim from deno_core 0.411
/// `jsruntime.rs::near_heap_limit_callback` (MIT, 2018-2026 Deno authors).
struct HeapCbSlot(Box<RefCell<dyn FnMut(usize, usize) -> usize>>);

// SAFETY: Registered with V8 `add_near_heap_limit_callback` passing the pinned
// `HeapCbSlot` pointer, which is always unregistered before slot replacement/drop.
unsafe extern "C" fn near_heap_limit_thunk(
    data: *mut core::ffi::c_void,
    current_heap_limit: usize,
    initial_heap_limit: usize,
) -> usize {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `data` is the HeapCbSlot's slot-storage pointer, handed to V8
        // by rearm_heap_limit_guard below; the slot outlives every callback
        // firing because removal always precedes slot replacement.
        let slot = unsafe { &*(data as *const HeapCbSlot) };
        (slot.0.borrow_mut())(current_heap_limit, initial_heap_limit)
    }))
    .unwrap_or(current_heap_limit)
}

/// Install the isolate-wide near-heap-limit callback AT MOST ONCE per
/// [`diting_runtime::SharedIsolate`]. Subsequent contexts attaching to the
/// same shared isolate reuse its existing [`SharedHeapStateSlot`] without
/// touching or overwriting `HeapCbSlot`.
pub(super) fn install_heap_limit_guard(
    runtime: &mut Vm,
    isolate_handle: IsolateHandle,
    state: std::sync::Arc<HeapLimitState>,
) -> std::sync::Arc<HeapLimitState> {
    install_heap_limit_guard_with_cap(runtime, isolate_handle, state)
}

pub(super) fn install_heap_limit_guard_with_cap(
    runtime: &mut Vm,
    isolate_handle: IsolateHandle,
    state: std::sync::Arc<HeapLimitState>,
) -> std::sync::Arc<HeapLimitState> {
    let shared = runtime.shared_isolate();
    let already_installed = shared.borrow().has_heap_guard();
    if already_installed {
        return runtime
            .with_isolate(|isolate| {
                isolate
                    .get_slot::<SharedHeapStateSlot>()
                    .map(|slot| slot.0.clone())
            })
            .unwrap_or(state);
    }
    shared.borrow_mut().set_heap_guard_installed();
    runtime.with_isolate(|isolate| {
        isolate.set_slot::<SharedHeapStateSlot>(SharedHeapStateSlot(state.clone()));
    });
    rearm_heap_limit_guard(runtime, isolate_handle, state.clone());
    state
}

/// Register (or re-register after `uninstall_heap_limit_guard`) the raw V8
/// near-heap-limit callback on `runtime`'s backing isolate.
fn rearm_heap_limit_guard(
    runtime: &mut Vm,
    isolate_handle: IsolateHandle,
    state: std::sync::Arc<HeapLimitState>,
) {
    let (realm_gate, _) = runtime.active_realm_gate();
    runtime.with_isolate(|isolate| {
        // SAFETY: `raw_isolate` points to this `OwnedIsolate` and is only
        // dereferenced inside `near_heap_limit_thunk`, which V8 invokes
        // synchronously on the isolate's own thread while the isolate is live.
        let raw_isolate = unsafe { isolate.as_raw_isolate_ptr() };
        let body = move |current_limit: usize, _initial_limit: usize| {
            let _ = state.restore_limit.compare_exchange(
                0,
                current_limit,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            );
            // #50 probe: the second captured repro showed tick_fn terminating
            // with NO watchdog fire anywhere near it — this guard is the only
            // other silent terminate_execution() call site. Make it visible.
            let t_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let strict_mode = state.strict_cap_bytes.is_some();
            if !strict_mode
                && !state
                    .pressured
                    .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "[heapguard] near-heap-limit at {} bytes (initial {}) — lending {}MB, pressure GC at the next safe point t={t_ms}\n",
                        current_limit,
                        _initial_limit,
                        HEAP_PRESSURE_HEADROOM_BYTES / 1024 / 1024
                    ),
                );
                return current_limit.saturating_add(HEAP_PRESSURE_HEADROOM_BYTES);
            }
            // Attribute the strike + unwind flag to whichever context is
            // currently entered on this isolate (shared-isolate safe; uses
            // `try_borrow` so an op already holding OpState never panics).
            // SAFETY: V8 invokes this callback synchronously on the isolate
            // thread while the isolate is alive; `with_op_state` only reads
            // rusty_v8's Rust-side isolate annex slots (no V8 C++ re-entry).
            let iso_ref = unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&raw_isolate) };
            let credited = diting_webidl::webidl::with_op_state(iso_ref, |op_state| {
                let Ok(st) = op_state.try_borrow() else {
                    return false;
                };
                let Some(realm_guard) = st.try_borrow::<RealmHeapGuard>() else {
                    return false;
                };
                realm_guard
                    .strikes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                realm_guard
                    .termination_unwound
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                true
            })
            .unwrap_or(false);
            let in_fg_drain = !credited
                && realm_gate
                    .try_lock()
                    .is_ok_and(|g| *g == diting_runtime::vm::FOREGROUND_DRAIN_REALM_ID);
            if credited || in_fg_drain {
                state
                    .tripped_credited_to_realm
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            state
                .tripped
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let unwind_headroom = if let Some(cap) = state.strict_cap_bytes {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "[heapguard] strict heap cap ({cap} bytes) tripped at {current_limit} bytes (initial {_initial_limit}) — terminating with {}MB unwind headroom t={t_ms}\n",
                        STRICT_HEAP_UNWIND_HEADROOM_BYTES / 1024 / 1024
                    ),
                );
                STRICT_HEAP_UNWIND_HEADROOM_BYTES
            } else {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "[heapguard] near-heap-limit tripped at {} bytes (initial {}) — pressure GC did not free enough; terminating t={t_ms}\n",
                        current_limit, _initial_limit
                    ),
                );
                HEAP_LIMIT_RECOVERY_HEADROOM_BYTES
            };
            isolate_handle.terminate_execution();
            current_limit.saturating_add(unwind_headroom)
        };
        // Belt-and-suspenders: recover_heap_limit removes before re-arming,
        // but a future call path that forgets must not leave V8 holding a
        // data pointer into a dropped slot box.
        if isolate.get_slot::<HeapCbSlot>().is_some() {
            isolate.remove_near_heap_limit_callback(near_heap_limit_thunk, 0);
        }
        isolate.set_slot::<HeapCbSlot>(HeapCbSlot(Box::new(RefCell::new(body))));
        let data = isolate.get_slot::<HeapCbSlot>().expect("just set") as *const HeapCbSlot
            as *mut core::ffi::c_void;
        isolate.add_near_heap_limit_callback(near_heap_limit_thunk, data);
    });
}

/// The remove half of [`rearm_heap_limit_guard`]: unregister the raw V8
/// callback AND take the slot out — the belt in rearm only removes when
/// the slot exists, so a remove that left the slot behind would fatal V8's
/// CHECK on the next re-arm (remove of an unregistered callback).
fn uninstall_heap_limit_guard(runtime: &mut Vm, restore_limit: usize) {
    runtime.with_isolate(|isolate| {
        if isolate.get_slot::<HeapCbSlot>().is_some() {
            isolate.remove_near_heap_limit_callback(near_heap_limit_thunk, restore_limit);
        }
        isolate.remove_slot::<HeapCbSlot>();
    });
}

/// Minimum V8 `used_heap_size` (16 MiB) before [`JsRuntime::trim_heap`] triggers
/// `low_memory_notification()`. Lowered from 48 MiB so moderate SPA settles
/// (20–40 MiB heaps) compact immediately instead of staying un-compacted
/// indefinitely (#307).
const TRIM_HEAP_THRESHOLD_BYTES: usize = 64 * 1024 * 1024;

/// Safe-point heap-limit recovery shared between [`JsRuntime`] and Dedicated
/// Web Workers. Returns `true` when either pressure or termination was handled.
fn recover_heap_limit_core(
    runtime: &mut Vm,
    isolate_handle: &IsolateHandle,
    heap_limit_state: &std::sync::Arc<HeapLimitState>,
    realm_heap_guard: &RealmHeapGuard,
) -> bool {
    let pressured = heap_limit_state
        .pressured
        .swap(false, std::sync::atomic::Ordering::SeqCst);
    let tripped = heap_limit_state
        .tripped
        .swap(false, std::sync::atomic::Ordering::SeqCst);
    if !pressured && !tripped {
        return false;
    }
    if runtime.shared_isolate().borrow().is_wedged() {
        return true;
    }
    let restore_limit = heap_limit_state
        .restore_limit
        .swap(0, std::sync::atomic::Ordering::SeqCst);
    if tripped {
        let credited = heap_limit_state
            .tripped_credited_to_realm
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        if !credited {
            realm_heap_guard
                .strikes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            realm_heap_guard
                .termination_unwound
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        runtime.revive();
        if heap_limit_state.strict_cap_bytes.is_some() {
            runtime.with_isolate(|isolate| isolate.low_memory_notification());
        }
        if restore_limit > 0 {
            uninstall_heap_limit_guard(runtime, restore_limit);
        }
        rearm_heap_limit_guard(runtime, isolate_handle.clone(), heap_limit_state.clone());
        tracing::warn!(
            "V8 heap limit reached: pressure GC did not free enough — terminated the current JavaScript task"
        );
    } else {
        runtime.with_isolate(|isolate| isolate.low_memory_notification());
        if restore_limit > 0 {
            uninstall_heap_limit_guard(runtime, restore_limit);
        }
        rearm_heap_limit_guard(runtime, isolate_handle.clone(), heap_limit_state.clone());
        tracing::warn!(
            "V8 heap near-limit: pressure GC ran at the safe point ({}MB headroom was lent)",
            HEAP_PRESSURE_HEADROOM_BYTES / 1024 / 1024
        );
    }
    true
}

/// Dedicated Web Worker heap-guard handle: registers both the isolate-wide
/// near-heap-limit callback and a per-worker [`RealmHeapGuard`] in `OpState`,
/// then runs pressure GC / limit restoration and enforces the 3-strike cap so
/// a leaking worker cannot climb +64 MiB per turn until process OOM.
pub(crate) struct WorkerHeapGuard {
    state: std::sync::Arc<HeapLimitState>,
    realm: RealmHeapGuard,
    isolate_handle: IsolateHandle,
}

impl WorkerHeapGuard {
    pub(crate) fn install(
        vm: &mut Vm,
        op_state: &Rc<RefCell<diting_runtime::state::OpState>>,
        isolate_handle: IsolateHandle,
    ) -> Self {
        let termination_unwound = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let realm = RealmHeapGuard::new(termination_unwound);
        op_state.borrow_mut().put(realm.clone());
        let state = install_heap_limit_guard(
            vm,
            isolate_handle.clone(),
            std::sync::Arc::new(HeapLimitState::default()),
        );
        Self {
            state,
            realm,
            isolate_handle,
        }
    }

    pub(crate) fn strikes(&self) -> usize {
        self.realm
            .strikes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Run safe-point pressure GC / heap-limit restoration. Returns `true`
    /// once the worker reaches [`WORKER_HEAP_GUARD_MAX_STRIKES`] and must exit.
    pub(crate) fn recover_and_should_terminate(&self, vm: &mut Vm) -> bool {
        recover_heap_limit_core(vm, &self.isolate_handle, &self.state, &self.realm);
        self.strikes() >= WORKER_HEAP_GUARD_MAX_STRIKES
    }
}

impl JsRuntime {
    /// How many times the heap guard terminated a task in this realm's
    /// lifetime (hosted-incident 10-14). The session actor drops the realm
    /// — freeing the isolate and its heap — once this crosses its strike
    /// limit, instead of letting an allocation-looping page ride
    /// terminate→GC→climb forever.
    pub fn heap_guard_strikes(&self) -> usize {
        self.realm_heap_guard
            .strikes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Snapshot of live V8 heap bytes plus V8-tracked external memory bytes.
    pub fn heap_used_plus_external_bytes(&mut self) -> usize {
        if self.runtime.shared_isolate().borrow().is_wedged() {
            return 0;
        }
        let hs = self.runtime.heap_statistics();
        hs.used_heap_size().saturating_add(hs.external_memory())
    }

    /// The page just settled: reconcile off-heap memory with V8 and hand V8 a
    /// low-memory notification (full GC, free pages returned) when the load
    /// left more than 16 MiB of JS heap behind. Scripts allocate freely while a
    /// page boots and nothing collects until pressure arrives; a JS-heavy page
    /// sat at ~175 MB of mostly dead heap (#307).
    pub fn trim_heap(&mut self) {
        if self.runtime.shared_isolate().borrow().is_wedged() {
            return;
        }
        self.sync_external_memory();
        let used = self
            .runtime
            .with_isolate(|isolate| isolate.get_heap_statistics().used_heap_size());
        if used > TRIM_HEAP_THRESHOLD_BYTES {
            self.runtime
                .with_isolate(|isolate| isolate.low_memory_notification());
        }
    }

    /// Safe-point recovery, run at evaluate / run_event_loop entry (same
    /// thread as the isolate). If the guard only flagged pressure, run the
    /// full low-memory GC and re-arm the guard at the real limit — the page
    /// survived. If it terminated, cancel the termination and restore
    /// (the pre-#224 recovery path).
    pub(super) fn recover_heap_limit(&mut self) -> bool {
        recover_heap_limit_core(
            &mut self.runtime,
            &self.isolate_handle,
            &self.heap_limit_state,
            &self.realm_heap_guard,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        JsRuntime, TRIM_HEAP_THRESHOLD_BYTES, WORKER_HEAP_GUARD_MAX_STRIKES, WorkerHeapGuard,
    };
    use std::sync::atomic::Ordering;

    #[test]
    fn worker_heap_guard_recovers_pressure_and_caps_at_three_strikes() {
        let mut rt = JsRuntime::new();
        let isolate_handle = rt.runtime.isolate_handle();
        let guard = WorkerHeapGuard::install(&mut rt.runtime, &rt.op_state, isolate_handle);
        assert_eq!(guard.strikes(), 0);

        // 1. Pressure-only trip runs GC and re-arms without consuming a strike.
        guard.state.pressured.store(true, Ordering::SeqCst);
        guard
            .state
            .restore_limit
            .store(64 * 1024 * 1024, Ordering::SeqCst);
        assert!(!guard.recover_and_should_terminate(&mut rt.runtime));
        assert!(!guard.state.pressured.load(Ordering::SeqCst));
        assert_eq!(guard.strikes(), 0);

        // 2. Hard termination trips accumulate strikes and trip circuit breaker at strike 3.
        for expected in 1..=WORKER_HEAP_GUARD_MAX_STRIKES {
            guard.state.tripped.store(true, Ordering::SeqCst);
            guard
                .state
                .restore_limit
                .store(64 * 1024 * 1024, Ordering::SeqCst);
            let should_term = guard.recover_and_should_terminate(&mut rt.runtime);
            assert_eq!(guard.strikes(), expected);
            assert_eq!(should_term, expected >= WORKER_HEAP_GUARD_MAX_STRIKES);
        }
    }

    #[test]
    fn trim_heap_threshold_and_sync_external_memory_track_js_state() {
        assert_eq!(TRIM_HEAP_THRESHOLD_BYTES, 64 * 1024 * 1024);

        let mut rt = JsRuntime::new();
        let base = rt.adjust_external_memory(0);
        rt.state
            .borrow()
            .ext_sheets
            .borrow_mut()
            .insert("https://example.test/app.css".into(), "a".repeat(65_536));
        rt.sync_external_memory();
        let after_add = rt.adjust_external_memory(0);
        assert!(
            after_add >= base + 65_536,
            "sync_external_memory should report external sheet bytes: base={base} after={after_add}"
        );

        // Idempotent when JsState has not changed.
        rt.sync_external_memory();
        assert_eq!(rt.adjust_external_memory(0), after_add);

        // Clearing the sheet produces a negative delta back to baseline.
        rt.state.borrow().ext_sheets.borrow_mut().clear();
        rt.sync_external_memory();
        assert_eq!(rt.adjust_external_memory(0), base);

        // trim_heap runs cleanly on a fresh realm (below 16 MiB floor).
        rt.trim_heap();
    }

    #[test]
    fn strict_48mib_heap_cap_terminates_allocation_loop_without_affecting_default_isolate() {
        const CAP_48_MIB: usize = 48 * 1024 * 1024;
        let mut default_rt = JsRuntime::new();
        let default_limit = default_rt.runtime.heap_statistics().heap_size_limit();

        let mut capped_rt = JsRuntime::with_strict_heap_cap("about:blank", CAP_48_MIB);
        let capped_limit = capped_rt.runtime.heap_statistics().heap_size_limit();
        assert!(
            capped_limit < default_limit,
            "strict-capped isolate limit ({capped_limit}) must be smaller than default ({default_limit})"
        );
        assert!(
            capped_limit <= 96 * 1024 * 1024,
            "48 MiB strict-capped isolate should stay tightly bounded, got {capped_limit}"
        );

        let res = capped_rt.execute_script(
            "<oom-test>",
            "let a = []; while (true) { a.push(new Array(100000).fill(1)); }",
        );
        assert!(
            res.is_err(),
            "runaway allocation loop under 48 MiB strict cap must terminate with Err"
        );
        assert!(
            capped_rt.heap_guard_strikes() >= 1,
            "strict heap cap must record at least one strike, got {}",
            capped_rt.heap_guard_strikes()
        );
        // Isolate recovers cleanly after unwind and can still run tiny expressions.
        capped_rt.recover_heap_limit();
        assert_eq!(capped_rt.evaluate("1 + 2").unwrap().as_f64(), Some(3.0));
        assert!(capped_rt.heap_used_plus_external_bytes() > 0);
    }
}
