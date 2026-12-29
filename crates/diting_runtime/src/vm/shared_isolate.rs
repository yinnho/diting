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

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::driver::OpDriver;
use crate::foreground::ForegroundEntry;
use crate::inspector::InspectorBridge;
use crate::modules::dynamic;
use crate::modules::eval::PendingEvalTable;
use crate::modules::map::{ModuleMap, initialize_import_meta_object_callback};
use crate::snapshot::{self, SnapshotError};
use crate::state::OpState;

use super::{
    InFunctionCtorSlot, InternalCodegenBypassSlot, IsolateEnterGuard, TrustedFunctionArgsSlot,
    WsIframeCspVerifiedSlot, allow_wasm_code_generation_callback, ensure_v8,
    modify_code_generation_callback, promise_reject_callback,
};

/// V8 heap threshold (16 MiB) above which disposing a context on a shared
/// isolate triggers a full `low_memory_notification()` immediately rather than
/// waiting for the periodic every-4-disposals cadence.
const SHARED_DISPOSE_LOW_MEM_THRESHOLD_BYTES: usize = 64 * 1024 * 1024;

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

/// Per-realm embedder attachment (e.g. `diting_webidl::WebidlRealmState`),
/// kept type-erased inside `diting_runtime` so the V8 substrate stays free of
/// WebIDL, DOM, or CSS crate dependencies.
pub trait RealmAttachment: Any {
    /// Install this attachment as the active realm state for `isolate_addr` on
    /// the current thread (called by `ActiveRealmGuard::enter` and on restore).
    fn activate(self: Rc<Self>, isolate_addr: usize);
    /// Clear the current thread's active realm state (called when exiting to a
    /// bare realm or outer non-entered scope).
    fn deactivate(&self);
    /// Drain pending GC weak-callback queues (e.g. DOM wrapper finalizers).
    fn drain_gc(&self);
    /// Pump due native timers and at most one native macrotask directly from
    /// Rust inside `Vm::poll` / `Vm::poll_event_loop` (before microtask
    /// checkpoint), eliminating per-task `op_sleep(0)` JS Promise trampolines.
    /// Returns `true` when any timer or macrotask ran.
    fn pump_native_turn(&self, _scope: &mut v8::PinScope<'_, '_>) -> bool {
        false
    }
    /// Milliseconds until the next native macrotask (`Some(0)`) or earliest
    /// pending timer deadline (`Some(ms)`), or `None` when both are empty.
    fn next_native_timer_delay_ms(&self) -> Option<u64> {
        None
    }
    /// Clear all `v8::Global`-bearing child contexts while the isolate is entered.
    fn clear_with_scope(&self, scope: &mut v8::PinScope<'_, '_, ()>);
    /// Clear all `v8::Global`-bearing tables without entering V8.
    fn clear_globals(&self);
    /// Downcast entry point for the concrete embedder state.
    fn as_any(&self) -> &dyn Any;
}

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
    pub(crate) attachment: RefCell<Option<Rc<dyn RealmAttachment>>>,
    pub(crate) modules: RefCell<Option<Rc<ModuleMap>>>,
    pub(crate) pending_eval: Rc<RefCell<PendingEvalTable>>,
}

impl RealmSlots {
    pub(crate) fn new(context_group_id: i32) -> Self {
        Self {
            realm_id: NEXT_REALM_ID.fetch_add(1, Ordering::Relaxed),
            context_group_id,
            driver: Rc::new(RefCell::new(OpDriver::new())),
            rejections: Rc::new(RefCell::new(RejectionState::default())),
            op_state: RefCell::new(None),
            attachment: RefCell::new(None),
            modules: RefCell::new(None),
            pending_eval: Rc::new(RefCell::new(PendingEvalTable::default())),
        }
    }

    /// Clear all child contexts' `ContextAnnex` slots and every `v8::Global`-
    /// bearing table inside this realm bundle while the isolate is entered.
    pub(crate) fn clear_with_scope(&self, scope: &mut v8::PinScope<'_, '_, ()>) {
        if let Some(att) = self.attachment.borrow_mut().take() {
            att.clear_with_scope(scope);
            att.deactivate();
        }
        self.clear_non_context_tables();
    }

