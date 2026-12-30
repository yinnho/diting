//! V8 entry-point helpers for [`super::Vm`].
//!
//! The VM impl owns loop state and dispatch policy; these helpers own the
//! scoped script/eval/settle crossings into V8. Keeping the two apart also
//! keeps each file below the production-line ratchet without cutting a live
//! algorithm into artificial pieces.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;

use crate::modules::eval::ModuleEvalError;
use crate::modules::load::RecursiveLoad;
use crate::modules::map::ModuleMap;
use crate::modules::{ModuleError, ModuleId};

use super::{ActiveJsGuard, LoopError, RealmSlots, SharedIsolate, Triplet, Vm};

/// Event target for [`Vm::dispatch_lifecycle_event`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleTarget {
    Document,
    Window,
}

pub(super) enum LoadStep {
    Pending,
    Progressed,
    Done(Result<ModuleId, ModuleEvalError>),
}

/// Advance one `RecursiveLoad` step; borrows `SharedIsolate` ONLY for the
/// synchronous V8 register/instantiate step — never across `poll_next` / `.await`.
pub(super) fn poll_load_once(
    load: &mut RecursiveLoad,
    shared: &Rc<RefCell<SharedIsolate>>,
    context: &v8::Global<v8::Context>,
    realm_slots: &Rc<RealmSlots>,
    map: &ModuleMap,
    cx: &mut std::task::Context<'_>,
) -> LoadStep {
    match load.poll_next(cx) {
        Poll::Pending => LoadStep::Pending,
        Poll::Ready(Some(Err(e))) => {
            LoadStep::Done(Err(ModuleEvalError::Threw(e.message().to_string())))
        }
        Poll::Ready(Some(Ok(item))) => {
            let err = {
                let mut shared_guard = shared.borrow_mut();
                shared_guard.enter_realm(context, realm_slots, |isolate, ctx, _| {
                    let r = {
                        v8::scope_with_context!(cs, isolate, ctx);
                        load.register(cs, &item)
                    };
                    r.err().map(|e| module_error_to_eval(isolate, ctx, e))
                })
            };
            match err {
                Some(e) => LoadStep::Done(Err(e)),
                None => LoadStep::Progressed,
            }
        }
        Poll::Ready(None) => {
            let root = load.root_module_id().expect("root registered before Done");
            let outcome = {
                let mut shared_guard = shared.borrow_mut();
                shared_guard.enter_realm(context, realm_slots, |isolate, ctx, _| {
                    let r = {
                        v8::scope_with_context!(cs, isolate, ctx);
                        map.instantiate_module(cs, root)
                    };
                    match r {
                        Ok(()) => Ok(root),
                        Err(e) => Err(module_error_to_eval(isolate, ctx, e)),
                    }
                })
            };
            LoadStep::Done(outcome)
        }
    }
}

/// Convert a failed V8 `TryCatch` scope into `LoopError` (`has_terminated()` /
/// `is_execution_terminating()` is the precise signal: the termination
/// interrupt carries no message).
macro_rules! tc_to_loop_error {
    ($tc:expr) => {
        if $tc.has_terminated() || $tc.is_execution_terminating() {
            crate::vm::LoopError::Terminated
        } else {
            let msg = match $tc.message() {
                Some(m) => m.get($tc).to_rust_string_lossy($tc),
                None => "<no message>".into(),
            };
            crate::vm::LoopError::TickThrew(msg)
        }
    };
}
pub(super) use tc_to_loop_error;

