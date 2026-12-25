//! Event dispatch algorithm (DOM Standard §2.9) split out of `event_target.rs`.

use super::event_target::{
    flag, handler_incumbent, hook_fn, hooks, list, private, receiver, remove_entry, s, store,
    throw_dom, throw_type, E_CAPTURE, E_CB, E_INCUMBENT, E_ONCE, E_ON_PROP, E_PASSIVE, E_REMOVED,
};
use super::event_target_cdp::maybe_pause_event_listener;
use v8::Local;

// ---- Event access (the only place dispatch touches event state) ---------

use super::event::{
    state_of, S_BUBBLES, S_CANCELABLE, S_CURRENT, S_DISPATCHED, S_IMMEDIATE, S_PASSIVE, S_PATH,
    S_PATH_DONE, S_PHASE, S_PREVENTED, S_STOPPED, S_TARGET, S_TRUSTED, S_TYPE, S_UNINITIALIZED,
    S_WAS_DISPATCHED,
};

/// A branded event, viewed as its state array. Invariants are event.rs':
/// slot presence is the brand, indices are the `S_*` constants.
struct EventView<'a> {
    obj: Local<'a, v8::Object>,
    st: Local<'a, v8::Array>,
}

impl<'a> EventView<'a> {
    fn new(scope: &mut v8::PinScope<'a, '_>, obj: Local<'a, v8::Object>) -> Option<Self> {
        state_of(scope, obj).map(|st| EventView { obj, st })
    }
    fn get(&self, scope: &mut v8::PinScope<'a, '_>, i: u32) -> Local<'a, v8::Value> {
        self.st
            .get_index(scope, i)
            .unwrap_or_else(|| v8::undefined(scope).into())
    }
    fn set(&self, scope: &mut v8::PinScope<'a, '_>, i: u32, v: Local<'a, v8::Value>) {
        self.st.set_index(scope, i, v);
    }
    fn truthy(&self, scope: &mut v8::PinScope<'a, '_>, i: u32) -> bool {
        self.get(scope, i).is_true()
    }
    fn set_bool(&self, scope: &mut v8::PinScope<'a, '_>, i: u32, v: bool) {
        self.set(scope, i, v8::Boolean::new(scope, v).into());
    }
    fn set_phase(
        &self,
        scope: &mut v8::PinScope<'a, '_>,
        phase: i32,
        current: Local<'a, v8::Value>,
    ) {
        let p = v8::Integer::new(scope, phase);
        self.set(scope, S_PHASE, p.into());
        self.set(scope, S_CURRENT, current);
    }
}

fn stamp_caught_err_loc<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    err: Local<'a, v8::Value>,
    msg_opt: Option<Local<'a, v8::Message>>,
) {
    let (Ok(err_obj), Some(m)) = (Local::<v8::Object>::try_from(err), msg_opt) else {
        return;
    };
    let fk = private(scope, "diting#err_file");
    if err_obj
        .get_private(scope, fk)
        .is_some_and(|v| v.is_string() && v.boolean_value(scope))
    {
        return;
    }
    if let Some(res) = m
        .get_script_resource_name(scope)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "<anonymous>" && s != "undefined")
    {
        let fv = s(scope, &res);
        let _ = err_obj.set_private(scope, fk, fv.into());
    }
    let line = (m.get_line_number(scope).unwrap_or(1) as i32).max(1);
    let col = (m.get_start_column() as i32 + 1).max(1);
    let lk = private(scope, "diting#err_line");
    let ck = private(scope, "diting#err_col");
    let lv = v8::Integer::new(scope, line);
    let cv = v8::Integer::new(scope, col);
    let _ = err_obj.set_private(scope, lk, lv.into());
    let _ = err_obj.set_private(scope, ck, cv.into());
}

fn report<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    err: Local<'a, v8::Value>,
) {
    if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "report") {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[err]);
        }
    }
}

/// Run the listeners of `target` registered for the event's type that match
/// `phase`. `capture_pass`: Some(true) = only capture listeners, Some(false)
/// = only non-capture, None never happens.
fn activate_window_user_activation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    let nav_k = s(scope, "navigator");
    let ua_k = s(scope, "userActivation");
    let hba_k = s(scope, "_hasBeenActive");
    let ia_k = s(scope, "_isActive");
    let par_k = s(scope, "parent");
    let tr = v8::Boolean::new(scope, true);
    let mut cur: Option<Local<v8::Object>> =
        crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, target)
            .and_then(|doc| {
                let dvk = s(scope, "defaultView");
                doc.get(scope, dvk.into())
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or(Some(global));
    for _ in 0..32 {
        let Some(win) = cur else {
            break;
        };
        if let Some(ua) = win
            .get(scope, nav_k.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|nav| nav.get(scope, ua_k.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = ua.set(scope, hba_k.into(), tr.into());
            let _ = ua.set(scope, ia_k.into(), tr.into());
        }
        if win.strict_equals(global.into()) {
            break;
        }
        let next = win
            .get(scope, par_k.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|p| !p.strict_equals(win.into()));
        cur = next.or(Some(global));
    }
}

fn is_error_event_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    evo: Local<'_, v8::Object>,
) -> bool {
    let ek = s(scope, "ErrorEvent");
    let pk = s(scope, "prototype");
    let Some(ee_proto) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| c.get(scope, pk.into()))
    else {
        return false;
    };
    let mut cur = evo.get_prototype(scope);
    for _ in 0..16 {
        let Some(p) = cur else {
            break;
        };
        if p.strict_equals(ee_proto) {
            return true;
        }
        cur = Local::<v8::Object>::try_from(p)
            .ok()
            .and_then(|o| o.get_prototype(scope));
    }
    false
}