    /// Clear every Rust-side and `v8::Global`-bearing table without entering
    /// V8 (used on #332 wedged teardown or before snapshot blob serialization).
    pub(crate) fn clear_globals(&self) {
        if let Some(att) = self.attachment.borrow_mut().take() {
            att.clear_globals();
            att.deactivate();
        }
        self.clear_non_context_tables();
    }

    fn clear_non_context_tables(&self) {
        self.rejections.borrow_mut().clear();
        if let Some(map) = self.modules.borrow_mut().take() {
            map.clear_globals();
        }
        self.pending_eval.borrow_mut().clear();
        *self.driver.borrow_mut() = OpDriver::new();
        self.op_state.borrow_mut().take();
        ACTIVE_OP_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
        ACTIVE_ATTACHMENT.with(|cell| {
            if let Some((_, att)) = cell.borrow_mut().take() {
                att.deactivate();
            }
        });
    }
}

thread_local! {
    /// Fast thread-local mirror of `(isolate_ptr, active_realm.op_state)`
    /// updated on `ActiveRealmGuard::enter`/`Drop`. Lets `with_op_state`
    /// resolve the active realm's `OpState` in a single pointer compare + `Rc`
    /// clone without touching V8's `Isolate::get_slot` or `RealmSlots`'s `RefCell`.
    static ACTIVE_OP_STATE: RefCell<Option<(usize, Rc<RefCell<OpState>>)>> =
        const { RefCell::new(None) };
    /// Fast thread-local mirror of `(isolate_ptr, active_realm.attachment)` so
    /// nested `ActiveRealmGuard` enters cleanly save and restore the embedder's
    /// thread-local active state without heap allocation.
    static ACTIVE_ATTACHMENT: RefCell<Option<(usize, Rc<dyn RealmAttachment>)>> =
        const { RefCell::new(None) };
}

/// Stable numeric identity of the underlying C++ `v8::Isolate*`.
///
/// `v8::Isolate` in `rusty_v8` is a `#[repr(transparent)]` wrapper around
/// `NonNull<RealIsolate>`, and `CallbackScope`/`FastApiCallbackOptions` yield
/// references to temporary stack wrappers rather than `&OwnedIsolate`. Taking
/// `iso as *const v8::Isolate as usize` therefore compares stack addresses and
/// misses TLS caches 100% of the time; this helper extracts the underlying C++
/// `RealIsolate*` pointer value instead.
#[inline]
pub fn isolate_identity(iso: &v8::Isolate) -> usize {
    const _: () =
        assert!(std::mem::size_of::<v8::UnsafeRawIsolatePtr>() == std::mem::size_of::<usize>());
    // SAFETY: `UnsafeRawIsolatePtr` is a pointer-sized transparent wrapper.
    unsafe { std::mem::transmute::<v8::UnsafeRawIsolatePtr, usize>(iso.as_raw_isolate_ptr()) }
}

/// Fast path for [`with_op_state`]: matches `scope` against the thread-local
/// active realm cache before falling back to V8 isolate slots.
#[inline]
pub fn active_op_state_fast(scope: &v8::Isolate) -> Option<Rc<RefCell<OpState>>> {
    let addr = isolate_identity(scope);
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

/// Borrow the active realm's [`OpState`] cell from any V8 callback scope.
#[inline]
pub fn with_op_state<R>(
    scope: &v8::Isolate,
    f: impl FnOnce(&Rc<RefCell<OpState>>) -> R,
) -> Option<R> {
    let slot = active_op_state_fast(scope)
        .or_else(|| active_realm_slots(scope).and_then(|realm| realm.op_state.borrow().clone()))?;
    Some(f(&slot))
}

/// Borrow the current context's [`OpState`] cell from an entered `PinScope`:
/// checks fast TLS first (when inside `ActiveRealmGuard`), falling back to the
/// current `v8::Context`'s own `RealmSlots` (handling V8 foreground tasks that
/// run outside `ActiveRealmGuard`).
#[inline]
pub fn with_op_state_from_scope<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&Rc<RefCell<OpState>>) -> R,
) -> Option<R> {
    let slot = active_op_state_fast(scope).or_else(|| {
        realm_slots_from_scope(scope).and_then(|realm| realm.op_state.borrow().clone())
    })?;
    Some(f(&slot))
}

