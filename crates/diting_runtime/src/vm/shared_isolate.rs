//! Multi-context V8 Isolate sharing (`SharedIsolate`) and per-Context slot
//! bundle (`RealmSlots`).
//!
//! Splits the V8 Isolate (1 `v8::OwnedIsolate` per [`SharedIsolate`]) from
//! individual browsing-context realms (1 `v8::Global<v8::Context>` + explicit
//! `v8::MicrotaskQueueHandle` + `Rc<RealmSlots>` per [`super::Vm`]).
//!
//! Single-context callers (`Vm::new` / `Vm::from_snapshot`) continue to work
//! unchanged by creating a private 1:1 `SharedIsolate`; multi-context callers
//! (`SharedIsolate::new` / `SharedIsolate::from_snapshot` +
//! `Vm::new_in_shared_isolate`) can host and churn N independent Chrome-157
//! Window realms inside one V8 Isolate with zero cross-talk and deterministic
//! memory reclamation.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::dom_host::DomHostHandle;
use crate::dom_wrapper::DomWrapperTable;
use crate::driver::OpDriver;
use crate::foreground::ForegroundEntry;
use crate::inspector::InspectorBridge;
use crate::modules::dynamic;
use crate::modules::eval::PendingEvalTable;
use crate::modules::map::{initialize_import_meta_object_callback, ModuleMap};
use crate::snapshot::{self, SnapshotError};
use crate::state::OpState;
use crate::webidl::worker_module_v8_d1m::WorkerModuleRegistry;
use crate::webidl::worklet_d2::WorkletRegistry;

use super::{
    allow_wasm_code_generation_callback, ensure_v8, modify_code_generation_callback,
    promise_reject_callback, InFunctionCtorSlot, InternalCodegenBypassSlot, IsolateEnterGuard,
    TrustedFunctionArgsSlot,
};

/// V8 heap threshold (16 MiB) above which disposing a context on a shared
/// isolate triggers a full `low_memory_notification()` immediately rather than
/// waiting for the periodic every-4-disposals cadence.
const SHARED_DISPOSE_LOW_MEM_THRESHOLD_BYTES: usize = 16 * 1024 * 1024;

/// Periodic full-GC cadence on a shared isolate when contexts are disposed
/// while sibling contexts remain alive.
const SHARED_DISPOSE_GC_CADENCE: usize = 4;

/// Promise-rejection tracking, the deno_core `exception_state.rs` law in our
/// shape: the raw V8 promise-reject callback appends (promise, reason) pairs
/// here; [`super::Vm::poll`] fires the JS handlers after the microtask drain.
#[derive(Default)]
pub(crate) struct RejectionState {
    /// Rejected with no handler, oldest first — unhandledrejection events
    /// waiting to fire.
    pub(crate) pending: VecDeque<(v8::Global<v8::Promise>, v8::Global<v8::Value>)>,
    /// Rejected, dispatched as unhandled, THEN handled late —
    /// rejectionhandled events, oldest first.
    pub(crate) pending_handled: VecDeque<(v8::Global<v8::Promise>, v8::Global<v8::Value>)>,
}

impl RejectionState {
    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.pending_handled.clear();
    }
}

/// Monotonic non-zero realm IDs for cross-thread watchdog active-realm gating
/// on [`SharedIsolate`].
static NEXT_REALM_ID: AtomicU64 = AtomicU64::new(1);

/// Per-Context (`Vm`) slot bundle attached to every `v8::Context` (and its
/// child popup / module-worker / AudioWorklet contexts) via
/// `Context::set_slot::<RealmSlots>`, AND pushed into the Isolate's
/// [`ActiveRealmSlot`] for the duration of every `Vm` turn.
///
/// **GC cycle invariant**: `v8::Context::set_slot` stores an `Rc<RealmSlots>`
/// inside V8's `ContextAnnex` which is freed only when V8 GCs the `Context` OR
/// when `local_ctx.clear_all_slots()` is called. Therefore `Vm::drop` MUST
/// clear every `v8::Global`-bearing table here AND call `clear_all_slots()` on
/// the context (and its child contexts) BEFORE dropping `Global<Context>`.
pub(crate) struct RealmSlots {
    pub(crate) realm_id: u64,
    pub(crate) context_group_id: i32,
    pub(crate) driver: Rc<RefCell<OpDriver>>,
    pub(crate) rejections: Rc<RefCell<RejectionState>>,
    pub(crate) op_state: RefCell<Option<Rc<RefCell<OpState>>>>,
    pub(crate) dom_host: RefCell<Option<DomHostHandle>>,
    pub(crate) dom_wrappers: Rc<RefCell<DomWrapperTable>>,
    pub(crate) modules: RefCell<Option<Rc<ModuleMap>>>,
    pub(crate) pending_eval: Rc<RefCell<PendingEvalTable>>,
    pub(crate) worker_modules: RefCell<Option<Rc<RefCell<WorkerModuleRegistry>>>>,
    pub(crate) worklets: RefCell<Option<Rc<RefCell<WorkletRegistry>>>>,
}

impl RealmSlots {
    pub(crate) fn new(context_group_id: i32) -> Self {
        Self {
            realm_id: NEXT_REALM_ID.fetch_add(1, Ordering::Relaxed),
            context_group_id,
            driver: Rc::new(RefCell::new(OpDriver::new())),
            rejections: Rc::new(RefCell::new(RejectionState::default())),
            op_state: RefCell::new(None),
            dom_host: RefCell::new(None),
            dom_wrappers: Rc::new(RefCell::new(DomWrapperTable::new())),
            modules: RefCell::new(None),
            pending_eval: Rc::new(RefCell::new(PendingEvalTable::default())),
            worker_modules: RefCell::new(None),
            worklets: RefCell::new(None),
        }
    }

    /// Clear all child contexts' `ContextAnnex` slots and every `v8::Global`-
    /// bearing table inside this realm bundle while the isolate is entered.
    pub(crate) fn clear_with_scope(&self, scope: &mut v8::PinScope<'_, '_, ()>) {
        if let Some(reg) = self.worker_modules.borrow_mut().take() {
            reg.borrow_mut().clear_with_scope(scope);
        }
        if let Some(reg) = self.worklets.borrow_mut().take() {
            reg.borrow_mut().clear_with_scope(scope);
        }
        self.clear_non_context_tables();
    }

    /// Clear every Rust-side and `v8::Global`-bearing table without entering
    /// V8 (used on #332 wedged teardown or before snapshot blob serialization).
    pub(crate) fn clear_globals(&self) {
        if let Some(reg) = self.worker_modules.borrow_mut().take() {
            reg.borrow_mut().clear();
        }
        if let Some(reg) = self.worklets.borrow_mut().take() {
            reg.borrow_mut().clear();
        }
        self.clear_non_context_tables();
    }

    /// Zero-`Rc`-clone fast borrow of the active realm's `DomWrapperTable` for
    /// short, non-reentrant leaf operations (never re-entering JS or tearing
    /// down a realm).
    #[inline]
    pub(crate) fn with_active_dom_wrappers_addr<R>(
        addr: usize,
        f: impl FnOnce(&RefCell<DomWrapperTable>) -> R,
    ) -> Option<R> {
        ACTIVE_DOM_WRAPPERS.with(|cell| {
            let guard = cell.borrow();
            let (cached_addr, tbl) = guard.as_ref()?;
            (*cached_addr == addr).then(|| f(tbl))
        })
    }