/// Drive multiple side ESM dependency graphs concurrently over one shared
/// [`ModuleMap`], instantiating each root as soon as its transitive static
/// imports settle. If `deadline` resolves before all graphs finish, roots
/// that already instantiated keep `Ok(ModuleId)` and only still-pending
/// graphs receive a timeout error.
pub(super) async fn drive_side_es_modules_batch(
    shared: &Rc<RefCell<SharedIsolate>>,
    context: &v8::Global<v8::Context>,
    realm_slots: &Rc<RealmSlots>,
    map: Rc<ModuleMap>,
    roots: Vec<(String, Option<String>)>,
    mut deadline: Pin<&mut dyn Future<Output = ()>>,
) -> Vec<Result<ModuleId, ModuleEvalError>> {
    if roots.is_empty() {
        return Vec::new();
    }
    let mut loads: Vec<Option<RecursiveLoad>> = roots
        .into_iter()
        .map(|(spec, code)| Some(RecursiveLoad::new_side(map.clone(), &spec, code)))
        .collect();
    let mut outcomes: Vec<Option<Result<ModuleId, ModuleEvalError>>> =
        (0..loads.len()).map(|_| None).collect();

    std::future::poll_fn(move |cx| {
        loop {
            let mut progressed = false;
            for idx in 0..loads.len() {
                let Some(load) = loads[idx].as_mut() else {
                    continue;
                };
                match poll_load_once(load, shared, context, realm_slots, &map, cx) {
                    LoadStep::Pending => {}
                    LoadStep::Progressed => progressed = true,
                    LoadStep::Done(outcome) => {
                        outcomes[idx] = Some(outcome);
                        loads[idx] = None;
                        progressed = true;
                    }
                }
            }
            if !progressed {
                break;
            }
        }

        if outcomes.iter().all(Option::is_some) {
            return Poll::Ready(
                outcomes
                    .iter_mut()
                    .map(|o| o.take().expect("all outcomes populated"))
                    .collect(),
            );
        }

        if deadline.as_mut().poll(cx).is_ready() {
            for slot in &mut loads {
                *slot = None;
            }
            return Poll::Ready(
                outcomes
                    .iter_mut()
                    .map(|o| {
                        o.take().unwrap_or_else(|| {
                            Err(ModuleEvalError::Threw(
                                "Module graph load timed out".to_string(),
                            ))
                        })
                    })
                    .collect(),
            );
        }

        Poll::Pending
    })
    .await
}

/// A module-machinery failure → the host's message-shaped error face.
/// Live exceptions string-ify (`String(v)` law, same as eval_string);
/// termination stays termination.
pub(super) fn module_error_to_eval(
    isolate: &mut v8::OwnedIsolate,
    context: &v8::Global<v8::Context>,
    error: ModuleError,
) -> ModuleEvalError {
    match error {
        ModuleError::Terminated => ModuleEvalError::Terminated,
        ModuleError::Loader(e) => ModuleEvalError::Threw(e.message().to_string()),
        ModuleError::Exception(exception) => {
            v8::scope_with_context!(cs, isolate, context);
            let exception = v8::Local::new(cs, exception);
            let message = exception
                .to_string(cs)
                .unwrap_or_else(|| v8::String::new(cs, "<exception>").unwrap());
            ModuleEvalError::Threw(message.to_rust_string_lossy(cs))
        }
    }
}

pub(super) fn eval_string_impl(
    isolate: &mut v8::OwnedIsolate,
    context: &v8::Global<v8::Context>,
    source: &str,
) -> Result<String, LoopError> {
    v8::scope_with_context!(cs, isolate, context);
    v8::tc_scope!(let tc, cs);
    let Some(src) = v8::String::new(tc, source) else {
        return Err(LoopError::TickThrew(
            "RangeError: script source exceeds V8 maximum string length".to_string(),
        ));
    };
    let value = match super::code_cache::compile_classic_cached(tc, source, src, None)
        .and_then(|script| script.run(tc))
    {
        Some(v) => v,
        None => return Err(tc_to_loop_error!(tc)),
    };
    // Coerce via V8's built-in ToString (immune to `delete globalThis.String`
    // or a hijacked/throwing `String` global). Handle Symbols explicitly so
    // `eval_string("Symbol('x')")` preserves `String(sym)` formatting without
    // throwing TypeError or looking up `globalThis.String`.
    if value.is_symbol() {
        let desc = v8::Local::<v8::Symbol>::try_from(value)
            .ok()
            .map(|sym| sym.description(tc))
            .filter(|d| !d.is_undefined())
            .and_then(|d| d.to_string(tc))
            .map(|d| d.to_rust_string_lossy(tc));
        return Ok(match desc {
            Some(d) => format!("Symbol({d})"),
            None => "Symbol()".to_string(),
        });
    }
    let Some(s) = value.to_string(tc) else {
        return Err(tc_to_loop_error!(tc));
    };
    Ok(s.to_rust_string_lossy(tc))
}

