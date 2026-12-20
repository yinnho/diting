//! The V8 vertical slice — a bare isolate driven by our own loop.
//!
//! Batch 2 proved the seam end to end on raw `v8`, with no deno_core
//! anywhere: one isolate, one context, one JS settlement face, and a loop
//! pass that runs the [`SettleQueue`] into JS and drains microtasks. The
//! acceptance pin is the campaign's minimal closed loop: terminate lands
//! mid-settlement → the batch parks instead of evaporating →
//! `cancel_terminate_execution` revives the isolate → the next poll
//! re-delivers → the awaiting promise settles. The #226/#240 shape, owned.
//!
//! What this slice deliberately does NOT have yet: the immediates/close
//! phases (diting uses neither — no setImmediate, no close callbacks
//! anywhere in the tree). The op driver (batch 3), the ring promise table
//! (batch 4, replacing the original Map seed — same settle law,
//! deno_core's ring shape learned and one deliberate divergence:
//! Missing-absorb instead of deno's throw), and the snapshot face
//! (batch 5: [`create_snapshot`] / [`Vm::from_snapshot`] — the dormant
//! shell baked once, restored per instance) are wired in. See
//! [`crate::driver`], [`crate::snapshot`], and the PRELUDE below.

use crate::driver::AfterTicks;
use crate::modules::eval::ModuleEvalError;
use crate::modules::load::RecursiveLoad;
use crate::modules::map::ModuleMap;
use crate::modules::{ModuleId, ModuleLoader};
use crate::settle::SettleQueue;
use crate::snapshot::SnapshotError;

mod async_op;
mod bake;
pub mod code_cache;
mod entry;
mod shared_isolate;
pub use async_op::{
    spawn_async_op, spawn_async_op_v8, wake_active_loop, AsyncOpOutcome, AsyncV8Value, Triplet,
};
use bake::install_faces;
pub use bake::{
    create_snapshot, create_snapshot_with_hooks, SnapshotHook, BARE_CONTEXT_SNAPSHOT_INDEX,
};
pub use code_cache::{clear as clear_code_cache, stats as code_cache_stats, CodeCacheStats};
pub use entry::LifecycleTarget;
use entry::{
    deliver_batch, drive_side_es_modules_batch, eval_string_impl, execute_script_impl,
    read_rejection_handler,
};
pub use shared_isolate::{
    active_op_state_fast, get_or_init_realm_attachment, inherit_realm_slots, isolate_identity,
    realm_attachment_from_context, realm_attachment_from_scope, with_op_state, RealmAttachment,
    SharedIsolate,
};
pub(crate) use shared_isolate::{
    active_realm_slots, realm_slots_from_scope, ActiveRealmGuard, ActiveRealmSlot, RealmSlots,
    RejectionState,
};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::sync::Once;
use std::task::{Context, Poll};

/// Triplets per delivery batch. deno_core ships the whole completed-ops vec
/// in one `__eventLoopTick` call; we settle per-triplet (the JS claim layer
/// in js/core_base.js already proved per-triplet calls are noise: ≤341 in
/// the worst real trace, against a cross-FFI boundary the settle ring pays
/// anyway). 512 keeps batches bounded without a second trip through the
/// queue.
const BATCH_CAP: usize = 512;

/// V8 initializes once per process (platform + engine). Same pattern as
/// deno_core's `init_v8`, minus its flag dance: our platform, non-
/// snapshotting. This crate's tests run in their own binary; when the crate
/// eventually replaces deno_core inside the diting runtime, this is the
/// only init left standing.
pub(crate) fn ensure_v8() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        v8::V8::initialize_platform(crate::foreground::platform());
        v8::V8::initialize();
    });
}

/// Why a delivery round failed. Both shapes park the batch; the difference
/// is who unblocks it: `Terminated` is the watchdog shape (revive, then
/// re-drive), `TickThrew` just needs the bug fixed — the message rides
/// along so the poison-drop path can surface it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopError {
    /// The termination interrupt bit this call. V8's terminate request is
    /// one-shot (pinned in the tests), so a next call may succeed without
    /// revive — the loop must not rely on either shape: park, re-drive,
    /// poison-drop after three failures.
    Terminated,
    /// The settlement call itself threw (not a termination interrupt).
    TickThrew(String),
}

/// Host-facing rendering (10d): diting formats entry-face errors with
/// `{}` and string-matches the termination symptom — "Uncaught Error:
/// execution terminated" is the exact shape the old deno_core host
/// surfaced, kept byte-for-byte so the host's
/// `contains("execution terminated")` heals stay honest.
impl std::fmt::Display for LoopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoopError::Terminated => f.write_str("Uncaught Error: execution terminated"),
            LoopError::TickThrew(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LoopError {}

/// What one [`Vm::poll_event_loop`] pass found — the reactor host's idle
/// signal. `idle()` is deno's run_event_loop-resolution law in our shape:
/// nothing in flight means the loop's work is done (timers are op_sleep
/// promises here, so `pending_ops` IS the timer face).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopActivity {
    /// Settlements reached JS this pass.
    pub delivered: bool,
    /// Async ops without a completion yet.
    pub pending_ops: usize,
    /// A module evaluation or dynamic import is still in flight.
    pub pending_modules: bool,
    /// Promise-rejection events are still waiting to fire (deno's
    /// `has_pending_promise_events`: unhandled or handled pairs queued).
    /// The loop is not done while an event has not reached the page.
    pub pending_rejections: bool,
    /// V8 engine-side asynchronous work (wasm async compilation's
    /// background half) or queued foreground tasks — deno's
    /// `has_pending_background_tasks` law: the loop is not idle while the
    /// engine still owes the page a resolution.
    pub pending_background: bool,
}

impl LoopActivity {
    pub fn idle(&self) -> bool {
        self.pending_ops == 0
            && !self.pending_modules
            && !self.pending_rejections
            && !self.pending_background
    }
}

/// Isolate slot counter allowing internal engine shims (`script_prep_d1l`,
/// `timer_belt_d1n`, `worker_*`) to invoke V8 `eval`/`Function` without
/// tripping page CSP `'unsafe-eval'` or Trusted Types `'script'` blocks.
type InternalCodegenBypass = Rc<Cell<u32>>;
/// Isolate slot counter set by the `Function`/`AsyncFunction`/`GeneratorFunction`
/// constructor wrapper when every argument is a `TrustedScript` (or 0 args).
type TrustedFunctionArgs = Rc<Cell<u32>>;
/// Isolate slot counter distinguishing `Function` constructor from `eval` inside
/// V8's `ModifyCodeGenerationFromStringsCallback`.
type InFunctionCtor = Rc<Cell<u32>>;

struct CounterGuard(Option<Rc<Cell<u32>>>);

impl Drop for CounterGuard {
    fn drop(&mut self) {
        if let Some(c) = &self.0 {
            c.set(c.get().saturating_sub(1));
        }
    }
}

fn enter_counter<T: 'static>(
    scope: &v8::Isolate,
    extract: impl FnOnce(&T) -> Rc<Cell<u32>>,
) -> CounterGuard {
    let cell = scope.get_slot::<T>().map(extract);
    if let Some(c) = &cell {
        c.set(c.get().saturating_add(1));
    }
    CounterGuard(cell)
}

#[derive(Clone)]
pub(super) struct InternalCodegenBypassSlot(pub(super) InternalCodegenBypass);
#[derive(Clone)]
pub(super) struct TrustedFunctionArgsSlot(pub(super) TrustedFunctionArgs);
#[derive(Clone)]
pub(super) struct InFunctionCtorSlot(pub(super) InFunctionCtor);

/// Perform a microtask checkpoint on the current context's own
/// [`v8::MicrotaskQueue`] (falling back to the isolate's default queue if the
/// context has been detached) and clear V8's kept-objects list so `WeakRef`
/// targets cannot pin closed or idle contexts.
pub fn perform_current_microtask_checkpoint(scope: &mut v8::PinScope<'_, '_>) {
    let context = scope.get_current_context();
    if let Some(mq) = context.get_microtask_queue() {
        mq.perform_checkpoint(scope);
    } else {
        scope.perform_microtask_checkpoint();
    }
    scope.clear_kept_objects();
}

thread_local! {
    static ALLOW_NEXT_CODEGEN_ONCE: Cell<bool> = const { Cell::new(false) };
}

struct NextCodegenOnceGuard;

impl Drop for NextCodegenOnceGuard {
    fn drop(&mut self) {
        ALLOW_NEXT_CODEGEN_ONCE.with(|c| c.set(false));
    }
}

/// Allow ONLY the single immediately-following host-initiated `eval` call
/// (when there is no JS caller frame on the stack and `source` is a string),
/// leaving inner `eval`/`new Function` calls inside the evaluated script under
/// full CSP and Trusted Types enforcement.
pub fn with_next_codegen_allowed_once<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    ALLOW_NEXT_CODEGEN_ONCE.with(|c| c.set(true));
    let _guard = NextCodegenOnceGuard;
    f(scope)
}