    #[inline]
    pub(crate) fn with_active_dom_wrappers_ref<R>(
        scope: &v8::Isolate,
        f: impl FnOnce(&RefCell<DomWrapperTable>) -> R,
    ) -> Option<R> {
        let addr = scope as *const v8::Isolate as usize;
        Self::with_active_dom_wrappers_addr(addr, f)
    }

    /// Zero-`Rc`-clone fast borrow of the active realm's `DomHost` keyed by
    /// isolate address (safe to call from V8 Fast API callbacks without opening
    /// a `CallbackScope`).
    #[inline]
    pub(crate) fn with_active_dom_host_addr<R>(
        addr: usize,
        f: impl FnOnce(&dyn crate::dom_host::DomHost) -> R,
    ) -> Option<R> {
        ACTIVE_DOM_HOST.with(|cell| {
            let guard = cell.borrow();
            let (cached_addr, host) = guard.as_ref()?;
            (*cached_addr == addr).then(|| f(host.as_ref()))
        })
    }

    /// Zero-`Rc`-clone fast borrow of the active realm's `DomHost` for short,
    /// non-reentrant leaf queries/mutations (never invoking JS or re-entering V8).
    #[inline]
    pub(crate) fn with_active_dom_host_ref<R>(
        scope: &v8::Isolate,
        f: impl FnOnce(&dyn crate::dom_host::DomHost) -> R,
    ) -> Option<R> {
        let addr = scope as *const v8::Isolate as usize;
        Self::with_active_dom_host_addr(addr, f)
    }

    fn clear_non_context_tables(&self) {
        self.rejections.borrow_mut().clear();
        self.dom_wrappers.borrow_mut().clear();
        if let Some(map) = self.modules.borrow_mut().take() {
            map.clear_globals();
        }
        self.pending_eval.borrow_mut().clear();
        *self.driver.borrow_mut() = OpDriver::new();
        self.op_state.borrow_mut().take();
        self.dom_host.borrow_mut().take();
        ACTIVE_OP_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
        ACTIVE_DOM_HOST.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
        ACTIVE_DOM_WRAPPERS.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    }
}

thread_local! {
    /// Fast thread-local mirror of `(isolate_ptr, active_realm.op_state)`
    /// updated on `ActiveRealmGuard::enter`/`Drop`. Lets `webidl::with_op_state`
    /// resolve the active realm's `OpState` in a single pointer compare + `Rc`
    /// clone without touching V8's `Isolate::get_slot` or `RealmSlots`'s `RefCell`.
    static ACTIVE_OP_STATE: RefCell<Option<(usize, Rc<RefCell<OpState>>)>> =
        const { RefCell::new(None) };
    /// Fast thread-local mirror of `(isolate_ptr, active_realm.dom_host)` so
    /// hot WebIDL callbacks invoke `DomHost` methods with a single pointer
    /// compare + `Rc` clone (zero `OpState` borrow or V8 slot lookup).
    static ACTIVE_DOM_HOST: RefCell<Option<(usize, DomHostHandle)>> =
        const { RefCell::new(None) };
    /// Fast thread-local mirror of `(isolate_ptr, active_realm.dom_wrappers)`
    /// so DOM wrapper lookups hit a single pointer compare + `Vec` index.
    static ACTIVE_DOM_WRAPPERS: RefCell<Option<(usize, Rc<RefCell<DomWrapperTable>>)>> =
        const { RefCell::new(None) };
}

/// Fast path for [`crate::dom_wrapper`] realm table lookups.
#[inline]
pub(crate) fn active_dom_wrappers_fast(
    scope: &v8::Isolate,
) -> Option<Rc<RefCell<DomWrapperTable>>> {
    let addr = scope as *const v8::Isolate as usize;
    ACTIVE_DOM_WRAPPERS.with(|cell| {
        let guard = cell.borrow();
        let (cached_addr, tbl) = guard.as_ref()?;
        if *cached_addr == addr {
            Some(tbl.clone())
        } else {
            None
        }
    })
}

/// Fast path for [`crate::dom_host::with_dom_host`].
#[inline]
pub(crate) fn active_dom_host_fast(scope: &v8::Isolate) -> Option<DomHostHandle> {
    let addr = scope as *const v8::Isolate as usize;
    ACTIVE_DOM_HOST.with(|cell| {
        let guard = cell.borrow();
        let (cached_addr, host) = guard.as_ref()?;
        if *cached_addr == addr {
            Some(host.clone())
        } else {
            None
        }
    })
}

/// Fast path for [`crate::webidl::with_op_state`]: matches `scope` against the
/// thread-local active realm cache before falling back to V8 isolate slots.
#[inline]
pub(crate) fn active_op_state_fast(scope: &v8::Isolate) -> Option<Rc<RefCell<OpState>>> {
    let addr = scope as *const v8::Isolate as usize;
    ACTIVE_OP_STATE.with(|cell| {
        let guard = cell.borrow();
        let (cached_addr, state) = guard.as_ref()?;
        if *cached_addr == addr {
            Some(state.clone())
        } else {
            None
        }
    })
}

/// Isolate-level slot pointing at the currently entered `Vm`'s [`RealmSlots`].
/// Managed exclusively by [`ActiveRealmGuard`] so nested enters save/restore.
#[derive(Clone)]
pub(crate) struct ActiveRealmSlot(pub(crate) Rc<RefCell<Option<Rc<RealmSlots>>>>);

/// Recover the currently active realm's [`RealmSlots`] from an `&v8::Isolate`.
#[inline]
pub(crate) fn active_realm_slots(scope: &v8::Isolate) -> Option<Rc<RealmSlots>> {
    let cell = scope.get_slot::<ActiveRealmSlot>()?;
    cell.0.borrow().clone()
}

/// Recover [`RealmSlots`] from an entered `PinScope`: checks the current
/// `v8::Context`'s own slot first (handling cross-context V8 callbacks and
/// child contexts), falling back to the isolate's [`ActiveRealmSlot`].
#[inline]
pub(crate) fn realm_slots_from_scope(scope: &v8::PinScope<'_, '_>) -> Option<Rc<RealmSlots>> {
    scope
        .get_current_context()
        .get_slot::<RealmSlots>()
        .or_else(|| active_realm_slots(scope))
}

/// RAII guard pushing a `Vm`'s [`RealmSlots`] into the isolate's
/// [`ActiveRealmSlot`] (and cross-thread `active_realm_gate`) and restoring the
/// previous value on drop (supporting nested enters cleanly).
pub(crate) struct ActiveRealmGuard {
    slot: Rc<RefCell<Option<Rc<RealmSlots>>>>,
    prev: Option<Rc<RealmSlots>>,
    active_realm_gate: Arc<Mutex<u64>>,
    prev_realm_id: u64,
    isolate_mut: *mut v8::Isolate,
    cancel_termination_on_exit: bool,
    prev_op_state: Option<(usize, Rc<RefCell<OpState>>)>,
    prev_dom_host: Option<(usize, DomHostHandle)>,
    prev_dom_wrappers: Option<(usize, Rc<RefCell<DomWrapperTable>>)>,
}