/// Copy the parent context's [`RealmSlots`] onto a child context (popup,
/// module worker, AudioWorklet) so cross-context callbacks resolve the same
/// realm bundle.
pub fn inherit_realm_slots(parent: v8::Local<'_, v8::Context>, child: v8::Local<'_, v8::Context>) {
    if let Some(parent_slots) = parent.get_slot::<RealmSlots>() {
        child.set_slot(parent_slots);
    }
}

/// Read the [`RealmAttachment`] installed on `ctx`, if any.
#[inline]
pub fn realm_attachment_from_context(
    ctx: v8::Local<'_, v8::Context>,
) -> Option<Rc<dyn RealmAttachment>> {
    ctx.get_slot::<RealmSlots>()
        .and_then(|s| s.attachment.borrow().clone())
}

/// Read the active realm's [`RealmAttachment`] from an entered `PinScope`.
#[inline]
pub fn realm_attachment_from_scope(
    scope: &v8::PinScope<'_, '_>,
) -> Option<Rc<dyn RealmAttachment>> {
    realm_slots_from_scope(scope).and_then(|s| s.attachment.borrow().clone())
}

/// Read or lazily initialize the active realm's [`RealmAttachment`]. When
/// newly initialized on an active isolate, also activates it on the current
/// thread so subsequent fast-path TLS lookups hit immediately.
pub fn get_or_init_realm_attachment(
    scope: &v8::PinScope<'_, '_>,
    init: impl FnOnce() -> Rc<dyn RealmAttachment>,
) -> Option<Rc<dyn RealmAttachment>> {
    let slots = realm_slots_from_scope(scope)?;
    if let Some(existing) = slots.attachment.borrow().clone() {
        return Some(existing);
    }
    let att = init();
    *slots.attachment.borrow_mut() = Some(att.clone());
    // Only populate fast TLS when an `ActiveRealmGuard` owns the restore
    // lifecycle; otherwise a bare `with_isolate` foreground task would leave
    // stale TLS pointing at this realm after exit.
    if active_realm_slots(scope).is_some() {
        let iso: &v8::Isolate = scope;
        let addr = isolate_identity(iso);
        ACTIVE_ATTACHMENT.with(|cell| {
            *cell.borrow_mut() = Some((addr, att.clone()));
        });
        att.clone().activate(addr);
    }
    Some(att)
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

/// Sentinel stored in `SharedIsolate::active_realm_gate` while draining
/// isolate-wide V8 foreground tasks (async Wasm compile, FinalizationRegistry
/// cleanup, GC tasks) outside any single realm. Watchdogs and CDP termination
/// treat this sentinel as terminable so a hostile `FinalizationRegistry`
/// callback cannot permanently wedge a shared isolate worker thread.
pub const FOREGROUND_DRAIN_REALM_ID: u64 = u64::MAX;

struct ForegroundDrainRealmGuard {
    active_realm_gate: Arc<Mutex<u64>>,
    prev_realm_id: u64,
}

impl ForegroundDrainRealmGuard {
    fn enter(active_realm_gate: &Arc<Mutex<u64>>) -> Self {
        let prev_realm_id = {
            let mut g = active_realm_gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *g, FOREGROUND_DRAIN_REALM_ID)
        };
        Self {
            active_realm_gate: Arc::clone(active_realm_gate),
            prev_realm_id,
        }
    }
}

impl Drop for ForegroundDrainRealmGuard {
    fn drop(&mut self) {
        let mut g = self
            .active_realm_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *g = self.prev_realm_id;
    }
}

/// RAII guard pushing a `Vm`'s [`RealmSlots`] into the isolate's
/// [`ActiveRealmSlot`] (and cross-thread `active_realm_gate`) and restoring the
/// previous value on drop (supporting nested enters cleanly).
pub(crate) struct ActiveRealmGuard {
    slot: Rc<RefCell<Option<Rc<RealmSlots>>>>,
    prev: Option<Rc<RealmSlots>>,
    active_realm_gate: Arc<Mutex<u64>>,
    prev_realm_id: u64,
    raw_isolate: v8::UnsafeRawIsolatePtr,
    cancel_termination_on_exit: bool,
    prev_op_state: Option<(usize, Rc<RefCell<OpState>>)>,
    prev_attachment: Option<(usize, Rc<dyn RealmAttachment>)>,
}