pub fn with_internal_codegen_allowed<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let _guard = enter_counter::<InternalCodegenBypassSlot>(scope, |s| s.0.clone());
    f(scope)
}

pub fn with_trusted_function_args<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let _guard = enter_counter::<TrustedFunctionArgsSlot>(scope, |s| s.0.clone());
    f(scope)
}

pub fn with_in_function_ctor<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let _guard = enter_counter::<InFunctionCtorSlot>(scope, |s| s.0.clone());
    f(scope)
}

pub(crate) fn is_internal_codegen_bypass(scope: &v8::Isolate) -> bool {
    scope
        .get_slot::<InternalCodegenBypassSlot>()
        .is_some_and(|s| s.0.get() > 0)
}

pub fn is_trusted_function_args(scope: &v8::Isolate) -> bool {
    scope
        .get_slot::<TrustedFunctionArgsSlot>()
        .is_some_and(|s| s.0.get() > 0)
}

pub fn is_in_function_ctor(scope: &v8::Isolate) -> bool {
    scope
        .get_slot::<InFunctionCtorSlot>()
        .is_some_and(|s| s.0.get() > 0)
}

pub(super) fn modify_code_generation_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Value>,
    is_code_like: bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    if is_internal_codegen_bypass(scope) {
        return v8::ModifyCodeGenerationFromStringsResult {
            codegen_allowed: true,
            modified_source: None,
        };
    }
    if ALLOW_NEXT_CODEGEN_ONCE.with(|c| c.get()) && source.is_string() {
        let no_js_caller =
            v8::StackTrace::current_stack_trace(scope, 1).is_none_or(|t| t.get_frame_count() == 0);
        if no_js_caller {
            ALLOW_NEXT_CODEGEN_ONCE.with(|c| c.set(false));
            return v8::ModifyCodeGenerationFromStringsResult {
                codegen_allowed: true,
                modified_source: None,
            };
        }
    }
    if let Some(hook) = crate::hooks::runtime_hooks().and_then(|h| h.evaluate_codegen_from_strings)
    {
        return hook(scope, source, is_code_like);
    }
    v8::ModifyCodeGenerationFromStringsResult {
        codegen_allowed: true,
        modified_source: None,
    }
}

// SAFETY: V8 invokes `allow_wasm_code_generation_callback` on the isolate's
// thread with valid `Context` and `String` handles for the duration of the call.
pub(super) unsafe extern "C" fn allow_wasm_code_generation_callback(
    context: v8::Local<v8::Context>,
    source: v8::Local<v8::String>,
) -> bool {
    // SAFETY: `context` belongs to the active V8 callback on this isolate thread.
    v8::callback_scope!(unsafe scope, context);
    if is_internal_codegen_bypass(scope) {
        return true;
    }
    if let Some(hook) = crate::hooks::runtime_hooks().and_then(|h| h.evaluate_wasm_codegen) {
        return hook(scope, source);
    }
    true
}

/// The raw V8 promise-reject callback (installed once per [`SharedIsolate`]).
///
/// Resolves the target realm's [`RejectionState`] via the rejected promise's
/// creation context (`Context::get_slot::<RealmSlots>()`), falling back to the
/// isolate's [`ActiveRealmSlot`] — guaranteeing strict per-context rejection
/// isolation when multiple contexts share one V8 Isolate.
///
/// SAFETY: V8 invokes this on the isolate's thread under its callback
/// contract; the scope macro opens the handle scope Global creation needs.
/// No panics across the boundary — a missing slot is a silent no-op.
pub(crate) unsafe extern "C" fn promise_reject_callback(message: v8::PromiseRejectMessage) {
    use v8::PromiseRejectEvent::*;
    // SAFETY: `message` is alive for this callback; the macro enters the
    // scope V8 requires.
    v8::callback_scope!(unsafe scope, &message);
    let promise = message.get_promise();
    let Some(realm) = promise
        .get_creation_context(scope)
        .and_then(|ctx| ctx.get_slot::<RealmSlots>())
        .or_else(|| active_realm_slots(scope))
    else {
        return;
    };
    let slot = &realm.rejections;
    match message.get_event() {
        PromiseRejectWithNoHandler => {
            let error = message.get_value().unwrap_or_else(|| {
                // deno unwrap()s here; the Option is real API surface and a
                // missing value pairs with undefined, not a panic in a raw
                // callback (a panic inside extern "C" is UB — abort).
                v8::undefined(scope).into()
            });
            let promise_global = v8::Global::new(scope, promise);
            let error_global = v8::Global::new(scope, error);
            slot.borrow_mut()
                .pending
                .push_back((promise_global, error_global));
        }
        PromiseHandlerAddedAfterReject => {
            // The code has until the loop yields to attach a handler and
            // avoid the unhandled event. If we already delivered it, this is
            // a rejectionhandled pair instead.
            let promise_global = v8::Global::new(scope, promise);
            let mut st = slot.borrow_mut();
            let previous_len = st.pending.len();
            st.pending.retain(|(key, _)| key != &promise_global);
            if st.pending.len() == previous_len {
                // Drop the borrow before touching V8 again (promise.result).
                drop(st);
                let result = promise.result(scope);
                let result_global = v8::Global::new(scope, result);
                slot.borrow_mut()
                    .pending_handled
                    .push_back((promise_global, result_global));
            }
        }
        PromiseRejectAfterResolved | PromiseResolveAfterResolved => {}
    }
}

/// `__diting_spawn(id, ticks, payload)` — the JS→Rust op entry.
///
/// `pub(crate)` because [`crate::snapshot::external_references`] pins this
/// exact function pointer into every blob; the two are one contract.
///
/// SAFETY: V8 invokes this under the API-callback contract (valid
/// FunctionCallbackInfo pointer, an open handle scope, on the isolate's
/// thread). We only touch the isolate through the recovered reference and
/// never outlive the call. No panics across this boundary — a missing active
/// realm is a silent no-op.
pub(crate) unsafe extern "C" fn spawn_callback(info: *const v8::FunctionCallbackInfo) {
    // SAFETY: V8 passed `info` for the duration of this synchronous callback;
    // `parts.isolate` points to the active isolate on the current thread.
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    // SAFETY: `parts.isolate` belongs to the live isolate invoking this callback.
    let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&parts.isolate) };
    let int_arg = |i: i32| {
        args.get(i)
            .try_cast::<v8::Integer>()
            .map(|v| v.value())
            .unwrap_or(0)
    };
    let id = int_arg(0);
    let ticks = int_arg(1).clamp(0, u32::MAX as i64) as u32;
    let payload = args
        .get(2)
        .try_cast::<v8::String>()
        .map(|s| s.to_rust_string_lossy(isolate))
        .unwrap_or_default();
    if let Some(realm) = active_realm_slots(isolate) {
        realm.driver.borrow_mut().spawn(AfterTicks {
            ticks,
            triplet: Triplet::new(id as i32, true, payload),
        });
    }
}

/// Panic-unwind-safe RAII guard around `v8::Isolate::enter()` / `exit()`.
/// Guarantees TLS isolate entry stays balanced even if a callback or closure
/// panics, preventing `Disposing the isolate that is entered by a thread`.
pub(super) struct IsolateEnterGuard(*mut v8::Isolate);

impl IsolateEnterGuard {
    #[inline]
    pub(super) fn new(isolate: &mut v8::OwnedIsolate) -> Self {
        let ptr: *mut v8::Isolate = &mut **isolate;
        // SAFETY: `isolate` outlives this stack guard; `Drop` calls `exit()`.
        unsafe { (*ptr).enter() };
        Self(ptr)
    }
}

impl Drop for IsolateEnterGuard {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: paired 1:1 with `IsolateEnterGuard::new`.
        unsafe { (*self.0).exit() };
    }
}

struct ActiveJsGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl<'a> ActiveJsGuard<'a> {
    #[inline]
    fn new(flag: &'a std::sync::atomic::AtomicBool) -> Self {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        Self(flag)
    }
}