impl ActiveRealmGuard {
    #[inline]
    pub(crate) fn enter(
        isolate: *mut v8::Isolate,
        slot: &Rc<RefCell<Option<Rc<RealmSlots>>>>,
        active_realm_gate: &Arc<Mutex<u64>>,
        realm: &Rc<RealmSlots>,
        cancel_termination_on_exit: bool,
    ) -> Self {
        let prev_realm_id = {
            let mut g = active_realm_gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *g, realm.realm_id)
        };
        let prev = slot.borrow_mut().replace(realm.clone());
        let next_op_state = realm
            .op_state
            .borrow()
            .as_ref()
            .map(|st| (isolate as usize, st.clone()));
        let next_dom_host = realm
            .dom_host
            .borrow()
            .as_ref()
            .map(|h| (isolate as usize, h.clone()));
        let next_dom_wrappers = Some((isolate as usize, realm.dom_wrappers.clone()));
        let prev_op_state =
            ACTIVE_OP_STATE.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next_op_state));
        let prev_dom_host =
            ACTIVE_DOM_HOST.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next_dom_host));
        let prev_dom_wrappers = ACTIVE_DOM_WRAPPERS
            .with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next_dom_wrappers));
        Self {
            slot: slot.clone(),
            prev,
            active_realm_gate: Arc::clone(active_realm_gate),
            prev_realm_id,
            isolate_mut: isolate,
            cancel_termination_on_exit,
            prev_op_state,
            prev_dom_host,
            prev_dom_wrappers,
        }
    }

    #[inline]
    pub(crate) fn was_nested(&self) -> bool {
        self.prev.is_some()
    }
}

impl Drop for ActiveRealmGuard {
    #[inline]
    fn drop(&mut self) {
        {
            let mut g = self
                .active_realm_gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *g = self.prev_realm_id;
        }
        // When exiting the outermost turn on a multi-context SharedIsolate,
        // clear any isolate-wide termination that landed right before we
        // released `active_realm_gate` so the next sibling realm starts clean.
        // SAFETY: `ActiveRealmGuard` drops AFTER `TurnExitCpedGuard` and BEFORE
        // `IsolateEnterGuard` while the isolate is entered and no inner borrow
        // of `isolate` remains live.
        if self.prev_realm_id == 0 && self.cancel_termination_on_exit {
            unsafe {
                (*self.isolate_mut).cancel_terminate_execution();
            }
        }
        *self.slot.borrow_mut() = self.prev.take();
        let prev_op_state = self.prev_op_state.take();
        ACTIVE_OP_STATE.with(|cell| {
            *cell.borrow_mut() = prev_op_state;
        });
        let prev_dom_host = self.prev_dom_host.take();
        ACTIVE_DOM_HOST.with(|cell| {
            *cell.borrow_mut() = prev_dom_host;
        });
        let prev_dom_wrappers = self.prev_dom_wrappers.take();
        ACTIVE_DOM_WRAPPERS.with(|cell| {
            *cell.borrow_mut() = prev_dom_wrappers;
        });
    }
}

/// RAII guard resetting V8's `ContinuationPreservedEmbedderData` (CPED) to
/// `undefined` when the outermost turn on a context finishes or unwinds, so a
/// terminated turn in Context A can never pin or leak `window` into Context B.
pub(crate) struct TurnExitCpedGuard {
    isolate: *mut v8::Isolate,
    context: *const v8::Global<v8::Context>,
    reset_on_drop: bool,
}

impl TurnExitCpedGuard {
    #[inline]
    pub(crate) fn new(
        isolate: &mut v8::OwnedIsolate,
        context: &v8::Global<v8::Context>,
        reset_on_drop: bool,
    ) -> Self {
        Self {
            isolate: &mut **isolate as *mut v8::Isolate,
            context: context as *const v8::Global<v8::Context>,
            reset_on_drop,
        }
    }
}

impl Drop for TurnExitCpedGuard {
    #[inline]
    fn drop(&mut self) {
        if self.reset_on_drop {
            // SAFETY: Constructed inside `SharedIsolate::enter_realm` /
            // `inspector_dispatch_for_context` AFTER `IsolateEnterGuard` and
            // dropped BEFORE `IsolateEnterGuard` and BEFORE the caller's
            // `&mut v8::OwnedIsolate` borrow ends, after the inner closure has
            // returned or unwound. `context` remains alive for the full guard.
            let isolate = unsafe { &mut *self.isolate };
            let context = unsafe { &*self.context };
            v8::scope_with_context!(cs, isolate, context);
            let undef: v8::Local<v8::Value> = v8::undefined(cs).into();
            cs.set_continuation_preserved_embedder_data(undef);
        }
    }
}

/// One V8 `OwnedIsolate` shared across 1..N [`super::Vm`] browsing contexts.
///
/// Single-threaded by design, owned via `Rc<RefCell<SharedIsolate>>`. All
/// isolate-wide callbacks, foreground-task registration, and V8 Inspector
/// plumbing are installed ONCE here; per-realm state lives in each `Vm`'s
/// [`RealmSlots`] and explicit `v8::MicrotaskQueueHandle`.
pub struct SharedIsolate {
    /// V8 Inspector bridge — MUST drop before `isolate`.
    pub(crate) inspector: Option<InspectorBridge>,
    pub(crate) next_context_group_id: i32,
    pub(crate) active_realm: Rc<RefCell<Option<Rc<RealmSlots>>>>,
    /// Cross-thread mutex recording the currently entered realm's `realm_id`
    /// (`0` when no realm is inside V8). Watchdogs on a `SharedIsolate` hold
    /// this lock across `terminate_execution()` so an async-parked realm's
    /// expired timer never terminates a sibling realm currently executing JS.
    pub(crate) active_realm_gate: Arc<Mutex<u64>>,
    pub(crate) active_contexts: usize,
    pub(crate) disposed_contexts: usize,
    pub(crate) has_heap_guard: bool,
    pub(crate) is_snapshot: bool,
    pub(crate) wedged: bool,
    pub(crate) fg_entry: Arc<ForegroundEntry>,
    pub(crate) fg_key: usize,
    pub(crate) active_js: Arc<AtomicBool>,
    pub(crate) cdp_terminated: Arc<AtomicBool>,
    /// `Option` so [`Self::mark_wedged`] can leak the isolate cleanly on drop
    /// (#332 watchdog wedge protection) without `ManuallyDrop` UB.
    isolate: Option<v8::OwnedIsolate>,
}

/// #332: intentionally leak a V8 handle/isolate when a watchdog cancel wedged
/// rusty_v8's isolate handle mutex — disposing would deadlock the session
/// thread forever. Wrapped in a named helper so intentional leaks grep cleanly.
#[inline]
pub(super) fn leak_wedged<T>(val: T) {
    let _ = std::mem::ManuallyDrop::new(val);
}

