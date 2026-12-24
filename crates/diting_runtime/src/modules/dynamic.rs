//! Dynamic `import()` — the host callback, graph loads, and settlement.
//!
//! Mirrors deno_core 0.411 `runtime/bindings.rs`
//! (`host_import_module_dynamically_callback`) and `modules/map/dynamic.rs`
//! (load, drain, evaluate, settle). The law: the host callback CREATES the
//! resolver + promise and returns the promise; the graph load runs as a
//! driven-from-the-event-loop future (never a spawned task); when the
//! stream ends the root is instantiated and evaluated; the evaluation
//! promise (TLA) is tapped by a wake handler and settled by polling its
//! state each pass; the user's promise resolves with the module namespace.
//!
//! Dropped from upstream, deliberately: continuation-preserved embedder
//! data (`cped` — node:vm machinery), the `.catch` re-throw wrapper that
//! re-stacks resolution errors at the import site (our rejections are
//! TypeError-shaped messages, Chrome's face — stack rewriting went with
//! it), import-attribute validation callbacks, import phases
//! (`import.source`/`import.defer`), and the lazy/synthetic fast paths.
//! TLA waiters STAY: a duplicate `import()` of a still-evaluating module
//! must resolve on completion, not hang.
//!
//! Re-entrancy law (upstream's, in caps, at `dynamic_import_resolve`): no
//! `ModuleMap` borrows are held while a resolver settles — settling can
//! run user microtasks, which can `import()` again, which re-enters the
//! map. Every drain below takes its vec out, merges survivors back, and
//! never holds a borrow across a resolve/reject/checkpoint.

use std::rc::Rc;
use std::task::{Context, Poll};

use super::load::RecursiveLoad;
use super::map::{
    module_map_from_scope, parse_import_attributes, safe_module_v8_str, DynImportEvaluation,
    ModuleMap,
};
use super::{ModuleError, ModuleEvalError, ModuleId, ModuleLoaderError};

/// The host callback V8 invokes for `import(specifier)`.
///
/// SAFETY: V8 calls this under the API-callback contract (valid
/// scope/context, on the isolate's thread). No panics cross the boundary —
/// a missing module-map slot (modules never installed) yields a rejected
/// TypeError, not a crash.
pub fn import_module_dynamically<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    host_defined_options: v8::Local<'s, v8::Data>,
    resource_name: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    import_attributes: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    crate::op_reg::guard_v8_boundary(None, || {
        import_module_dynamically_inner(
            scope,
            host_defined_options,
            resource_name,
            specifier,
            import_attributes,
        )
    })
}