impl Drop for ActiveJsGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One V8 browsing-context realm driven by our loop (one `v8::Global<v8::Context>`,
/// explicit `v8::MicrotaskQueueHandle`, and `Rc<RealmSlots>`), backed by a
/// [`SharedIsolate`]. Single-threaded by design, like everything that lives
/// next to an isolate.
pub struct Vm {
    /// V8 Global handles — cleared & dropped in `Vm::drop` while `SharedIsolate`
    /// is still alive.
    settle_fn: Option<v8::Global<v8::Function>>,
    context: Option<v8::Global<v8::Context>>,
    /// Per-Context explicit `v8::MicrotaskQueueHandle` — MUST drop before
    /// `OwnedIsolate` disposes (and after `context`).
    microtask_queue: Option<v8::MicrotaskQueueHandle>,
    queue: SettleQueue<Triplet>,
    /// Per-Context slot bundle attached via `Context::set_slot::<RealmSlots>`.
    realm_slots: Rc<RealmSlots>,
    /// True while this isolate is synchronously executing JS (via
    /// `execute_script` or `inspector_dispatch`).
    active_js: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set by CDP `Runtime.terminateExecution` so execution callers distinguish
    /// intentional CDP interruption from watchdog timeouts and cleanly revive
    /// the isolate.
    cdp_terminated: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Unique V8 Inspector context-group id allocated from `SharedIsolate`.
    context_group_id: i32,
    /// Backing V8 Isolate (1:1 for `Vm::new` / `Vm::from_snapshot`, or 1:N via
    /// `Vm::new_in_shared_isolate`). Drops AFTER all V8 handles on this `Vm`.
    shared: Rc<RefCell<SharedIsolate>>,
    /// Installed ops — dropped LAST (after `shared` in single-context mode, or
    /// right after this context's teardown on a shared isolate). `OpSet` owns
    /// no `v8::Global` handles.
    ops: Option<crate::op_reg::OpSet>,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        let keep_isolate_alive = Rc::strong_count(&self.shared) > 1;
        let wedged = self.shared.borrow().is_wedged();
        if wedged {
            if let Some(ops) = self.ops.take() {
                shared_isolate::leak_wedged(ops);
            }
        }
        let mut shared = self.shared.borrow_mut();
        shared.teardown_context(
            &mut self.context,
            &mut self.settle_fn,
            &mut self.microtask_queue,
            &mut self.ops,
            &self.realm_slots,
            self.context_group_id,
            keep_isolate_alive,
        );
    }
}

impl Vm {
    pub fn new() -> Self {
        let shared = SharedIsolate::new();
        Self::new_in_shared_isolate(shared)
    }

    /// Revive a dormant shell baked by [`create_snapshot`]. The container
    /// is validated first ([`crate::snapshot::deconstruct`]); a v8 blob
    /// that is valid V8 but not OUR shell (no `__diting_settle` face)
    /// panics loudly — that is a wrong-blob bug, not a runtime condition.
    ///
    /// Takes `&'static` so the v8 segment is handed to V8 as a borrowed
    /// `Cow` — the blob must outlive the isolate, and a copy per isolate
    /// was 4.4MiB of dead weight per session (#311).
    pub fn from_snapshot(bytes: &'static [u8]) -> Result<Self, SnapshotError> {
        let shared = SharedIsolate::from_snapshot(bytes)?;
        Ok(Self::new_in_shared_isolate(shared))
    }

    /// Create a brand-new isolated Window realm (`v8::Context` + explicit
    /// `v8::MicrotaskQueueHandle` + [`RealmSlots`]) inside an existing
    /// [`SharedIsolate`].
    pub fn new_in_shared_isolate(shared: Rc<RefCell<SharedIsolate>>) -> Self {
        let (
            context,
            settle_fn,
            microtask_queue,
            realm_slots,
            context_group_id,
            active_js,
            cdp_terminated,
        ) = {
            let mut guard = shared.borrow_mut();
            assert!(
                !guard.is_wedged(),
                "cannot create a Vm context on a wedged SharedIsolate"
            );
            let context_group_id = guard.alloc_context_group_id();
            let realm_slots = Rc::new(RealmSlots::new(context_group_id));
            let is_snapshot = guard.is_snapshot;
            let active_js = guard.active_js.clone();
            // Each Vm owns its own per-context `cdp_terminated` flag so a
            // targeted `pause_eval::terminate_execution(s_a)` on a shared
            // isolate never poisons a sibling context's `take_cdp_terminated`.
            let cdp_terminated = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let active_realm_slot = guard.active_realm.clone();
            let active_realm_gate = guard.active_realm_gate.clone();

            let (context, settle_fn, microtask_queue) = {
                let iso = guard.isolate_mut();
                let _enter = IsolateEnterGuard::new(iso);
                let iso_ptr = &mut **iso as *mut v8::Isolate;
                let _realm = ActiveRealmGuard::enter(
                    iso_ptr,
                    &active_realm_slot,
                    &active_realm_gate,
                    &realm_slots,
                    false,
                );

                let microtask_queue = v8::MicrotaskQueue::new(iso, v8::MicrotasksPolicy::Explicit);
                let mq_ptr = (microtask_queue.as_ref() as *const v8::MicrotaskQueue).cast_mut();

                let context = {
                    v8::scope!(let scope, iso);
                    // On a snapshot-backed isolate this deserializes the blob's
                    // default context (`Context[0]`) with our explicit queue;
                    // on a fresh isolate it creates a bare context dressed below.
                    let ctx = v8::Context::new(
                        scope,
                        v8::ContextOptions {
                            microtask_queue: Some(mq_ptr),
                            ..Default::default()
                        },
                    );
                    if is_snapshot {
                        ctx.set_allow_generation_from_strings(false);
                    }
                    ctx.set_slot::<RealmSlots>(realm_slots.clone());
                    v8::Global::new(scope, ctx)
                };

                if !is_snapshot {
                    // Restores already carry the faces in the blob.
                    install_faces(iso, &context);
                }

                let settle_fn = {
                    v8::scope_with_context!(cs, iso, &context);
                    let name = v8::String::new(cs, "__diting_settle").unwrap();
                    let settle_fn = cs
                        .get_current_context()
                        .global(cs)
                        .get(cs, name.into())
                        .and_then(|f| f.try_cast::<v8::Function>().ok())
                        .expect("context has __diting_settle — without it this is not our shell");
                    let undef: v8::Local<v8::Value> = v8::undefined(cs).into();
                    cs.set_continuation_preserved_embedder_data(undef);
                    v8::Global::new(cs, settle_fn)
                };

                (context, settle_fn, microtask_queue)
            };

            guard.active_contexts += 1;
            (
                context,
                settle_fn,
                microtask_queue,
                realm_slots,
                context_group_id,
                active_js,
                cdp_terminated,
            )
        };

        Self {
            settle_fn: Some(settle_fn),
            context: Some(context),
            microtask_queue: Some(microtask_queue),
            queue: SettleQueue::new(),
            realm_slots,
            active_js,
            cdp_terminated,
            context_group_id,
            shared,
            ops: None,
        }
    }

    /// Access the backing [`SharedIsolate`].
    pub fn shared_isolate(&self) -> Rc<RefCell<SharedIsolate>> {
        Rc::clone(&self.shared)
    }

    /// True when this `Vm` shares its backing V8 Isolate with sibling contexts
    /// or an external `SharedIsolate` pool handle.
    pub fn is_shared_isolate(&self) -> bool {
        self.shared.borrow().active_contexts > 1 || Rc::strong_count(&self.shared) > 1
    }

    /// Cross-thread active-realm gate and this realm's unique non-zero ID,
    /// used by watchdogs on a [`SharedIsolate`] so an expired timer never
    /// terminates a sibling realm currently executing JS.
    pub fn active_realm_gate(&self) -> (std::sync::Arc<std::sync::Mutex<u64>>, u64) {
        (
            std::sync::Arc::clone(&self.shared.borrow().active_realm_gate),
            self.realm_slots.realm_id,
        )
    }

    /// Unique V8 Inspector context-group id assigned to this `Vm` context.
    pub fn context_group_id(&self) -> i32 {
        self.context_group_id
    }

    #[cfg(test)]
    pub(crate) fn realm_slots(&self) -> &Rc<RealmSlots> {
        &self.realm_slots
    }

    #[inline]
    fn context_ref(&self) -> &v8::Global<v8::Context> {
        self.context.as_ref().expect("Vm context is alive")
    }

    /// A completed op enters the pipeline. Settlement happens on the next
    /// [`Vm::poll`], in completion order.
    pub fn settle(&mut self, triplet: Triplet) {
        self.queue.push(triplet);
    }

    /// Lazily attach the native V8 Inspector to this isolate, register this
    /// context's group, set its live notification sink, and return the pause
    /// bypass handle.
    pub fn attach_inspector(
        &mut self,
        sink: crate::inspector::NotificationSink,
    ) -> (
        std::sync::mpsc::Sender<crate::inspector::InspectorCommand>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let ctx = self.context_ref();
        let group_id = self.context_group_id;
        let mut shared = self.shared.borrow_mut();
        let bridge = shared.ensure_inspector_for_context(ctx, group_id);
        bridge.set_notification_sink(group_id, sink);
        bridge.pause_handle()
    }

    /// Thread-safe handle for IO-lane V8 Inspector interrupts & termination.
    pub fn inspector_interrupt_handle(&self) -> Option<crate::inspector::InspectorInterruptHandle> {
        let group_id = self.context_group_id;
        self.shared
            .borrow()
            .inspector
            .as_ref()
            .map(|b| b.interrupt_handle(group_id))
    }

    /// Expose isolate handle + active-JS / CDP-terminated flags even before
    /// `V8Inspector` is attached so `Runtime.terminateExecution` and target
    /// teardown can interrupt runaway JS immediately.
    pub fn isolate_interrupt_state(
        &mut self,
    ) -> (
        v8::IsolateHandle,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        (
            self.shared.borrow().isolate_handle(),
            self.active_js.clone(),
            self.cdp_terminated.clone(),
        )
    }