impl Drop for SharedIsolate {
    fn drop(&mut self) {
        if self.wedged {
            // #332: watchdog cancel wedged inside `terminate_execution()`,
            // holding rusty_v8's isolate handle mutex — disposing would block
            // forever. Leak inspector + isolate; keep fg_key registered so its
            // address cannot collide and `live_isolates()` stays honest.
            if let Some(insp) = self.inspector.take() {
                leak_wedged(insp);
            }
            if let Some(iso) = self.isolate.take() {
                leak_wedged(iso);
            }
            return;
        }
        // Deregister from foreground-task registry BEFORE dropping the isolate
        // so address reuse by a later isolate never routes into a dead queue.
        crate::foreground::deregister(self.fg_key);
        // Drop inspector BEFORE isolate while the isolate is entered.
        if let Some(insp) = self.inspector.take() {
            if let Some(iso) = self.isolate.as_mut() {
                let _enter = IsolateEnterGuard::new(iso);
                drop(insp);
            } else {
                drop(insp);
            }
        }
        drop(self.isolate.take());
        if std::env::var("DITING_REALM_HEAP_STATS")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(false)
        {
            eprintln!(
                "isolate dropped key={:x} registry_len={}",
                self.fg_key,
                crate::foreground::registry_len()
            );
        }
    }
}

impl SharedIsolate {
    /// Create a fresh non-snapshot `SharedIsolate`.
    pub fn new() -> Rc<RefCell<Self>> {
        Self::build(None).expect("fresh isolate creation is infallible")
    }

    /// Create a snapshot-backed `SharedIsolate` from a container baked by
    /// [`super::create_snapshot`] / [`super::create_snapshot_with_hooks`].
    pub fn from_snapshot(bytes: &'static [u8]) -> Result<Rc<RefCell<Self>>, SnapshotError> {
        Self::build(Some(bytes))
    }

    fn build(snapshot: Option<&'static [u8]>) -> Result<Rc<RefCell<Self>>, SnapshotError> {
        ensure_v8();
        let mut isolate = match snapshot {
            None => v8::Isolate::new(Default::default()),
            Some(bytes) => {
                let parts = snapshot::deconstruct(bytes)?;
                let params = v8::Isolate::create_params()
                    .snapshot_blob(v8::StartupData::from(parts.v8_blob))
                    .external_references(snapshot::external_references());
                v8::Isolate::new(params)
            }
        };
        let fg_key = {
            const _: () = assert!(
                std::mem::size_of::<v8::UnsafeRawIsolatePtr>() == std::mem::size_of::<usize>()
            );
            // SAFETY: pointer-sized transparent wrapper, asserted above.
            unsafe {
                std::mem::transmute::<v8::UnsafeRawIsolatePtr, usize>(isolate.as_raw_isolate_ptr())
            }
        };
        // Register BEFORE any other V8 call (deno #35408: allocations can trip
        // GC observers that post foreground tasks immediately).
        let fg_entry = crate::foreground::register(fg_key);
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);

        // Isolate-level stack-scoped counters.
        isolate.set_slot::<InternalCodegenBypassSlot>(InternalCodegenBypassSlot(Rc::new(
            Cell::new(0),
        )));
        isolate.set_slot::<TrustedFunctionArgsSlot>(TrustedFunctionArgsSlot(Rc::new(Cell::new(0))));
        isolate.set_slot::<InFunctionCtorSlot>(InFunctionCtorSlot(Rc::new(Cell::new(0))));

        // Active-realm pointer pushed/restored by `ActiveRealmGuard`.
        let active_realm = Rc::new(RefCell::new(None));
        isolate.set_slot::<ActiveRealmSlot>(ActiveRealmSlot(active_realm.clone()));

        // Install all 5 isolate-level callbacks ONCE per SharedIsolate.
        isolate.set_promise_reject_callback(promise_reject_callback);
        isolate.set_modify_code_generation_from_strings_callback(modify_code_generation_callback);
        isolate.set_allow_wasm_code_generation_callback(allow_wasm_code_generation_callback);
        isolate.set_host_import_module_dynamically_callback(dynamic::import_module_dynamically);
        isolate.set_host_initialize_import_meta_object_callback(
            initialize_import_meta_object_callback,
        );