fn call_on_error_5args<'s>(
    tc: &mut v8::PinScope<'s, '_>,
    handler: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    evo: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let mk = s(tc, "message");
    let fk = s(tc, "filename");
    let lk = s(tc, "lineno");
    let ck = s(tc, "colno");
    let ek = s(tc, "error");
    let msg = evo.get(tc, mk.into()).unwrap_or_else(|| s(tc, "").into());
    let file = evo.get(tc, fk.into()).unwrap_or_else(|| s(tc, "").into());
    let line = evo
        .get(tc, lk.into())
        .unwrap_or_else(|| v8::Integer::new(tc, 0).into());
    let col = evo
        .get(tc, ck.into())
        .unwrap_or_else(|| v8::Integer::new(tc, 0).into());
    let err = evo
        .get(tc, ek.into())
        .unwrap_or_else(|| v8::null(tc).into());
    handler.call(tc, target.into(), &[msg, file, line, col, err])
}

fn callback_is_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Value>,
) -> bool {
    let Ok(cbo) = Local::<v8::Object>::try_from(cb) else {
        return true;
    };
    if let Some(cw) = crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, cbo) {
        return crate::webidl::dom::events_handlers::iframe_win_is_fully_active(scope, global, cw);
    }
    true
}

fn push_cb_win_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    has_win_event: bool,
    hide_win_event: bool,
    has_iframes: bool,
    cb_obj: Local<'_, v8::Object>,
    evo: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Value>)> {
    let ev_win = if has_iframes {
        crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, cb_obj)
            .or_else(|| has_win_event.then_some(global))?
    } else {
        has_win_event.then_some(global)?
    };
    let key = crate::realm_state::cached_ev_priv(scope, 3, b"diting#current-event");
    let prev = ev_win
        .get_private(scope, key)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let next: Local<v8::Value> = if hide_win_event {
        v8::undefined(scope).into()
    } else {
        evo.into()
    };
    let _ = ev_win.set_private(scope, key, next);
    Some((ev_win, prev))
}

fn restore_cb_win_event(
    scope: &mut v8::PinScope<'_, '_>,
    saved: Option<(Local<'_, v8::Object>, Local<'_, v8::Value>)>,
) {
    if let Some((ev_win, prev)) = saved {
        let key = crate::realm_state::cached_ev_priv(scope, 3, b"diting#current-event");
        let _ = ev_win.set_private(scope, key, prev);
    }
}

fn realm_has_win_event(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    if let Some(cached) =
        crate::realm_state::with_active_realm_ref(scope, |st| st.is_window_realm.get())
    {
        if cached >= 0 {
            return cached != 0;
        }
    }
    let wkey = s(scope, "Window");
    let has = global.has_own_property(scope, wkey.into()) == Some(true);
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.is_window_realm.set(i8::from(has));
    });
    has
}

fn legacy_event_type_alias(ty: &str) -> Option<&'static str> {
    match ty {
        "animationstart" => Some("webkitAnimationStart"),
        "animationiteration" => Some("webkitAnimationIteration"),
        "animationend" => Some("webkitAnimationEnd"),
        "transitionend" => Some("webkitTransitionEnd"),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)] // DOM §2.9 inner invoke carries phase, capture, and shadow window.event visibility flags