    pub fn take_cdp_terminated(&self) -> bool {
        let local = self
            .cdp_terminated
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        let insp = self
            .shared
            .borrow()
            .inspector
            .as_ref()
            .is_some_and(|b| b.take_cdp_terminated(self.context_group_id));
        local || insp
    }

    /// Dispatch a CDP protocol JSON message directly into the V8 Inspector
    /// session (`Debugger.*`, `Profiler.*`, `Runtime.*`).
    pub fn inspector_dispatch(&mut self, call_id: i32, message: &str) -> Result<String, String> {
        let res = {
            let _active = ActiveJsGuard::new(&self.active_js);
            let ctx = self.context.as_ref().expect("Vm context is alive");
            let mut shared = self.shared.borrow_mut();
            shared.inspector_dispatch_for_context(
                ctx,
                &self.realm_slots,
                self.context_group_id,
                call_id,
                message,
            )
        };
        if self.take_cdp_terminated() {
            self.shared
                .borrow_mut()
                .isolate_mut()
                .cancel_terminate_execution();
        }
        res
    }

    pub fn pending(&self) -> usize {
        self.queue.pending()
    }

    pub fn stats(&self) -> crate::settle::Stats {
        self.queue.stats()
    }

    /// An async op starts on this Vm — the Rust-side face of what
    /// `__diting_spawn` does from JS. Its completion settles on a later
    /// [`Vm::poll`].
    pub fn spawn_op(&mut self, fut: impl Future<Output = Triplet> + 'static) {
        self.realm_slots.driver.borrow_mut().spawn(fut);
    }

    /// Milliseconds until the next native macrotask (`Some(0)`) or earliest
    /// pending timer deadline (`Some(ms)`), or `None` when both are empty.
    pub fn next_native_timer_delay_ms(&self) -> Option<u64> {
        self.realm_slots
            .attachment
            .borrow()
            .as_ref()
            .and_then(|att| att.next_native_timer_delay_ms())
    }

    /// Wake this VM's registered event-loop waker directly (no `op_sleep(0)`).
    pub fn wake_loop(&self) {
        self.realm_slots.driver.borrow().wake_loop();
    }

    /// Async ops in flight (started, no completion yet).
    pub fn pending_ops(&self) -> usize {
        self.realm_slots.driver.borrow().pending_ops()
    }