impl ActiveRealmGuard {
    #[inline]
    pub(crate) fn enter(
        isolate: &v8::OwnedIsolate,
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
        let iso_id = isolate_identity(isolate);
        // SAFETY: `isolate` is alive and entered for the entire lifetime of this guard.
        let raw_isolate = unsafe { isolate.as_raw_isolate_ptr() };
        let next_op_state = realm
            .op_state
            .borrow()
            .as_ref()
            .map(|st| (iso_id, st.clone()));
        let next_attachment = realm
            .attachment
            .borrow()
            .as_ref()
            .map(|a| (iso_id, a.clone()));
        let prev_op_state =
            ACTIVE_OP_STATE.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next_op_state));
        let prev_attachment = ACTIVE_ATTACHMENT
            .with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next_attachment.clone()));
        match next_attachment {
            Some((addr, att)) => att.activate(addr),
            None => {
                if let Some((_, ref prev_att)) = prev_attachment {
                    prev_att.deactivate();
                }
            }
        }
        Self {
            slot: slot.clone(),
            prev,
            active_realm_gate: Arc::clone(active_realm_gate),
            prev_realm_id,
            raw_isolate,
            cancel_termination_on_exit,
            prev_op_state,
            prev_attachment,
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
            // SAFETY: `raw_isolate` is the currently entered isolate on this thread
            // and no inner `&mut v8::Isolate` borrow remains live after `f` returns.
            let iso = unsafe { v8::Isolate::from_raw_isolate_ptr(self.raw_isolate) };
            iso.cancel_terminate_execution();
        }
        *self.slot.borrow_mut() = self.prev.take();
        let prev_op_state = self.prev_op_state.take();
        ACTIVE_OP_STATE.with(|cell| {
            *cell.borrow_mut() = prev_op_state;
        });
        let prev_attachment = self.prev_attachment.take();
        let exited = ACTIVE_ATTACHMENT
            .with(|cell| std::mem::replace(&mut *cell.borrow_mut(), prev_attachment.clone()));
        match prev_attachment {
            Some((addr, att)) => att.activate(addr),
            None => {
                if let Some((_, att)) = exited {
                    att.deactivate();
                }
            }
        }
    }
}

/// RAII guard resetting V8's `ContinuationPreservedEmbedderData` (CPED) to
/// `undefined` when the outermost turn on a context finishes or unwinds, so a
/// terminated turn in Context A can never pin or leak `window` into Context B.
pub(crate) struct TurnExitCpedGuard {
    raw_isolate: v8::UnsafeRawIsolatePtr,
    context: *const v8::Global<v8::Context>,
    reset_on_drop: bool,
}

impl TurnExitCpedGuard {
    #[inline]
    pub(crate) fn new(
        isolate: &v8::OwnedIsolate,
        context: &v8::Global<v8::Context>,
        reset_on_drop: bool,
    ) -> Self {
        Self {
            // SAFETY: `isolate` outlives this stack guard on the isolate thread.
            raw_isolate: unsafe { isolate.as_raw_isolate_ptr() },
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
            // dropped BEFORE `IsolateEnterGuard` after the inner closure has
            // returned or unwound. `context` remains alive for the full guard.
            let mut isolate = unsafe { v8::Isolate::from_raw_isolate_ptr(self.raw_isolate) };
            let context = unsafe { &*self.context };
            v8::scope_with_context!(cs, &mut isolate, context);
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
    pub(crate) active_js_depth: Arc<AtomicUsize>,
    pub(crate) active_js: Arc<AtomicBool>,
    /// Live `v8::Weak<v8::Context>` finalizers retaining detached `OpSet`s
    /// until V8 collects each retired context (self-removed on finalizer run
    /// and cleared on isolate teardown so `Box<WeakData>` never leaks).
    retired_op_sets: Rc<RefCell<std::collections::HashMap<u64, v8::Weak<v8::Context>>>>,
    next_retired_op_id: u64,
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
            if let Ok(mut retired) = self.retired_op_sets.try_borrow_mut() {
                for (_, w) in retired.drain() {
                    leak_wedged(w);
                }
            }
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
        // Drop remaining weak handles + inspector BEFORE isolate while entered
        // so V8 cancels weak callbacks cleanly and `live_weak_count` hits 0.
        let pending_retired: Vec<v8::Weak<v8::Context>> = self
            .retired_op_sets
            .try_borrow_mut()
            .map(|mut m| m.drain().map(|(_, w)| w).collect())
            .unwrap_or_default();
        if let Some(iso) = self.isolate.as_mut() {
            let _enter = IsolateEnterGuard::new(iso);
            drop(pending_retired);
            if let Some(insp) = self.inspector.take() {
                drop(insp);
            }
        } else {
            drop(pending_retired);
            if let Some(insp) = self.inspector.take() {
                drop(insp);
            }
        }
        drop(self.isolate.take());
        if std::env::var("DITING_REALM_HEAP_STATS")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
        {
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "isolate dropped key={:x} registry_len={}\n",
                    self.fg_key,
                    crate::foreground::registry_len()
                ),
            );
        }
    }
}

