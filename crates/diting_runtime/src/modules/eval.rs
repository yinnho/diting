//! Module evaluation — the top-level-await completion pattern.
//!
//! Mirrors deno_core 0.411 `modules/map/evaluation.rs`. The law:
//! `module.evaluate()` on an instantiated module returns V8's INTERNAL
//! TLA promise; we attach then2 handlers keyed by a monotonic eval id into
//! an isolate-owned `PendingEvalSlot`, they clear
//! `pending_mod_evaluation`, wake the host loop, and complete our
//! oneshot; the returned future is the oneshot's receiver. Already
//! `Evaluated` → immediately ready. Under terminate or isolate teardown
//! the slot drops any unsettled `EvalState` and its sender un-sent → the
//! receiver resolves `Terminated` (upstream's `ExecutionTerminated`)
//! without leaking `ModuleMap` or `ModuleLoader`.
//!
//! Dropped from upstream: the `main_module_callbacks` notify fan-out (our
//! host has no main-module notify contract) and the
//! `evaluating_top_level` microtask-suppression flag (it guards nested
//! lazy-load checkpoints during evaluation — no lazy loads here; our
//! loop drains microtasks only at explicit checkpoints, same discipline).
//!
//! The oneshot is ours, std-only: upstream reaches for tokio's.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use super::map::{module_map_from_scope, ModuleMap};
use super::ModuleId;

/// Why a module evaluation failed. `Threw` carries the exception's
/// message (the host's error face is message-shaped today); `Terminated`
/// is the watchdog interrupt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleEvalError {
    Threw(String),
    Terminated,
}

/// Message-shaped, same strings deno_core's CoreError arms display (the
/// host formats load/eval errors with `{}`; `Terminated` uses the
/// ExecutionTerminated text so host-side `contains("execution terminated")`
/// checks keep matching).
impl std::fmt::Display for ModuleEvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModuleEvalError::Threw(msg) => f.write_str(msg),
            ModuleEvalError::Terminated => f.write_str(
                "Cannot evaluate module, because JavaScript execution has been terminated",
            ),
        }
    }
}

/// The shared cell behind [`OneshotSender`]/[`OneshotReceiver`].
struct OneshotInner<T> {
    value: Option<T>,
    waker: Option<Waker>,
    /// The sender vanished without sending — the drop-is-a-signal shape
    /// (upstream: a dropped tokio oneshot sender reads as
    /// ExecutionTerminated).
    sender_dropped: bool,
}

pub(crate) struct OneshotSender<T> {
    inner: Rc<RefCell<OneshotInner<T>>>,
}

pub(crate) struct OneshotReceiver<T> {
    inner: Rc<RefCell<OneshotInner<T>>>,
}

pub(crate) fn oneshot<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    let inner = Rc::new(RefCell::new(OneshotInner {
        value: None,
        waker: None,
        sender_dropped: false,
    }));
    (
        OneshotSender {
            inner: inner.clone(),
        },
        OneshotReceiver { inner },
    )
}

impl<T> OneshotSender<T> {
    pub(crate) fn send(self, value: T) {
        let waker = {
            let mut inner = self.inner.borrow_mut();
            inner.value = Some(value);
            inner.waker.take()
        };
        // Drop the RefCell guard BEFORE waking so a synchronous Waker that
        // re-polls the receiver cannot trigger a RefCell borrow panic.
        if let Some(waker) = waker {
            waker.wake();
        }
        // self drops at the end of this fn; Drop sees the value present and
        // leaves the drop-marker unset — that ordering IS the protocol.
    }
}