fn invoke<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    ev: &EventView<'a>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    ty_str: &str,
    on_key: Option<&str>,
    native_hooks: bool,
    has_win_event: bool,
    has_iframes: bool,
    phase: i32,
    capture_pass: bool,
    hide_win_event: bool,
    host_empty_stack: &mut Option<bool>,
) {
    let found = invoke_for_type(
        scope,
        h,
        ev,
        target,
        ty,
        ty_str,
        on_key,
        native_hooks,
        has_win_event,
        has_iframes,
        phase,
        capture_pass,
        hide_win_event,
        host_empty_stack,
    );
    // DOM §2.9 "invoke" step 6: if no matching listener ran for a trusted
    // standard animation/transition event on this target, retry with its
    // legacy `webkit*` alias while temporarily setting `event.type` to that alias.
    if !found && ev.truthy(scope, S_TRUSTED) && !ev.truthy(scope, S_IMMEDIATE) {
        if let Some(legacy) = legacy_event_type_alias(ty_str) {
            let legacy_ty = s(scope, legacy);
            let legacy_on_key = crate::webidl::dom::event_hooks::eh_inline_handler_key(legacy);
            ev.set(scope, S_TYPE, legacy_ty.into());
            let _ = invoke_for_type(
                scope,
                h,
                ev,
                target,
                legacy_ty,
                legacy,
                legacy_on_key.as_deref(),
                native_hooks,
                has_win_event,
                has_iframes,
                phase,
                capture_pass,
                hide_win_event,
                host_empty_stack,
            );
            ev.set(scope, S_TYPE, ty.into());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn invoke_for_type<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    ev: &EventView<'a>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    ty_str: &str,
    on_key: Option<&str>,
    native_hooks: bool,
    has_win_event: bool,
    has_iframes: bool,
    phase: i32,
    capture_pass: bool,
    hide_win_event: bool,
    host_empty_stack: &mut Option<bool>,
) -> bool {
    // Listener bookkeeping is optional here: DOM §2.9's inner invoke stamps
    // phase/currentTarget and fires the event handler IDL attribute
    // (`target.onfoo`) even when ZERO listeners are registered — a target no
    // addEventListener ever touched still runs its on* leg (`<body onload>`
    // pages register no window 'load' listeners at all).
    let l = store(scope, target, false).and_then(|st| list(scope, st, ty, false));
    // Spec: iterate a clone; listeners added during the walk do not run,
    // removed ones (flag) are skipped.
    let snapshot: Vec<Local<'a, v8::Array>> = match l {
        Some(l) => {
            let n = l.length();
            (0..n)
                .filter_map(|i| {
                    l.get_index(scope, i)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                })
                .collect()
        }
        None => Vec::new(),
    };
    if capture_pass && snapshot.is_empty() {
        return false;
    }
    let global_for_ty = scope.get_current_context().global(scope);
    let legacy_on_handler = ty_str == "error" && target.strict_equals(global_for_ty.into());
    let skip_fallback_handler = capture_pass
        || (native_hooks
            && !legacy_on_handler
            && crate::webidl::dom::event_hooks::eh_dom_node_definitely_no_handler(
                scope, target, on_key,
            ));
    if snapshot.is_empty() && skip_fallback_handler {
        return false;
    }
    ev.set_phase(scope, phase, target.into());
    // `window.onerror` keeps the legacy hook path: 5-argument spreading
    // `(message, source, line, col, error)` and its no-re-entry guard live in
    // the hook. Other targets (e.g. Worker.onerror) use registration-order
    // synced IDL listeners.
    let is_beforeunload = ty_str == "beforeunload";
    let is_win_error = ty_str == "error"
        && (target.strict_equals(global_for_ty.into())
            || (has_iframes
                && crate::webidl::dom::event_hooks::is_iframe_win_target(
                    scope,
                    global_for_ty,
                    target,
                )));
    let has_synced_on_prop = !legacy_on_handler
        && snapshot
            .iter()
            .any(|e| flag(scope, *e, E_ON_PROP) && !flag(scope, *e, E_REMOVED));
    let mut found_listener = false;
    // Fallback for event handler IDL attributes (`target.onfoo` or inline
    // HTML attributes) that were not registered via `sync_on_handler_listener`.
    if !skip_fallback_handler && !has_synced_on_prop && !ev.truthy(scope, S_IMMEDIATE) {
        if let Some((h_obj, hf)) =
            h.and_then(|h_obj| hook_fn(scope, h_obj, "handler").map(|hf| (h_obj, hf)))
        {
            let evv: Local<v8::Value> = ev.obj.into();
            if let Some(handler) = hf
                .call(scope, h_obj.into(), &[target.into(), evv])
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                found_listener = true;
                if !has_iframes
                    || (crate::webidl::dom::events_handlers::target_is_fully_active(
                        scope,
                        global_for_ty,
                        target,
                    ) && callback_is_fully_active(scope, global_for_ty, handler.into()))
                {
                    let inc_override = handler_incumbent(scope, handler.into(), target);
                    let global = global_for_ty;
                    let prev_inc = inc_override.map(|inc| {
                        let ik = s(scope, "diting#g:incumbentWindow");
                        let ipk = v8::Private::for_api(scope, Some(ik));
                        let prev_prop = global
                            .get_private(scope, ipk)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        let prev_cont = scope.get_continuation_preserved_embedder_data();
                        global.set_private(scope, ipk, inc);
                        scope.set_continuation_preserved_embedder_data(inc);
                        (ipk, prev_prop, prev_cont)
                    });
                    let saved_ev = push_cb_win_event(
                        scope,
                        global,
                        has_win_event,
                        hide_win_event,
                        has_iframes,
                        handler.into(),
                        ev.obj,
                    );
                    let use_5args = is_win_error && is_error_event_obj(scope, global, ev.obj);
                    {
                        v8::tc_scope!(let tc, scope);
                        maybe_pause_event_listener(tc, target, ty, handler.into());
                        let ret = diting_runtime::vm::without_cdp_bridge_privileged(|| {
                            if use_5args {
                                call_on_error_5args(tc, handler, target, ev.obj)
                            } else {
                                handler.call(tc, target.into(), &[evv])
                            }
                        });
                        // Legacy event-handler semantics (HTML §8.1.7.2):
                        // - `window.onerror` with ErrorEvent: `return true` cancels.
                        // - `beforeunload`: coerce non-null/undefined return value to
                        //   DOMString while `window.event` is still set.
                        // - All other `on*`: `return false` cancels cancelable events.
                        if let Some(r) = ret {
                            if use_5args {
                                if r.is_true()
                                    && ev.truthy(tc, S_CANCELABLE)
                                    && !ev.truthy(tc, S_PASSIVE)
                                {
                                    ev.set_bool(tc, S_PREVENTED, true);
                                }
                            } else if is_beforeunload {
                                if !r.is_null_or_undefined() {
                                    if let Some(coerced) = r.to_string(tc) {
                                        let rvk = s(tc, "returnValue");
                                        let cur_rv = ev
                                            .obj
                                            .get(tc, rvk.into())
                                            .filter(|v| v.is_string())
                                            .map(|v| v.to_rust_string_lossy(tc))
                                            .unwrap_or_default();
                                        if cur_rv.is_empty() {
                                            let _ = ev.obj.set(tc, rvk.into(), coerced.into());
                                        }
                                        if ev.truthy(tc, S_CANCELABLE) && !ev.truthy(tc, S_PASSIVE)
                                        {
                                            ev.set_bool(tc, S_PREVENTED, true);
                                        }
                                    }
                                }
                            } else if r.is_boolean()
                                && !r.is_true()
                                && ev.truthy(tc, S_CANCELABLE)
                                && !ev.truthy(tc, S_PASSIVE)
                            {
                                ev.set_bool(tc, S_PREVENTED, true);
                            }
                        }
                        if tc.has_caught() && !tc.has_terminated() {
                            let exc = tc.exception();
                            let msg = tc.message();
                            tc.reset();
                            if let Some(exc) = exc {
                                stamp_caught_err_loc(tc, exc, msg);
                                if let Some(child_win) =
                                    crate::webidl::iframe::iframe_context::object_iframe_win(
                                        tc,
                                        global,
                                        handler.into(),
                                    )
                                {
                                    crate::webidl::iframe::iframe_scripts::report_iframe_uncaught_error(
                                        tc, global, child_win, exc,
                                    );
                                } else {
                                    report(tc, h, exc);
                                }
                            }
                        }
                    }
                    restore_cb_win_event(scope, saved_ev);
                    if let Some((ipk, prev_prop, prev_cont)) = prev_inc {
                        global.set_private(scope, ipk, prev_prop);
                        scope.set_continuation_preserved_embedder_data(prev_cont);
                    }
                }
            }
        }
    }
    if snapshot.is_empty() {
        return found_listener;
    }
    if native_hooks {
        crate::webidl::dom::event_hooks::eh_enter_direct(scope, global_for_ty);
    } else if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "enter") {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[]);
        }
    }
    // HTML §8.1.4.4 "clean up after running script": microtask checkpoints run
    // between listeners ONLY when the outer JS execution stack is empty (host
    // dispatch). Memoize stack emptiness once per `dispatchEvent` rather than
    // capturing a V8 stack trace after every listener call.
    let need_host_mt_checkpoint = *host_empty_stack.get_or_insert_with(|| {
        !scope.is_execution_terminating()
            && v8::StackTrace::current_stack_trace(scope, 1)
                .is_none_or(|st| st.get_frame_count() == 0)
    });
    for e in snapshot {
        if flag(scope, e, E_REMOVED) || flag(scope, e, E_CAPTURE) != capture_pass {
            continue;
        }
        let is_on_prop = flag(scope, e, E_ON_PROP);
        if is_on_prop && legacy_on_handler {
            continue;
        }
        found_listener = true;
        if !is_on_prop && flag(scope, e, E_ONCE) {
            remove_entry_by(scope, target, ty, e);
        }
        let passive = flag(scope, e, E_PASSIVE);
        if passive {
            ev.set_bool(scope, S_PASSIVE, true);
        }
        let Some(cb) = e.get_index(scope, E_CB) else {
            continue;
        };
        if has_iframes
            && (!crate::webidl::dom::events_handlers::target_is_fully_active(
                scope,
                global_for_ty,
                target,
            ) || !callback_is_fully_active(scope, global_for_ty, cb))
        {
            if passive {
                ev.set_bool(scope, S_PASSIVE, false);
            }
            continue;
        }
        let inc_override = e
            .get_index(scope, E_INCUMBENT)
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| {
                Local::<v8::Object>::try_from(cb)
                    .ok()
                    .and_then(|co| handler_incumbent(scope, co, target))
            });
        let global = global_for_ty;
        let cb_obj_opt = Local::<v8::Object>::try_from(cb).ok();
        let cb_realm_ctx = if has_iframes {
            cb_obj_opt
                .and_then(|cbo| {
                    crate::webidl::iframe::iframe_context::object_realm_context(scope, global, cbo)
                })
                .filter(|c| *c != scope.get_current_context())
        } else {
            None
        };
        let prev_inc = inc_override.map(|inc| {
            let ik = s(scope, "diting#g:incumbentWindow");
            let ipk = v8::Private::for_api(scope, Some(ik));
            let prev_prop = global
                .get_private(scope, ipk)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let prev_cont = scope.get_continuation_preserved_embedder_data();
            global.set_private(scope, ipk, inc);
            scope.set_continuation_preserved_embedder_data(inc);
            (ipk, prev_prop, prev_cont)
        });
        let saved_ev = cb_obj_opt.and_then(|cbo| {
            push_cb_win_event(
                scope,
                global,
                has_win_event,
                hide_win_event,
                has_iframes,
                cbo,
                ev.obj,
            )
        });
        let mut missing_handle_event_ctx: Option<v8::Global<v8::Context>> = None;
        let mut cross_realm_exc: Option<v8::Global<v8::Value>> = None;
        if let Some(ctx) = cb_realm_ctx {
            v8::scope!(let hs, scope);
            let cs = &mut v8::ContextScope::new(hs, ctx);
            v8::tc_scope!(let tc, cs);
            let recv: Local<v8::Value> = target.into();
            let evv: Local<v8::Value> = ev.obj.into();
            if let Ok(f) = Local::<v8::Function>::try_from(cb) {
                maybe_pause_event_listener(tc, target, ty, cb);
                let ret =
                    diting_runtime::vm::without_cdp_bridge_privileged(|| f.call(tc, recv, &[evv]));
                if is_on_prop {
                    if let Some(r) = ret {
                        if is_beforeunload {
                            if !r.is_null_or_undefined() {
                                if let Some(coerced) = r.to_string(tc) {
                                    let rvk = s(tc, "returnValue");
                                    let cur_rv = ev
                                        .obj
                                        .get(tc, rvk.into())
                                        .filter(|v| v.is_string())
                                        .map(|v| v.to_rust_string_lossy(tc))
                                        .unwrap_or_default();
                                    if cur_rv.is_empty() {
                                        let _ = ev.obj.set(tc, rvk.into(), coerced.into());
                                    }
                                    if ev.truthy(tc, S_CANCELABLE) && !ev.truthy(tc, S_PASSIVE) {
                                        ev.set_bool(tc, S_PREVENTED, true);
                                    }
                                }
                            }
                        } else if r.is_boolean()
                            && !r.is_true()
                            && ev.truthy(tc, S_CANCELABLE)
                            && !ev.truthy(tc, S_PASSIVE)
                        {
                            ev.set_bool(tc, S_PREVENTED, true);
                        }
                    }
                }
            } else if let Ok(o) = Local::<v8::Object>::try_from(cb) {
                let k = s(tc, "handleEvent");
                match o
                    .get(tc, k.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    Some(hf) => {
                        maybe_pause_event_listener(tc, target, ty, cb);
                        diting_runtime::vm::without_cdp_bridge_privileged(|| {
                            hf.call(tc, o.into(), &[evv]);
                        });
                    }
                    None => {
                        if !tc.has_caught() {
                            let m = s(
                                tc,
                                "Failed to execute 'handleEvent' on 'EventListener': The provided callback is not callable.",
                            );
                            let ex = v8::Exception::type_error(tc, m);
                            tc.throw_exception(ex);
                        }
                    }
                }
            }
            if tc.has_caught() && !tc.has_terminated() {
                let exc = tc.exception();
                let msg = tc.message();
                tc.reset();
                if let Some(exc) = exc {
                    stamp_caught_err_loc(tc, exc, msg);
                    cross_realm_exc = Some(v8::Global::new(tc, exc));
                }
            }
        } else {
            v8::tc_scope!(let tc, scope);
            let recv: Local<v8::Value> = target.into();
            // listeners receive the EVENT OBJECT itself — the state array is
            // engine-internal storage and must never leak into page hands.
            let evv: Local<v8::Value> = ev.obj.into();
            if let Ok(f) = Local::<v8::Function>::try_from(cb) {
                maybe_pause_event_listener(tc, target, ty, cb);
                let ret =
                    diting_runtime::vm::without_cdp_bridge_privileged(|| f.call(tc, recv, &[evv]));
                if is_on_prop {
                    if let Some(r) = ret {
                        if is_beforeunload {
                            if !r.is_null_or_undefined() {
                                if let Some(coerced) = r.to_string(tc) {
                                    let rvk = s(tc, "returnValue");
                                    let cur_rv = ev
                                        .obj
                                        .get(tc, rvk.into())
                                        .filter(|v| v.is_string())
                                        .map(|v| v.to_rust_string_lossy(tc))
                                        .unwrap_or_default();
                                    if cur_rv.is_empty() {
                                        let _ = ev.obj.set(tc, rvk.into(), coerced.into());
                                    }
                                    if ev.truthy(tc, S_CANCELABLE) && !ev.truthy(tc, S_PASSIVE) {
                                        ev.set_bool(tc, S_PREVENTED, true);
                                    }
                                }
                            }
                        } else if r.is_boolean()
                            && !r.is_true()
                            && ev.truthy(tc, S_CANCELABLE)
                            && !ev.truthy(tc, S_PASSIVE)
                        {
                            ev.set_bool(tc, S_PREVENTED, true);
                        }
                    }
                }
            } else if let Ok(o) = Local::<v8::Object>::try_from(cb) {
                let k = s(tc, "handleEvent");
                match o
                    .get(tc, k.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    Some(hf) => {
                        maybe_pause_event_listener(tc, target, ty, cb);
                        diting_runtime::vm::without_cdp_bridge_privileged(|| {
                            hf.call(tc, o.into(), &[evv]);
                        });
                    }
                    None => {
                        if !tc.has_caught() {
                            if let Some(octx) = o
                                .get_creation_context(tc)
                                .filter(|c| *c != tc.get_current_context())
                            {
                                missing_handle_event_ctx = Some(v8::Global::new(tc, octx));
                            } else {
                                let m = s(
                                    tc,
                                    "Failed to execute 'handleEvent' on 'EventListener': The provided callback is not callable.",
                                );
                                let target_win_te = crate::webidl::core::v8_util::priv_get(
                                    tc,
                                    target,
                                    b"diting#mql:ownerWin",
                                )
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|w| {
                                    let raw_w =
                                        crate::webidl::iframe::iframe_context::unwrap_iframe_win(
                                            tc, w,
                                        );
                                    let g = crate::webidl::iframe::iframe_context::existing_child_global_for_win(
                                        tc, raw_w,
                                    )
                                    .or_else(|| {
                                        crate::webidl::iframe::iframe_context::child_global_for_win(
                                            tc, global, raw_w,
                                        )
                                    })
                                    .unwrap_or(w);
                                    let tk = s(tc, "TypeError");
                                    g.get(tc, tk.into())
                                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                                })
                                .and_then(|te| te.new_instance(tc, &[m.into()]))
                                .map(Local::<v8::Value>::from);
                                let ex = target_win_te
                                    .unwrap_or_else(|| v8::Exception::type_error(tc, m));
                                tc.throw_exception(ex);
                            }
                        }
                    }
                }
            }
            if tc.has_caught() && !tc.has_terminated() {
                let exc = tc.exception();
                let msg = tc.message();
                tc.reset();
                if let Some(exc) = exc {
                    stamp_caught_err_loc(tc, exc, msg);
                    let cb_child_win = cb_obj_opt.and_then(|cbo| {
                        crate::webidl::iframe::iframe_context::object_iframe_win(tc, global, cbo)
                    });
                    if let Some(child_win) = cb_child_win {
                        crate::webidl::iframe::iframe_scripts::report_iframe_uncaught_error(
                            tc, global, child_win, exc,
                        );
                    } else {
                        report(tc, h, exc);
                    }
                }
            }
        }
        if let Some(exc_g) = cross_realm_exc {
            let exc_l = Local::new(scope, &exc_g);
            let cb_child_win = cb_obj_opt.and_then(|cbo| {
                crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, cbo)
            });
            if let Some(child_win) = cb_child_win {
                crate::webidl::iframe::iframe_scripts::report_iframe_uncaught_error(
                    scope, global, child_win, exc_l,
                );
            } else {
                report(scope, h, exc_l);
            }
        }
        if let Some(octx_g) = missing_handle_event_ctx {
            let ex_g: v8::Global<v8::Value> = {
                v8::scope!(let hs, scope);
                let octx_l = Local::new(hs, &octx_g);
                let cs = &mut v8::ContextScope::new(hs, octx_l);
                let m = s(
                    cs,
                    "Failed to execute 'handleEvent' on 'EventListener': The provided callback is not callable.",
                );
                let ex = v8::Exception::type_error(cs, m);
                v8::Global::new(cs, ex)
            };
            let ex_l = Local::new(scope, &ex_g);
            let octx_l = Local::new(scope, &octx_g);
            let cg = octx_l.global(scope);
            let child_win = crate::webidl::iframe::iframe_context::win_for_child_global(scope, cg);
            if let Some(cw) = child_win {
                crate::webidl::iframe::iframe_scripts::report_iframe_uncaught_error(
                    scope, global, cw, ex_l,
                );
            } else {
                report(scope, h, ex_l);
            }
        }
        restore_cb_win_event(scope, saved_ev);
        if let Some((ipk, prev_prop, prev_cont)) = prev_inc {
            global.set_private(scope, ipk, prev_prop);
            scope.set_continuation_preserved_embedder_data(prev_cont);
        }
        if passive {
            ev.set_bool(scope, S_PASSIVE, false);
        }
        // HTML §8.1.4.4 "clean up after running script": when the JS execution
        // context stack is empty (host-dispatched event such as script `error`/
        // `load` or timer callback), perform a microtask checkpoint after each
        // event listener before invoking the next listener — EXCEPT during
        // `#report-the-error`, where all `error` listeners finish before the
        // checkpoint runs.
        if need_host_mt_checkpoint && !scope.is_execution_terminating() {
            let in_error_report =
                crate::webidl::core::v8_util::priv_get_bool(scope, global, b"diting#g:reporting")
                    || crate::webidl::core::v8_util::priv_get_bool(
                        scope,
                        global,
                        b"diting#in_w_onerror",
                    );
            if !in_error_report {
                // HTML §8.1.4.4 "clean up after running script": microtask
                // checkpoints execute with an empty JS stack, so clear any outer
                // Rust helper's `diting#g:incumbentWindow` / CPED (such as
                // `cb_post_msg_microtask`) while draining microtasks.
                let ik = s(scope, "diting#g:incumbentWindow");
                let ipk = v8::Private::for_api(scope, Some(ik));
                let prev_mt_prop = global
                    .get_private(scope, ipk)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let prev_mt_cont = scope.get_continuation_preserved_embedder_data();
                let u: Local<v8::Value> = v8::undefined(scope).into();
                global.set_private(scope, ipk, u);
                scope.set_continuation_preserved_embedder_data(u);
                diting_runtime::vm::perform_current_microtask_checkpoint(scope);
                global.set_private(scope, ipk, prev_mt_prop);
                scope.set_continuation_preserved_embedder_data(prev_mt_cont);
            }
        }
        if ev.truthy(scope, S_IMMEDIATE) {
            break;
        }
    }
    if native_hooks {
        crate::webidl::dom::event_hooks::eh_exit_direct(scope, global_for_ty);
    } else if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "exit") {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[]);
        }
    }
    found_listener
}