/// [`Vm::execute_script`]'s body: same entry mapping as
/// `eval_string_impl`, but the value survives as a Global and the script
/// carries the caller's name in its origin.
pub(super) fn execute_script_impl(
    isolate: &mut v8::OwnedIsolate,
    context: &v8::Global<v8::Context>,
    name: &str,
    source: &str,
) -> Result<v8::Global<v8::Value>, LoopError> {
    v8::scope_with_context!(cs, isolate, context);
    v8::tc_scope!(let tc, cs);
    let Some(src) = v8::String::new(tc, source) else {
        return Err(LoopError::TickThrew(
            "RangeError: script source exceeds V8 maximum string length".to_string(),
        ));
    };
    let Some(name_s) = v8::String::new(tc, name) else {
        return Err(LoopError::TickThrew(
            "RangeError: script name exceeds V8 maximum string length".to_string(),
        ));
    };
    let origin = v8::ScriptOrigin::new(
        tc,
        name_s.into(),
        0,
        0,
        false,
        -1,
        None,
        false,
        false,
        false,
        None,
    );
    let value = match super::code_cache::compile_classic_cached(tc, source, src, Some(&origin))
        .and_then(|s| s.run(tc))
    {
        Some(v) => v,
        None => return Err(tc_to_loop_error!(tc)),
    };
    Ok(v8::Global::new(tc, value))
}

/// Deliver one batch: per-triplet `__diting_settle(id, ok, payload)` calls.
/// A prefix may already have settled on a failed earlier attempt — the JS
/// side absorbs the re-delivery (Map miss) — so the whole batch re-feeds.
pub(super) fn deliver_batch(
    isolate: &mut v8::OwnedIsolate,
    context: &v8::Global<v8::Context>,
    settle_fn: &v8::Global<v8::Function>,
    batch: &[Triplet],
) -> Result<(), LoopError> {
    let mut failure: Option<LoopError> = None;
    {
        v8::scope_with_context!(cs, isolate, context);
        v8::tc_scope!(let tc, cs);
        let f = v8::Local::new(tc, settle_fn);
        for t in batch {
            if tc.is_execution_terminating() {
                failure = Some(LoopError::Terminated);
                break;
            }
            let id = v8::Integer::new(tc, t.promise_id);
            let ok = v8::Boolean::new(tc, t.ok);
            let payload: v8::Local<v8::Value> = match &t.v8_payload {
                Some(v) => v.to_v8(tc),
                None => match v8::String::new(tc, &t.payload) {
                    Some(s) => s.into(),
                    None => {
                        let err_msg = v8::String::new(
                            tc,
                            "RangeError: op settle payload exceeds V8 maximum string length",
                        )
                        .map(Into::into)
                        .unwrap_or_else(|| v8::undefined(tc).into());
                        let recv: v8::Local<v8::Value> = v8::undefined(tc).into();
                        let args: [v8::Local<v8::Value>; 3] =
                            [id.into(), v8::Boolean::new(tc, false).into(), err_msg];
                        if f.call(tc, recv, &args).is_none() {
                            failure = Some(tc_to_loop_error!(tc));
                            break;
                        }
                        continue;
                    }
                },
            };
            let recv: v8::Local<v8::Value> = v8::undefined(tc).into();
            let args: [v8::Local<v8::Value>; 3] = [id.into(), ok.into(), payload];
            if f.call(tc, recv, &args).is_none() {
                failure = Some(tc_to_loop_error!(tc));
                break;
            }
        }
    }
    match failure {
        None => Ok(()),
        Some(err) => Err(err),
    }
}

/// The live handler under a rejection-face global, if the page registered
/// one (PRELUDE's registration face stores it there — baked into the blob
/// with the registering bootstrap, so restores need no rehydration).
pub(super) fn read_rejection_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
) -> Option<v8::Global<v8::Function>> {
    let key = v8::String::new(scope, name)?;
    let global = scope.get_current_context().global(scope);
    global
        .get(scope, key.into())
        .and_then(|v| v.try_cast::<v8::Function>().ok())
        .map(|f| v8::Global::new(scope, f))
}