fn import_module_dynamically_inner<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    host_defined_options: v8::Local<'s, v8::Data>,
    resource_name: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    import_attributes: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    if let Some(hook) = crate::hooks::runtime_hooks().and_then(|h| h.try_worker_dynamic_import) {
        if let Some(p) = hook(
            scope,
            host_defined_options,
            resource_name,
            specifier,
            import_attributes,
        ) {
            return Some(p);
        }
    }
    let Some(map) = module_map_from_scope(scope) else {
        let resolver = v8::PromiseResolver::new(scope)?;
        let promise = resolver.get_promise(scope);
        if let Some(msg) = safe_module_v8_str(scope, "Dynamic import is not available") {
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
        }
        return Some(promise);
    };

    let specifier_str = specifier.to_rust_string_lossy(scope);
    let referrer = resource_name.to_rust_string_lossy(scope);

    // Resolve active script options per WHATWG HTML §8.1.5 / §8.1.6.5:
    // 1. `<inline-handler>` (element event handler attributes) never inherits
    //    the calling script's base URL or nonce.
    // 2. V8 `host_defined_options` (covers direct scripts, modules, direct eval,
    //    `new Function`, and `setTimeout(string)`).
    // 3. When V8 passes empty options & anonymous/undefined resource name, check
    //    live JS stack `script_id`s (indirect eval) and then CPED string
    //    (`Promise.resolve(str).then(eval)` / `.then(Function)`).
    let host_opts = if referrer == "<inline-handler>" {
        None
    } else {
        super::ScriptHostOptions::from_v8(scope, host_defined_options).or_else(|| {
            if !referrer.is_empty() && referrer != "undefined" && referrer != "<anonymous>" {
                return None;
            }
            if let Some(trace) = v8::StackTrace::current_stack_trace(scope, 16) {
                let count = trace.get_frame_count();
                let mut ids = Vec::with_capacity(count);
                for i in 0..count {
                    if let Some(frame) = trace.get_frame(scope, i) {
                        if let Some(name) = frame.get_script_name(scope) {
                            let ns = name.to_rust_string_lossy(scope);
                            if ns == "<inline-handler>" {
                                return None;
                            }
                        }
                        let sid = frame.get_script_id() as i32;
                        if sid > 0 {
                            ids.push(sid);
                        }
                    }
                }
                if !ids.is_empty() {
                    if let Some(found) = map.loader().options_for_script_ids(&ids) {
                        return Some(found);
                    }
                }
            }
            super::ScriptHostOptions::from_cped_v8(scope)
        })
    };

    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);

    // Resolve specifier BEFORE parsing import attributes so error order is
    // specifier -> attribute key -> type attribute value.
    let resolved = map
        .loader()
        .resolve_with_options(&specifier_str, &referrer, host_opts.as_ref());
    let resolved_spec = match resolved {
        Ok(spec) => spec,
        Err(e) => {
            // Chrome's face: a bad specifier is a TypeError at the import
            // site, catchable by user code.
            if let Some(msg) = safe_module_v8_str(scope, e.message()) {
                let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            }
            return Some(promise);
        }
    };

    let allow_css = map.loader().allow_css_modules();
    let module_type = match parse_import_attributes(scope, import_attributes, false, allow_css) {
        Ok(t) => t,
        Err(e) => {
            if let Some(msg) = safe_module_v8_str(scope, e.message()) {
                let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            }
            return Some(promise);
        }
    };

    let global = scope.get_current_context().global(scope);
    if let Some(check_csp) = crate::hooks::runtime_hooks().and_then(|h| h.check_worker_csp) {
        let csp_kind = match module_type {
            crate::RequestedModuleType::Json | crate::RequestedModuleType::Text => "connect",
            crate::RequestedModuleType::Css => "style",
            crate::RequestedModuleType::JavaScript => "script-elem",
        };
        if !check_csp(scope, global, csp_kind, resolved_spec.as_str()) {
            let text = format!(
                "Failed to fetch dynamically imported module: {resolved_spec} (violates Content Security Policy)"
            );
            if let Some(msg) = safe_module_v8_str(scope, &text) {
                let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            }
            return Some(promise);
        }
    }

    // Fast path: the module is already in the map.
    if let Some(id) = map.get_id_typed(resolved_spec.as_str(), module_type) {
        if let Some((_, exc)) = map.find_parse_error_dfs(id).map(|(i, e, _)| (i, e)) {
            let exc_l = v8::Local::new(scope, exc);
            let _ = resolver.reject(scope, exc_l);
            return Some(promise);
        }
        if let Some(handle) = map.get_handle(id) {
            let module = v8::Local::new(scope, handle);
            if module.get_status() == v8::ModuleStatus::Errored {
                let exc = module.get_exception();
                let _ = resolver.reject(scope, exc);
                return Some(promise);
            }
            if module.get_status() == v8::ModuleStatus::Evaluated {
                let has_pending_tla = map
                    .pending_dyn_evaluations
                    .borrow()
                    .iter()
                    .any(|pending| pending.module_id == id);
                if has_pending_tla {
                    map.pending_tla_waiters
                        .borrow_mut()
                        .entry(id)
                        .or_default()
                        .push(v8::Global::new(scope, resolver));
                    return Some(promise);
                }
                let namespace = module.get_module_namespace();
                let _ = resolver.resolve(scope, namespace);
                return Some(promise);
            }
        }
    }

    if map.dynamic_import_map.borrow().len() >= super::map::MAX_DYNAMIC_IMPORTS_INFLIGHT {
        if let Some(msg) = safe_module_v8_str(scope, "Too many concurrent dynamic imports") {
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
        }
        return Some(promise);
    }

    let load_referrer = host_opts
        .as_ref()
        .filter(|o| !o.opaque_base && !o.base_url.is_empty())
        .map(|o| o.base_url.as_str())
        .unwrap_or(&referrer);
    let load = RecursiveLoad::new_dynamic(
        map.clone(),
        &specifier_str,
        load_referrer,
        Ok(resolved_spec),
        module_type,
    );
    map.dynamic_import_map
        .borrow_mut()
        .insert(load.id(), v8::Global::new(scope, resolver));
    map.pending_dynamic_loads.borrow_mut().push(load);
    map.wake();
    Some(promise)
}