fn remove_entry_by<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    entry: Local<'a, v8::Array>,
) {
    if let (Some(cb), cap) = (entry.get_index(scope, E_CB), flag(scope, entry, E_CAPTURE)) {
        remove_entry(scope, target, ty, cb, cap);
    }
}

crate::webidl::core::v8_util::webidl_cb!(pub(super) fn dispatch(scope, args, mut rv) {
    let prefix = "Failed to execute 'dispatchEvent' on 'EventTarget'";
    let Some(target) = receiver(scope, args.this().into()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    if args.length() < 1 {
        throw_type(
            scope,
            &format!("{prefix}: 1 argument required, but only 0 present."),
        );
        return;
    }
    let h = hooks(scope);
    let evv = args.get(0);
    let Ok(evo) = Local::<v8::Object>::try_from(evv) else {
        throw_type(
            scope,
            &format!("{prefix}: parameter 1 is not of type 'Event'."),
        );
        return;
    };
    // The brand check is native: the event state private slot. A page
    // cannot forge it (no for_api symbols from script), so `{}` and other
    // look-alikes are rejected exactly like Chrome.
    let Some(ev) = EventView::new(scope, evo) else {
        throw_type(
            scope,
            &format!("{prefix}: parameter 1 is not of type 'Event'."),
        );
        return;
    };
    if ev.truthy(scope, S_DISPATCHED) {
        throw_dom(
            scope,
            &format!("{prefix}: The event is already being dispatched."),
            "InvalidStateError",
        );
        return;
    }
    if ev.truthy(scope, S_UNINITIALIZED) {
        throw_dom(
            scope,
            &format!("{prefix}: The event provided is uninitialized."),
            "InvalidStateError",
        );
        return;
    }
    if ev.truthy(scope, S_WAS_DISPATCHED) {
        ev.set_bool(scope, S_TRUSTED, false);
    }
    ev.set_bool(scope, S_WAS_DISPATCHED, true);
    ev.set_bool(scope, S_DISPATCHED, true);

    let ty = match ev.get(scope, S_TYPE).to_string(scope) {
        Some(t) => t,
        None => return,
    };
    ev.set(scope, S_TARGET, target.into());
    // (刀93) Chrome: a synthetic `unload` dispatch fires NOTHING. Unload
    // listeners live in Chrome's separate unload registry — window, document,
    // a div, a bare EventTarget, all zero on dispatchEvent (k93-fire3) — and
    // the onunload handler attribute is equally dead (k93-fire2 ul.hdl=0);
    // only the real page-unload pipeline reads that registry. The dispatch
    // itself still runs: target stamp, epilogue resets, true return.
    let dead_unload = !ev.truthy(scope, S_TRUSTED) && {
        let u: Local<v8::Value> = s(scope, "unload").into();
        let t: Local<v8::Value> = ty.into();
        t.strict_equals(u)
    };
    let mut flip: Option<Local<v8::Value>> = None;
    let mut clear_targets = false;
    let mut final_rel_override: Option<Local<v8::Object>> = None;
    let native_hooks = h.is_some_and(|h_obj| {
        crate::webidl::dom::event_hooks::is_native_event_hooks(scope, h_obj)
    });
    let ty_s = ty.to_rust_string_lossy(scope);
    if !dead_unload {
        // #335: window.event via private slot `diting#current-event` so
        // `[Replaceable]` author overrides (`window.event = ...`) are never
        // clobbered, workers never gain `self.event`, and shadow-tree listeners
        // observe `undefined`.
        let global = scope.get_current_context().global(scope);
        // HTML §6.4.4.1: trusted activation-triggering input events trigger
        // user activation on the target's owning window and ancestors.
        if ev.truthy(scope, S_TRUSTED) {
            let is_act_ev = match ty_s.as_str() {
                "click" | "mousedown" | "pointerdown" | "pointerup" | "keyup" | "touchend" => true,
                "keydown" => {
                    let kk = s(scope, "key");
                    !evo.get(scope, kk.into())
                        .filter(|v| v.is_string())
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == "Escape")
                }
                _ => false,
            };
            if is_act_ev {
                activate_window_user_activation(scope, global, target);
            }
        }
        let orig_target_in_shadow =
            crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, target);
        // Origin observation: fires once per dispatch, right after the target is
        // stamped (mouse offsetX/Y resolution for Nodes).
        if native_hooks {
            if !crate::webidl::dom::event_hooks::eh_origin_fast(scope, global, target, evo, &ty_s) {
                if let Some(h) = h {
                    if let Some(f) = hook_fn(scope, h, "origin") {
                        let u = v8::undefined(scope);
                        f.call(scope, u.into(), &[target.into(), evo.into()]);
                    }
                }
            }
        } else if let Some(h) = h {
            if let Some(f) = hook_fn(scope, h, "origin") {
                let u = v8::undefined(scope);
                f.call(scope, u.into(), &[target.into(), evo.into()]);
            }
        }

        // event path: target first, then ancestors through the fast direct DOM
        // parent walk (or parent hook fallback for shadow/iframe/custom targets).
        let mut path: Vec<Local<v8::Object>> = if native_hooks {
            if let Some(fast_path) =
                crate::webidl::dom::event_hooks::eh_build_path_fast(scope, global, target, &ty_s)
            {
                fast_path
            } else {
                let mut p = vec![target];
                if let Some(pf) = h.and_then(|h| hook_fn(scope, h, "parent")) {
                    let mut cur = target;
                    for _ in 0..4096 {
                        let u = v8::undefined(scope);
                        let next =
                            pf.call(scope, u.into(), &[cur.into(), evo.into(), target.into()]);
                        match next.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
                            Some(n) => {
                                p.push(n);
                                cur = n;
                            }
                            None => break,
                        }
                    }
                }
                p
            }
        } else {
            let mut p = vec![target];
            if let Some(pf) = h.and_then(|h| hook_fn(scope, h, "parent")) {
                let mut cur = target;
                for _ in 0..4096 {
                    let u = v8::undefined(scope);
                    let next = pf.call(scope, u.into(), &[cur.into(), evo.into(), target.into()]);
                    match next.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
                        Some(n) => {
                            p.push(n);
                            cur = n;
                        }
                        None => break,
                    }
                }
            }
            p
        };
        let _ = &mut path;
        let rel_in_shadow = if crate::webidl::dom::event_hooks::any_shadow_roots(scope) {
            let rk = s(scope, "relatedTarget");
            evo.get(scope, rk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|rt| crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, rt))
        } else {
            false
        };
        let has_shadow = orig_target_in_shadow
            || rel_in_shadow
            || crate::webidl::dom::event_hooks::path_has_shadow_root(scope, &path);
        if !orig_target_in_shadow && crate::webidl::dom::event_hooks::any_shadow_roots(scope) {
            final_rel_override =
                crate::webidl::dom::event_hooks::pre_dispatch_retarget_related(scope, evo, target);
        }
        // Snapshot per-entry shadow membership before any listener moves nodes.
        let path_in_shadow: Vec<bool> = if has_shadow {
            path.iter()
                .map(|&n| crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, n))
                .collect()
        } else {
            Vec::new()
        };
        if has_shadow {
            if let Some(&last_item) = path.last() {
                let last_rt =
                    crate::webidl::dom::event_hooks::retarget_for_current(scope, target, last_item);
                let last_rel_shadow = {
                    let rk = s(scope, "relatedTarget");
                    evo.get(scope, rk.into())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .is_some_and(|rel| {
                            let rrel = crate::webidl::dom::event_hooks::retarget_for_current(
                                scope, rel, last_item,
                            );
                            crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, rrel)
                        })
                };
                clear_targets = crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, last_rt)
                    || last_rel_shadow;
            }
        }
        // the path is the event's composedPath() for the duration of the dispatch
        let path_arr: Local<v8::Value> = if path.len() <= 16 {
            let u: Local<v8::Value> = v8::undefined(scope).into();
            let mut elems = [u; 16];
            for (i, o) in path.iter().enumerate() {
                elems[i] = (*o).into();
            }
            v8::Array::new_with_elements(scope, &elems[..path.len()]).into()
        } else {
            let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
            v8::Array::new_with_elements(scope, &elems).into()
        };
        ev.set(scope, S_PATH, path_arr);
        ev.set_bool(scope, S_PATH_DONE, false);
        // Activation pre-pass (the click pre-flip): an opaque token handed back
        // to activationPost in the epilogue. undefined = no activation arm.
        flip = if native_hooks && ty_s != "click" {
            None
        } else {
            h.and_then(|h| hook_fn(scope, h, "activationPre"))
                .and_then(|f| {
                    let u = v8::undefined(scope);
                    f.call(scope, u.into(), &[target.into(), ty.into()])
                })
                .filter(|v| !v.is_undefined() && !v.is_null())
        };

        let mut host_empty_stack: Option<bool> = None;
        let any_capture = crate::dom_wrapper::has_capture_listeners(scope);
        let has_win_event = realm_has_win_event(scope, global);
        let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
        let on_key_owned = crate::webidl::dom::event_hooks::eh_inline_handler_key(&ty_s);
        let on_key = on_key_owned.as_deref();
        if !has_shadow {
            // capture phase: root first (skipped completely when no capture
            // listeners have ever been registered in this realm).
            if any_capture {
                for i in (1..path.len()).rev() {
                    if ev.truthy(scope, S_STOPPED) {
                        break;
                    }
                    invoke(
                        scope,
                        h,
                        &ev,
                        path[i],
                        ty,
                        &ty_s,
                        on_key,
                        native_hooks,
                        has_win_event,
                        has_iframes,
                        1,
                        true,
                        false,
                        &mut host_empty_stack,
                    );
                }
                if !ev.truthy(scope, S_STOPPED) {
                    invoke(
                        scope,
                        h,
                        &ev,
                        path[0],
                        ty,
                        &ty_s,
                        on_key,
                        native_hooks,
                        has_win_event,
                        has_iframes,
                        2,
                        true,
                        false,
                        &mut host_empty_stack,
                    );
                }
            }
            // target: bubble listeners
            if !ev.truthy(scope, S_STOPPED) {
                invoke(
                    scope,
                    h,
                    &ev,
                    path[0],
                    ty,
                    &ty_s,
                    on_key,
                    native_hooks,
                    has_win_event,
                    has_iframes,
                    2,
                    false,
                    false,
                    &mut host_empty_stack,
                );
            }
            // bubble phase
            if ev.truthy(scope, S_BUBBLES) {
                for &cur in &path[1..] {
                    if ev.truthy(scope, S_STOPPED) {
                        break;
                    }
                    invoke(
                        scope,
                        h,
                        &ev,
                        cur,
                        ty,
                        &ty_s,
                        on_key,
                        native_hooks,
                        has_win_event,
                        has_iframes,
                        3,
                        false,
                        false,
                        &mut host_empty_stack,
                    );
                }
            }
        } else {
            let bubbles = ev.truthy(scope, S_BUBBLES);
            // capture phase: root down to path[1], with per-target retargeting
            for i in (1..path.len()).rev() {
                if ev.truthy(scope, S_STOPPED) {
                    break;
                }
                let cur = path[i];
                if crate::webidl::dom::event_hooks::should_suppress_related_target_at(
                    scope, evo, target, cur,
                ) {
                    continue;
                }
                let rt = crate::webidl::dom::event_hooks::retarget_for_current(scope, target, cur);
                let vis = crate::webidl::dom::event_hooks::visible_composed_path_for_current(
                    scope, &path, cur,
                );
                ev.set(scope, S_TARGET, rt.into());
                ev.set(scope, S_PATH, vis.into());
                let hide = path_in_shadow[i]
                    || crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, rt);
                let at_host_target = rt.strict_equals(cur.into());
                let phase = if at_host_target { 2 } else { 1 };
                invoke(
                    scope,
                    h,
                    &ev,
                    cur,
                    ty,
                    &ty_s,
                    on_key,
                    native_hooks,
                    has_win_event,
                    has_iframes,
                    phase,
                    true,
                    hide,
                    &mut host_empty_stack,
                );
                if at_host_target && !bubbles && !ev.truthy(scope, S_STOPPED) {
                    invoke(
                        scope,
                        h,
                        &ev,
                        cur,
                        ty,
                        &ty_s,
                        on_key,
                        native_hooks,
                        has_win_event,
                        has_iframes,
                        2,
                        false,
                        hide,
                        &mut host_empty_stack,
                    );
                }
            }
            // target: path[0]
            if !ev.truthy(scope, S_STOPPED)
                && !crate::webidl::dom::event_hooks::should_suppress_related_target_at(
                    scope, evo, target, path[0],
                )
            {
                let vis = crate::webidl::dom::event_hooks::visible_composed_path_for_current(
                    scope, &path, path[0],
                );
                ev.set(scope, S_TARGET, target.into());
                ev.set(scope, S_PATH, vis.into());
                invoke(
                    scope,
                    h,
                    &ev,
                    path[0],
                    ty,
                    &ty_s,
                    on_key,
                    native_hooks,
                    has_win_event,
                    has_iframes,
                    2,
                    true,
                    path_in_shadow[0],
                    &mut host_empty_stack,
                );
                if !ev.truthy(scope, S_STOPPED) {
                    invoke(
                        scope,
                        h,
                        &ev,
                        path[0],
                        ty,
                        &ty_s,
                        on_key,
                        native_hooks,
                        has_win_event,
                        has_iframes,
                        2,
                        false,
                        path_in_shadow[0],
                        &mut host_empty_stack,
                    );
                }
            }
            // bubble phase
            if bubbles {
                for i in 1..path.len() {
                    if ev.truthy(scope, S_STOPPED) {
                        break;
                    }
                    let cur = path[i];
                    if crate::webidl::dom::event_hooks::should_suppress_related_target_at(
                        scope, evo, target, cur,
                    ) {
                        continue;
                    }
                    let rt =
                        crate::webidl::dom::event_hooks::retarget_for_current(scope, target, cur);
                    let vis = crate::webidl::dom::event_hooks::visible_composed_path_for_current(
                        scope, &path, cur,
                    );
                    ev.set(scope, S_TARGET, rt.into());
                    ev.set(scope, S_PATH, vis.into());
                    let hide = path_in_shadow[i]
                        || crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, rt);
                    let phase = if rt.strict_equals(cur.into()) { 2 } else { 3 };
                    invoke(
                        scope,
                        h,
                        &ev,
                        cur,
                        ty,
                        &ty_s,
                        on_key,
                        native_hooks,
                        has_win_event,
                        has_iframes,
                        phase,
                        false,
                        hide,
                        &mut host_empty_stack,
                    );
                }
            }
            if let Some(&root_item) = path.last() {
                let final_rt =
                    crate::webidl::dom::event_hooks::retarget_for_current(scope, target, root_item);
                ev.set(scope, S_TARGET, final_rt.into());
            }
        }
    } // !dead_unload
      // dispatch epilogue: the spec clears the path; composedPath() returns
      // [] from here on (pathDone), not a recomputed walk.
    let nul = v8::null(scope);
    ev.set_phase(scope, 0, nul.into());
    ev.set_bool(scope, S_STOPPED, false);
    ev.set_bool(scope, S_IMMEDIATE, false);
    ev.set(scope, S_PATH, nul.into());
    ev.set_bool(scope, S_PATH_DONE, true);
    ev.set_bool(scope, S_DISPATCHED, false);
    if clear_targets {
        ev.set(scope, S_TARGET, nul.into());
        crate::webidl::dom::event_hooks::set_event_related_target(scope, evo, nul.into());
    } else if let Some(rel_ov) = final_rel_override {
        crate::webidl::dom::event_hooks::set_event_related_target(scope, evo, rel_ov.into());
    }
    let canceled = ev.truthy(scope, S_PREVENTED);
    // Activation epilogue: commit/cancel the flip and run post-click
    // activation. A boolean return overrides dispatchEvent's result (the
    // legacy checked-change arm returns early with !defaultPrevented).
    let mut ret = !canceled;
    let global_post = scope.get_current_context().global(scope);
    if native_hooks {
        if !crate::webidl::dom::event_hooks::eh_act_post_fast(
            scope,
            global_post,
            target,
            &ty_s,
            flip.is_some(),
        ) {
            if let Some(h) = h {
                if let Some(f) = hook_fn(scope, h, "activationPost") {
                    let u = v8::undefined(scope);
                    let tok = flip.unwrap_or_else(|| u.into());
                    if let Some(r) = f.call(scope, u.into(), &[target.into(), evo.into(), tok]) {
                        if r.is_boolean() {
                            ret = r.is_true();
                        }
                    }
                }
            }
        }
    } else if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "activationPost") {
            let u = v8::undefined(scope);
            let tok = flip.unwrap_or_else(|| u.into());
            if let Some(r) = f.call(scope, u.into(), &[target.into(), evo.into(), tok]) {
                if r.is_boolean() {
                    ret = r.is_true();
                }
            }
        }
    }
    rv.set_bool(ret);
});