pub(super) fn set_ready_state_in(scope: &mut v8::PinScope<'_, '_>, state: &str) {
    if scope.is_execution_terminating() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    if let (Some(k), Some(v)) = (
        v8::String::new(tc, "__documentReadyState__"),
        v8::String::new(tc, state),
    ) {
        let _ = global.set(tc, k.into(), v.into());
    }
    crate::tc_reset_safe!(tc);
}

pub(super) fn dispatch_lifecycle_event_in(
    scope: &mut v8::PinScope<'_, '_>,
    target: super::LifecycleTarget,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) {
    if scope.is_execution_terminating() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let Some(ev_k) = v8::String::new(tc, "Event") else {
        crate::tc_reset_safe!(tc);
        return;
    };
    let Some(ev_ctor) = global
        .get(tc, ev_k.into())
        .and_then(|v| v.try_cast::<v8::Function>().ok())
    else {
        crate::tc_reset_safe!(tc);
        return;
    };
    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
        crate::tc_reset_safe!(tc);
        return;
    }
    let Some(ty_v) = v8::String::new(tc, event_type) else {
        crate::tc_reset_safe!(tc);
        return;
    };
    let init = v8::Object::new(tc);
    if let Some(bk) = v8::String::new(tc, "bubbles") {
        let bv = v8::Boolean::new(tc, bubbles);
        let _ = init.set(tc, bk.into(), bv.into());
    }
    if let Some(ck) = v8::String::new(tc, "cancelable") {
        let cv = v8::Boolean::new(tc, cancelable);
        let _ = init.set(tc, ck.into(), cv.into());
    }
    let Some(ev) = ev_ctor.new_instance(tc, &[ty_v.into(), init.into()]) else {
        crate::tc_reset_safe!(tc);
        return;
    };
    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
        crate::tc_reset_safe!(tc);
        return;
    }
    if let Some(mk) =
        v8::String::new_from_one_byte(tc, b"diting#g:markTrusted", v8::NewStringType::Internalized)
    {
        let pk = v8::Private::for_api(tc, Some(mk));
        if let Some(mf) = global
            .get_private(tc, pk)
            .and_then(|v| v.try_cast::<v8::Function>().ok())
        {
            let _ = mf.call(tc, global.into(), &[ev.into()]);
        }
    }
    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
        crate::tc_reset_safe!(tc);
        return;
    }
    let target_obj = match target {
        super::LifecycleTarget::Window => Some(global),
        super::LifecycleTarget::Document => v8::String::new(tc, "document")
            .and_then(|k| global.get(tc, k.into()))
            .and_then(|v| v.try_cast::<v8::Object>().ok()),
    };
    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
        crate::tc_reset_safe!(tc);
        return;
    }
    if let (Some(t_obj), Some(dk)) = (target_obj, v8::String::new(tc, "dispatchEvent"))
        && let Some(df) = t_obj
            .get(tc, dk.into())
            .and_then(|v| v.try_cast::<v8::Function>().ok())
        && !tc.is_execution_terminating()
        && tc.can_continue()
    {
        let _ = df.call(tc, t_obj.into(), &[ev.into()]);
    }
    crate::tc_reset_safe!(tc);
}

pub(super) fn call_global_void_in(scope: &mut v8::PinScope<'_, '_>, fn_name: &str) {
    if scope.is_execution_terminating() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    if let Some(k) = v8::String::new(tc, fn_name)
        && let Some(f) = global
            .get(tc, k.into())
            .and_then(|v| v.try_cast::<v8::Function>().ok())
        && !tc.is_execution_terminating()
        && tc.can_continue()
    {
        let _ = f.call(tc, global.into(), &[]);
    }
    crate::tc_reset_safe!(tc);
}

pub(super) fn set_global_i32_in(scope: &mut v8::PinScope<'_, '_>, prop: &str, value: i32) {
    if scope.is_execution_terminating() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    if let Some(k) = v8::String::new(tc, prop) {
        let v = v8::Integer::new(tc, value);
        let _ = global.set(tc, k.into(), v.into());
    }
    crate::tc_reset_safe!(tc);
}