/// Process-wide default V8 heap limits (initial, max) in bytes configured by
/// the embedder before constructing isolates. Zero means "use V8 default".
static DEFAULT_HEAP_INITIAL_BYTES: AtomicUsize = AtomicUsize::new(0);
static DEFAULT_HEAP_MAX_BYTES: AtomicUsize = AtomicUsize::new(0);

fn default_heap_limits() -> Option<(usize, usize)> {
    let initial = DEFAULT_HEAP_INITIAL_BYTES.load(Ordering::Relaxed);
    let max = DEFAULT_HEAP_MAX_BYTES.load(Ordering::Relaxed);
    if initial > 0 || max > 0 {
        let clamped_initial = if max > 0 && initial > max {
            max
        } else {
            initial
        };
        Some((clamped_initial, max))
    } else {
        None
    }
}

impl SharedIsolate {
    /// Configure process-wide default per-isolate V8 heap limits applied by
    /// [`Self::new`] and [`Self::from_snapshot`] when no explicit override is
    /// passed to [`Self::from_snapshot_with_heap_limits`].
    pub fn set_default_heap_limits(initial_bytes: usize, max_bytes: usize) {
        DEFAULT_HEAP_INITIAL_BYTES.store(initial_bytes, Ordering::Relaxed);
        DEFAULT_HEAP_MAX_BYTES.store(max_bytes, Ordering::Relaxed);
    }

    /// Create a fresh non-snapshot `SharedIsolate`.
    pub fn new() -> Rc<RefCell<Self>> {
        Self::build(None, default_heap_limits()).expect("fresh isolate creation is infallible")
    }

    /// Create a snapshot-backed `SharedIsolate` from a container baked by
    /// [`super::create_snapshot`] / [`super::create_snapshot_with_hooks`].
    pub fn from_snapshot(bytes: &'static [u8]) -> Result<Rc<RefCell<Self>>, SnapshotError> {
        Self::build(Some(bytes), default_heap_limits())
    }

    /// Create a snapshot-backed `SharedIsolate` with explicit per-isolate V8
    /// heap limits (`Some((initial_bytes, max_bytes))`, or `None` for V8 defaults).
    pub fn from_snapshot_with_heap_limits(
        bytes: &'static [u8],
        heap_limits: Option<(usize, usize)>,
    ) -> Result<Rc<RefCell<Self>>, SnapshotError> {
        Self::build(Some(bytes), heap_limits)
    }

