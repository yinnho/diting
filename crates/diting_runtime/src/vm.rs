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

use crate::driver::{AfterTicks, OpDriver};
use crate::modules::dynamic;
use crate::modules::eval::ModuleEvalError;
use crate::modules::load::RecursiveLoad;
use crate::modules::map::{initialize_import_meta_object_callback, ModuleMap, ModuleSlot};
use crate::modules::{ModuleId, ModuleLoader};
use crate::settle::SettleQueue;
use crate::snapshot::{self, SnapshotError};

mod bake;
mod entry;
use bake::install_faces;
pub use bake::{create_snapshot, create_snapshot_with_hooks, SnapshotHook};
use entry::{
    deliver_batch, drive_side_es_modules_batch, eval_string_impl, execute_script_impl,
    module_error_to_eval, read_rejection_handler,
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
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

/// One completed async-op result on its way to a JS promise.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Triplet {
    pub promise_id: i32,
    pub ok: bool,
    /// Serialized payload. Resolve hands it to JS as a string; reject wraps
    /// it in an Error. Richer value shapes arrive with the real op faces.
    pub payload: String,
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

/// The driver lives in an isolate slot behind Rc<RefCell>: raw V8 function
/// callbacks have no closure capture, so `__diting_spawn` recovers the
/// isolate from the callback parts and finds the driver here (deno's ops
/// reach their OpCtx external the same way). RefCell because spawn can
/// fire from inside JS microtasks while the loop holds no borrow — the
/// loop drops its borrow before any JS runs (pinned by a test).
type DriverSlot = Rc<RefCell<OpDriver>>;

/// Promise-rejection tracking, the deno_core `exception_state.rs` law in our
/// shape: the raw V8 promise-reject callback appends (promise, reason) pairs
/// here; [`Vm::poll`] fires the JS handlers after the microtask drain.
/// Single-threaded next to the isolate like the DriverSlot.
#[derive(Default)]
struct RejectionState {
    /// Rejected with no handler, oldest first — unhandledrejection events
    /// waiting to fire.
    pending: VecDeque<(v8::Global<v8::Promise>, v8::Global<v8::Value>)>,
    /// Rejected, dispatched as unhandled, THEN handled late —
    /// rejectionhandled events, oldest first.
    pending_handled: VecDeque<(v8::Global<v8::Promise>, v8::Global<v8::Value>)>,
}

type RejectionSlot = Rc<RefCell<RejectionState>>;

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
struct InternalCodegenBypassSlot(InternalCodegenBypass);
#[derive(Clone)]
struct TrustedFunctionArgsSlot(TrustedFunctionArgs);
#[derive(Clone)]
struct InFunctionCtorSlot(InFunctionCtor);

/// Perform a microtask checkpoint on the current context's own
/// [`v8::MicrotaskQueue`] (falling back to the isolate's default queue if the
/// context has been detached) and clear V8's kept-objects list so `WeakRef`
/// targets cannot pin closed or idle contexts.
pub(crate) fn perform_current_microtask_checkpoint(scope: &mut v8::PinScope<'_, '_>) {
    let context = scope.get_current_context();
    if let Some(mq) = context.get_microtask_queue() {
        mq.perform_checkpoint(scope);
    } else {
        scope.perform_microtask_checkpoint();
    }
    scope.clear_kept_objects();
}

pub(crate) fn with_internal_codegen_allowed<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let _guard = enter_counter::<InternalCodegenBypassSlot>(scope, |s| s.0.clone());
    f(scope)
}

pub(crate) fn with_trusted_function_args<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let _guard = enter_counter::<TrustedFunctionArgsSlot>(scope, |s| s.0.clone());
    f(scope)
}

pub(crate) fn with_in_function_ctor<'s, 'i, R>(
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

pub(crate) fn is_trusted_function_args(scope: &v8::Isolate) -> bool {
    scope
        .get_slot::<TrustedFunctionArgsSlot>()
        .is_some_and(|s| s.0.get() > 0)
}

pub(crate) fn is_in_function_ctor(scope: &v8::Isolate) -> bool {
    scope
        .get_slot::<InFunctionCtorSlot>()
        .is_some_and(|s| s.0.get() > 0)
}

fn modify_code_generation_callback<'s>(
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
    crate::webidl::trusted_types_d2::evaluate_codegen_from_strings(scope, source, is_code_like)
}

unsafe extern "C" fn allow_wasm_code_generation_callback(
    context: v8::Local<v8::Context>,
    source: v8::Local<v8::String>,
) -> bool {
    v8::callback_scope!(unsafe scope, context);
    if is_internal_codegen_bypass(scope) {
        return true;
    }
    crate::webidl::trusted_types_d2::evaluate_wasm_codegen(scope, source)
}