pub(super) fn document_charset_in(scope: &mut v8::PinScope<'_, '_>) -> Option<String> {
    if scope.is_execution_terminating() {
        return None;
    }
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let Some(dk) = v8::String::new(tc, "document") else {
        crate::tc_reset_safe!(tc);
        return None;
    };
    let Some(doc) = global
        .get(tc, dk.into())
        .and_then(|v| v.try_cast::<v8::Object>().ok())
    else {
        crate::tc_reset_safe!(tc);
        return None;
    };
    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
        crate::tc_reset_safe!(tc);
        return None;
    }
    let Some(ck) = v8::String::new(tc, "characterSet") else {
        crate::tc_reset_safe!(tc);
        return None;
    };
    let Some(val) = doc.get(tc, ck.into()) else {
        crate::tc_reset_safe!(tc);
        return None;
    };
    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
        crate::tc_reset_safe!(tc);
        return None;
    }
    if !val.is_string() {
        return None;
    }
    let s = val.to_rust_string_lossy(tc);
    (!s.is_empty()).then_some(s)
}

impl Vm {
    /// Run a closure inside this VM's V8 scope while holding `ActiveJsGuard`
    /// so the watchdog recognizes JS execution is active.
    pub fn with_active_js_scope<R>(&mut self, f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R) -> R {
        let active_js_depth = self.active_js_depth.clone();
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js_depth, &active_js);
        self.with_scope(f)
    }

    /// Assign `globalThis.__documentReadyState__ = state` natively (fires the
    /// lifecycle setter without compiling JS).
    pub fn set_ready_state(&mut self, state: &str) {
        let active_js_depth = self.active_js_depth.clone();
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js_depth, &active_js);
        self.with_scope(|scope| set_ready_state_in(scope, state));
    }

    /// Construct a trusted `Event(event_type, { bubbles, cancelable })` and
    /// dispatch it on `document` or `window` natively without compiling JS.
    pub fn dispatch_lifecycle_event(
        &mut self,
        target: LifecycleTarget,
        event_type: &str,
        bubbles: bool,
        cancelable: bool,
    ) {
        let active_js_depth = self.active_js_depth.clone();
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js_depth, &active_js);
        self.with_scope(|scope| {
            dispatch_lifecycle_event_in(scope, target, event_type, bubbles, cancelable)
        });
    }

    /// Invoke a zero-arg helper on `globalThis` if present and callable.
    pub fn call_global_void(&mut self, fn_name: &str) {
        let active_js_depth = self.active_js_depth.clone();
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js_depth, &active_js);
        self.with_scope(|scope| call_global_void_in(scope, fn_name));
    }

    /// Set an `i32` property on `globalThis` without compiling JS.
    pub fn set_global_i32(&mut self, prop: &str, value: i32) {
        self.with_scope(|scope| set_global_i32_in(scope, prop, value));
    }

    /// Read `document.characterSet` natively without compiling JS.
    pub fn document_charset(&mut self) -> Option<String> {
        self.with_scope(document_charset_in)
    }
}

#[cfg(test)]
mod entry_hardening_tests {
    use super::*;

    #[test]
    fn eval_string_survives_deleted_string_global_symbols_and_throwing_to_string() {
        let mut vm = Vm::new();
        assert_eq!(vm.eval_string("Symbol('wave1')").unwrap(), "Symbol(wave1)");
        assert_eq!(vm.eval_string("Symbol()").unwrap(), "Symbol()");

        // Page deleting or sabotaging `globalThis.String` must never panic.
        assert_eq!(
            vm.eval_string("delete globalThis.String; 42").unwrap(),
            "42"
        );
        assert_eq!(
            vm.eval_string("globalThis.String = () => { throw new Error('hijack'); }; 'ok'")
                .unwrap(),
            "ok"
        );

        // Object whose toString throws returns Err(LoopError::TickThrew), not panic.
        let err = vm
            .eval_string("({ toString() { throw new Error('boom'); } })")
            .unwrap_err();
        assert!(
            matches!(err, LoopError::TickThrew(ref msg) if msg.contains("boom")),
            "expected TickThrew(boom), got {err:?}"
        );
    }

