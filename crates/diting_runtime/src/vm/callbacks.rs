//! Isolate-level V8 callbacks & stack-scoped RAII bypass/guard slot counters,
//! split from `vm.rs` to keep the VM module focused and under the god-file cap.

use std::cell::Cell;
use std::rc::Rc;

use crate::driver::AfterTicks;

use super::async_op::Triplet;
use super::shared_isolate::{RealmSlots, active_realm_slots, realm_slots_from_scope};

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
/// Isolate slot counter set around `op_ws_open` when Rust WebIDL already
/// verified the iframe or worker WebSocket CSP policy (replaces spoofable JSON).
type WsIframeCspVerified = Rc<Cell<u32>>;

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
#[derive(Clone)]
pub(super) struct WsIframeCspVerifiedSlot(pub(super) WsIframeCspVerified);

fn run_microtask_checkpoint_cleanup(
    scope: &mut v8::PinScope<'_, '_>,
    context: v8::Local<'_, v8::Context>,
) {
    let global = context.global(scope);
    let Some(pk_name) =
        v8::String::new_from_utf8(scope, b"diting#g:idbDeact", v8::NewStringType::Internalized)
    else {
        return;
    };
    let pk = v8::Private::for_api(scope, Some(pk_name));
    let Some(arr_v) = global.get_private(scope, pk) else {
        return;
    };
    let Ok(arr) = v8::Local::<v8::Array>::try_from(arr_v) else {
        return;
    };
    let len = arr.length();
    if len == 0 {
        return;
    }
    let empty = v8::Array::new(scope, 0);
    let _ = global.set_private(scope, pk, empty.into());
    let (Some(ak), Some(dk), Some(done_k), Some(abort_k), Some(cq_k), Some(live_k), Some(comm_k)) = (
        v8::String::new_from_utf8(scope, b"active", v8::NewStringType::Internalized),
        v8::String::new_from_utf8(scope, b"dispatchDepth", v8::NewStringType::Internalized),
        v8::String::new_from_utf8(scope, b"done", v8::NewStringType::Internalized),
        v8::String::new_from_utf8(scope, b"aborted", v8::NewStringType::Internalized),
        v8::String::new_from_utf8(scope, b"completeQueued", v8::NewStringType::Internalized),
        v8::String::new_from_utf8(scope, b"live", v8::NewStringType::Internalized),
        v8::String::new_from_utf8(scope, b"committing", v8::NewStringType::Internalized),
    ) else {
        return;
    };
    let fls = v8::Boolean::new(scope, false);
    let tru = v8::Boolean::new(scope, true);
    for i in 0..len {
        let Some(tv) = arr.get_index(scope, i) else {
            continue;
        };
        let Ok(t) = v8::Local::<v8::Object>::try_from(tv) else {
            continue;
        };
        let depth = t
            .get(scope, dk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if depth <= 0 {
            let _ = t.set(scope, ak.into(), fls.into());
            let done = t
                .get(scope, done_k.into())
                .is_some_and(|v| v.boolean_value(scope));
            let aborted = t
                .get(scope, abort_k.into())
                .is_some_and(|v| v.boolean_value(scope));
            let cq = t
                .get(scope, cq_k.into())
                .is_some_and(|v| v.boolean_value(scope));
            let live_sz = t
                .get(scope, live_k.into())
                .and_then(|v| v8::Local::<v8::Set>::try_from(v).ok())
                .map(|s| s.size())
                .unwrap_or(0);
            if !done && !aborted && cq && live_sz == 0 {
                let _ = t.set(scope, comm_k.into(), tru.into());
            }
        }
    }
}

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
    run_microtask_checkpoint_cleanup(scope, context);
    scope.clear_kept_objects();
}

/// Enqueue `microtask` onto the current context's own [`v8::MicrotaskQueue`]
/// (falling back to the isolate's default queue only if the context has none).
///
/// Calling `scope.enqueue_microtask(...)` directly targets V8's isolate-wide
/// default queue, which on a `SharedIsolate` both starves the owning context's
/// explicit queue and leaks microtasks into sibling contexts whenever anything
/// drains the default queue.
pub fn enqueue_current_microtask(
    scope: &mut v8::PinScope<'_, '_>,
    microtask: v8::Local<'_, v8::Function>,
) {
    let context = scope.get_current_context();
    if let Some(mq) = context.get_microtask_queue() {
        mq.enqueue_microtask(scope, microtask);
    } else {
        scope.enqueue_microtask(microtask);
    }
}

thread_local! {
    static ALLOW_NEXT_CODEGEN_ONCE: Cell<bool> = const { Cell::new(false) };
    static CDP_BRIDGE_PRIVILEGED: Cell<bool> = const { Cell::new(false) };
}

