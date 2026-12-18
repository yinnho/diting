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

/// Native snapshot of timer-wheel, macrotask, fetch, iframe, and `readyState`
/// signals for settle/readiness polling with zero JS script compilation.
#[derive(Clone, Copy, Debug)]
pub struct SettleStateSnapshot {
    /// `0` = `"loading"`, `1` = `"interactive"`, `2` = `"complete"`.
    pub ready_state_stage: u8,
    pub quiet_now: bool,
    pub quiet_within_window: bool,
    pub heap_len: u32,
    pub intervals: u32,
    pub armed_in_ms: Option<f64>,
    pub pending_iframe_loads: bool,
    pub inflight_fetches: u64,
    pub mt_depth: f64,
    pub mt_armed: bool,
    pub mt_qlen: u32,
}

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
                match load.poll_next(cx) {
                    Poll::Pending => {}
                    Poll::Ready(Some(Err(e))) => {
                        outcomes[idx] = Some(Err(ModuleEvalError::Threw(e.message().to_string())));
                        loads[idx] = None;
                        progressed = true;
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
                        if let Some(e) = err {
                            outcomes[idx] = Some(Err(e));
                            loads[idx] = None;
                        }
                        progressed = true;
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
    let src = v8::String::new(tc, source).expect("script source fits");
    let value = match super::code_cache::compile_classic_cached(tc, source, src, None)
        .and_then(|script| script.run(tc))
    {
        Some(v) => v,
        None if tc.has_terminated() => return Err(LoopError::Terminated),
        None => {
            let msg = match tc.message() {
                Some(m) => m.get(tc).to_rust_string_lossy(tc),
                None => "<no message>".into(),
            };
            return Err(LoopError::TickThrew(msg));
        }
    };
    // String(value) coercion through the global constructor.
    let key = v8::String::new(tc, "String").unwrap();
    let string_fn = tc
        .get_current_context()
        .global(tc)
        .get(tc, key.into())
        .and_then(|f| f.try_cast::<v8::Function>().ok())
        .expect("String global exists");
    let coerced = string_fn
        .call(tc, v8::undefined(tc).into(), &[value])
        .expect("String() of a primitive does not throw");
    let s = coerced
        .try_cast::<v8::String>()
        .expect("String() returns string");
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
    let src = v8::String::new(tc, source).expect("script source fits");
    let name_s = v8::String::new(tc, name).expect("script name fits");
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
        None if tc.has_terminated() => return Err(LoopError::Terminated),
        None => {
            let msg = match tc.message() {
                Some(m) => m.get(tc).to_rust_string_lossy(tc),
                None => "<no message>".into(),
            };
            return Err(LoopError::TickThrew(msg));
        }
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
    // What tripped the first failing call. None-variant = the termination
    // interrupt; Some = a JS exception with its message.
    let mut failure: Option<Option<String>> = None;
    {
        v8::scope_with_context!(cs, isolate, context);
        v8::tc_scope!(let tc, cs);
        let f = v8::Local::new(tc, settle_fn);
        for t in batch {
            let id = v8::Integer::new(tc, t.promise_id);
            let ok = v8::Boolean::new(tc, t.ok);
            let payload = v8::String::new(tc, &t.payload).expect("settle payload fits a V8 string");
            let recv: v8::Local<v8::Value> = v8::undefined(tc).into();
            let args: [v8::Local<v8::Value>; 3] = [id.into(), ok.into(), payload.into()];
            if f.call(tc, recv, &args).is_none() {
                // has_terminated() is the precise signal: the termination
                // interrupt has no message, and is_execution_terminating()
                // is only reliable while the exception is still unwinding
                // (both pinned by the tripwire test below).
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
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    if let (Some(k), Some(v)) = (
        v8::String::new(tc, "__documentReadyState__"),
        v8::String::new(tc, state),
    ) {
        let _ = global.set(tc, k.into(), v.into());
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn dispatch_lifecycle_event_in(
    scope: &mut v8::PinScope<'_, '_>,
    target: super::LifecycleTarget,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let Some(ev_k) = v8::String::new(tc, "Event") else {
        return;
    };
    let Some(ev_ctor) = global
        .get(tc, ev_k.into())
        .and_then(|v| v.try_cast::<v8::Function>().ok())
    else {
        return;
    };
    let Some(ty_v) = v8::String::new(tc, event_type) else {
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
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    if let Some(mk) = v8::String::new(tc, "__diting_markTrusted") {
        if let Some(mf) = global
            .get(tc, mk.into())
            .and_then(|v| v.try_cast::<v8::Function>().ok())
        {
            let _ = mf.call(tc, global.into(), &[ev.into()]);
        }
    }
    let target_obj = match target {
        super::LifecycleTarget::Window => Some(global),
        super::LifecycleTarget::Document => v8::String::new(tc, "document")
            .and_then(|k| global.get(tc, k.into()))
            .and_then(|v| v.try_cast::<v8::Object>().ok()),
    };
    if let (Some(t_obj), Some(dk)) = (target_obj, v8::String::new(tc, "dispatchEvent")) {
        if let Some(df) = t_obj
            .get(tc, dk.into())
            .and_then(|v| v.try_cast::<v8::Function>().ok())
        {
            let _ = df.call(tc, t_obj.into(), &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn call_global_void_in(scope: &mut v8::PinScope<'_, '_>, fn_name: &str) {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    if let Some(k) = v8::String::new(tc, fn_name) {
        if let Some(f) = global
            .get(tc, k.into())
            .and_then(|v| v.try_cast::<v8::Function>().ok())
        {
            let _ = f.call(tc, global.into(), &[]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn set_global_i32_in(scope: &mut v8::PinScope<'_, '_>, prop: &str, value: i32) {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    if let Some(k) = v8::String::new(tc, prop) {
        let v = v8::Integer::new(tc, value);
        let _ = global.set(tc, k.into(), v.into());
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn document_charset_in(scope: &mut v8::PinScope<'_, '_>) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let dk = v8::String::new(tc, "document")?;
    let doc = global
        .get(tc, dk.into())
        .and_then(|v| v.try_cast::<v8::Object>().ok())?;
    let ck = v8::String::new(tc, "characterSet")?;
    let val = doc.get(tc, ck.into())?;
    if !val.is_string() {
        return None;
    }
    let s = val.to_rust_string_lossy(tc);
    (!s.is_empty()).then_some(s)
}

impl Vm {
    /// Increment/decrement the macrotask drain's host-wait counter natively
    /// (zero JS script compilation).
    pub fn set_mt_host_wait(&mut self, on: bool) {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::timer_belt_d1n::set_mt_host_wait_native(scope, global, on);
        });
    }

    /// Put this realm's timer wheel on background budget `level` (0 foreground,
    /// 1 1Hz, 2 1-min chained timers) natively without compiling JS.
    pub fn set_timer_background(&mut self, level: u8) {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            crate::webidl::timer_belt_d1n::set_timer_background_native(tc, global, level);
            if tc.has_caught() {
                tc.reset();
            }
        });
    }

    /// Recover leaked macrotask depth, stalled MessagePorts, and overdue timer
    /// wheel entries natively without compiling JS.
    pub fn recover_mt_termination(&mut self) {
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js);
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            crate::webidl::timer_belt_d1n::recover_mt_termination_native(tc, global);
            if tc.has_caught() {
                tc.reset();
            }
        });
    }

    /// True if the macrotask chain, timer wheel, or fetch ring has stalled
    /// (native equivalent of `__diting_mt_stalled() || __diting_wheel_stalled() || __diting_fetch_stalled()`).
    pub fn is_event_loop_stalled(&mut self) -> bool {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let stalled = crate::webidl::timer_belt_d1n::is_event_loop_stalled_native(tc, global);
            if tc.has_caught() {
                tc.reset();
                return false;
            }
            stalled
        })
    }

    /// JSON diagnostic dump of macrotask/wheel/fetch-ring state (`__diting_mt_dump`).
    pub fn mt_dump(&mut self) -> Option<String> {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let out = crate::webidl::timer_belt_d1n::mt_dump_native(tc, global);
            if tc.has_caught() {
                tc.reset();
                return None;
            }
            out
        })
    }

    /// Queued macrotask count (`__MT_STATE().qlen`) without compiling JS.
    pub fn macrotask_backlog(&mut self) -> u64 {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::timer_belt_d1n::macrotask_backlog_native(scope, global)
        })
    }

    /// In-flight fetch map size (`__inflightFetches.size`) without compiling JS.
    pub fn inflight_fetches(&mut self) -> u64 {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::async_shims_d1d::inflight_fetches_native(scope, global)
        })
    }

    /// True when no inflight fetches, iframes, macrotasks, or timers within
    /// `window_ms` are pending (native `__diting_settle_quiet`).
    pub fn settle_quiet(&mut self, window_ms: u64) -> bool {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let q =
                crate::webidl::async_shims_d1d::settle_quiet_native(tc, global, window_ms as f64);
            if tc.has_caught() {
                tc.reset();
                return false;
            }
            q
        })
    }

    /// True when `__diting_inflightIframes > 0` (zero JS compilation).
    pub fn has_pending_iframe_loads(&mut self) -> bool {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::async_shims_d1d::pending_iframe_loads_native(scope, global)
        })
    }

    /// Single-crossing native snapshot of settle/readiness signals.
    pub fn probe_settle_state(&mut self, soon_window_ms: u64) -> SettleStateSnapshot {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let snap = crate::webidl::async_shims_d1d::probe_settle_state_native(
                tc,
                global,
                soon_window_ms as f64,
            );
            if tc.has_caught() {
                tc.reset();
            }
            snap
        })
    }

    /// Assign `globalThis.__documentReadyState__ = state` natively (fires the
    /// lifecycle setter without compiling JS).
    pub fn set_ready_state(&mut self, state: &str) {
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js);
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
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js);
        self.with_scope(|scope| {
            dispatch_lifecycle_event_in(scope, target, event_type, bubbles, cancelable)
        });
    }

    /// Invoke a zero-arg helper on `globalThis` if present and callable.
    pub fn call_global_void(&mut self, fn_name: &str) {
        let active_js = self.active_js.clone();
        let _active = ActiveJsGuard::new(&active_js);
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