    #[test]
    fn native_entry_helpers_propagate_termination_without_swallowing() {
        fn cb_terminate(
            scope: &mut v8::PinScope<'_, '_>,
            _args: v8::FunctionCallbackArguments<'_>,
            _rv: v8::ReturnValue<'_, v8::Value>,
        ) {
            scope.terminate_execution();
        }

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let f = v8::Function::new(scope, cb_terminate).unwrap();
            let k = v8::String::new(scope, "__term").unwrap();
            global.set(scope, k.into(), f.into());
        });

        // 1) `set_ready_state_in` must propagate termination triggered by its setter.
        vm.eval_string(
            r#"
            globalThis.__afterReady = false;
            Object.defineProperty(globalThis, '__documentReadyState__', {
                configurable: true,
                set() { __term(); while (true) {} globalThis.__afterReady = true; }
            });
            "#,
        )
        .unwrap();
        let terminated = vm.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            set_ready_state_in(outer, "complete");
            outer.has_terminated() || outer.is_execution_terminating()
        });
        assert!(
            terminated,
            "set_ready_state_in must not swallow TerminateExecution"
        );
        vm.revive();
        assert_eq!(
            vm.eval_string("String(globalThis.__afterReady)").unwrap(),
            "false"
        );

        // 2) `call_global_void_in` must propagate termination.
        vm.eval_string(
            r#"
            globalThis.__afterVoid = false;
            globalThis.__voidTerm = () => { __term(); while (true) {} globalThis.__afterVoid = true; };
            "#,
        )
        .unwrap();
        let terminated = vm.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            call_global_void_in(outer, "__voidTerm");
            outer.has_terminated() || outer.is_execution_terminating()
        });
        assert!(
            terminated,
            "call_global_void_in must not swallow TerminateExecution"
        );
        vm.revive();
        assert_eq!(
            vm.eval_string("String(globalThis.__afterVoid)").unwrap(),
            "false"
        );

        // 3) `dispatch_lifecycle_event_in` must stop immediately if Event ctor terminates
        //    (without calling dispatchEvent) AND propagate termination from dispatchEvent.
        vm.eval_string(
            r#"
            globalThis.__dispatchCalls = 0;
            globalThis.Event = function() { __term(); while (true) {} };
            globalThis.dispatchEvent = () => { globalThis.__dispatchCalls++; };
            "#,
        )
        .unwrap();
        let terminated = vm.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            dispatch_lifecycle_event_in(outer, LifecycleTarget::Window, "load", false, false);
            outer.has_terminated() || outer.is_execution_terminating()
        });
        assert!(
            terminated,
            "dispatch_lifecycle_event_in must propagate termination from Event ctor"
        );
        vm.revive();
        assert_eq!(
            vm.eval_string("String(globalThis.__dispatchCalls)")
                .unwrap(),
            "0"
        );

        vm.eval_string(
            r#"
            globalThis.Event = function(t) { this.type = t; };
            globalThis.dispatchEvent = () => { globalThis.__dispatchCalls++; __term(); while (true) {} };
            "#,
        )
        .unwrap();
        let terminated = vm.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            dispatch_lifecycle_event_in(outer, LifecycleTarget::Window, "load", false, false);
            outer.has_terminated() || outer.is_execution_terminating()
        });
        assert!(
            terminated,
            "dispatch_lifecycle_event_in must propagate termination from dispatchEvent"
        );
        vm.revive();
        assert_eq!(
            vm.eval_string("String(globalThis.__dispatchCalls)")
                .unwrap(),
            "1"
        );

        // 4) `set_global_i32_in` and `document_charset_in` propagate termination too.
        vm.eval_string(
            r#"
            Object.defineProperty(globalThis, '__termI32', {
                configurable: true,
                set() { __term(); while (true) {} }
            });
            globalThis.document = {
                get characterSet() { __term(); while (true) {} return 'UTF-8'; }
            };
            "#,
        )
        .unwrap();
        let terminated_i32 = vm.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            set_global_i32_in(outer, "__termI32", 7);
            outer.has_terminated() || outer.is_execution_terminating()
        });
        assert!(
            terminated_i32,
            "set_global_i32_in must propagate termination"
        );
        vm.revive();

        let (cs_val, terminated_cs) = vm.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            let res = document_charset_in(outer);
            (
                res,
                outer.has_terminated() || outer.is_execution_terminating(),
            )
        });
        assert!(cs_val.is_none());
        assert!(
            terminated_cs,
            "document_charset_in must propagate termination"
        );
        vm.revive();
    }
}