/// The raw V8 promise-reject callback (installed in [`Vm::build`]).
///
/// Law verbatim from deno_core 0.411 `exception_state.rs::
/// track_promise_rejection` (MIT, 2018-2026 Deno authors):
/// `PromiseRejectWithNoHandler` → queue the (promise, reason) pair;
/// `PromiseHandlerAddedAfterReject` → retain-remove from the pending queue,
/// and when it was ALREADY dispatched (not found), queue a rejectionhandled
/// pair using the promise's own result as the reason. The two AfterResolved
/// events never warn (deno #1272). One divergence: deno gates the
/// rejectionhandled enqueue on a registered handled-callback (an enqueue-time
/// scope dance); we queue unconditionally and no-op at dispatch when nobody
/// listens — same observable events.
///
/// SAFETY: V8 invokes this on the isolate's thread under its callback
/// contract; the scope macro opens the handle scope Global creation needs.
/// No panics across the boundary — a missing slot is a silent no-op (the
/// promise would simply never fire an event, loud in every rejection test).
pub(crate) unsafe extern "C" fn promise_reject_callback(message: v8::PromiseRejectMessage) {
    use v8::PromiseRejectEvent::*;
    // SAFETY: `message` is alive for this callback; the macro enters the
    // scope V8 requires.
    v8::callback_scope!(unsafe scope, &message);
    let Some(slot) = scope.get_slot::<RejectionSlot>() else {
        return;
    };
    let promise = message.get_promise();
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
/// `pub(crate)` because [`crate::snapshot::EXTERNAL_REFERENCES`] pins this
/// exact function pointer into every blob; the two are one contract.
///
/// SAFETY: V8 invokes this under the API-callback contract (valid
/// FunctionCallbackInfo pointer, an open handle scope, on the isolate's
/// thread). We only touch the isolate through the recovered reference and
/// never outlive the call. No panics across this boundary — a panic inside
/// `extern "C"` is UB (abort), so a missing slot is a silent no-op: the
/// promise would hang, and every driver test would fail loudly anyway.
pub(crate) unsafe extern "C" fn spawn_callback(info: *const v8::FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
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
    if let Some(driver) = isolate.get_slot::<DriverSlot>() {
        driver.borrow_mut().spawn(AfterTicks {
            ticks,
            triplet: Triplet {
                promise_id: id as i32,
                ok: true,
                payload,
            },
        });
    }
}

/// The normalized completion of an async op body: `Ok` resolves the
/// promise with the payload string, `Err` rejects it with the message.
/// The `#[string]` / `JsErrorBox` return faces of the async four collapse
/// to this at their hand-written glue.
pub type AsyncOpOutcome = Result<String, String>;

/// The shared body of a hand-written async op (campaign batch 10c):
/// park the body future on the isolate's op driver against a promise id
/// the JS async stub already allocated in the ring table. The stub
/// (installed by [`crate::op_reg::OpSet::install_onto`] over the raw
/// wrapper — deno_core's `setUpAsyncStub` law, confirmed by
/// cargo-expanding its slow stub) allocates the promise, prepends the
/// id, and returns the promise; the raw wrapper decodes
/// `(promise_id, user args...)` and lands here. No V8 scope is needed:
/// the promise never gets built on the Rust side, settlement rides the
/// pipeline every driver completion rides — [`Vm::poll`] drives →
/// completion triplet → `__diting_settle` → the ring entry resolves or
/// rejects.
///
/// Returns false when the isolate has no driver slot (not our shell);
/// the raw wrapper then just returns — the stub's promise would hang,
/// loud in every test that exercises an async op.
pub fn spawn_async_op(
    isolate: &v8::Isolate,
    promise_id: i32,
    fut: impl Future<Output = AsyncOpOutcome> + 'static,
) -> bool {
    let Some(driver) = isolate.get_slot::<DriverSlot>() else {
        return false;
    };
    driver.borrow_mut().spawn(async move {
        match fut.await {
            Ok(payload) => Triplet {
                promise_id,
                ok: true,
                payload,
            },
            Err(message) => Triplet {
                promise_id,
                ok: false,
                payload: message,
            },
        }
    });
    true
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

/// A bare V8 isolate driven by our loop. Single-threaded by design, like
/// everything that lives next to an isolate.
pub struct Vm {
    /// V8 Inspector bridge — MUST drop before `context` and `isolate`.
    inspector: Option<crate::inspector::InspectorBridge>,
    /// V8 Global handles — drop before `isolate` so `v8__Global__Reset`
    /// releases their storage cells cleanly while the isolate is still alive,
    /// instead of leaving them pinned through `v8::Isolate::Dispose()`.
    settle_fn: v8::Global<v8::Function>,
    context: v8::Global<v8::Context>,
    isolate: v8::OwnedIsolate,
    queue: SettleQueue<Triplet>,
    /// Installed ops, kept alive past `isolate` disposal — the `v8::External`
    /// wrappers in installed JS functions hold raw pointers into these boxes
    /// (op_reg's law), and `OpSet` owns no `v8::Global` handles.
    ops: Option<crate::op_reg::OpSet>,
    /// The foreground-task registry entry (wasm async compilation and other
    /// engine-side completions land here from any thread; the loop drains
    /// at pass top — [`crate::foreground`]).
    fg: std::sync::Arc<crate::foreground::ForegroundEntry>,
    /// The registry key (the raw isolate pointer). Drop deregisters — the
    /// key is only unique while the isolate lives.
    fg_key: usize,
    /// True while this isolate is synchronously executing JS (via
    /// `execute_script` or `inspector_dispatch`).
    active_js: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set by CDP `Runtime.terminateExecution` so execution callers distinguish
    /// intentional CDP interruption from watchdog timeouts and cleanly revive
    /// the isolate.
    cdp_terminated: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

/// Deregister from the foreground-task registry BEFORE the isolate drops —
/// a later isolate can reuse the address, and a stale entry would route its
/// posts into a dead queue.
impl Drop for Vm {
    fn drop(&mut self) {
        crate::foreground::deregister(self.fg_key);
        // #276 memory forensics: prove realms die with their sessions —
        // the registry length is the live-isolate count.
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

impl Vm {
    pub fn new() -> Self {
        // A fresh isolate cannot fail to build — only the restore path has
        // error shapes, and those belong to from_snapshot.
        Self::build(None).expect("fresh isolate creation is infallible")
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
        Self::build(Some(bytes))
    }

    fn build(snapshot: Option<&'static [u8]>) -> Result<Self, SnapshotError> {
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
        // deno_core setup.rs `isolate_ptr_to_key` law: transmute the
        // repr(transparent) UnsafeRawIsolatePtr to the usize the platform's
        // post_task will hand back as the isolate key.
        let fg_key = {
            const _: () = assert!(
                std::mem::size_of::<v8::UnsafeRawIsolatePtr>() == std::mem::size_of::<usize>()
            );
            // SAFETY: pointer-sized transparent wrapper, asserted above.
            unsafe {
                std::mem::transmute::<v8::UnsafeRawIsolatePtr, usize>(isolate.as_raw_isolate_ptr())
            }
        };
        // Register BEFORE any other V8 call. Everything below — context
        // deserialization included — allocates, and allocating can trip GC
        // observers that post foreground tasks; an unregistered isolate's
        // posts are dropped, so a late registration is a silent-drop window
        // (deno #35408: registration must be unconditional from isolate
        // birth; a missing entry may only ever mean shutdown deregistered).
        let fg = crate::foreground::register(fg_key);
        // Microtasks run exactly when the loop drains them — never
        // implicitly at some V8-internal checkpoint. The loop owns the
        // schedule. (Runtime policy, not heap state — set on both paths.)
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        // The op driver goes in before any JS runs — __diting_spawn finds
        // it through this slot.
        isolate.set_slot::<DriverSlot>(Rc::new(RefCell::new(OpDriver::new())));
        // Rejection tracking from the first JS on: the raw callback finds
        // its queue through this slot (deno installs both at JsRuntime init).
        isolate.set_slot::<RejectionSlot>(Rc::new(RefCell::new(RejectionState::default())));
        isolate.set_slot::<InternalCodegenBypassSlot>(InternalCodegenBypassSlot(Rc::new(
            Cell::new(0),
        )));
        isolate.set_slot::<TrustedFunctionArgsSlot>(TrustedFunctionArgsSlot(Rc::new(Cell::new(0))));
        isolate.set_slot::<InFunctionCtorSlot>(InFunctionCtorSlot(Rc::new(Cell::new(0))));
        isolate.set_promise_reject_callback(promise_reject_callback);
        if snapshot.is_some() {
            isolate
                .set_modify_code_generation_from_strings_callback(modify_code_generation_callback);
            isolate.set_allow_wasm_code_generation_callback(allow_wasm_code_generation_callback);
        }

        let context = {
            v8::scope!(let scope, &mut isolate);
            // On a snapshot-backed isolate this returns the blob's default
            // context — the dressed shell. On a fresh isolate it is a new
            // context the prelude dresses below.
            let context = v8::Context::new(scope, Default::default());
            if snapshot.is_some() {
                context.set_allow_generation_from_strings(false);
            }
            v8::Global::new(scope, context)
        };
        if snapshot.is_none() {
            // Restores already carry the faces in the blob.
            install_faces(&mut isolate, &context);
        }
        let settle_fn = {
            v8::scope_with_context!(cs, &mut isolate, &context);
            let name = v8::String::new(cs, "__diting_settle").unwrap();
            let settle_fn = cs
                .get_current_context()
                .global(cs)
                .get(cs, name.into())
                .and_then(|f| f.try_cast::<v8::Function>().ok())
                .expect("context has __diting_settle — without it this is not our shell");
            v8::Global::new(cs, settle_fn)
        };
        Ok(Self {
            inspector: None,
            settle_fn,
            context,
            isolate,
            queue: SettleQueue::new(),
            ops: None,
            fg,
            fg_key,
            active_js: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cdp_terminated: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    /// A completed op enters the pipeline. Settlement happens on the next
    /// [`Vm::poll`], in completion order.
    pub fn settle(&mut self, triplet: Triplet) {
        self.queue.push(triplet);
    }

    /// Lazily attach the native V8 Inspector to this isolate, set the live
    /// notification sink, and return the pause bypass handle.
    pub fn attach_inspector(
        &mut self,
        sink: crate::inspector::NotificationSink,
    ) -> (
        std::sync::mpsc::Sender<crate::inspector::InspectorCommand>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        if self.inspector.is_none() {
            let bridge = crate::inspector::InspectorBridge::create(
                &mut self.isolate,
                &self.context,
                self.active_js.clone(),
                self.cdp_terminated.clone(),
            );
            self.inspector = Some(bridge);
        }
        let bridge = self.inspector.as_ref().expect("just created");
        bridge.set_notification_sink(sink);
        bridge.pause_handle()
    }

    /// Thread-safe handle for IO-lane V8 Inspector interrupts & termination.
    pub fn inspector_interrupt_handle(&self) -> Option<crate::inspector::InspectorInterruptHandle> {
        self.inspector.as_ref().map(|b| b.interrupt_handle())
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
            self.isolate.thread_safe_handle(),
            self.active_js.clone(),
            self.cdp_terminated.clone(),
        )
    }

    pub fn take_cdp_terminated(&self) -> bool {
        self.cdp_terminated
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Dispatch a CDP protocol JSON message directly into the V8 Inspector
    /// session (`Debugger.*`, `Profiler.*`, `Runtime.*`).
    pub fn inspector_dispatch(&mut self, call_id: i32, message: &str) -> Result<String, String> {
        if self.inspector.is_none() {
            let bridge = crate::inspector::InspectorBridge::create(
                &mut self.isolate,
                &self.context,
                self.active_js.clone(),
                self.cdp_terminated.clone(),
            );
            self.inspector = Some(bridge);
        }
        let res = {
            let _active = ActiveJsGuard::new(&self.active_js);
            let bridge = self.inspector.as_ref().expect("just created");
            let r = bridge.dispatch(call_id, message);
            bridge.drain_interrupt_queue();
            r
        };
        if self
            .cdp_terminated
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.isolate.cancel_terminate_execution();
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
        let driver = self
            .isolate
            .get_slot::<DriverSlot>()
            .expect("Vm::new installs the driver slot")
            .clone();
        driver.borrow_mut().spawn(fut);
    }

    /// Async ops in flight (started, no completion yet).
    pub fn pending_ops(&self) -> usize {
        self.isolate
            .get_slot::<DriverSlot>()
            .expect("Vm::new installs the driver slot")
            .borrow()
            .pending_ops()
    }

    /// Install sync ops onto the context's globalThis and return the shared
    /// state cell — hosts `put()` their state into it before first JS runs
    /// (`op_state().borrow_mut().put(..)` face). The op set is owned by the
    /// Vm for the isolate's lifetime (the Externals point into it).
    /// Enter/exit discipline: same as eval_string.
    pub fn install_ops(
        &mut self,
        decls: Vec<crate::op_reg::OpDecl>,
    ) -> std::rc::Rc<std::cell::RefCell<crate::state::OpState>> {
        let set = crate::op_reg::OpSet::new(decls);
        let state = set.state();
        self.isolate
            .set_slot::<crate::webidl::OpStateSlot>(state.clone());
        {
            let _enter = IsolateEnterGuard::new(&mut self.isolate);
            v8::scope_with_context!(cs, &mut self.isolate, &self.context);
            let global = cs.get_current_context().global(cs);
            set.install_onto(cs, global);
        }
        self.ops = Some(set);
        state
    }

    /// Install an [`OpState`] cell directly onto this isolate so native WebIDL
    /// callbacks can borrow host state via [`crate::webidl::with_op_state`]
    /// even when no JS op table is installed.
    pub fn set_op_state(&mut self, state: std::rc::Rc<std::cell::RefCell<crate::state::OpState>>) {
        self.isolate.set_slot::<crate::webidl::OpStateSlot>(state);
    }

    /// Install sync ops into a NAMESPACE OBJECT reached by walking
    /// `globalThis.path[0].path[1]…` (10d flip: diting's snapshot scripts
    /// capture `const _OPS = Deno.core.ops` at bake time — the ops must
    /// land in THAT object, never on globalThis, where they would become
    /// enumerable window properties and change the fingerprint face). The
    /// shell script bakes the empty namespace; every segment must exist
    /// here, or the host forgot to bake its shell — a loud panic, not a
    /// silent empty ops table.
    pub fn install_ops_under(
        &mut self,
        decls: Vec<crate::op_reg::OpDecl>,
        path: &[&str],
    ) -> std::rc::Rc<std::cell::RefCell<crate::state::OpState>> {
        let set = crate::op_reg::OpSet::new(decls);
        let state = set.state();
        self.isolate
            .set_slot::<crate::webidl::OpStateSlot>(state.clone());
        {
            let _enter = IsolateEnterGuard::new(&mut self.isolate);
            v8::scope_with_context!(cs, &mut self.isolate, &self.context);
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
        }
        self.ops = Some(set);
        state
    }

    /// Raw isolate access under the enter/exit discipline — the host's
    /// isolate-level faces (near-heap-limit guard family) go through here.
    /// The closure must not run JS and must not stash the reference.
    pub fn with_isolate<R>(&mut self, f: impl FnOnce(&mut v8::OwnedIsolate) -> R) -> R {
        let _enter = IsolateEnterGuard::new(&mut self.isolate);
        f(&mut self.isolate)
    }

    /// Install the module machinery: the map goes in the isolate slot,
    /// V8's module host callbacks get registered. Must run before any
    /// module face; scripts and ops work without it (a Vm that never sees
    /// ESM never pays for it). The slot is how the extern-C and
    /// builder-shape callbacks reach the map — same trick as the driver
    /// slot, one map per Vm (single-context isolate; deno_core needs a
    /// per-realm annex, we don't).
    pub fn install_modules(&mut self, loader: Rc<dyn ModuleLoader>) {
        let map = Rc::new(ModuleMap::new(loader));
        self.isolate.set_slot::<ModuleSlot>(map);
        self.isolate
            .set_host_import_module_dynamically_callback(dynamic::import_module_dynamically);
        self.isolate
            .set_host_initialize_import_meta_object_callback(
                initialize_import_meta_object_callback,
            );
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
            .isolate
            .get_slot::<ModuleSlot>()
            .cloned()
            .expect("Vm::install_modules runs before module loads");
        let mut load = RecursiveLoad::new_side(map.clone(), name, Some(code));
        let Vm {
            isolate, context, ..
        } = self;
        // `context` destructures as &mut Global<Context>, which has no
        // Handle impl — reborrow to the shared reference the macro wants.
        let context: &v8::Global<v8::Context> = context;
        let map = map.clone();
        std::future::poll_fn(move |cx| {
            loop {
                match load.poll_next(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Some(Err(e))) => {
                        return Poll::Ready(Err(ModuleEvalError::Threw(e.message().to_string())));
                    }
                    Poll::Ready(Some(Ok(item))) => {
                        // Enter/exit per registration — see eval_string;
                        // awaits between passes mean the TLS slot cannot be
                        // held across the whole drive.
                        let err = {
                            let _enter = IsolateEnterGuard::new(isolate);
                            let r = {
                                v8::scope_with_context!(cs, isolate, context);
                                load.register(cs, &item)
                            };
                            r.err().map(|e| module_error_to_eval(isolate, context, e))
                        };
                        if let Some(e) = err {
                            return Poll::Ready(Err(e));
                        }
                    }
                    Poll::Ready(None) => {
                        let root = load.root_module_id().expect("root registered before Done");
                        let outcome = {
                            let _enter = IsolateEnterGuard::new(isolate);
                            let r = {
                                v8::scope_with_context!(cs, isolate, context);
                                map.instantiate_module(cs, root)
                            };
                            match r {
                                Ok(()) => Ok(root),
                                Err(e) => Err(module_error_to_eval(isolate, context, e)),
                            }
                        };
                        return Poll::Ready(outcome);
                    }
                }
            }
        })
        .await
    }

    /// Load and instantiate a batch of side ESM module graphs concurrently
    /// over the shared [`ModuleMap`], preserving any already-instantiated
    /// roots if `deadline` resolves before stragglers finish.
    pub async fn load_side_es_modules_batch(
        &mut self,
        roots: Vec<(String, Option<String>)>,
        deadline: std::pin::Pin<&mut dyn Future<Output = ()>>,
    ) -> Vec<Result<ModuleId, ModuleEvalError>> {
        let map = self
            .isolate
            .get_slot::<ModuleSlot>()
            .cloned()
            .expect("Vm::install_modules runs before module loads");
        let Vm {
            isolate, context, ..
        } = self;
        let context: &v8::Global<v8::Context> = context;
        drive_side_es_modules_batch(isolate, context, map, roots, deadline).await
    }

    /// Evaluate an instantiated module. The returned future borrows
    /// NOTHING (the map is an Rc, the completion rides a oneshot) — the
    /// host pumps the event loop while awaiting it, exactly deno_core's
    /// `mod_evaluate` shape.
    pub fn mod_evaluate(&mut self, id: ModuleId) -> crate::modules::eval::ModEvaluateFuture {
        let map = self
            .isolate
            .get_slot::<ModuleSlot>()
            .cloned()
            .expect("Vm::install_modules runs before module evaluation");
        let _enter = IsolateEnterGuard::new(&mut self.isolate);
        v8::scope_with_context!(cs, &mut self.isolate, &self.context);
        map.mod_evaluate(cs, id)
    }

    /// Extract the uncaught V8 exception from a module that settled in
    /// `v8::ModuleStatus::Errored`, removing any duplicate queued unhandled
    /// rejection for the same exception value.
    pub fn take_module_evaluation_exception(
        &mut self,
        id: ModuleId,
    ) -> Option<v8::Global<v8::Value>> {
        let map = self.isolate.get_slot::<ModuleSlot>().cloned()?;
        let handle = map.get_handle(id)?;
        let rej_slot = self.isolate.get_slot::<RejectionSlot>().cloned();
        let exc = {
            let _enter = IsolateEnterGuard::new(&mut self.isolate);
            v8::scope_with_context!(cs, &mut self.isolate, &self.context);
            let module = v8::Local::new(cs, handle);
            if module.get_status() != v8::ModuleStatus::Errored {
                return None;
            }
            v8::Global::new(cs, module.get_exception())
        };
        if let Some(rej_slot) = rej_slot {
            rej_slot
                .borrow_mut()
                .pending
                .retain(|(_, reason)| reason != &exc);
        }
        Some(exc)
    }

    /// True while a static module evaluation (TLA) is in flight — the
    /// host loop's keep-pumping condition.
    pub fn has_pending_module_evaluation(&self) -> bool {
        self.isolate
            .get_slot::<ModuleSlot>()
            .map(|m| m.has_pending_module_evaluation())
            .unwrap_or(false)
    }

    /// True while any dynamic import is unresolved (loading, evaluating,
    /// or waiting on TLA).
    pub fn has_pending_dynamic_imports(&self) -> bool {
        self.isolate
            .get_slot::<ModuleSlot>()
            .map(|m| m.has_pending_dynamic_imports())
            .unwrap_or(false)
    }

    /// One module-progress pass with the CALLER's waker — the face a
    /// reactor-driven host drives (its loop waker lands in every module
    /// future; module-side wakeups wake the loop). The poll-driven
    /// [`Vm::poll`] wraps this with an advisory flag waker.
    pub fn poll_modules(&mut self, cx: &mut Context<'_>) -> Result<(), LoopError> {
        let Some(map) = self.isolate.get_slot::<ModuleSlot>().cloned() else {
            return Ok(());
        };
        let r = {
            let _enter = IsolateEnterGuard::new(&mut self.isolate);
            v8::scope_with_context!(cs, &mut self.isolate, &self.context);
            map.poll_progress(cx, cs)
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
        self.isolate.terminate_execution();
    }

    /// The recovery arm: clear the terminate flag. The next [`Vm::poll`]
    /// re-delivers whatever parked — this pair is the closed loop.
    pub fn revive(&mut self) {
        self.isolate.cancel_terminate_execution();
    }

    /// Heap statistics snapshot for this realm (env-gated memory
    /// forensics, #276 memory work): the embedder reads used/total right
    /// after snapshot restore and after realm init to decompose the
    /// per-isolate cost. Zero cost when the knob is off — one struct copy.
    pub fn heap_statistics(&mut self) -> v8::HeapStatistics {
        self.isolate.get_heap_statistics()
    }

    /// Full GC with compaction, sized for the post-init shrink
    /// (`DITING_REALM_SHRINK`, #276): measured on the tip release
    /// binary it costs ~2ms and returns ~1.4MB per realm (physical
    /// 6.62→5.18MB), i.e. ~16MB across a 25-realm crawl — trades ~2ms
    /// per realm build for that, so it ships default-OFF.
    pub fn shrink_heap(&mut self) {
        self.isolate.low_memory_notification();
    }

    /// Report a net change (in bytes) in embedder-owned memory associated with
    /// this isolate (native DOM, images, canvases, stylesheets, retained
    /// response bodies) so V8's GC accounts for off-heap pressure when
    /// scheduling major collections.
    ///
    /// Enters the isolate because positive deltas consult `LocalHeap::Current()`
    /// and may trigger GC.
    pub fn adjust_external_memory(&mut self, change_in_bytes: i64) -> i64 {
        let _enter = IsolateEnterGuard::new(&mut self.isolate);
        self.isolate
            .adjust_amount_of_external_allocated_memory(change_in_bytes)
    }

    /// Cross-thread terminate/cancel handle (the watchdog family's face —
    /// v8-native `IsolateHandle`, same type deno handed out through
    /// `v8_isolate().thread_safe_handle()`).
    pub fn isolate_handle(&self) -> v8::IsolateHandle {
        self.isolate.thread_safe_handle()
    }

    /// Evaluate a named script and keep the result VALUE (the embedder's
    /// execute_script — deno's shape). The name rides the script origin, so
    /// it surfaces in Error.stack for failing scripts; `eval_string` keeps
    /// frames origin-less for the driver/test surface. Terminations and
    /// exceptions map like every other entry face.
    pub fn execute_script(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<v8::Global<v8::Value>, LoopError> {
        let Vm {
            isolate,
            context,
            active_js,
            inspector,
            ..
        } = self;
        let _active = ActiveJsGuard::new(active_js);
        // Enter/exit discipline — see eval_string.
        let _enter = IsolateEnterGuard::new(isolate);
        let result = execute_script_impl(isolate, context, name, source);
        if let Some(ref bridge) = inspector {
            bridge.drain_interrupt_queue();
        }
        result
    }

    /// A handle scope entered on the vm's context — the `deno_core::scope!`
    /// shape the host uses to convert Globals (v8_to_json class of work).
    /// The closure's current context is the vm's; every Local it makes dies
    /// at the boundary, so return data or Globals, not Locals.
    pub fn with_scope<R>(&mut self, f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R) -> R {
        let isolate = &mut self.isolate;
        // Enter/exit discipline — see eval_string.
        let _enter = IsolateEnterGuard::new(isolate);
        v8::scope_with_context!(cs, isolate, &self.context);
        f(cs)
    }

    /// One loop pass: drive async op futures (completions enter the
    /// queue), deliver queued settlements into JS, then drain microtasks
    /// (promise continuations queued by this round's resolves).
    ///
    /// The driver borrow ends before delivery on purpose: JS that runs
    /// during settle/drain may spawn new ops, and the spawn callback needs
    /// the driver free (pinned by the chained-op test).
    ///
    /// `Ok(true)` = something was delivered. `Err` = a batch parked; the
    /// pass stops there — under termination the microtask drain would
    /// refuse anyway, and after a tick throw the poison policy owns what
    /// happens next. The drive still ran: an op completing under terminate
    /// parks in the queue instead of evaporating (#226/#240, the law).
    pub fn poll(&mut self) -> Result<bool, LoopError> {
        let flag_waker = {
            let driver = self
                .isolate
                .get_slot::<DriverSlot>()
                .expect("Vm::new installs the driver slot")
                .clone();
            // The sync face's "waker" is the advisory flag (see
            // register_loop_waker): spawn wakes the flag, the poll-driven
            // embedder re-drives until idle.
            let flag_waker = driver.borrow().flag_waker();
            driver.borrow_mut().register_loop_waker(&flag_waker.clone());
            driver.borrow_mut().drive(&mut self.queue);
            flag_waker
        };
        // Same flag wakes for foreground posts on the sync face.
        crate::foreground::set_waker(&self.fg, &flag_waker);
        // Module progress (dynamic imports) rides between the Rust drive
        // and JS delivery: its loads are Rust-side futures like ops, its
        // settlements land in JS like triplets. A sink waker is enough:
        // the sync face re-polls every pass, so a wake has nothing to
        // schedule.
        {
            let mut cx = Context::from_waker(std::task::Waker::noop());
            self.poll_modules(&mut cx)?;
        }
        // Enter/exit discipline — see eval_string. The early-return on a
        // parked batch must NOT skip the exit, so the drain moves inside.
        let (delivered, rej_res) = {
            let _enter = IsolateEnterGuard::new(&mut self.isolate);
            // Pre-phase: drain foreground tasks (same law as poll_event_loop —
            // the sync embedder parks between polls, so every queued post runs
            // now or never).
            let _ran_fg = crate::foreground::drain(&self.fg);
            let delivered = self.deliver_round();
            let rej_res = if delivered.is_ok() {
                self.drain_microtasks();
                self.dispatch_rejections()
            } else {
                Ok(())
            };
            (delivered, rej_res)
        };
        let d = delivered?;
        rej_res?;
        Ok(d)
    }

    /// The reactor face (10d): one pass driven by the CALLER's waker. Op
    /// bodies parked on tokio (timers, network) receive `cx`'s waker through
    /// `drive_with`, so the reactor wakes this loop directly — a parked
    /// host task needs no polling cadence of its own. Module machinery
    /// gets the same waker. Everything else is a `poll` pass.
    ///
    /// The host parks in its own `poll_fn` on `LoopActivity::idle() ==
    /// false`; a wake means "call me again".
    pub fn poll_event_loop(&mut self, cx: &mut Context<'_>) -> Result<LoopActivity, LoopError> {
        {
            let driver = self
                .isolate
                .get_slot::<DriverSlot>()
                .expect("Vm::new installs the driver slot")
                .clone();
            // deno's state.waker.register(cx.waker()) law: spawns from inside
            // a pass (and completions racing the park) re-schedule THIS task.
            driver.borrow_mut().register_loop_waker(cx.waker());
            driver.borrow_mut().drive_with(&mut self.queue, cx.waker());
        }
        // Foreground posts wake this same task (deno setup.rs law).
        crate::foreground::set_waker(&self.fg, cx.waker());
        self.poll_modules(cx)?;
        // Enter/exit discipline — see eval_string. The early-return on a
        // parked batch or rejection dispatch must NEVER skip `isolate.exit()`,
        // or `OwnedIsolate::drop` will hit `Disposing the isolate that is entered by a thread`.
        let (delivered, rej_res) = {
            let _enter = IsolateEnterGuard::new(&mut self.isolate);
            // Pre-phase: drain foreground tasks (deno poll_event_loop phase 0).
            // Runs BEFORE any delivery — an async wasm compile resolving here is
            // what unblocks the promises this pass is about to settle.
            let _ran_fg = crate::foreground::drain(&self.fg);
            let delivered = self.deliver_round();
            let rej_res = if delivered.is_ok() {
                self.drain_microtasks();
                self.dispatch_rejections()
            } else {
                Ok(())
            };
            (delivered, rej_res)
        };
        let delivered = delivered?;
        rej_res?;
        let pending_rejections = self
            .isolate
            .get_slot::<RejectionSlot>()
            .map(|slot| {
                let st = slot.borrow();
                !st.pending.is_empty() || !st.pending_handled.is_empty()
            })
            .unwrap_or(false);
        // V8's own counter + our queue: both faces of "engine work still in
        // flight" (background threads compiling, foreground posts waiting).
        let pending_background =
            self.isolate.has_pending_background_tasks() || crate::foreground::has_pending(&self.fg);
        Ok(LoopActivity {
            delivered,
            pending_ops: self.pending_ops(),
            pending_modules: self.has_pending_module_evaluation()
                || self.has_pending_dynamic_imports(),
            pending_rejections,
            pending_background,
        })
    }

    fn deliver_round(&mut self) -> Result<bool, LoopError> {
        let Vm {
            isolate,
            context,
            settle_fn,
            queue,
            ..
        } = self;
        queue.deliver(BATCH_CAP, |batch| {
            deliver_batch(isolate, context, settle_fn, batch)
        })
    }

    fn drain_microtasks(&mut self) {
        // No is_execution_terminating() gate here: that flag reads true only
        // WHILE the termination exception is unwinding — after our boundary
        // caught and cleared it, the flag is false whether or not the
        // terminate request is still armed (pinned in the tests). Delivery
        // failures are the loop's only terminate signal.
        v8::scope_with_context!(scope, &mut self.isolate, &self.context);
        perform_current_microtask_checkpoint(scope);
    }

    /// Phase 2c — fire pending promise-rejection events, AFTER the microtask
    /// drain (deno_core `jsruntime.rs::dispatch_rejections` law): handled
    /// pairs first (rejectionhandled fires before any later
    /// unhandledrejection), then the unhandled batch, swapped out WHOLE so
    /// rejections arriving inside the handlers queue for the next round.
    ///
    /// The handlers are read live from the context globals each round
    /// (PRELUDE registration face) — absent handler = drain silently (a bare
    /// V8 fired no event either). Handled-phase exceptions are ignored, deno
    /// law (`dispatch_handled_rejections` never opens a try-catch); an
    /// unhandled-phase exception or termination propagates to the loop with
    /// the un-fired remainder re-queued — deno drops the tail; we park it,
    /// the settle-queue law applied to its sibling queue.
    ///
    /// Enter/exit discipline: the caller holds the isolate entered (both
    /// `poll` faces call this inside their enter/exit block).
    fn dispatch_rejections(&mut self) -> Result<(), LoopError> {
        let Some(slot) = self.isolate.get_slot::<RejectionSlot>() else {
            return Ok(());
        };
        let slot = slot.clone();

        // Phase 1 — rejectionhandled. Pop-per-item: the borrow must be DOWN
        // while JS runs (the promise-reject callback re-enters the slot from
        // any rejection born inside a listener).
        loop {
            let item = slot.borrow_mut().pending_handled.pop_front();
            let Some((promise, reason)) = item else { break };
            let handler = {
                v8::scope_with_context!(cs, &mut self.isolate, &self.context);
                read_rejection_handler(cs, "__ditingHandledRejectionHandler")
            };
            if let Some(handler) = handler {
                v8::scope_with_context!(cs, &mut self.isolate, &self.context);
                let f = v8::Local::new(cs, &handler);
                let recv: v8::Local<v8::Value> = v8::undefined(cs).into();
                let args: [v8::Local<v8::Value>; 2] = [
                    v8::Local::<v8::Promise>::new(cs, &promise).into(),
                    v8::Local::new(cs, &reason),
                ];
                // Return ignored — see the law note above.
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
            v8::scope_with_context!(cs, &mut self.isolate, &self.context);
            read_rejection_handler(cs, "__ditingUnhandledRejectionHandler")
        };
        let Some(handler) = handler else {
            return Ok(()); // nobody listens: drained, like a bare V8
        };

        let mut failure: Option<Option<String>> = None;
        {
            v8::scope_with_context!(cs, &mut self.isolate, &self.context);
            v8::tc_scope!(let tc, cs);
            let f = v8::Local::new(tc, &handler);
            let recv: v8::Local<v8::Value> = v8::undefined(tc).into();
            for (i, (promise, reason)) in batch.iter().enumerate() {
                let args: [v8::Local<v8::Value>; 2] = [
                    v8::Local::<v8::Promise>::new(tc, promise).into(),
                    v8::Local::new(tc, reason),
                ];
                if f.call(tc, recv, &args).is_none() {
                    // Park the un-fired remainder, order kept, ahead of
                    // anything queued during the handler run.
                    let mut st = slot.borrow_mut();
                    for (p, r) in batch[i..].iter().rev() {
                        st.pending.push_front((p.clone(), r.clone()));
                    }
                    failure = Some(if tc.has_terminated() {
                        None
                    } else {
                        Some(match tc.message() {
                            Some(m) => m.get(tc).to_rust_string_lossy(tc),
                            None => "<no message>".into(),
                        })
                    });
                    break;
                }
            }
        }
        match failure {
            None => Ok(()),
            Some(None) => Err(LoopError::Terminated),
            Some(Some(msg)) => Err(LoopError::TickThrew(msg)),
        }
    }

    /// Run a script in the context and return its value as a string
    /// (`String(v)` semantics; null and undefined stay distinct). The
    /// driver/test probe surface.
    pub fn eval_string(&mut self, source: &str) -> Result<String, LoopError> {
        let Vm {
            isolate, context, ..
        } = self;
        // Enter/exit discipline: in this v8 crate an OwnedIsolate is
        // ENTERED at construction and stays the thread's current isolate
        // until dropped — the NEWEST live isolate wins the TLS slot. With
        // more than one Vm alive (one blob, many restores — the dormant
        // shell shape), flipping the entry back before our scopes open is
        // on us; ContextScope::new checks TLS current, not ownership.
        // Balanced around the whole call, callbacks included.
        let _enter = IsolateEnterGuard::new(isolate);
        eval_string_impl(isolate, context, source)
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

        vm.settle(Triplet {
            promise_id: id,
            ok: true,
            payload: "hello".into(),
        });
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
        vm.settle(Triplet {
            promise_id: id,
            ok: true,
            payload: "survived".into(),
        });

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

        vm.settle(Triplet {
            promise_id: a,
            ok: true,
            payload: "first".into(),
        });
        vm.settle(Triplet {
            promise_id: b,
            ok: true,
            payload: "second".into(),
        });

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
        vm.settle(Triplet {
            promise_id: id,
            ok: true,
            payload: "once".into(),
        });
        assert!(vm.poll().unwrap());
        // Re-feed the same triplet — the parked-batch replay shape.
        vm.settle(Triplet {
            promise_id: id,
            ok: true,
            payload: "again".into(),
        });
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
        vm.settle(Triplet {
            promise_id: 999_001,
            ok: true,
            payload: "gone".into(),
        });
        vm.settle(Triplet {
            promise_id: id,
            ok: true,
            payload: "kept".into(),
        });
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
        vm.settle(Triplet {
            promise_id: id,
            ok: false,
            payload: "boom".into(),
        });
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
        vm.settle(Triplet {
            promise_id: id,
            ok: true,
            payload: "real".into(),
        });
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