    /// Install sync ops onto the context's globalThis and return the shared
    /// state cell — hosts `put()` their state into it before first JS runs
    /// (`op_state().borrow_mut().put(..)` face). The op set is owned by the
    /// Vm for the context's lifetime (the Externals point into it).
    pub fn install_ops(
        &mut self,
        decls: Vec<crate::op_reg::OpDecl>,
    ) -> std::rc::Rc<std::cell::RefCell<crate::state::OpState>> {
        let set = crate::op_reg::OpSet::new(decls);
        let state = set.state();
        *self.realm_slots.op_state.borrow_mut() = Some(state.clone());
        {
            let ctx = self.context.as_ref().expect("Vm context is alive");
            let mut shared = self.shared.borrow_mut();
            shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, _| {
                v8::scope_with_context!(cs, iso, ctx);
                let global = cs.get_current_context().global(cs);
                set.install_onto(cs, global);
            });
        }
        self.ops = Some(set);
        state
    }

    /// Install an [`OpState`] cell directly onto this context's realm slots so
    /// native WebIDL callbacks can borrow host state via
    /// [`crate::webidl::with_op_state`] even when no JS op table is installed.
    pub fn set_op_state(&mut self, state: std::rc::Rc<std::cell::RefCell<crate::state::OpState>>) {
        *self.realm_slots.op_state.borrow_mut() = Some(state);
    }

    /// Install sync ops into a NAMESPACE OBJECT reached by walking
    /// `globalThis.path[0].path[1]…` (10d flip: diting's snapshot scripts
    /// capture `const _OPS = Deno.core.ops` at bake time — the ops must
    /// land in THAT object, never on globalThis, where they would become
    /// enumerable window properties and change the fingerprint face).
    pub fn install_ops_under(
        &mut self,
        decls: Vec<crate::op_reg::OpDecl>,
        path: &[&str],
    ) -> std::rc::Rc<std::cell::RefCell<crate::state::OpState>> {
        let set = crate::op_reg::OpSet::new(decls);
        let state = set.state();
        *self.realm_slots.op_state.borrow_mut() = Some(state.clone());
        {
            let ctx = self.context.as_ref().expect("Vm context is alive");
            let mut shared = self.shared.borrow_mut();
            shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, _| {
                v8::scope_with_context!(cs, iso, ctx);
                let mut target = cs.get_current_context().global(cs);
                for seg in path {
                    let key = v8::String::new(cs, seg)
                        .unwrap_or_else(|| panic!("namespace segment {seg} does not fit a string"));
                    let next = target
                        .get(cs, key.into())
                        .and_then(|v| v.try_cast::<v8::Object>().ok())
                        .unwrap_or_else(|| {
                            panic!("namespace {seg} missing on the global object — bake the shell script before installing ops under it")
                        });
                    target = next;
                }
                set.install_onto(cs, target);
            });
        }
        self.ops = Some(set);
        state
    }

    /// Install an embedder [`RealmAttachment`] (e.g. `diting_webidl`'s realm
    /// state) on this `Vm` so it follows `ActiveRealmGuard` enter/leave, GC
    /// drains, and context teardown automatically.
    pub fn set_realm_attachment(&mut self, attachment: Rc<dyn RealmAttachment>) {
        *self.realm_slots.attachment.borrow_mut() = Some(attachment);
    }

    /// Return the currently installed [`RealmAttachment`], if any.
    pub fn realm_attachment(&self) -> Option<Rc<dyn RealmAttachment>> {
        self.realm_slots.attachment.borrow().clone()
    }

    /// Raw isolate access under the enter/exit discipline — the host's
    /// isolate-level faces (near-heap-limit guard family) go through here.
    /// The closure must not run JS and must not stash the reference.
    pub fn with_isolate<R>(&mut self, f: impl FnOnce(&mut v8::OwnedIsolate) -> R) -> R {
        let mut shared = self.shared.borrow_mut();
        shared.with_isolate_in_realm(&self.realm_slots, f)
    }

    /// Install the per-Context module machinery (`ModuleMap` stored in this
    /// context's [`RealmSlots`]). V8's isolate-level module callbacks are
    /// installed once on [`SharedIsolate`] and dispatch via `Context::get_slot`.
    pub fn install_modules(&mut self, loader: Rc<dyn ModuleLoader>) {
        let map = Rc::new(ModuleMap::new(loader));
        *self.realm_slots.modules.borrow_mut() = Some(map);
    }

    /// Load a side ESM module whose ROOT source is given inline (the
    /// page's module code; its imports fetch through the loader). Drives
    /// the graph to completion — the embedder awaits this before
    /// evaluation; no event-loop pumping happens inside (no JS runs during
    /// a load). Returns the root's [`ModuleId`], instantiated and ready
    /// for [`Vm::mod_evaluate`].
    pub async fn load_side_es_module_from_code(
        &mut self,
        name: &str,
        code: String,
    ) -> Result<ModuleId, ModuleEvalError> {
        let map = self
            .realm_slots
            .modules
            .borrow()
            .clone()
            .expect("Vm::install_modules runs before module loads");
        let mut load = RecursiveLoad::new_side(map.clone(), name, Some(code));
        let Vm {
            shared,
            context,
            realm_slots,
            ..
        } = self;
        let context: &v8::Global<v8::Context> = context.as_ref().expect("Vm context is alive");
        let map = map.clone();
        std::future::poll_fn(move |cx| loop {
            match entry::poll_load_once(&mut load, shared, context, realm_slots, &map, cx) {
                entry::LoadStep::Pending => return Poll::Pending,
                entry::LoadStep::Progressed => {}
                entry::LoadStep::Done(outcome) => return Poll::Ready(outcome),
            }
        })
        .await
    }

    /// Load and instantiate a batch of side ESM module graphs concurrently
    /// over this context's [`ModuleMap`], preserving any already-instantiated
    /// roots if `deadline` resolves before stragglers finish.
    pub async fn load_side_es_modules_batch(
        &mut self,
        roots: Vec<(String, Option<String>)>,
        deadline: std::pin::Pin<&mut dyn Future<Output = ()>>,
    ) -> Vec<Result<ModuleId, ModuleEvalError>> {
        let map = self
            .realm_slots
            .modules
            .borrow()
            .clone()
            .expect("Vm::install_modules runs before module loads");
        let Vm {
            shared,
            context,
            realm_slots,
            ..
        } = self;
        let context: &v8::Global<v8::Context> = context.as_ref().expect("Vm context is alive");
        drive_side_es_modules_batch(shared, context, realm_slots, map, roots, deadline).await
    }

    /// Evaluate an instantiated module. The returned future borrows
    /// NOTHING (the map is an Rc, the completion rides a oneshot) — the
    /// host pumps the event loop while awaiting it, exactly deno_core's
    /// `mod_evaluate` shape.
    pub fn mod_evaluate(&mut self, id: ModuleId) -> crate::modules::eval::ModEvaluateFuture {
        let map = self
            .realm_slots
            .modules
            .borrow()
            .clone()
            .expect("Vm::install_modules runs before module evaluation");
        let ctx = self.context.as_ref().expect("Vm context is alive");
        let mut shared = self.shared.borrow_mut();
        shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, _| {
            v8::scope_with_context!(cs, iso, ctx);
            map.mod_evaluate(cs, id)
        })
    }

    /// Extract the uncaught V8 exception from a module that settled in
    /// `v8::ModuleStatus::Errored`, removing any duplicate queued unhandled
    /// rejection for the same exception value.
    pub fn take_module_evaluation_exception(
        &mut self,
        id: ModuleId,
    ) -> Option<v8::Global<v8::Value>> {
        let map = self.realm_slots.modules.borrow().clone()?;
        let handle = map.get_handle(id)?;
        let ctx = self.context.as_ref().expect("Vm context is alive");
        let exc = {
            let mut shared = self.shared.borrow_mut();
            shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, _| {
                v8::scope_with_context!(cs, iso, ctx);
                let module = v8::Local::new(cs, handle);
                if module.get_status() != v8::ModuleStatus::Errored {
                    return None;
                }
                Some(v8::Global::new(cs, module.get_exception()))
            })
        }?;
        self.realm_slots
            .rejections
            .borrow_mut()
            .pending
            .retain(|(_, reason)| reason != &exc);
        Some(exc)
    }

    /// True while a static module evaluation (TLA) is in flight — the
    /// host loop's keep-pumping condition.
    pub fn has_pending_module_evaluation(&self) -> bool {
        let map = self.realm_slots.modules.borrow().clone();
        map.map(|m| m.has_pending_module_evaluation())
            .unwrap_or(false)
    }

    /// True while any dynamic import is unresolved (loading, evaluating,
    /// or waiting on TLA).
    pub fn has_pending_dynamic_imports(&self) -> bool {
        let map = self.realm_slots.modules.borrow().clone();
        map.map(|m| m.has_pending_dynamic_imports())
            .unwrap_or(false)
    }

    /// One module-progress pass with the CALLER's waker — the face a
    /// reactor-driven host drives (its loop waker lands in every module
    /// future; module-side wakeups wake the loop). The poll-driven
    /// [`Vm::poll`] wraps this with an advisory flag waker.
    pub fn poll_modules(&mut self, cx: &mut Context<'_>) -> Result<(), LoopError> {
        let Some(map) = self.realm_slots.modules.borrow().clone() else {
            return Ok(());
        };
        let r = {
            let ctx = self.context.as_ref().expect("Vm context is alive");
            let mut shared = self.shared.borrow_mut();
            shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, _| {
                v8::scope_with_context!(cs, iso, ctx);
                map.poll_progress(cx, cs)
            })
        };
        r.map_err(|e| match e {
            ModuleEvalError::Terminated => LoopError::Terminated,
            ModuleEvalError::Threw(m) => LoopError::TickThrew(m),
        })
    }

    /// The watchdog arm: any JS currently running stops at the next
    /// checkpoint (uncatchable). Triplets already queued are untouched —
    /// parking is the queue's job. The interrupt itself is one-shot
    /// (pinned in tests); [`Vm::revive`] is the belt-and-suspenders cancel.
    pub fn terminate(&mut self) {
        self.shared.borrow_mut().isolate_mut().terminate_execution();
    }

    /// The recovery arm: clear the terminate flag. The next [`Vm::poll`]
    /// re-delivers whatever parked — this pair is the closed loop.
    pub fn revive(&mut self) {
        self.shared
            .borrow_mut()
            .isolate_mut()
            .cancel_terminate_execution();
    }

    /// Heap statistics snapshot for this isolate (env-gated memory
    /// forensics, #276 memory work).
    pub fn heap_statistics(&mut self) -> v8::HeapStatistics {
        self.shared.borrow_mut().heap_statistics()
    }

    /// Full GC with compaction, sized for the post-init shrink
    /// (`DITING_REALM_SHRINK`, #276).
    pub fn shrink_heap(&mut self) {
        self.shared.borrow_mut().shrink_heap();
        if let Some(att) = self.realm_slots.attachment.borrow().clone() {
            att.drain_gc();
        }
    }

    /// Report a net change (in bytes) in embedder-owned memory associated with
    /// this isolate so V8's GC accounts for off-heap pressure when scheduling
    /// major collections.
    pub fn adjust_external_memory(&mut self, change_in_bytes: i64) -> i64 {
        self.shared
            .borrow_mut()
            .with_isolate(|iso| iso.adjust_amount_of_external_allocated_memory(change_in_bytes))
    }

    /// Cross-thread terminate/cancel handle (the watchdog family's face).
    pub fn isolate_handle(&self) -> v8::IsolateHandle {
        self.shared.borrow().isolate_handle()
    }

    /// Evaluate a named script and keep the result VALUE (the embedder's
    /// execute_script — deno's shape). The name rides the script origin, so
    /// it surfaces in Error.stack for failing scripts.
    pub fn execute_script(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<v8::Global<v8::Value>, LoopError> {
        let _active = ActiveJsGuard::new(&self.active_js);
        let ctx = self.context.as_ref().expect("Vm context is alive");
        let mut shared = self.shared.borrow_mut();
        shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, inspector| {
            let result = execute_script_impl(iso, ctx, name, source);
            if let Some(bridge) = inspector {
                bridge.drain_interrupt_queue();
            }
            result
        })
    }

    /// A handle scope entered on the vm's context — the `deno_core::scope!`
    /// shape the host uses to convert Globals (v8_to_json class of work).
    pub fn with_scope<R>(&mut self, f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R) -> R {
        let ctx = self.context.as_ref().expect("Vm context is alive");
        let mut shared = self.shared.borrow_mut();
        shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, _| {
            v8::scope_with_context!(cs, iso, ctx);
            f(cs)
        })
    }

    /// Like [`Self::with_scope`], but brackets the call with `ActiveJsGuard`
    /// and drains any inspector interrupt queue on exit — matching
    /// [`Self::execute_script`] for native-Rust script compilation/evaluation.
    pub fn with_active_scope<R>(&mut self, f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R) -> R {
        let _active = ActiveJsGuard::new(&self.active_js);
        let ctx = self.context.as_ref().expect("Vm context is alive");
        let mut shared = self.shared.borrow_mut();
        shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, inspector| {
            let result = {
                v8::scope_with_context!(cs, iso, ctx);
                f(cs)
            };
            if let Some(bridge) = inspector {
                bridge.drain_interrupt_queue();
            }
            result
        })
    }

    /// One loop pass: drive async op futures (completions enter the
    /// queue), deliver queued settlements into JS, then drain this context's
    /// explicit microtask queue.
    pub fn poll(&mut self) -> Result<bool, LoopError> {
        let flag_waker = {
            let driver = &self.realm_slots.driver;
            let flag_waker = driver.borrow().flag_waker();
            driver.borrow_mut().register_loop_waker(&flag_waker.clone());
            driver.borrow_mut().drive(&mut self.queue);
            flag_waker
        };
        let fg_entry = self.shared.borrow().fg_entry.clone();
        crate::foreground::set_waker(&fg_entry, self.context_group_id, &flag_waker);
        {
            let mut cx = Context::from_waker(std::task::Waker::noop());
            self.poll_modules(&mut cx)?;
        }
        let (delivered, rej_res) = {
            let Vm {
                settle_fn,
                context,
                queue,
                realm_slots,
                shared,
                ..
            } = self;
            let ctx = context.as_ref().expect("Vm context is alive");
            let sfn = settle_fn.as_ref().expect("Vm settle_fn is alive");
            let mut shared_guard = shared.borrow_mut();
            shared_guard.enter_realm(ctx, realm_slots, |iso, ctx, _| {
                let _ran_fg = crate::foreground::drain(&fg_entry);
                let mut delivered =
                    queue.deliver(BATCH_CAP, |batch| deliver_batch(iso, ctx, sfn, batch));
                let rej_res = if delivered.is_ok() {
                    {
                        v8::scope_with_context!(scope, iso, ctx);
                        perform_current_microtask_checkpoint(scope);
                        if !scope.is_execution_terminating() {
                            let att = realm_slots.attachment.borrow().clone();
                            if let Some(ref att) = att {
                                if att.pump_native_turn(scope) {
                                    delivered = Ok(true);
                                    if !scope.is_execution_terminating() {
                                        perform_current_microtask_checkpoint(scope);
                                    }
                                }
                            }
                        }
                    }
                    dispatch_rejections_in(iso, ctx, &realm_slots.rejections)
                } else {
                    Ok(())
                };
                (delivered, rej_res)
            })
        };
        let d = delivered?;
        rej_res?;
        Ok(d)
    }

    /// The reactor face (10d): one pass driven by the CALLER's waker.
    pub fn poll_event_loop(&mut self, cx: &mut Context<'_>) -> Result<LoopActivity, LoopError> {
        {
            let driver = &self.realm_slots.driver;
            driver.borrow_mut().register_loop_waker(cx.waker());
            driver.borrow_mut().drive_with(&mut self.queue, cx.waker());
        }
        let fg_entry = self.shared.borrow().fg_entry.clone();
        crate::foreground::set_waker(&fg_entry, self.context_group_id, cx.waker());
        self.poll_modules(cx)?;
        let (delivered, rej_res) = {
            let Vm {
                settle_fn,
                context,
                queue,
                realm_slots,
                shared,
                ..
            } = self;
            let ctx = context.as_ref().expect("Vm context is alive");
            let sfn = settle_fn.as_ref().expect("Vm settle_fn is alive");
            let mut shared_guard = shared.borrow_mut();
            shared_guard.enter_realm(ctx, realm_slots, |iso, ctx, _| {
                let _ran_fg = crate::foreground::drain(&fg_entry);
                let mut delivered =
                    queue.deliver(BATCH_CAP, |batch| deliver_batch(iso, ctx, sfn, batch));
                let rej_res = if delivered.is_ok() {
                    {
                        v8::scope_with_context!(scope, iso, ctx);
                        perform_current_microtask_checkpoint(scope);
                        if !scope.is_execution_terminating() {
                            let att = realm_slots.attachment.borrow().clone();
                            if let Some(ref att) = att {
                                if att.pump_native_turn(scope) {
                                    delivered = Ok(true);
                                    if !scope.is_execution_terminating() {
                                        perform_current_microtask_checkpoint(scope);
                                    }
                                }
                            }
                        }
                    }
                    dispatch_rejections_in(iso, ctx, &realm_slots.rejections)
                } else {
                    Ok(())
                };
                (delivered, rej_res)
            })
        };
        let delivered = delivered?;
        rej_res?;
        if let Some(att) = self.realm_slots.attachment.borrow().clone() {
            att.drain_gc();
        }
        let pending_rejections = {
            let st = self.realm_slots.rejections.borrow();
            !st.pending.is_empty() || !st.pending_handled.is_empty()
        };
        let pending_background = self.shared.borrow_mut().has_pending_background_tasks()
            || crate::foreground::has_pending(&fg_entry);
        Ok(LoopActivity {
            delivered,
            pending_ops: self.pending_ops(),
            pending_modules: self.has_pending_module_evaluation()
                || self.has_pending_dynamic_imports(),
            pending_rejections,
            pending_background,
        })
    }

    /// Run a script in the context and return its value as a string
    /// (`String(v)` semantics; null and undefined stay distinct).
    pub fn eval_string(&mut self, source: &str) -> Result<String, LoopError> {
        let ctx = self.context.as_ref().expect("Vm context is alive");
        let mut shared = self.shared.borrow_mut();
        shared.enter_realm(ctx, &self.realm_slots, |iso, ctx, _| {
            eval_string_impl(iso, ctx, source)
        })
    }
}