struct CdpBridgePrivGuard(bool);

impl Drop for CdpBridgePrivGuard {
    fn drop(&mut self) {
        CDP_BRIDGE_PRIVILEGED.with(|c| c.set(self.0));
    }
}

/// Grant host-level CDP bridge privilege (`globalThis.__diting_cdp` and
/// `globalThis.__diting_inspector_claim`) for the synchronous duration of `f`.
/// Only trusted host eval / preload entry points may invoke this.
pub fn with_cdp_bridge_privileged<R>(f: impl FnOnce() -> R) -> R {
    let prev = CDP_BRIDGE_PRIVILEGED.with(|c| c.replace(true));
    let _guard = CdpBridgePrivGuard(prev);
    f()
}

/// Temporarily drop host-level CDP bridge privilege while synchronously
/// invoking untrusted page callbacks (e.g. DOM event listeners dispatched by a
/// CDP input action, or frame/isolated-world script evaluations).
pub fn without_cdp_bridge_privileged<R>(f: impl FnOnce() -> R) -> R {
    let prev = CDP_BRIDGE_PRIVILEGED.with(|c| c.replace(false));
    let _guard = CdpBridgePrivGuard(prev);
    f()
}

/// True only while executing synchronously inside a trusted host CDP/eval entry
/// point (and outside any re-entered untrusted page listener).
#[inline]
pub fn is_cdp_bridge_privileged() -> bool {
    CDP_BRIDGE_PRIVILEGED.with(|c| c.get())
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

/// Mark the synchronous prologue of an `op_ws_open` invocation as having
/// already cleared per-iframe or worker CSP checks in Rust.
pub fn with_ws_iframe_csp_verified<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>) -> R,
) -> R {
    let _guard = enter_counter::<WsIframeCspVerifiedSlot>(scope, |s| s.0.clone());
    f(scope)
}

pub fn is_ws_iframe_csp_verified(scope: &v8::Isolate) -> bool {
    scope
        .get_slot::<WsIframeCspVerifiedSlot>()
        .is_some_and(|s| s.0.get() > 0)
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
    crate::op_reg::guard_v8_boundary(
        v8::ModifyCodeGenerationFromStringsResult {
            codegen_allowed: false,
            modified_source: None,
        },
        || {
            if is_internal_codegen_bypass(scope) {
                return v8::ModifyCodeGenerationFromStringsResult {
                    codegen_allowed: true,
                    modified_source: None,
                };
            }
            if crate::hooks::is_bidi_codegen_caller(scope) {
                return v8::ModifyCodeGenerationFromStringsResult {
                    codegen_allowed: true,
                    modified_source: None,
                };
            }
            if ALLOW_NEXT_CODEGEN_ONCE.with(|c| c.get()) && source.is_string() {
                let no_js_caller = v8::StackTrace::current_stack_trace(scope, 1)
                    .is_none_or(|t| t.get_frame_count() == 0);
                if no_js_caller {
                    ALLOW_NEXT_CODEGEN_ONCE.with(|c| c.set(false));
                    return v8::ModifyCodeGenerationFromStringsResult {
                        codegen_allowed: true,
                        modified_source: None,
                    };
                }
            }
            if let Some(hook) =
                crate::hooks::runtime_hooks().and_then(|h| h.evaluate_codegen_from_strings)
            {
                return hook(scope, source, is_code_like);
            }
            v8::ModifyCodeGenerationFromStringsResult {
                codegen_allowed: true,
                modified_source: None,
            }
        },
    )
}

// SAFETY: V8 invokes `allow_wasm_code_generation_callback` on the isolate's
// thread with valid `Context` and `String` handles for the duration of the call.
pub(super) unsafe extern "C" fn allow_wasm_code_generation_callback(
    context: v8::Local<v8::Context>,
    source: v8::Local<v8::String>,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `context` belongs to the active V8 callback on this isolate thread.
        v8::callback_scope!(unsafe scope, context);
        if is_internal_codegen_bypass(scope) {
            return true;
        }
        if let Some(hook) = crate::hooks::runtime_hooks().and_then(|h| h.evaluate_wasm_codegen) {
            return hook(scope, source);
        }
        true
    }))
    .unwrap_or(false)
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
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        promise_reject_callback_inner(message);
    }));
}

fn promise_reject_callback_inner(message: v8::PromiseRejectMessage) {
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
    crate::op_reg::guard_ffi_callback(info, "__diting_spawn", || {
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
        // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
        v8::callback_scope!(unsafe scope, info);
        if let Some(realm) = realm_slots_from_scope(scope) {
            realm.driver.borrow_mut().spawn(AfterTicks {
                ticks,
                triplet: Triplet::new(id as i32, true, payload),
            });
        }
    });
}