    fn build(
        snapshot: Option<&'static [u8]>,
        heap_limits: Option<(usize, usize)>,
    ) -> Result<Rc<RefCell<Self>>, SnapshotError> {
        ensure_v8();
        let mut isolate = match snapshot {
            None => {
                let mut params = v8::Isolate::create_params();
                if let Some((initial, max)) = heap_limits {
                    let initial = if max > 0 && initial > max {
                        max
                    } else {
                        initial
                    };
                    params = params.heap_limits(initial, max);
                }
                v8::Isolate::new(params)
            }
            Some(bytes) => {
                let parts = snapshot::deconstruct(bytes)?;
                let mut params = v8::Isolate::create_params()
                    .snapshot_blob(v8::StartupData::from(parts.v8_blob))
                    .external_references(snapshot::external_references());
                if let Some((initial, max)) = heap_limits {
                    let initial = if max > 0 && initial > max {
                        max
                    } else {
                        initial
                    };
                    params = params.heap_limits(initial, max);
                }
                v8::Isolate::new(params)
            }
        };
        let fg_key = isolate_identity(&isolate);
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
        isolate.set_slot::<WsIframeCspVerifiedSlot>(WsIframeCspVerifiedSlot(Rc::new(Cell::new(0))));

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
            active_js_depth: Arc::new(AtomicUsize::new(0)),
            active_js: Arc::new(AtomicBool::new(false)),
            retired_op_sets: Rc::new(RefCell::new(std::collections::HashMap::new())),
            next_retired_op_id: 1,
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

    /// Drain isolate-wide V8 foreground tasks (async Wasm compile,
    /// FinalizationRegistry cleanup, GC tasks) with ONLY the isolate entered
    /// (no sibling `ActiveRealmGuard` on TLS), while setting
    /// `FOREGROUND_DRAIN_REALM_ID` and `ActiveJsGuard` so watchdogs and CDP
    /// `terminate_execution` can break out of hostile `FinalizationRegistry`
    /// infinite loops, and clearing any residual termination before returning.
    pub(super) fn drain_foreground_guarded(
        &mut self,
        fg_entry: &Arc<crate::foreground::ForegroundEntry>,
        active_js_depth: &std::sync::atomic::AtomicUsize,
        active_js: &std::sync::atomic::AtomicBool,
    ) -> usize {
        let SharedIsolate {
            isolate,
            active_realm_gate,
            ..
        } = self;
        let iso = isolate.as_mut().expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        let _active = super::ActiveJsGuard::new(active_js_depth, active_js);
        let _fg_gate = ForegroundDrainRealmGuard::enter(active_realm_gate);
        let ran = crate::foreground::drain(fg_entry);
        if iso.is_execution_terminating() {
            iso.cancel_terminate_execution();
        }
        ran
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
        let _realm = ActiveRealmGuard::enter(
            iso,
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
        let _realm = ActiveRealmGuard::enter(
            iso,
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
            active_js_depth,
            active_js,
            active_realm_gate,
            ..
        } = self;
        let iso = isolate.as_mut().expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        let bridge = inspector.get_or_insert_with(|| {
            InspectorBridge::create(
                iso,
                active_js_depth.clone(),
                active_js.clone(),
                active_realm_gate.clone(),
            )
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
            active_js_depth,
            active_js,
            ..
        } = self;
        let iso = isolate.as_mut().expect("SharedIsolate has been disposed");
        let _enter = IsolateEnterGuard::new(iso);
        let _realm = ActiveRealmGuard::enter(
            iso,
            active_realm,
            active_realm_gate,
            realm_slots,
            *active_contexts > 1,
        );
        let _cped = TurnExitCpedGuard::new(iso, context, !_realm.was_nested());
        let bridge = inspector.get_or_insert_with(|| {
            InspectorBridge::create(
                iso,
                active_js_depth.clone(),
                active_js.clone(),
                active_realm_gate.clone(),
            )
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
            retired_op_sets,
            next_retired_op_id,
            ..
        } = self;

        if let Some(iso) = isolate.as_mut() {
            let _enter = IsolateEnterGuard::new(iso);
            {
                let _realm = ActiveRealmGuard::enter(
                    iso,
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
                    // Sever both private `diting#g:ops` and any test-exposed
                    // `globalThis._OPS` before detaching slots so late host/GC
                    // callbacks in this dying realm cannot reach ops.
                    let global = local_ctx.global(cs);
                    if let Some(pk_name) = v8::String::new(cs, super::PRIV_OPS_KEY) {
                        let pk = v8::Private::for_api(cs, Some(pk_name));
                        let _ = global.delete_private(cs, pk);
                    }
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
                    if keep_isolate_alive && let Some(mut op_set) = ops.take() {
                        if let Ok(mut st) = op_set.state().try_borrow_mut() {
                            st.clear();
                        }
                        op_set.detach_state();
                        let weak_id = *next_retired_op_id;
                        *next_retired_op_id = next_retired_op_id.wrapping_add(1).max(1);
                        let retired_ref = Rc::clone(retired_op_sets);
                        let weak = v8::Weak::with_guaranteed_finalizer(
                            cs,
                            local_ctx,
                            Box::new(move || {
                                crate::op_reg::guard_v8_boundary((), || {
                                    drop(op_set);
                                    if let Ok(mut map) = retired_ref.try_borrow_mut() {
                                        map.remove(&weak_id);
                                    }
                                });
                            }),
                        );
                        if let Ok(mut map) = retired_op_sets.try_borrow_mut() {
                            map.insert(weak_id, weak);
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
        let mut fut = std::pin::pin!(fut);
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
        let from_with_op_state = super::with_op_state(scope, |st| {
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

    #[test]
    fn inspector_default_context_and_terminate_are_isolated_per_context_group() {
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared);

        vm_a.attach_inspector(Arc::new(|_| {}));
        vm_b.attach_inspector(Arc::new(|_| {}));
        vm_a.eval_string("globalThis.tag = 'ctx-A'").unwrap();
        vm_b.eval_string("globalThis.tag = 'ctx-B'").unwrap();

        // Runtime.evaluate WITHOUT explicit `contextId` must resolve to each
        // group's own default context via `ensure_default_context_in_group`.
        let res_a = vm_a
            .inspector_dispatch(
                10,
                r#"{"id":10,"method":"Runtime.evaluate","params":{"expression":"globalThis.tag","returnByValue":true}}"#,
            )
            .unwrap();
        let res_b = vm_b
            .inspector_dispatch(
                11,
                r#"{"id":11,"method":"Runtime.evaluate","params":{"expression":"globalThis.tag","returnByValue":true}}"#,
            )
            .unwrap();
        assert!(
            res_a.contains("\"ctx-A\""),
            "default context A mismatch: {res_a}"
        );
        assert!(
            res_b.contains("\"ctx-B\""),
            "default context B mismatch: {res_b}"
        );

        // Terminating vm_a's live JS loop via vm_a's inspector interrupt handle
        // must mark ONLY vm_a as cdp_terminated and must NEVER leak to sibling vm_b.
        let handle_a = vm_a
            .inspector_interrupt_handle()
            .expect("vm_a inspector interrupt handle");
        let _ = vm_b.inspector_interrupt_handle();
        let stopper = std::thread::spawn(move || {
            for _ in 0..200 {
                if handle_a.terminate_execution() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            false
        });
        assert!(
            vm_a.execute_script("spin.js", "while (true) {}").is_err(),
            "infinite loop in vm_a must be terminated"
        );
        assert!(
            stopper.join().unwrap(),
            "interrupt handle must terminate active JS"
        );
        vm_a.revive();

        assert!(
            vm_a.take_cdp_terminated(),
            "vm_a must observe its own cdp_terminated flag"
        );
        assert!(
            !vm_b.take_cdp_terminated(),
            "sibling vm_b must NOT inherit vm_a's cdp_terminated flag"
        );
        assert_eq!(vm_b.eval_string("1 + 1").unwrap(), "2");
    }

    #[test]
    fn wave_g_retired_op_sets_weak_handles_reclaimed_without_leak() {
        let shared = SharedIsolate::new();
        let mut keep_alive = Vm::new_in_shared_isolate(shared.clone());
        keep_alive.eval_string("globalThis.k = 1").unwrap();

        for i in 0..8 {
            let mut tmp = Vm::new_in_shared_isolate(shared.clone());
            tmp.eval_string(&format!("globalThis.x = {i}")).unwrap();
            drop(tmp);
        }
        // Trigger GC inside the shared isolate; retired op-set Weak finalizers
        // must drop their entries from `retired_op_sets` (never ManuallyDrop-leaked).
        shared.borrow_mut().shrink_heap();
        let remaining = shared.borrow().retired_op_sets.borrow().len();
        assert!(
            remaining < 8,
            "expected GC to reclaim retired op_set weak handles, still had {remaining}"
        );
        drop(keep_alive);
        drop(shared);
    }
}