impl<T> Drop for OneshotSender<T> {
    fn drop(&mut self) {
        // Only a signal when nothing was sent (send() marks by value).
        let waker = {
            let mut inner = self.inner.borrow_mut();
            if inner.value.is_none() {
                inner.sender_dropped = true;
                inner.waker.take()
            } else {
                None
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<T> Future for OneshotReceiver<T> {
    type Output = Result<T, Dropped>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut inner = self.inner.borrow_mut();
        if let Some(value) = inner.value.take() {
            return Poll::Ready(Ok(value));
        }
        if inner.sender_dropped {
            return Poll::Ready(Err(Dropped));
        }
        inner.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// The sender went away without a verdict — module evaluation under
/// termination, the only shape that lands here.
pub(crate) struct Dropped;

/// The future handed to the host: resolves when the module's evaluation
/// promise settles (or immediately, for the degenerate paths).
pub struct ModEvaluateFuture {
    receiver: OneshotReceiver<Result<(), ModuleEvalError>>,
}

impl Future for ModEvaluateFuture {
    type Output = Result<(), ModuleEvalError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        Pin::new(&mut this.receiver)
            .poll(cx)
            .map(|r| r.unwrap_or(Err(ModuleEvalError::Terminated)))
    }
}

/// Per-evaluation completion state stored in [`PendingEvalSlot`] on the
/// isolate rather than `Box::into_raw` inside a `v8::External`.
///
/// Holding no `Rc<ModuleMap>` here (callbacks recover the map from
/// `ModuleSlot` on the isolate) and owning the table in an isolate slot
/// ensures `OwnedIsolate::drop` (`prepare_annex_for_dispose`) drops every
/// unsettled `EvalState` — and its `OneshotSender` — with zero leaked
/// bytes, zero `Rc` cycles, and zero `unsafe`.
struct EvalState {
    sender: Option<OneshotSender<Result<(), ModuleEvalError>>>,
    url: String,
}

#[derive(Default)]
pub(crate) struct PendingEvalTable {
    next_id: u64,
    entries: HashMap<u64, EvalState>,
}

impl PendingEvalTable {
    /// Drop every unsettled `EvalState` (and its `OneshotSender`, signaling
    /// `Terminated` to any awaiting `ModEvaluateFuture`) on context teardown.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

type PendingEvalSlot = Rc<RefCell<PendingEvalTable>>;

fn ensure_pending_eval_slot(scope: &mut v8::PinScope<'_, '_>) -> PendingEvalSlot {
    if let Some(realm) = crate::vm::realm_slots_from_scope(scope) {
        return realm.pending_eval.clone();
    }
    if let Some(slot) = scope.get_slot::<PendingEvalSlot>() {
        return slot.clone();
    }
    let slot = Rc::new(RefCell::new(PendingEvalTable::default()));
    scope.set_slot::<PendingEvalSlot>(slot.clone());
    slot
}

fn report_module_uncaught_error(
    scope: &mut v8::PinScope<'_, '_>,
    err: v8::Local<'_, v8::Value>,
    url: &str,
) {
    let global = scope.get_current_context().global(scope);
    let Some(key) = v8::String::new_from_one_byte(
        scope,
        b"diting#g:reportUncaughtError",
        v8::NewStringType::Internalized,
    ) else {
        return;
    };
    let pk = v8::Private::for_api(scope, Some(key));
    let Some(report_fn) = global
        .get_private(scope, pk)
        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let clean = super::map::strip_inline_module_marker(url);
    v8::tc_scope!(let tc, scope);
    if let Some(url_v) = v8::String::new(tc, clean) {
        let _ = report_fn.call(tc, global.into(), &[err, url_v.into()]);
    } else {
        let _ = report_fn.call(tc, global.into(), &[err]);
    }
    if tc.has_caught() && !tc.has_terminated() {
        tc.reset();
    }
}

fn take_state(
    scope: &mut v8::PinScope<'_, '_>,
    arg: v8::Local<v8::Value>,
) -> Option<(EvalState, bool)> {
    let (id, lossless) = v8::Local::<v8::BigInt>::try_from(arg).ok()?.u64_value();
    if !lossless {
        return None;
    }
    let slot = crate::vm::realm_slots_from_scope(scope)
        .map(|realm| realm.pending_eval.clone())
        .or_else(|| scope.get_slot::<PendingEvalSlot>().cloned())?;
    let mut table = slot.borrow_mut();
    let state = table.entries.remove(&id)?;
    let still_pending = !table.entries.is_empty();
    Some((state, still_pending))
}

fn on_fulfilled(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue,
) {
    crate::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        let Some((mut state, still_pending)) = take_state(scope, args.data()) else {
            return;
        };
        if let Some(map) = module_map_from_scope(scope) {
            map.pending_mod_evaluation.set(still_pending);
            map.wake();
        }
        if let Some(sender) = state.sender.take() {
            sender.send(Ok(()));
        }
    });
}

fn on_rejected(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue,
) {
    crate::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        let Some((mut state, still_pending)) = take_state(scope, args.data()) else {
            return;
        };
        if let Some(map) = module_map_from_scope(scope) {
            map.pending_mod_evaluation.set(still_pending);
            map.wake();
        }
        let err = args.get(0);
        // HTML §8.1.6.5 "run a module script": an uncaught exception from a
        // `<script type="module">` is reported via "report an exception" on
        // `window` (NOT as `unhandledrejection`), with the exact JS exception object.
        report_module_uncaught_error(scope, err, &state.url);
        let msg = value_to_message(scope, err);
        if let Some(sender) = state.sender.take() {
            sender.send(Err(ModuleEvalError::Threw(msg)));
        }
    });
}

impl ModuleMap {
    /// Evaluate an instantiated module. TLA-aware: the returned future
    /// completes when the evaluation promise settles; a sync-degenerating
    /// module completes within the first poll.
    pub(crate) fn mod_evaluate(
        self: &Rc<Self>,
        scope: &mut v8::PinScope,
        id: ModuleId,
    ) -> ModEvaluateFuture {
        v8::tc_scope!(let tc, scope);

        let url = self
            .get_base_url_by_id(id)
            .or_else(|| self.get_name_by_id(id))
            .unwrap_or_default();

        let module = self
            .get_handle(id)
            .map(|handle| v8::Local::new(tc, handle))
            .expect("module id is registered");

        if module.get_status() == v8::ModuleStatus::Evaluated {
            let (sender, receiver) = oneshot();
            sender.send(Ok(()));
            return ModEvaluateFuture { receiver };
        }
        if module.get_status() == v8::ModuleStatus::Errored {
            let (sender, receiver) = oneshot();
            let exc = module.get_exception();
            report_module_uncaught_error(tc, exc, &url);
            let msg = value_to_message(tc, exc);
            sender.send(Err(ModuleEvalError::Threw(msg)));
            return ModEvaluateFuture { receiver };
        }
        assert_eq!(
            module.get_status(),
            v8::ModuleStatus::Instantiated,
            "Module not instantiated: {} ({})",
            self.get_name_by_id(id).unwrap_or_default(),
            id,
        );

        let (sender, receiver) = oneshot();

        let mod_name = self.get_name_by_id(id).unwrap_or_default();
        let clean_mod_url = super::map::strip_inline_module_marker(&url);
        let eval_host_opts = self
            .loader()
            .host_options_for_module(&mod_name, clean_mod_url)
            .unwrap_or_else(|| super::ScriptHostOptions {
                base_url: clean_mod_url.to_string(),
                credentials: "same-origin".to_string(),
                ..Default::default()
            });
        let saved_cped = eval_host_opts.enter_cped(tc);
        let eval_res = module.evaluate(tc);
        if let Some(prev) = saved_cped {
            tc.set_continuation_preserved_embedder_data(prev);
        }
        let Some(value) = eval_res else {
            if tc.has_terminated() || tc.is_execution_terminating() {
                // Sender drops un-sent → receiver resolves Terminated.
            } else {
                // Synchronous failure outside the TLA promise (linking
                // machinery). Surface the pending exception's message.
                let exc = tc.exception();
                tc.reset();
                let msg = match exc {
                    Some(e) => {
                        report_module_uncaught_error(tc, e, &url);
                        value_to_message(tc, e)
                    }
                    None => "module evaluation failed".into(),
                };
                sender.send(Err(ModuleEvalError::Threw(msg)));
            }
            return ModEvaluateFuture { receiver };
        };

        self.pending_mod_evaluation.set(true);

        let promise = v8::Local::<v8::Promise>::try_from(value)
            .expect("module evaluation result is a promise under TLA");

        let eval_slot = ensure_pending_eval_slot(tc);
        let eval_id = {
            let mut table = eval_slot.borrow_mut();
            table.next_id = table.next_id.wrapping_add(1);
            let id = table.next_id;
            table.entries.insert(
                id,
                EvalState {
                    sender: Some(sender),
                    url: url.clone(),
                },
            );
            id
        };

        let eval_id_val = v8::BigInt::new_from_u64(tc, eval_id);
        let on_fulfilled_fn = v8::FunctionBuilder::<v8::Function>::new(on_fulfilled)
            .data(eval_id_val.into())
            .build(tc);
        let on_rejected_fn = v8::FunctionBuilder::<v8::Function>::new(on_rejected)
            .data(eval_id_val.into())
            .build(tc);

        if on_fulfilled_fn.is_none()
            || on_rejected_fn.is_none()
            || promise
                .then2(tc, on_fulfilled_fn.unwrap(), on_rejected_fn.unwrap())
                .is_none()
        {
            // Attaching failed (shutdown-shape stack pressure). Reclaim the
            // pending state and synthesize the verdict from the promise
            // itself, upstream's fallback ladder verbatim.
            let (state, still_pending) = {
                let mut table = eval_slot.borrow_mut();
                let state = table.entries.remove(&eval_id);
                let still_pending = !table.entries.is_empty();
                (state, still_pending)
            };
            self.pending_mod_evaluation.set(still_pending);
            if let Some(mut state) = state {
                if let Some(sender) = state.sender.take() {
                    match promise.state() {
                        v8::PromiseState::Fulfilled => sender.send(Ok(())),
                        v8::PromiseState::Rejected => {
                            let result = promise.result(tc);
                            report_module_uncaught_error(tc, result, &state.url);
                            let msg = value_to_message(tc, result);
                            sender.send(Err(ModuleEvalError::Threw(msg)));
                        }
                        v8::PromiseState::Pending => {
                            // Nothing to report and no way to be woken — the
                            // sender drop is the terminated signal.
                        }
                    }
                }
            }
        }

        // The module-evaluation checkpoint: promise/microtask jobs queued
        // during top-level evaluation run here, and V8's internal TLA
        // resume machinery for async graphs advances on these checkpoints.
        crate::vm::perform_current_microtask_checkpoint(tc);

        ModEvaluateFuture { receiver }
    }
}

/// A V8 value → its message string. `String(v)` coercion covers Error
/// objects (message) and raw rejections alike.
fn value_to_message(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> String {
    match value.to_string(scope) {
        Some(string) => string.to_rust_string_lossy(scope),
        None => "<unprintable exception>".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::{ModuleLoadResponse, ModuleLoader, ModuleLoaderError};
    use crate::vm::Vm;
    use std::sync::Arc;
    use url::Url;

    struct TrackingLoader {
        token: Arc<()>,
    }

    impl ModuleLoader for TrackingLoader {
        fn resolve(&self, specifier: &str, referrer: &str) -> Result<Url, ModuleLoaderError> {
            Url::parse(specifier)
                .or_else(|_| Url::parse(referrer).and_then(|base| base.join(specifier)))
                .map_err(|_| ModuleLoaderError::generic(format!("invalid specifier {specifier:?}")))
        }

        fn load(&self, url: &Url, _maybe_referrer: Option<&str>) -> ModuleLoadResponse {
            let _ = &self.token;
            ModuleLoadResponse::Sync(Err(ModuleLoaderError::generic(format!(
                "unexpected external load {url}"
            ))))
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

    #[test]
    fn unsettled_tla_drops_module_map_and_loader_on_vm_drop() {
        let token = Arc::new(());
        let loader: Rc<dyn ModuleLoader> = Rc::new(TrackingLoader {
            token: Arc::clone(&token),
        });
        let loader_weak = Rc::downgrade(&loader);

        let mut vm = Vm::new();
        vm.install_modules(loader);

        let map_weak = vm
            .realm_slots()
            .modules
            .borrow()
            .as_ref()
            .map(Rc::downgrade)
            .expect("ModuleMap installed in RealmSlots");

        let id = block_on_sync(vm.load_side_es_module_from_code(
            "https://t.test/unsettled.js",
            "await new Promise(() => {});".to_string(),
        ))
        .expect("module loads");

        let mut eval_fut = std::pin::pin!(vm.mod_evaluate(id));
        let eval_slot_weak = Rc::downgrade(&vm.realm_slots().pending_eval);

        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(eval_fut.as_mut().poll(&mut cx), Poll::Pending));
        assert!(vm.has_pending_module_evaluation());
        assert_eq!(Arc::strong_count(&token), 2);
        assert_eq!(loader_weak.strong_count(), 1);
        assert_eq!(map_weak.strong_count(), 1);

        // Dropping the Vm while TLA is still pending must free PendingEvalSlot,
        // ModuleMap, and ModuleLoader — zero retained references.
        drop(vm);

        assert_eq!(
            eval_slot_weak.strong_count(),
            0,
            "PendingEvalSlot must drop with the isolate"
        );
        assert_eq!(
            map_weak.strong_count(),
            0,
            "ModuleMap must not leak when a TLA promise never settles"
        );
        assert_eq!(
            loader_weak.strong_count(),
            0,
            "ModuleLoader must not leak when a TLA promise never settles"
        );
        assert_eq!(
            Arc::strong_count(&token),
            1,
            "loader-owned Arc must drop on isolate teardown"
        );
        // The dropped OneshotSender resolves the pending future as Terminated.
        assert_eq!(
            eval_fut.as_mut().poll(&mut cx),
            Poll::Ready(Err(ModuleEvalError::Terminated))
        );
    }

    #[test]
    fn settled_tla_fulfill_and_reject_clear_pending_eval_table() {
        let token = Arc::new(());
        let loader: Rc<dyn ModuleLoader> = Rc::new(TrackingLoader { token });
        let mut vm = Vm::new();
        vm.install_modules(loader);

        let ok_id = block_on_sync(vm.load_side_es_module_from_code(
            "https://t.test/ok.js",
            "globalThis.okVal = await Promise.resolve('done');".to_string(),
        ))
        .expect("ok module loads");
        let mut ok_fut = std::pin::pin!(vm.mod_evaluate(ok_id));
        let mut cx = Context::from_waker(Waker::noop());
        let ok_res = loop {
            if let Poll::Ready(r) = ok_fut.as_mut().poll(&mut cx) {
                break r;
            }
            vm.poll().unwrap();
        };
        assert_eq!(ok_res, Ok(()));
        assert!(!vm.has_pending_module_evaluation());
        assert_eq!(vm.eval_string("globalThis.okVal").unwrap(), "done");

        let err_id = block_on_sync(vm.load_side_es_module_from_code(
            "https://t.test/err.js",
            "await Promise.reject(new Error('tla-boom'));".to_string(),
        ))
        .expect("err module loads");
        let mut err_fut = std::pin::pin!(vm.mod_evaluate(err_id));
        let err_res = loop {
            if let Poll::Ready(r) = err_fut.as_mut().poll(&mut cx) {
                break r;
            }
            vm.poll().unwrap();
        };
        match err_res {
            Err(ModuleEvalError::Threw(msg)) => {
                assert!(msg.contains("tla-boom"), "unexpected error: {msg}");
            }
            other => panic!("expected Threw, got {other:?}"),
        }
        assert!(!vm.has_pending_module_evaluation());
        let remaining = vm.realm_slots().pending_eval.borrow().entries.len();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn concurrent_tla_modules_stay_pending_until_last_settles() {
        let token = Arc::new(());
        let loader: Rc<dyn ModuleLoader> = Rc::new(TrackingLoader { token });
        let mut vm = Vm::new();
        vm.install_modules(loader);

        let id_a = block_on_sync(
            vm.load_side_es_module_from_code(
                "https://t.test/a.js",
                "await new Promise(r => { globalThis.__resA = r; }); globalThis.doneA = true;"
                    .to_string(),
            ),
        )
        .unwrap();
        let id_b = block_on_sync(
            vm.load_side_es_module_from_code(
                "https://t.test/b.js",
                "await new Promise(r => { globalThis.__resB = r; }); globalThis.doneB = true;"
                    .to_string(),
            ),
        )
        .unwrap();

        let mut fut_a = std::pin::pin!(vm.mod_evaluate(id_a));
        let mut fut_b = std::pin::pin!(vm.mod_evaluate(id_b));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(fut_a.as_mut().poll(&mut cx), Poll::Pending));
        assert!(matches!(fut_b.as_mut().poll(&mut cx), Poll::Pending));
        assert!(vm.has_pending_module_evaluation());

        // Settle B first; A is still in flight so pending_mod_evaluation must stay true.
        vm.eval_string("globalThis.__resB()").unwrap();
        vm.poll().unwrap();
        assert_eq!(fut_b.as_mut().poll(&mut cx), Poll::Ready(Ok(())));
        assert!(matches!(fut_a.as_mut().poll(&mut cx), Poll::Pending));
        assert!(
            vm.has_pending_module_evaluation(),
            "pending flag must remain true while module A is still awaiting"
        );

        // Settle A; now both are done and pending_mod_evaluation clears.
        vm.eval_string("globalThis.__resA()").unwrap();
        vm.poll().unwrap();
        assert_eq!(fut_a.as_mut().poll(&mut cx), Poll::Ready(Ok(())));
        assert!(!vm.has_pending_module_evaluation());
        assert_eq!(
            vm.eval_string("globalThis.doneA && globalThis.doneB")
                .unwrap(),
            "true"
        );
    }

    #[test]
    fn oneshot_sender_drops_refcell_before_reentrant_waker() {
        use std::sync::Arc;
        use std::task::Wake;

        thread_local! {
            static REENTRANT_RX: RefCell<Option<OneshotReceiver<u32>>> = const { RefCell::new(None) };
            static REENTRANT_GOT: RefCell<Option<Result<u32, Dropped>>> = const { RefCell::new(None) };
        }
        struct TlWaker;
        impl Wake for TlWaker {
            fn wake(self: Arc<Self>) {
                REENTRANT_RX.with(|slot| {
                    if let Some(mut rx) = slot.borrow_mut().take() {
                        let mut cx = Context::from_waker(Waker::noop());
                        if let Poll::Ready(res) = Pin::new(&mut rx).poll(&mut cx) {
                            REENTRANT_GOT.with(|g| *g.borrow_mut() = Some(res));
                        }
                    }
                });
            }
        }

        // 1) send() path with synchronous re-entrant Waker
        let (tx, mut rx) = oneshot::<u32>();
        let waker = Waker::from(Arc::new(TlWaker));
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(Pin::new(&mut rx).poll(&mut cx), Poll::Pending));
        REENTRANT_RX.with(|slot| *slot.borrow_mut() = Some(rx));
        REENTRANT_GOT.with(|g| *g.borrow_mut() = None);
        tx.send(42);
        REENTRANT_GOT.with(|g| assert!(matches!(*g.borrow(), Some(Ok(42)))));

        // 2) Drop path with synchronous re-entrant Waker
        let (tx2, mut rx2) = oneshot::<u32>();
        assert!(matches!(Pin::new(&mut rx2).poll(&mut cx), Poll::Pending));
        REENTRANT_RX.with(|slot| *slot.borrow_mut() = Some(rx2));
        REENTRANT_GOT.with(|g| *g.borrow_mut() = None);
        drop(tx2);
        REENTRANT_GOT.with(|g| assert!(matches!(*g.borrow(), Some(Err(Dropped)))));
    }
}