        Ok(Rc::new(RefCell::new(Self {
            inspector: None,
            next_context_group_id: 1,
            active_realm,
            active_realm_gate: Arc::new(Mutex::new(0)),
            active_contexts: 0,
            disposed_contexts: 0,
            has_heap_guard: false,
            is_snapshot: snapshot.is_some(),
            wedged: false,
            fg_entry,
            fg_key,
            active_js: Arc::new(AtomicBool::new(false)),
            cdp_terminated: Arc::new(AtomicBool::new(false)),
            isolate: Some(isolate),
        })))
    }

    /// Number of currently live [`super::Vm`] contexts attached to this isolate.
    pub fn active_contexts(&self) -> usize {
        self.active_contexts
    }

    /// True if a watchdog cancel wedged this isolate (#332).
    pub fn is_wedged(&self) -> bool {
        self.wedged
    }

    /// Arm the #332 leak-degrade path so dropping this isolate and its contexts
    /// skips V8 disposal instead of deadlocking on rusty_v8's handle mutex.
    pub fn mark_wedged(&mut self) {
        self.wedged = true;
    }

    /// Whether the near-heap-limit callback has already been installed on this
    /// isolate (so multi-context hosts install it at most once per isolate).
    pub fn has_heap_guard(&self) -> bool {
        self.has_heap_guard
    }

    /// Record that the near-heap-limit callback has been installed on this
    /// isolate.
    pub fn set_heap_guard_installed(&mut self) {
        self.has_heap_guard = true;
    }

    /// Cross-thread terminate/cancel handle for this V8 Isolate.
    pub fn isolate_handle(&self) -> v8::IsolateHandle {
        self.isolate
            .as_ref()
            .expect("SharedIsolate has been disposed")
            .thread_safe_handle()
    }

    /// Raw isolate access under the enter/exit discipline (heap-limit guard
    /// installation, memory statistics, external-memory accounting).
    pub fn with_isolate<R>(&mut self, f: impl FnOnce(&mut v8::OwnedIsolate) -> R) -> R {
        let iso = self
            .isolate
            .as_mut()
            .expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        f(iso)
    }

    /// Raw isolate access under both enter/exit and `ActiveRealmGuard`
    /// discipline so callbacks invoked during the closure resolve `realm_slots`.
    pub(super) fn with_isolate_in_realm<R>(
        &mut self,
        realm_slots: &Rc<RealmSlots>,
        f: impl FnOnce(&mut v8::OwnedIsolate) -> R,
    ) -> R {
        let SharedIsolate {
            isolate,
            active_realm,
            active_realm_gate,
            active_contexts,
            ..
        } = self;
        let iso = isolate.as_mut().expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        let iso_ptr = &mut **iso as *mut v8::Isolate;
        let _realm = ActiveRealmGuard::enter(
            iso_ptr,
            active_realm,
            active_realm_gate,
            realm_slots,
            *active_contexts > 1,
        );
        f(iso)
    }

    /// Snapshot of V8 heap statistics for this isolate.
    pub fn heap_statistics(&mut self) -> v8::HeapStatistics {
        self.with_isolate(|iso| iso.get_heap_statistics())
    }

    /// Trigger a full GC + heap compaction via `low_memory_notification()`.
    pub fn shrink_heap(&mut self) {
        self.with_isolate(|iso| iso.low_memory_notification());
    }

    /// Clear any pending V8 execution termination flag on a healthy isolate so
    /// a subsequent sibling context turn cannot inherit a prior context's
    /// termination.
    pub fn cancel_terminate_execution(&mut self) {
        if self.wedged {
            return;
        }
        if let Some(iso) = self.isolate.as_mut() {
            iso.cancel_terminate_execution();
        }
    }

    pub(super) fn alloc_context_group_id(&mut self) -> i32 {
        let id = self.next_context_group_id;
        self.next_context_group_id = self.next_context_group_id.wrapping_add(1).max(1);
        id
    }

    pub(super) fn isolate_mut(&mut self) -> &mut v8::OwnedIsolate {
        self.isolate
            .as_mut()
            .expect("SharedIsolate has been disposed")
    }

    pub(super) fn has_pending_background_tasks(&mut self) -> bool {
        self.isolate_mut().has_pending_background_tasks()
    }

    /// Enter this isolate for a single `Vm` turn: balances `IsolateEnterGuard`,
    /// pushes `ActiveRealmGuard`, and resets CPED to `undefined` on outermost
    /// exit (normal return, error, termination, or panic unwind).
    pub(super) fn enter_realm<R>(
        &mut self,
        context: &v8::Global<v8::Context>,
        realm_slots: &Rc<RealmSlots>,
        f: impl FnOnce(&mut v8::OwnedIsolate, &v8::Global<v8::Context>, Option<&InspectorBridge>) -> R,
    ) -> R {
        let SharedIsolate {
            isolate,
            inspector,
            active_realm,
            active_realm_gate,
            active_contexts,
            ..
        } = self;
        let iso = isolate.as_mut().expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        let iso_ptr = &mut **iso as *mut v8::Isolate;
        let _realm = ActiveRealmGuard::enter(
            iso_ptr,
            active_realm,
            active_realm_gate,
            realm_slots,
            *active_contexts > 1,
        );
        let _cped = TurnExitCpedGuard::new(iso, context, !_realm.was_nested());
        f(iso, context, inspector.as_ref())
    }

    /// Lazily create the `InspectorBridge` on this isolate and idempotently
    /// register `context` under `context_group_id`.
    pub(super) fn ensure_inspector_for_context(
        &mut self,
        context: &v8::Global<v8::Context>,
        context_group_id: i32,
    ) -> &mut InspectorBridge {
        let SharedIsolate {
            isolate,
            inspector,
            active_js,
            cdp_terminated,
            ..
        } = self;
        let iso = isolate.as_mut().expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        let bridge = inspector.get_or_insert_with(|| {
            InspectorBridge::create(iso, active_js.clone(), cdp_terminated.clone())
        });
        bridge.register_context(iso, context, context_group_id);
        bridge
    }

    /// Dispatch a CDP message to V8 Inspector for `context_group_id` with this
    /// realm's `ActiveRealmGuard` active and CPED reset on exit.
    pub(super) fn inspector_dispatch_for_context(
        &mut self,
        context: &v8::Global<v8::Context>,
        realm_slots: &Rc<RealmSlots>,
        context_group_id: i32,
        call_id: i32,
        message: &str,
    ) -> Result<String, String> {
        let SharedIsolate {
            isolate,
            inspector,
            active_realm,
            active_realm_gate,
            active_contexts,
            active_js,
            cdp_terminated,
            ..
        } = self;
        let iso = isolate.as_mut().expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        let iso_ptr = &mut **iso as *mut v8::Isolate;
        let _realm = ActiveRealmGuard::enter(
            iso_ptr,
            active_realm,
            active_realm_gate,
            realm_slots,
            *active_contexts > 1,
        );
        let _cped = TurnExitCpedGuard::new(iso, context, !_realm.was_nested());
        let bridge = inspector.get_or_insert_with(|| {
            InspectorBridge::create(iso, active_js.clone(), cdp_terminated.clone())
        });
        bridge.register_context(iso, context, context_group_id);
        let res = bridge.dispatch_for_group(context_group_id, call_id, message);
        bridge.drain_interrupt_queue();
        res
    }

    /// Deterministic zero-leak teardown of one [`super::Vm`] context while the
    /// `OwnedIsolate` is still alive.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn teardown_context(
        &mut self,
        context: &mut Option<v8::Global<v8::Context>>,
        settle_fn: &mut Option<v8::Global<v8::Function>>,
        microtask_queue: &mut Option<v8::MicrotaskQueueHandle>,
        ops: &mut Option<crate::op_reg::OpSet>,
        realm_slots: &Rc<RealmSlots>,
        context_group_id: i32,
        keep_isolate_alive: bool,
    ) {
        crate::foreground::remove_waker(&self.fg_entry, context_group_id);

        if self.wedged {
            realm_slots.clear_globals();
            if let Some(f) = settle_fn.take() {
                leak_wedged(f);
            }
            if let Some(c) = context.take() {
                leak_wedged(c);
            }
            if let Some(mq) = microtask_queue.take() {
                leak_wedged(mq);
            }
            if let Some(op_set) = ops.take() {
                leak_wedged(op_set);
            }
            self.active_contexts = self.active_contexts.saturating_sub(1);
            return;
        }

        let SharedIsolate {
            isolate,
            inspector,
            active_realm,
            active_realm_gate,
            active_contexts,
            disposed_contexts,
            ..
        } = self;

        if let Some(iso) = isolate.as_mut() {
            let _enter = IsolateEnterGuard::new(iso);
            {
                let iso_ptr = &mut **iso as *mut v8::Isolate;
                let _realm = ActiveRealmGuard::enter(
                    iso_ptr,
                    active_realm,
                    active_realm_gate,
                    realm_slots,
                    false,
                );
                if let Some(ctx_global) = context.as_ref() {
                    v8::scope_with_context!(cs, iso, ctx_global);
                    let undef: v8::Local<v8::Value> = v8::undefined(cs).into();
                    cs.set_continuation_preserved_embedder_data(undef);
                    let local_ctx = cs.get_current_context();
                    // Sever `globalThis._OPS` before detaching slots so late
                    // host/GC callbacks in this dying realm cannot reach ops.
                    let global = local_ctx.global(cs);
                    if let Some(k) = v8::String::new(cs, "_OPS") {
                        let _ = global.delete(cs, k.into());
                    }
                    if let Some(insp) = inspector.as_mut() {
                        insp.context_destroyed(local_ctx, context_group_id);
                    }
                    local_ctx.clear_all_slots();
                    // When this SharedIsolate outlives the dying Vm, keep the
                    // emptied `OpSet` (`Vec<Box<OpCtx>>`) alive at its stable
                    // heap addresses until V8 actually GCs `local_ctx` (or
                    // disposes the isolate), preventing any `v8::External`
                    // use-after-free from deferred FinalizationRegistry tasks
                    // while freeing 100% of `OpState` (`JsState`/DOM/CSS) now.
                    if keep_isolate_alive {
                        if let Some(mut op_set) = ops.take() {
                            if let Ok(mut st) = op_set.state().try_borrow_mut() {
                                st.clear();
                            }
                            op_set.detach_state();
                            let weak = v8::Weak::with_guaranteed_finalizer(
                                cs,
                                local_ctx,
                                Box::new(move || {
                                    drop(op_set);
                                }),
                            );
                            let _pinned = std::mem::ManuallyDrop::new(weak);
                        }
                    }
                }
                {
                    v8::scope!(let hs, iso);
                    realm_slots.clear_with_scope(hs);
                }
            }

            // Explicitly drop V8 handles belonging to this context while the
            // isolate is alive and entered (`context` before `microtask_queue`).
            drop(settle_fn.take());
            drop(context.take());
            drop(microtask_queue.take());

            iso.clear_kept_objects();

            *active_contexts = active_contexts.saturating_sub(1);
            *disposed_contexts += 1;

            // When sibling contexts or an external pool handle keep this
            // isolate alive, nudge V8 GC to reclaim the disposed context.
            if *active_contexts > 0 || keep_isolate_alive {
                iso.memory_pressure_notification(v8::MemoryPressureLevel::Moderate);
                let used = iso.get_heap_statistics().used_heap_size();
                if (*disposed_contexts).is_multiple_of(SHARED_DISPOSE_GC_CADENCE)
                    || used > SHARED_DISPOSE_LOW_MEM_THRESHOLD_BYTES
                {
                    iso.low_memory_notification();
                }
            }
        } else {
            realm_slots.clear_globals();
            drop(settle_fn.take());
            drop(context.take());
            drop(microtask_queue.take());
            *active_contexts = active_contexts.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::{ModuleLoadResponse, ModuleLoader, ModuleLoaderError, ModuleSource};
    use crate::op_reg::{OpCtx, OpDecl};
    use crate::vm::Vm;
    use std::collections::HashMap;
    use std::future::Future;
    use std::task::{Context, Poll, Wake, Waker};
    use url::Url;

    struct MapLoader {
        files: HashMap<String, String>,
        token: Arc<()>,
    }

    impl ModuleLoader for MapLoader {
        fn resolve(&self, specifier: &str, referrer: &str) -> Result<Url, ModuleLoaderError> {
            Url::parse(specifier)
                .or_else(|_| Url::parse(referrer).and_then(|base| base.join(specifier)))
                .map_err(|_| ModuleLoaderError::generic(format!("bad specifier {specifier:?}")))
        }

        fn load(&self, url: &Url, _maybe_referrer: Option<&str>) -> ModuleLoadResponse {
            let _ = &self.token;
            match self.files.get(url.as_str()) {
                Some(code) => ModuleLoadResponse::Sync(Ok(ModuleSource {
                    code: code.clone(),
                    module_url_found: Some(url.clone()),
                })),
                None => ModuleLoadResponse::Sync(Err(ModuleLoaderError::generic(format!(
                    "not found: {url}"
                )))),
            }
        }
    }

    fn block_on_sync<F: Future>(fut: F) -> F::Output {
        let mut cx = Context::from_waker(Waker::noop());
        let mut fut = Box::pin(fut);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::hint::spin_loop(),
            }
        }
    }

    struct TagState(String);

    unsafe extern "C" fn op_read_tag_slow(info: *const v8::FunctionCallbackInfo) {
        let info = unsafe { &*info };
        let parts = info.get_parts();
        let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
        let mut rv = v8::ReturnValue::from_function_callback_info(info);
        v8::callback_scope!(unsafe scope, info);
        let ext = v8::Local::<v8::External>::try_from(args.data()).expect("OpCtx external");
        let opctx = unsafe { &*(ext.value() as *const OpCtx) };
        let from_opctx = opctx
            .state
            .borrow()
            .try_borrow::<TagState>()
            .map(|t| t.0.clone())
            .unwrap_or_default();
        let from_with_op_state = crate::webidl::with_op_state(scope, |st| {
            st.borrow()
                .try_borrow::<TagState>()
                .map(|t| t.0.clone())
                .unwrap_or_default()
        })
        .unwrap_or_default();
        let combined = format!("{from_opctx}|{from_with_op_state}");
        rv.set(v8::String::new(scope, &combined).unwrap().into());
    }

    fn op_read_tag_impl(_info: *const v8::FunctionCallbackInfo) -> usize {
        0
    }

    fn make_tag_op_decl() -> OpDecl {
        OpDecl::new("op_read_tag", 0, op_read_tag_slow, op_read_tag_impl)
    }

    #[test]
    fn two_contexts_on_one_shared_isolate_are_fully_isolated() {
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared.clone());

        assert_eq!(shared.borrow().active_contexts(), 2);
        assert!(vm_a.is_shared_isolate());
        assert!(vm_b.is_shared_isolate());
        assert_ne!(vm_a.context_group_id(), vm_b.context_group_id());

        // 1. Independent globals
        vm_a.eval_string("globalThis.x = 'from-A'").unwrap();
        vm_b.eval_string("globalThis.x = 'from-B'").unwrap();
        assert_eq!(vm_a.eval_string("globalThis.x").unwrap(), "from-A");
        assert_eq!(vm_b.eval_string("globalThis.x").unwrap(), "from-B");

        // 2. Independent OpState & installed ops (both OpCtx and webidl::with_op_state)
        let state_a = vm_a.install_ops(vec![make_tag_op_decl()]);
        state_a.borrow_mut().put(TagState("realm-A".into()));
        let state_b = vm_b.install_ops(vec![make_tag_op_decl()]);
        state_b.borrow_mut().put(TagState("realm-B".into()));
        assert_eq!(
            vm_a.eval_string("globalThis.op_read_tag()").unwrap(),
            "realm-A|realm-A"
        );
        assert_eq!(
            vm_b.eval_string("globalThis.op_read_tag()").unwrap(),
            "realm-B|realm-B"
        );

        // 3. Independent MicrotaskQueues
        vm_a.eval_string(
            "globalThis.mt = 0; Promise.resolve().then(() => { globalThis.mt += 1; })",
        )
        .unwrap();
        vm_b.eval_string(
            "globalThis.mt = 0; Promise.resolve().then(() => { globalThis.mt += 10; })",
        )
        .unwrap();
        assert_eq!(vm_a.eval_string("globalThis.mt").unwrap(), "0");
        assert_eq!(vm_b.eval_string("globalThis.mt").unwrap(), "0");
        // Polling A drains ONLY A's microtasks.
        vm_a.poll().unwrap();
        assert_eq!(vm_a.eval_string("globalThis.mt").unwrap(), "1");
        assert_eq!(vm_b.eval_string("globalThis.mt").unwrap(), "0");
        // Polling B drains B's microtasks.
        vm_b.poll().unwrap();
        assert_eq!(vm_a.eval_string("globalThis.mt").unwrap(), "1");
        assert_eq!(vm_b.eval_string("globalThis.mt").unwrap(), "10");

        // 4. Independent unhandled rejection routing (`promise_reject_callback`)
        vm_a.eval_string(
            "globalThis.rejs = []; \
             __diting_set_unhandled_rejection_handler((p, r) => globalThis.rejs.push(String(r))); \
             Promise.reject('boom-A');",
        )
        .unwrap();
        vm_b.eval_string(
            "globalThis.rejs = []; \
             __diting_set_unhandled_rejection_handler((p, r) => globalThis.rejs.push(String(r))); \
             Promise.reject('boom-B');",
        )
        .unwrap();
        vm_a.poll().unwrap();
        assert_eq!(
            vm_a.eval_string("globalThis.rejs.join(',')").unwrap(),
            "boom-A"
        );
        assert_eq!(
            vm_b.eval_string("globalThis.rejs.join(',')").unwrap(),
            "",
            "polling A must not dispatch B's rejection"
        );
        vm_b.poll().unwrap();
        assert_eq!(
            vm_b.eval_string("globalThis.rejs.join(',')").unwrap(),
            "boom-B"
        );
        assert_eq!(
            vm_a.eval_string("globalThis.rejs.join(',')").unwrap(),
            "boom-A",
            "polling B must not double-route into A"
        );

        // 5. Independent ModuleMaps + dynamic import()
        let token = Arc::new(());
        let mut files_a = HashMap::new();
        files_a.insert(
            "https://a.test/dep.js".to_string(),
            "export const val = 'mod-A';".to_string(),
        );
        let mut files_b = HashMap::new();
        files_b.insert(
            "https://b.test/dep.js".to_string(),
            "export const val = 'mod-B';".to_string(),
        );
        vm_a.install_modules(Rc::new(MapLoader {
            files: files_a,
            token: token.clone(),
        }));
        vm_b.install_modules(Rc::new(MapLoader {
            files: files_b,
            token,
        }));

        vm_a.eval_string(
            "globalThis.modOut = ''; \
             import('https://a.test/dep.js').then(m => { globalThis.modOut = m.val; });",
        )
        .unwrap();
        vm_b.eval_string(
            "globalThis.modOut = ''; \
             import('https://b.test/dep.js').then(m => { globalThis.modOut = m.val; });",
        )
        .unwrap();
        // A cannot import B's URL (returns loader error via A's ModuleMap).
        vm_a.eval_string(
            "globalThis.crossErr = ''; \
             import('https://b.test/dep.js').catch(e => { globalThis.crossErr = String(e); });",
        )
        .unwrap();
        for _ in 0..3 {
            vm_a.poll().unwrap();
            vm_b.poll().unwrap();
        }
        assert_eq!(vm_a.eval_string("globalThis.modOut").unwrap(), "mod-A");
        assert_eq!(vm_b.eval_string("globalThis.modOut").unwrap(), "mod-B");
        assert!(
            vm_a.eval_string("globalThis.crossErr")
                .unwrap()
                .contains("not found"),
            "A's dynamic import must consult only A's ModuleMap"
        );

        // 6. CPED reset between turns
        vm_a.with_scope(|s| {
            let sentinel = v8::String::new(s, "leaked-cped").unwrap();
            s.set_continuation_preserved_embedder_data(sentinel.into());
            assert_eq!(
                s.get_continuation_preserved_embedder_data()
                    .to_rust_string_lossy(s),
                "leaked-cped"
            );
        });
        vm_b.with_scope(|s| {
            assert!(
                s.get_continuation_preserved_embedder_data().is_undefined(),
                "CPED must reset to undefined on turn exit before entering Context B"
            );
        });
        vm_a.with_scope(|s| {
            assert!(
                s.get_continuation_preserved_embedder_data().is_undefined(),
                "CPED must also reset before re-entering Context A on a new turn"
            );
        });
    }

    #[test]
    fn context_churn_on_one_shared_isolate_reclaims_memory_and_drops_slots() {
        let shared = SharedIsolate::new();
        let mut anchor = Vm::new_in_shared_isolate(shared.clone());
        anchor.eval_string("globalThis.anchor = 'alive'").unwrap();

        let mut op_state_weaks = Vec::new();
        let mut module_map_weaks = Vec::new();
        let mut loader_weaks = Vec::new();
        let mut realm_weaks = Vec::new();
        let mut eval_futures = Vec::new();

        // Warm up 4 cycles before recording heap baseline so V8's initial
        // compilation/shared-space allocations settle.
        let mut used_after_warmup: usize = 0;

        for i in 0..32_usize {
            let mut vm = Vm::new_in_shared_isolate(shared.clone());
            let state = vm.install_ops(vec![make_tag_op_decl()]);
            state.borrow_mut().put(TagState(format!("churn-{i}")));
            op_state_weaks.push(Rc::downgrade(&state));
            drop(state);

            let token = Arc::new(());
            let loader: Rc<dyn ModuleLoader> = Rc::new(MapLoader {
                files: HashMap::new(),
                token,
            });
            loader_weaks.push(Rc::downgrade(&loader));
            vm.install_modules(loader);

            let map_weak = vm
                .realm_slots()
                .modules
                .borrow()
                .as_ref()
                .map(Rc::downgrade)
                .expect("ModuleMap installed");
            module_map_weaks.push(map_weak);
            realm_weaks.push(Rc::downgrade(vm.realm_slots()));

            // Allocate ~512 KiB of transient JS heap + start an unsettled TLA module.
            vm.eval_string(
                "globalThis.garbage = new Array(2000).fill('x'.repeat(256)); \
                 globalThis.op_read_tag()",
            )
            .unwrap();
            let id = block_on_sync(vm.load_side_es_module_from_code(
                &format!("https://churn.test/{i}.js"),
                "await new Promise(() => {});".to_string(),
            ))
            .expect("tla module loads");
            let mut fut = Box::pin(vm.mod_evaluate(id));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
            eval_futures.push(fut);

            drop(vm);

            // Immediately after drop, EVERY Rc owned by the dropped context
            // must already be at strong_count == 0 (no ContextAnnex / TLA cycles).
            assert_eq!(
                op_state_weaks[i].strong_count(),
                0,
                "OpState leaked at churn iteration {i}"
            );
            assert_eq!(
                module_map_weaks[i].strong_count(),
                0,
                "ModuleMap leaked at churn iteration {i}"
            );
            assert_eq!(
                loader_weaks[i].strong_count(),
                0,
                "ModuleLoader leaked at churn iteration {i}"
            );
            assert_eq!(
                realm_weaks[i].strong_count(),
                0,
                "RealmSlots leaked at churn iteration {i}"
            );

            if i == 3 {
                shared.borrow_mut().shrink_heap();
                used_after_warmup = shared.borrow_mut().heap_statistics().used_heap_size();
            }
        }

        // Every unsettled TLA future must resolve as Terminated once its Vm dropped.
        let mut cx = Context::from_waker(Waker::noop());
        for (i, fut) in eval_futures.iter_mut().enumerate() {
            assert_eq!(
                fut.as_mut().poll(&mut cx),
                Poll::Ready(Err(crate::modules::ModuleEvalError::Terminated)),
                "unsettled TLA future {i} did not terminate on Vm::drop"
            );
        }

        assert_eq!(shared.borrow().active_contexts(), 1);
        assert_eq!(anchor.eval_string("globalThis.anchor").unwrap(), "alive");

        let used_final = shared.borrow_mut().heap_statistics().used_heap_size();
        // 32 iterations * ~512 KiB = >16 MiB allocated; bounded heap proves
        // disposed contexts were reclaimed rather than growing monotonically.
        let growth_budget = used_after_warmup + 12 * 1024 * 1024;
        assert!(
            used_final <= growth_budget,
            "shared isolate heap grew monotonically across 32 churned contexts: warmup={used_after_warmup}, final={used_final}, budget={growth_budget}"
        );
    }

    #[test]
    fn dropping_last_vm_disposes_shared_isolate() {
        let baseline = crate::live_isolates();
        let shared = SharedIsolate::new();
        let fg_key = shared.borrow().fg_key;
        let shared_weak = Rc::downgrade(&shared);

        let vm_a = Vm::new_in_shared_isolate(shared.clone());
        let vm_b = Vm::new_in_shared_isolate(shared);
        assert!(crate::foreground::is_registered(fg_key));
        assert!(crate::live_isolates() >= 1);

        drop(vm_a);
        assert_eq!(
            shared_weak.strong_count(),
            1,
            "SharedIsolate stays alive while vm_b still holds it"
        );
        assert!(crate::foreground::is_registered(fg_key));

        drop(vm_b);
        assert_eq!(
            shared_weak.strong_count(),
            0,
            "dropping last Vm must dispose SharedIsolate"
        );
        assert!(
            !crate::foreground::is_registered(fg_key),
            "foreground registry entry must be removed on SharedIsolate drop"
        );

        // Under parallel cargo test a sibling thread may momentarily hold a Vm;
        // wait briefly for sibling tests to finish and verify live_isolates
        // returned to (or below) baseline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while crate::live_isolates() > baseline && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(
            crate::live_isolates() <= baseline,
            "live_isolates() did not return to baseline: now={} baseline={baseline}",
            crate::live_isolates()
        );
    }

    #[test]
    fn foreground_wakers_do_not_clobber_sibling_contexts() {
        struct CountWaker(std::sync::atomic::AtomicUsize);
        impl Wake for CountWaker {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }

        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared.clone());

        let count_a = Arc::new(CountWaker(std::sync::atomic::AtomicUsize::new(0)));
        let count_b = Arc::new(CountWaker(std::sync::atomic::AtomicUsize::new(0)));
        let waker_a = Waker::from(count_a.clone());
        let waker_b = Waker::from(count_b.clone());
        let mut cx_a = Context::from_waker(&waker_a);
        let mut cx_b = Context::from_waker(&waker_b);

        vm_a.poll_event_loop(&mut cx_a).unwrap();
        vm_b.poll_event_loop(&mut cx_b).unwrap();

        let fg_entry = shared.borrow().fg_entry.clone();
        let before_a = count_a.0.load(std::sync::atomic::Ordering::SeqCst);
        let before_b = count_b.0.load(std::sync::atomic::Ordering::SeqCst);
        // Both contexts' wakers must be registered concurrently and woken together.
        assert_eq!(crate::foreground::wake_all_for_test(&fg_entry), 2);
        assert_eq!(
            count_a.0.load(std::sync::atomic::Ordering::SeqCst),
            before_a + 1
        );
        assert_eq!(
            count_b.0.load(std::sync::atomic::Ordering::SeqCst),
            before_b + 1
        );

        // After dropping A, A's waker is removed while B's stays active (note:
        // dropping A may itself post V8 GC foreground tasks waking B).
        drop(vm_a);
        let a_after_drop = count_a.0.load(std::sync::atomic::Ordering::SeqCst);
        let b_before_wake = count_b.0.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(crate::foreground::wake_all_for_test(&fg_entry), 1);
        assert_eq!(
            count_a.0.load(std::sync::atomic::Ordering::SeqCst),
            a_after_drop,
            "dropped context A's waker must not be woken again"
        );
        assert!(
            count_b.0.load(std::sync::atomic::Ordering::SeqCst) > b_before_wake,
            "surviving context B's waker must be woken"
        );

        let mut vm_c = Vm::new_in_shared_isolate(shared);
        let count_c = Arc::new(CountWaker(std::sync::atomic::AtomicUsize::new(0)));
        let waker_c = Waker::from(count_c.clone());
        let mut cx_c = Context::from_waker(&waker_c);
        vm_c.poll_event_loop(&mut cx_c).unwrap();
        let b_before_bc = count_b.0.load(std::sync::atomic::Ordering::SeqCst);
        let c_before_bc = count_c.0.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(crate::foreground::wake_all_for_test(&fg_entry), 2);
        assert!(count_b.0.load(std::sync::atomic::Ordering::SeqCst) > b_before_bc);
        assert!(count_c.0.load(std::sync::atomic::Ordering::SeqCst) > c_before_bc);

        drop(vm_b);
        drop(vm_c);
        assert_eq!(crate::foreground::wake_all_for_test(&fg_entry), 0);
    }

    #[test]
    fn inspector_supports_multiple_contexts_and_context_destroyed() {
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared.clone());

        let notifs_a = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let notifs_b = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        {
            let sink_a = notifs_a.clone();
            vm_a.attach_inspector(Arc::new(move |m| sink_a.lock().unwrap().push(m)));
            let sink_b = notifs_b.clone();
            vm_b.attach_inspector(Arc::new(move |m| sink_b.lock().unwrap().push(m)));
        }

        vm_a.eval_string("globalThis.who = 'A'").unwrap();
        vm_b.eval_string("globalThis.who = 'B'").unwrap();

        let res_a = vm_a
            .inspector_dispatch(
                1,
                r#"{"id":1,"method":"Runtime.evaluate","params":{"expression":"globalThis.who","contextId":1}}"#,
            )
            .unwrap();
        let res_b = vm_b
            .inspector_dispatch(
                2,
                r#"{"id":2,"method":"Runtime.evaluate","params":{"expression":"globalThis.who","contextId":2}}"#,
            )
            .unwrap();

        assert!(
            res_a.contains("\"A\""),
            "unexpected inspector A reply: {res_a}"
        );
        assert!(
            res_b.contains("\"B\""),
            "unexpected inspector B reply: {res_b}"
        );

        // Group isolation: session A cannot evaluate in context 2 (owned by group B).
        let cross = vm_a
            .inspector_dispatch(
                3,
                r#"{"id":3,"method":"Runtime.evaluate","params":{"expression":"globalThis.who","contextId":2}}"#,
            )
            .unwrap();
        assert!(
            cross.contains("\"error\""),
            "group A must not access group B's execution context: {cross}"
        );
        // Each sink received its own Runtime.executionContextCreated notification.
        assert!(
            notifs_a
                .lock()
                .unwrap()
                .iter()
                .any(|n| n.contains("executionContextCreated")),
            "sink A must receive executionContextCreated"
        );
        assert!(
            notifs_b
                .lock()
                .unwrap()
                .iter()
                .any(|n| n.contains("executionContextCreated")),
            "sink B must receive executionContextCreated"
        );

        // Dropping A invokes `context_destroyed` cleanly while B stays usable.
        drop(vm_a);
        let res_b2 = vm_b
            .inspector_dispatch(
                4,
                r#"{"id":4,"method":"Runtime.evaluate","params":{"expression":"globalThis.who + '!'","contextId":2}}"#,
            )
            .unwrap();
        assert!(
            res_b2.contains("\"B!\""),
            "unexpected inspector B reply after A dropped: {res_b2}"
        );
    }
}