/// Phase 2c — fire pending promise-rejection events for one context, AFTER
/// its microtask drain. Caller holds the isolate entered and `ActiveRealmGuard`
/// active.
fn dispatch_rejections_in(
    isolate: &mut v8::OwnedIsolate,
    context: &v8::Global<v8::Context>,
    slot: &Rc<RefCell<RejectionState>>,
) -> Result<(), LoopError> {
    // Phase 1 — rejectionhandled. Pop-per-item so the borrow is DOWN while JS runs.
    loop {
        let item = slot.borrow_mut().pending_handled.pop_front();
        let Some((promise, reason)) = item else { break };
        let handler = {
            v8::scope_with_context!(cs, isolate, context);
            read_rejection_handler(cs, "__ditingHandledRejectionHandler")
        };
        if let Some(handler) = handler {
            v8::scope_with_context!(cs, isolate, context);
            let f = v8::Local::new(cs, &handler);
            let recv: v8::Local<v8::Value> = v8::undefined(cs).into();
            let args: [v8::Local<v8::Value>; 2] = [
                v8::Local::<v8::Promise>::new(cs, &promise).into(),
                v8::Local::new(cs, &reason),
            ];
            let _ = f.call(cs, recv, &args);
        }
    }

    // Phase 2 — unhandled, swap out whole.
    let batch: Vec<(v8::Global<v8::Promise>, v8::Global<v8::Value>)> = {
        let mut st = slot.borrow_mut();
        std::mem::take(&mut st.pending).into()
    };
    if batch.is_empty() {
        return Ok(());
    }
    let handler = {
        v8::scope_with_context!(cs, isolate, context);
        read_rejection_handler(cs, "__ditingUnhandledRejectionHandler")
    };
    let Some(handler) = handler else {
        return Ok(());
    };

    let mut failure: Option<LoopError> = None;
    {
        v8::scope_with_context!(cs, isolate, context);
        v8::tc_scope!(let tc, cs);
        let f = v8::Local::new(tc, &handler);
        let recv: v8::Local<v8::Value> = v8::undefined(tc).into();
        for (i, (promise, reason)) in batch.iter().enumerate() {
            let args: [v8::Local<v8::Value>; 2] = [
                v8::Local::<v8::Promise>::new(tc, promise).into(),
                v8::Local::new(tc, reason),
            ];
            if f.call(tc, recv, &args).is_none() {
                let mut st = slot.borrow_mut();
                for (p, r) in batch[i..].iter().rev() {
                    st.pending.push_front((p.clone(), r.clone()));
                }
                failure = Some(entry::tc_to_loop_error!(tc));
                break;
            }
        }
    }
    match failure {
        None => Ok(()),
        Some(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// V8-face tripwire (discovered 2026-10-17, same-thread arming): the
    /// terminate request is ONE-SHOT — the first call after arming throws
    /// the termination interrupt (no message), and the SECOND call, with no
    /// `cancel_terminate_execution` in between, succeeds. Also:
    /// `is_execution_terminating()` reads false both before the bite and
    /// after the exception cleared — it is only true while unwinding.
    ///
    /// The loop is correct under BOTH one-shot and sticky V8 (a failed
    /// delivery parks; the next poll re-drives; three failures poison-drop),
    /// so if this pin ever fails, the engine's terminate semantics drifted —
    /// go look, don't delete.
    #[test]
    fn v8_face_terminate_request_is_oneshot() {
        let mut vm = Vm::new();
        vm.terminate();
        assert!(
            matches!(vm.eval_string("1+1"), Err(LoopError::Terminated)),
            "first call after arming bites"
        );
        assert_eq!(
            vm.eval_string("2+2").unwrap(),
            "4",
            "second call without revive succeeds — the request was consumed"
        );
        vm.terminate();
        vm.revive();
        assert_eq!(vm.eval_string("3+3").unwrap(), "6", "revive stays harmless");
    }

    /// The settle path with no interruption: defer, complete, poll once —
    /// the promise resolves and its microtask continuation ran.
    #[test]
    fn settle_reaches_promise_and_drains_microtasks() {
        let mut vm = Vm::new();
        let id = vm.eval_string("globalThis.__diting_defer()").unwrap();
        let id: i32 = id.parse().unwrap();
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "null"
        );

        vm.settle(Triplet::new(id, true, "hello".into()));
        assert!(vm.poll().unwrap(), "one round delivered the batch");
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "hello"
        );
        assert_eq!(vm.pending(), 0);
    }

    /// THE acceptance pin (plan 步骤 4): terminate lands while a completed
    /// op sits undelivered → the batch parks instead of evaporating →
    /// revive → next poll re-delivers → the promise settles. #226/#240
    /// closed at the layer that owns dispatch.
    #[test]
    fn terminate_parks_revive_replays_promise_settles() {
        let mut vm = Vm::new();
        let id: i32 = vm
            .eval_string("globalThis.__diting_defer()")
            .unwrap()
            .parse()
            .unwrap();

        // Op completes Rust-side; delivery has not been attempted yet.
        vm.settle(Triplet::new(id, true, "survived".into()));

        // Watchdog fires. Same thread, deterministic: nothing is executing,
        // so the flag arms and bites the NEXT JS call — the delivery itself.
        vm.terminate();
        assert!(matches!(vm.poll(), Err(LoopError::Terminated)));

        // The batch did NOT evaporate — it parked, whole.
        assert_eq!(vm.pending(), 1, "parked batch still counts as pending");
        assert_eq!(vm.stats().parked_batches, 1);
        assert_eq!(vm.stats().delivered, 0);
        // And JS never heard it:
        vm.revive();
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "null",
            "terminated round delivered nothing"
        );

        // Revived. The next pass re-delivers parked-first; the promise
        // settles and the microtask tap flips.
        assert!(vm.poll().unwrap());
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "survived"
        );
        assert_eq!(vm.pending(), 0);
        let s = vm.stats();
        assert_eq!(s.delivered, 1);
        assert_eq!(s.dropped_batches, 0);
    }

    /// Terminate arms BEFORE any triplet reaches JS: the whole batch parks
    /// (nothing half-settles), revive replays all of it, every id settles
    /// exactly once. Mid-batch interruption (prefix settled, tail parked)
    /// reduces to the same replay+absorb law, pinned directly below.
    #[test]
    fn terminate_before_delivery_parks_whole_batch_replay_settles_once() {
        let mut vm = Vm::new();
        let a: i32 = vm
            .eval_string("globalThis.__diting_defer()")
            .unwrap()
            .parse()
            .unwrap();
        let b: i32 = vm
            .eval_string("globalThis.__diting_defer()")
            .unwrap()
            .parse()
            .unwrap();

        vm.settle(Triplet::new(a, true, "first".into()));
        vm.settle(Triplet::new(b, true, "second".into()));

        vm.terminate();
        assert!(matches!(vm.poll(), Err(LoopError::Terminated)));
        vm.revive();

        assert!(vm.poll().unwrap());
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "second"
        );
        assert_eq!(
            vm.eval_string("globalThis.__diting_tableCounts()").unwrap(),
            "0,0",
            "both ids settled exactly once on the replay — ring and map drained"
        );
        assert_eq!(vm.stats().delivered, 2);
    }

    /// The replay-safety floor, pinned directly: settling the same id twice
    /// (a parked prefix re-fed after the JS side already consumed it) is a
    /// no-op — second settle absorbs, no double-resolve, no throw.
    #[test]
    fn double_settle_of_consumed_id_absorbs() {
        let mut vm = Vm::new();
        let id: i32 = vm
            .eval_string("globalThis.__diting_defer()")
            .unwrap()
            .parse()
            .unwrap();
        vm.settle(Triplet::new(id, true, "once".into()));
        assert!(vm.poll().unwrap());
        // Re-feed the same triplet — the parked-batch replay shape.
        vm.settle(Triplet::new(id, true, "again".into()));
        assert!(vm.poll().unwrap(), "absorb is not an error");
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "once",
            "a consumed id re-settles as a no-op"
        );
    }

    /// A batch with a stale id absorbs and the rest still settles.
    #[test]
    fn stale_id_absorbs_rest_settles() {
        let mut vm = Vm::new();
        let id: i32 = vm
            .eval_string("globalThis.__diting_defer()")
            .unwrap()
            .parse()
            .unwrap();
        vm.settle(Triplet::new(999_001, true, "gone".into()));
        vm.settle(Triplet::new(id, true, "kept".into()));
        assert!(vm.poll().unwrap());
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "kept"
        );
    }

    /// Rejection face: ok=false settles through reject; the error tap
    /// flips instead of the resolve tap.
    #[test]
    fn reject_face() {
        let mut vm = Vm::new();
        let id: i32 = vm
            .eval_string("globalThis.__diting_defer()")
            .unwrap()
            .parse()
            .unwrap();
        vm.settle(Triplet::new(id, false, "boom".into()));
        assert!(vm.poll().unwrap());
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastRejected").unwrap(),
            "boom"
        );
        assert_eq!(
            vm.eval_string("globalThis.__diting_lastResolved").unwrap(),
            "null"
        );
    }

    /// The async op roundtrip: JS calls __diting_op_sleep → the raw spawn
    /// callback starts an AfterTicks future in the driver → polls drive it
    /// to completion → the queue delivers → the promise settles → the
    /// microtask drain runs the continuation. ticks=2 = two passes pending,
    /// settlement on the second poll.
    #[test]
    fn op_roundtrip_through_future() {
        let mut vm = Vm::new();
        vm.eval_string(
            "globalThis.r = null; \
             __diting_op_sleep(2, 'hi').then(function (v) { globalThis.r = v; })",
        )
        .unwrap();
        assert_eq!(vm.pending_ops(), 1, "the spawn callback started the op");
        assert_eq!(vm.eval_string("globalThis.r").unwrap(), "null");

        vm.poll().unwrap(); // tick 1 of 2: future still pending
        assert_eq!(
            vm.eval_string("globalThis.r").unwrap(),
            "null",
            "nothing settled a tick early"
        );
        assert_eq!(vm.pending_ops(), 1);

        vm.poll().unwrap(); // tick 2 of 2: completes, delivers, drains
        assert_eq!(vm.eval_string("globalThis.r").unwrap(), "hi");
        assert_eq!(vm.pending_ops(), 0);
    }

    /// The money pin — #226's exact shape with a real op: watchdog
    /// terminates while an op is in flight; the op completes Rust-side
    /// anyway (the interrupt only bites JS); the completion parks in the
    /// queue instead of evaporating; revive re-delivers and the promise
    /// settles. deno_core drops this triplet on the floor at the same
    /// moment; that gap is why this crate exists.
    #[test]
    fn op_completing_under_terminate_parks_and_lands_on_revive() {
        let mut vm = Vm::new();
        vm.eval_string(
            "globalThis.r = null; \
             __diting_op_sleep(1, 'late').then(function (v) { globalThis.r = v; })",
        )
        .unwrap();
        vm.terminate();

        // Pass under terminate: the drive runs (Rust is immune), the
        // completion lands in the queue, the delivery bites the one-shot
        // interrupt and parks.
        assert!(matches!(vm.poll(), Err(LoopError::Terminated)));
        assert_eq!(vm.pending(), 1, "the completion parked, not evaporated");
        assert_eq!(
            vm.pending_ops(),
            0,
            "the op itself finished — the queue is the survival layer"
        );

        vm.revive();
        assert!(vm.poll().unwrap());
        assert_eq!(vm.eval_string("globalThis.r").unwrap(), "late");
    }

    /// Completion order wins over spawn order: fast op settles first even
    /// though it was started second.
    #[test]
    fn multiple_ops_settle_in_completion_order() {
        let mut vm = Vm::new();
        vm.eval_string(
            "globalThis.order = []; \
             __diting_op_sleep(3, 'slow').then(function (v) { order.push(v); }); \
             __diting_op_sleep(1, 'fast').then(function (v) { order.push(v); })",
        )
        .unwrap();
        assert_eq!(vm.pending_ops(), 2);
        for _ in 0..3 {
            vm.poll().unwrap();
        }
        assert_eq!(
            vm.eval_string("globalThis.order.join(',')").unwrap(),
            "fast,slow"
        );
        assert_eq!(vm.pending_ops(), 0);
    }

    /// The RefCell discipline pin: a continuation that runs during the
    /// microtask drain spawns the next op — the loop must have dropped its
    /// driver borrow before any JS ran, or this callback would deadlock
    /// (borrow_mut inside borrow_mut). Chained ops work exactly like the
    /// chained timers real pages run.
    #[test]
    fn op_chained_from_continuation_spawns_next_pass() {
        let mut vm = Vm::new();
        vm.eval_string(
            "globalThis.done = false; \
             __diting_op_sleep(1, 'a').then(function () { \
               __diting_op_sleep(1, 'b').then(function () { globalThis.done = true; }); \
             })",
        )
        .unwrap();

        vm.poll().unwrap(); // 'a' settles; the drain runs the continuation → spawns 'b'
        assert_eq!(
            vm.pending_ops(),
            1,
            "the continuation spawned op 'b' during the microtask drain"
        );
        assert_eq!(vm.eval_string("globalThis.done").unwrap(), "false");

        vm.poll().unwrap(); // 'b' completes this pass, settles, drain flips the flag
        assert_eq!(vm.eval_string("globalThis.done").unwrap(), "true");
    }

    /// Ring law 1 — eviction: more concurrent promises than ring slots.
    /// The first RING_SIZE+ entries keep their slots; the extra ten evict
    /// the OLDEST occupants of their slots into the overflow map. All of
    /// them settle, settled in reverse order (map path and ring path
    /// interleaved).
    #[test]
    fn ring_overflow_evicts_to_map_and_all_settle() {
        let mut vm = Vm::new();
        vm.eval_string(
            "globalThis.count = 0; globalThis.ids = []; \
             for (let i = 0; i < RING_SIZE + 10; i++) { \
               const r = __diting_register(); \
               r.promise.then(function () { globalThis.count++; }); \
               globalThis.ids.push(r.id); \
             } \
             globalThis.__diting_tableCounts()",
        )
        .unwrap();
        // 4096 ring slots hold the LAST 4096 registrations; the first 10
        // were evicted to the map when their slots got reclaimed.
        assert_eq!(
            vm.eval_string("globalThis.__diting_tableCounts()").unwrap(),
            "4096,10"
        );

        vm.eval_string(
            "for (let i = globalThis.ids.length - 1; i >= 0; i--) { \
               __diting_settle(globalThis.ids[i], true, 'x'); \
             }",
        )
        .unwrap();
        assert_eq!(
            vm.eval_string("globalThis.__diting_tableCounts()").unwrap(),
            "0,0",
            "every promise taken, both ring and map drained"
        );
        vm.poll().unwrap(); // drain the 4106 microtask continuations
        assert_eq!(vm.eval_string("globalThis.count").unwrap(), "4106");
    }

    /// Ring law 2 — slot collision: two live promises whose ids differ by
    /// exactly RING_SIZE land on the same slot. The second takes the ring
    /// slot; the first moves to the map. Both settle through their own
    /// path.
    #[test]
    fn ring_same_slot_two_live_ids_both_settle() {
        let mut vm = Vm::new();
        vm.eval_string(
            "globalThis.count = 0; \
             __diting_setNextId(5); \
             const a = __diting_register(); \
             __diting_setNextId(5 + RING_SIZE); \
             const b = __diting_register(); \
             a.promise.then(function () { globalThis.count++; }); \
             b.promise.then(function () { globalThis.count++; }); \
             __diting_settle(a.id, true, 'a'); \
             __diting_settle(b.id, true, 'b');",
        )
        .unwrap();
        vm.poll().unwrap(); // drain the two continuations
        assert_eq!(
            vm.eval_string("globalThis.count").unwrap(),
            "2",
            "a settled via the map, b via the ring — own paths, both land"
        );
        assert_eq!(
            vm.eval_string("globalThis.__diting_tableCounts()").unwrap(),
            "0,0"
        );
    }

    /// Ring law 3 — the id guard: a settle for an id that maps to an
    /// occupied slot but is NOT the entry's own id must absorb WITHOUT
    /// clearing that slot (the entry[2] === id check). The ring's promise
    /// still settles afterwards.
    #[test]
    fn missing_id_on_occupied_slot_absorbs_without_disturbance() {
        let mut vm = Vm::new();
        vm.eval_string(
            "globalThis.count = 0; \
             const a = __diting_register(); \
             globalThis.firstId = a.id; \
             a.promise.then(function () { globalThis.count++; }); \
             __diting_settle(a.id + RING_SIZE, true, 'bogus');",
        )
        .unwrap();
        assert_eq!(
            vm.eval_string("globalThis.__diting_tableCounts()").unwrap(),
            "1,0",
            "the bogus settle neither cleared the slot nor leaked an entry"
        );
        let id: i32 = vm
            .eval_string("globalThis.firstId")
            .unwrap()
            .parse()
            .unwrap();
        vm.settle(Triplet::new(id, true, "real".into()));
        vm.poll().unwrap();
        assert_eq!(
            vm.eval_string("globalThis.count").unwrap(),
            "1",
            "the real settle still lands through Rust delivery"
        );
    }

    /// Ring law 4 — wraparound: the id counter wraps at 2^31-1 back to 0
    /// (deno's async op stub arithmetic). Ids on both sides of the wrap
    /// settle normally.
    #[test]
    fn id_counter_wraps_at_i32_max() {
        let mut vm = Vm::new();
        let ids = vm
            .eval_string(
                "globalThis.count = 0; \
                 __diting_setNextId(0x7fffffff); \
                 const top = __diting_register(); \
                 const wrapped = __diting_register(); \
                 [top.id, wrapped.id].join(',')",
            )
            .unwrap();
        assert_eq!(
            ids, "2147483647,0",
            "the counter wrapped back to zero, both ids stay non-negative i32"
        );
        vm.eval_string(
            "top.promise.then(function () { globalThis.count++; }); \
             wrapped.promise.then(function () { globalThis.count++; }); \
             __diting_settle(2147483647, true, 'x'); \
             __diting_settle(0, true, 'x'); \
             globalThis.__diting_tableCounts()",
        )
        .unwrap();
        assert_eq!(
            vm.eval_string("globalThis.__diting_tableCounts()").unwrap(),
            "0,0"
        );
        vm.poll().unwrap();
        assert_eq!(vm.eval_string("globalThis.count").unwrap(), "2");
    }
}