impl ModuleMap {
    /// One module-progress pass over dynamic imports: drain ready load
    /// steps, settle finished evaluations. Loops while settling freed
    /// dependent imports (upstream's `has_evaluated` loop — an import that
    /// only becomes resolvable after another import's evaluation settles
    /// must not wait a whole loop turn).
    pub(crate) fn poll_progress(
        self: &Rc<Self>,
        cx: &mut Context<'_>,
        scope: &mut v8::PinScope,
    ) -> Result<(), ModuleEvalError> {
        // Registered unconditionally, like upstream: module-side wakeups
        // (TLA handlers) need the loop to re-poll.
        *self.waker.borrow_mut() = Some(cx.waker().clone());

        let mut has_evaluated = true;
        while has_evaluated {
            has_evaluated = false;
            self.drain_dynamic_loads(cx, scope)?;
            if self.evaluate_dyn_imports(scope) {
                has_evaluated = true;
            }
        }
        Ok(())
    }

    /// Drive every in-flight dynamic-import load one step. Load futures
    /// are polled right here (the loop's poll — never a spawned task).
    fn drain_dynamic_loads(
        self: &Rc<Self>,
        cx: &mut Context<'_>,
        scope: &mut v8::PinScope,
    ) -> Result<(), ModuleEvalError> {
        if self.pending_dynamic_loads.borrow().is_empty() {
            return Ok(());
        }
        let mut loads = std::collections::VecDeque::from(std::mem::take(
            &mut *self.pending_dynamic_loads.borrow_mut(),
        ));
        // Survivors (and loads spawned re-entrantly during this drain,
        // which land in the live vec) merge back afterwards.
        let mut keep: Vec<RecursiveLoad> = Vec::new();
        // A terminate interrupt kills the load being processed (its stream
        // errored — same as upstream's errored load, not retried) but must
        // NOT vaporize the rest of the in-flight graphs: the #226 law,
        // module edition. Break out, re-queue the survivors, then surface.
        let terminated = 'terminated: {
            // NOT `loads.drain(..)`: a full-range Drain dropped on early
            // exit deletes the un-yielded remainder (std law, easy to
            // miss — probed). Popping from VecDeque is O(1) and keeps the
            // un-yielded remainder owned by `loads`.
            while let Some(mut load) = loads.pop_front() {
                loop {
                    match load.poll_next(cx) {
                        Poll::Pending => {
                            keep.push(load);
                            break;
                        }
                        Poll::Ready(Some(Ok(item))) => {
                            v8::tc_scope!(let tc, scope);
                            match load.register(tc, &item) {
                                Ok(_) => continue,
                                Err(ModuleError::Exception(exception)) => {
                                    let exception = v8::Local::new(tc, exception);
                                    self.dynamic_import_reject(tc, load.id(), exception);
                                    break;
                                }
                                Err(ModuleError::Loader(e)) => {
                                    self.dynamic_import_reject_loader(tc, load.id(), &e);
                                    break;
                                }
                                Err(ModuleError::Terminated) => {
                                    self.dynamic_import_map.borrow_mut().remove(&load.id());
                                    break 'terminated true;
                                }
                            }
                        }
                        Poll::Ready(Some(Err(e))) => {
                            v8::tc_scope!(let tc, scope);
                            self.dynamic_import_reject_loader(tc, load.id(), &e);
                            break;
                        }
                        Poll::Ready(None) => {
                            // Graph complete: instantiate, then evaluate.
                            let root = load.root_module_id().expect("root registered before Done");
                            v8::tc_scope!(let tc, scope);
                            if let Err((_, _, e)) = self.instantiate_module_raw(tc, root) {
                                match e {
                                    ModuleError::Exception(exception) => {
                                        let exception = v8::Local::new(tc, exception);
                                        self.dynamic_import_reject(tc, load.id(), exception);
                                    }
                                    ModuleError::Loader(le) => {
                                        self.dynamic_import_reject_loader(tc, load.id(), &le);
                                    }
                                    ModuleError::Terminated => {
                                        self.dynamic_import_map.borrow_mut().remove(&load.id());
                                        break 'terminated true;
                                    }
                                }
                                break;
                            }
                            let state_resolver =
                                self.dynamic_import_map.borrow().get(&load.id()).cloned();
                            if let Some(resolver) = state_resolver {
                                if self
                                    .dynamic_import_module_evaluate(tc, root, load.id(), resolver)
                                    .is_err()
                                {
                                    break 'terminated true;
                                }
                            }
                            break;
                        }
                    }
                }
            }
            false
        };
        {
            let mut pending = self.pending_dynamic_loads.borrow_mut();
            pending.extend(keep);
            pending.extend(loads);
        }
        if terminated {
            return Err(ModuleEvalError::Terminated);
        }
        Ok(())
    }

    /// Evaluate a dynamically imported module. The TLA promise gets a
    /// wake handler (so the loop re-polls) and lands in the evaluation
    /// list, settled by [`Self::evaluate_dyn_imports`].
    fn dynamic_import_module_evaluate(
        self: &Rc<Self>,
        scope: &mut v8::PinScope,
        id: ModuleId,
        load_id: super::ModuleLoadId,
        _resolver: v8::Global<v8::PromiseResolver>,
    ) -> Result<(), ModuleEvalError> {
        let Some(handle) = self.get_handle(id) else {
            self.dynamic_import_map.borrow_mut().remove(&load_id);
            return Ok(());
        };
        let module = v8::Local::new(scope, handle);
        if module.get_status() == v8::ModuleStatus::Errored {
            let exc = module.get_exception();
            self.dynamic_import_reject(scope, load_id, exc);
            return Ok(());
        }
        if !matches!(
            module.get_status(),
            v8::ModuleStatus::Instantiated | v8::ModuleStatus::Evaluated
        ) {
            self.dynamic_import_map.borrow_mut().remove(&load_id);
            return Ok(());
        }

        v8::tc_scope!(let tc, scope);
        let maybe_value = module.evaluate(tc);
        if let Some(value) = maybe_value {
            let promise = v8::Local::<v8::Promise>::try_from(value)
                .expect("module evaluation result is a promise under TLA");

            fn wake_module(
                scope: &mut v8::PinScope<'_, '_>,
                _args: v8::FunctionCallbackArguments<'_>,
                _rv: v8::ReturnValue,
            ) {
                if let Some(map) = module_map_from_scope(scope) {
                    map.wake();
                }
            }
            let wake = v8::FunctionBuilder::<v8::Function>::new(wake_module).build(tc);
            if let Some(wake) = wake {
                promise.then2(tc, wake, wake);
            }
            self.pending_dyn_evaluations
                .borrow_mut()
                .push(DynImportEvaluation {
                    load_id,
                    module_id: id,
                    promise: v8::Global::new(tc, promise),
                });
        } else if tc.has_terminated() || tc.is_execution_terminating() {
            self.dynamic_import_map.borrow_mut().remove(&load_id);
            return Err(ModuleEvalError::Terminated);
        } else {
            // Sync failure outside the TLA promise: reject and drop our map
            // entry so `has_pending_dynamic_imports()` never stays pinned true.
            let exc = tc.exception().unwrap_or_else(|| {
                let msg = v8::String::new(tc, "Dynamic module evaluation failed")
                    .unwrap_or_else(|| v8::String::empty(tc));
                v8::Exception::error(tc, msg)
            });
            tc.reset();
            self.dynamic_import_reject(tc, load_id, exc);
        }
        Ok(())
    }

    /// Settle dynamic imports whose evaluation promise completed. Returns
    /// whether anything settled (the poll_progress loop's fuel).
    fn evaluate_dyn_imports(self: &Rc<Self>, scope: &mut v8::PinScope) -> bool {
        if self.pending_dyn_evaluations.borrow().is_empty() {
            return false;
        }
        let pending = std::mem::take(&mut *self.pending_dyn_evaluations.borrow_mut());
        let mut still = Vec::new();
        let mut resolved_any = false;
        for eval in pending {
            let promise = v8::Local::new(scope, &eval.promise);
            match promise.state() {
                v8::PromiseState::Pending => still.push(eval),
                v8::PromiseState::Fulfilled => {
                    resolved_any = true;
                    self.dynamic_import_resolve(scope, eval.load_id, eval.module_id);
                    self.resolve_tla_waiters(scope, eval.module_id);
                }
                v8::PromiseState::Rejected => {
                    resolved_any = true;
                    let exception = v8::Global::new(scope, promise.result(scope));
                    self.dynamic_import_reject(
                        scope,
                        eval.load_id,
                        v8::Local::new(scope, exception.clone()),
                    );
                    self.reject_tla_waiters(scope, eval.module_id, exception);
                }
            }
        }
        self.pending_dyn_evaluations.borrow_mut().extend(still);
        resolved_any
    }

    /// Resolve a finished dynamic import with the module namespace.
    fn dynamic_import_resolve(
        self: &Rc<Self>,
        scope: &mut v8::PinScope,
        load_id: super::ModuleLoadId,
        module_id: ModuleId,
    ) {
        let Some(resolver) = self.dynamic_import_map.borrow_mut().remove(&load_id) else {
            return;
        };
        let resolver = v8::Local::new(scope, resolver);
        let Some(module) = self.get_handle(module_id).map(|h| v8::Local::new(scope, h)) else {
            return;
        };
        // No map borrows held across the resolve: settling can run user
        // microtasks that import() again (upstream's re-entrancy law).
        let namespace = module.get_module_namespace();
        let _ = resolver.resolve(scope, namespace);
        crate::vm::perform_current_microtask_checkpoint(scope);
    }

    /// Reject a dynamic import with a live exception (verbatim — compile
    /// and evaluation errors keep their JS identity).
    fn dynamic_import_reject(
        self: &Rc<Self>,
        scope: &mut v8::PinScope,
        load_id: super::ModuleLoadId,
        exception: v8::Local<v8::Value>,
    ) {
        let Some(resolver) = self.dynamic_import_map.borrow_mut().remove(&load_id) else {
            return;
        };
        let resolver = v8::Local::new(scope, resolver);
        let _ = resolver.reject(scope, exception);
        crate::vm::perform_current_microtask_checkpoint(scope);
    }

    /// Reject with a message-shaped failure as a TypeError — Chrome's
    /// face for resolution and network failures of `import()`.
    fn dynamic_import_reject_loader(
        self: &Rc<Self>,
        scope: &mut v8::PinScope,
        load_id: super::ModuleLoadId,
        error: &ModuleLoaderError,
    ) {
        let Some(msg) = safe_module_v8_str(scope, error.message()) else {
            self.dynamic_import_map.borrow_mut().remove(&load_id);
            return;
        };
        let exception = v8::Exception::type_error(scope, msg);
        self.dynamic_import_reject(scope, load_id, exception);
    }

    /// Duplicate imports waiting on a module's TLA: resolve them all.
    fn resolve_tla_waiters(self: &Rc<Self>, scope: &mut v8::PinScope, module_id: ModuleId) {
        let waiters = self.pending_tla_waiters.borrow_mut().remove(&module_id);
        let Some(waiters) = waiters else { return };
        let Some(module) = self.get_handle(module_id).map(|h| v8::Local::new(scope, h)) else {
            return;
        };
        let namespace = module.get_module_namespace();
        for resolver in waiters {
            let _ = v8::Local::new(scope, resolver).resolve(scope, namespace);
        }
        crate::vm::perform_current_microtask_checkpoint(scope);
    }

    fn reject_tla_waiters(
        self: &Rc<Self>,
        scope: &mut v8::PinScope,
        module_id: ModuleId,
        exception: v8::Global<v8::Value>,
    ) {
        let waiters = self.pending_tla_waiters.borrow_mut().remove(&module_id);
        let Some(waiters) = waiters else { return };
        let exception = v8::Local::new(scope, exception);
        for resolver in waiters {
            let _ = v8::Local::new(scope, resolver).reject(scope, exception);
        }
        crate::vm::perform_current_microtask_checkpoint(scope);
    }
}