#[cfg(test)]
mod shrink_tests {
    use super::{ensure_v8, eval_string_impl, perform_current_microtask_checkpoint, Vm};

    /// #276: shrink_heap is a full GC — it must not panic and the heap
    /// statistics must stay sane (used <= total) on a fresh realm.
    #[test]
    fn shrink_heap_keeps_a_fresh_realm_consistent() {
        let mut vm = Vm::new();
        vm.shrink_heap();
        let h = vm.heap_statistics();
        assert!(h.used_heap_size() <= h.total_heap_size());
        assert!(h.total_heap_size() > 0);
    }

    /// RAII IsolateEnterGuard pin: a Rust panic inside `with_scope` must exit
    /// the isolate during stack unwind so `OwnedIsolate::drop` never hits
    /// `Disposing the isolate that is entered by a thread`.
    #[test]
    fn panic_inside_with_scope_unwinds_and_drops_cleanly() {
        let mut vm = Vm::new();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vm.with_scope(|_scope| {
                panic!("simulated host callback panic");
            });
        }));
        assert!(caught.is_err());
        assert_eq!(vm.eval_string("40 + 2").unwrap(), "42");
        drop(vm);
    }

    #[test]
    fn adjust_external_memory_tracks_deltas_and_multi_vm_drop_order() {
        let mut vm1 = Vm::new();
        let mut vm2 = Vm::new();

        let base1 = vm1.adjust_external_memory(0);
        let delta1 = 4 * 1024 * 1024_i64;
        assert_eq!(vm1.adjust_external_memory(delta1), base1 + delta1);
        assert_eq!(vm1.adjust_external_memory(0), base1 + delta1);

        let base2 = vm2.adjust_external_memory(0);
        let delta2 = 1024 * 1024_i64;
        assert_eq!(vm2.adjust_external_memory(delta2), base2 + delta2);
        assert_eq!(vm2.adjust_external_memory(0), base2 + delta2);

        // Adjusting vm2 must not perturb vm1, and subtracting restores baselines.
        assert_eq!(vm1.adjust_external_memory(0), base1 + delta1);
        assert_eq!(vm1.adjust_external_memory(-delta1), base1);
        assert_eq!(vm2.adjust_external_memory(-delta2), base2);

        // OwnedIsolate requires LIFO drop order on the same thread; Vm drops
        // its Global handles (`settle_fn`, `context`) cleanly before `isolate`.
        drop(vm2);
        drop(vm1);
    }

    /// Context-scoped microtask checkpoints drain ONLY the entered context's
    /// explicit `MicrotaskQueue`, leaving sibling contexts' queues untouched.
    #[test]
    fn perform_current_microtask_checkpoint_isolates_context_queues() {
        ensure_v8();
        let mut isolate = v8::Isolate::new(Default::default());
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);

        // Declare queues before contexts (and after isolate) so reverse drop
        // order always releases Globals -> MicrotaskQueueHandles -> Isolate.
        let q_a = v8::MicrotaskQueue::new(&mut isolate, v8::MicrotasksPolicy::Explicit);
        let q_b = v8::MicrotaskQueue::new(&mut isolate, v8::MicrotasksPolicy::Explicit);
        let (ctx_a, ctx_b) = {
            v8::scope!(let scope, &mut isolate);
            let a = v8::Context::new(scope, Default::default());
            a.set_microtask_queue(q_a.as_ref());
            let b = v8::Context::new(scope, Default::default());
            b.set_microtask_queue(q_b.as_ref());
            assert!(std::ptr::eq(a.get_microtask_queue().unwrap(), q_a.as_ref()));
            assert!(std::ptr::eq(b.get_microtask_queue().unwrap(), q_b.as_ref()));
            (v8::Global::new(scope, a), v8::Global::new(scope, b))
        };

        // Enqueue one microtask in each context; neither runs under Explicit policy.
        eval_string_impl(
            &mut isolate,
            &ctx_a,
            "globalThis.ran = 0; Promise.resolve().then(() => { globalThis.ran += 1; }); 'ok'",
        )
        .unwrap();
        eval_string_impl(
            &mut isolate,
            &ctx_b,
            "globalThis.ran = 0; Promise.resolve().then(() => { globalThis.ran += 1; }); 'ok'",
        )
        .unwrap();
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_a, "globalThis.ran").unwrap(),
            "0"
        );
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_b, "globalThis.ran").unwrap(),
            "0"
        );

        // Draining the isolate's default queue does not touch either explicit queue.
        isolate.perform_microtask_checkpoint();
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_a, "globalThis.ran").unwrap(),
            "0"
        );
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_b, "globalThis.ran").unwrap(),
            "0"
        );

        // Checkpoint in context A: drains ONLY context A's queue; B stays at 0.
        {
            v8::scope_with_context!(scope, &mut isolate, &ctx_a);
            perform_current_microtask_checkpoint(scope);
        }
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_a, "globalThis.ran").unwrap(),
            "1"
        );
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_b, "globalThis.ran").unwrap(),
            "0"
        );

        // Checkpoint in context B: now context B's queue drains; A stays at 1.
        {
            v8::scope_with_context!(scope, &mut isolate, &ctx_b);
            perform_current_microtask_checkpoint(scope);
        }
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_a, "globalThis.ran").unwrap(),
            "1"
        );
        assert_eq!(
            eval_string_impl(&mut isolate, &ctx_b, "globalThis.ran").unwrap(),
            "1"
        );
    }
}
