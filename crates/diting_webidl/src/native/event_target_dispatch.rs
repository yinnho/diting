//! Event dispatch algorithm (DOM Standard §2.9) split out of `event_target.rs`.

use super::event_target::listeners::{
    self, DispatchDepthGuard, EventTypeBuf, EventTypeRef, ListenerSnap, TypeBucketHandle,
};
use super::event_target::{
    handler_incumbent, hook_fn, notify_unregistered_custom, receiver, s,
    skip_fallback_handler_fast, throw_dom, throw_type,
};
use super::event_target_cdp::maybe_pause_event_listener;
use super::event_target_dispatch_helpers::{
    ActiveWinEventGuard, activate_window_user_activation, apply_on_prop_return, call_hook_noarg,
    call_on_error_5args, cb_iframe_win_and_ctx, dom_mutation_epoch_fast, fast_dispatch_realm_info,
    has_click_in_progress, has_stamped_incumbent_now, inline_handler_key_fast, is_error_event_obj,
    is_legacy_anim_or_trans_event, is_reporting_error_fast, legacy_event_type_alias,
    lookup_iframe_win_fallback_fast, mql_owner_type_error, push_incumbent_override,
    report_listener_exc, resolve_dispatch_hooks, resolve_parent_hook, restore_incumbent_override,
    stamp_caught_err_loc,
};
use crate::webidl::core::v8_util::{as_fn, as_obj, istr, priv_get_bool};
use crate::webidl::dom::event_hooks::{self, PathTargetKind};
use crate::webidl::iframe::iframe_context as ictx;
use v8::Local;

// ---- Event access (the only place dispatch touches event state) ---------

use super::event::{
    EventStateHandle, F_DISPATCHED, F_IMMEDIATE, F_NO_EVX, F_PATH_DONE, F_PREVENTED, F_STOPPED,
    F_TRUSTED, F_UNINITIALIZED, F_WAS_DISPATCHED, S_BUBBLES, S_CANCELABLE, S_COMPOSED,
    S_DISPATCHED, S_IMMEDIATE, S_PASSIVE, S_PATH_DONE, S_PREVENTED, S_STOPPED, S_TARGET, S_TRUSTED,
    S_TYPE, S_UNINITIALIZED, S_WAS_DISPATCHED, state_of,
};
use super::event_target_shadow::{
    ActiveCheckCache, ActivePathGuard, FastEventPath, LazyPath, build_fast_event_path,
    dispatch_shadow, resolve_lazy_target,
};

/// A branded event, viewed through its Oilpan `EventCppObj` state handle.
pub(super) struct EventView<'a> {
    pub(super) obj: Local<'a, v8::Object>,
    st: EventStateHandle<'a>,
}

impl<'a> EventView<'a> {
    #[inline]
    fn new(scope: &mut v8::PinScope<'a, '_>, obj: Local<'a, v8::Object>) -> Option<Self> {
        state_of(scope, obj).map(|st| EventView { obj, st })
    }
    #[inline]
    pub(super) fn get(&self, scope: &v8::PinScope<'a, '_>, i: u32) -> Local<'a, v8::Value> {
        self.st
            .get_index(scope, i)
            .unwrap_or_else(|| v8::undefined(scope).into())
    }
    #[inline]
    pub(super) fn set(&self, scope: &v8::PinScope<'_, '_>, i: u32, v: Local<'_, v8::Value>) {
        self.st.set_index(scope, i, v);
    }
    #[inline]
    pub(super) fn truthy(&self, scope: &v8::PinScope<'_, '_>, i: u32) -> bool {
        let ev = self.st.as_ref();
        match i {
            S_BUBBLES => ev.flag(super::event::F_BUBBLES),
            S_CANCELABLE => ev.flag(super::event::F_CANCELABLE),
            S_COMPOSED => ev.flag(super::event::F_COMPOSED),
            S_PREVENTED => ev.flag(F_PREVENTED),
            S_STOPPED => ev.flag(F_STOPPED),
            S_IMMEDIATE => ev.flag(F_IMMEDIATE),
            S_PASSIVE => ev.flag(super::event::F_PASSIVE),
            S_TRUSTED => ev.flag(F_TRUSTED),
            S_DISPATCHED => ev.flag(F_DISPATCHED),
            S_PATH_DONE => ev.flag(F_PATH_DONE),
            S_UNINITIALIZED => ev.flag(F_UNINITIALIZED),
            S_WAS_DISPATCHED => ev.flag(F_WAS_DISPATCHED),
            _ => self.st.get_index(scope, i).is_some_and(|v| v.is_true()),
        }
    }
    #[inline]
    pub(super) fn set_bool(&self, scope: &v8::PinScope<'_, '_>, i: u32, v: bool) {
        let ev = self.st.as_ref();
        match i {
            S_BUBBLES => ev.set_flag(super::event::F_BUBBLES, v),
            S_CANCELABLE => ev.set_flag(super::event::F_CANCELABLE, v),
            S_COMPOSED => ev.set_flag(super::event::F_COMPOSED, v),
            S_PREVENTED => ev.set_flag(F_PREVENTED, v),
            S_STOPPED => ev.set_flag(F_STOPPED, v),
            S_IMMEDIATE => ev.set_flag(F_IMMEDIATE, v),
            S_PASSIVE => ev.set_flag(super::event::F_PASSIVE, v),
            S_TRUSTED => ev.set_flag(F_TRUSTED, v),
            S_DISPATCHED => ev.set_flag(F_DISPATCHED, v),
            S_PATH_DONE => ev.set_flag(F_PATH_DONE, v),
            S_UNINITIALIZED => ev.set_flag(F_UNINITIALIZED, v),
            S_WAS_DISPATCHED => ev.set_flag(F_WAS_DISPATCHED, v),
            _ => {
                let bv: Local<v8::Value> = v8::Boolean::new(scope, v).into();
                self.st.set_index(scope, i, bv);
            }
        }
    }
    #[inline]
    fn set_phase(&self, scope: &v8::PinScope<'_, '_>, phase: i32, current: Local<'_, v8::Value>) {
        let ev = self.st.as_ref();
        ev.phase.set(phase);
        ev.set_current_target(scope, current);
    }
    #[inline]
    fn set_path_token(&self, scope: &v8::PinScope<'_, '_>, tok: i32) {
        self.st.as_ref().set_path_token(scope, tok);
    }
    #[inline]
    fn finish_dispatch(&self, scope: &v8::PinScope<'_, '_>) {
        let ev = self.st.as_ref();
        ev.phase.set(0);
        ev.set_current_target(scope, v8::null(scope).into());
        ev.clear_path(scope);
        let f = ev.flags.get();
        ev.flags
            .set((f & !(F_STOPPED | F_IMMEDIATE | F_DISPATCHED)) | F_PATH_DONE);
    }
    #[inline]
    fn ui_ptr(
        &self,
    ) -> Option<v8::cppgc::UnsafePtr<crate::webidl::dom::uievent_defs::UiEventCppObj>> {
        self.st.ui_ptr()
    }
    #[inline]
    fn has_no_evx(&self) -> bool {
        self.st.flag(F_NO_EVX)
    }
}

enum CbOutcome {
    Done,
    Terminated,
    CrossRealmExc(v8::Global<v8::Value>),
    MissingHandleEventCtx(v8::Global<v8::Context>),
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn call_listener_cb<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ctx: DispatchCtx<'a, '_>,
    target: Local<'a, v8::Object>,
    ev: &EventView<'a>,
    cb: Local<'a, v8::Value>,
    cb_iwin: Option<Local<'a, v8::Object>>,
    flags: u8,
) -> CbOutcome {
    if scope.is_execution_terminating() {
        return CbOutcome::Terminated;
    }
    let (is_on_prop, is_beforeunload, same_realm) =
        ((flags & 1) != 0, (flags & 2) != 0, (flags & 4) != 0);
    v8::tc_scope!(let tc, scope);
    let (recv, evv): (Local<v8::Value>, Local<v8::Value>) = (target.into(), ev.obj.into());
    let mut missing_ctx = None;
    if let Ok(f) = Local::<v8::Function>::try_from(cb) {
        maybe_pause_event_listener(tc, target, ctx.ty, cb);
        let ret = diting_runtime::vm::without_cdp_bridge_privileged(|| f.call(tc, recv, &[evv]));
        if is_on_prop
            && let Some(r) = ret
            && !tc.is_execution_terminating()
            && tc.can_continue()
        {
            apply_on_prop_return(tc, ev, is_beforeunload, r);
        }
    } else if let Ok(o) = Local::<v8::Object>::try_from(cb) {
        let k = istr(tc, b"handleEvent");
        if let Some(hf) = o.get(tc, k.into()).and_then(as_fn) {
            maybe_pause_event_listener(tc, target, ctx.ty, cb);
            diting_runtime::vm::without_cdp_bridge_privileged(|| {
                hf.call(tc, o.into(), &[evv]);
            });
        } else if !tc.has_caught() && !tc.is_execution_terminating() && tc.can_continue() {
            if same_realm
                && let Some(octx) = o
                    .get_creation_context(tc)
                    .filter(|c| *c != tc.get_current_context())
            {
                missing_ctx = Some(v8::Global::new(tc, octx));
            } else {
                let m = s(
                    tc,
                    "Failed to execute 'handleEvent' on 'EventListener': The provided callback is not callable.",
                );
                let te = same_realm
                    .then(|| mql_owner_type_error(tc, ctx.global, target, m))
                    .flatten();
                tc.throw_exception(te.unwrap_or_else(|| v8::Exception::type_error(tc, m)));
            }
        }
    }
    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
        diting_runtime::tc_reset_safe!(tc);
        return CbOutcome::Terminated;
    }
    if tc.has_caught() {
        let (exc, msg) = (tc.exception(), tc.message());
        diting_runtime::tc_reset_safe!(tc);
        if let Some(exc) = exc {
            stamp_caught_err_loc(tc, exc, msg);
            if same_realm {
                report_listener_exc(tc, ctx.global, ctx.h, ctx.native_hooks, cb_iwin, exc);
                if tc.is_execution_terminating() {
                    return CbOutcome::Terminated;
                }
            } else {
                return CbOutcome::CrossRealmExc(v8::Global::new(tc, exc));
            }
        }
    }
    missing_ctx.map_or(CbOutcome::Done, CbOutcome::MissingHandleEventCtx)
}

/// Invariant per-dispatch context shared across every `invoke()` call in a
/// single `dispatchEvent` (keeps `invoke()` compact and under rustfmt's
/// god-file cap).
#[derive(Clone, Copy)]
pub(super) struct DispatchCtx<'a, 's> {
    pub(super) global: Local<'a, v8::Object>,
    pub(super) h: Option<Local<'a, v8::Object>>,
    pub(super) et_listeners_priv: Local<'a, v8::Private>,
    pub(super) ty: Local<'a, v8::String>,
    pub(super) ty_s: &'s str,
    pub(super) ty_ref: EventTypeRef<'s>,
    pub(super) on_key: Option<&'s str>,
    pub(super) native_hooks: bool,
    pub(super) all_targets_fully_active: bool,
    pub(super) has_win_event: bool,
    pub(super) has_iframes: bool,
    pub(super) has_stamped_incumbent: bool,
    pub(super) has_membrane: bool,
}

pub(super) struct RunState<'a, 'b, 'p> {
    pub(super) lazy_path: &'b mut LazyPath<'a, 'p>,
    pub(super) host_empty_stack: &'b mut Option<bool>,
    pub(super) active_cache: &'b mut ActiveCheckCache<'a>,
    pub(super) any_listener_ran: &'b mut bool,
    pub(super) win_ev: &'b mut ActiveWinEventGuard<'a>,
}

pub(super) enum ListLookupCache<'a, 'b> {
    None,
    Record(&'b mut Option<TypeBucketHandle<'a>>, &'b mut bool),
    Reuse(Option<TypeBucketHandle<'a>>),
}

#[derive(Clone, Copy)]
pub(super) struct InvokeStep<'a> {
    pub(super) target: Local<'a, v8::Object>,
    pub(super) kind: PathTargetKind<'a>,
    pub(super) retargeted: Option<Local<'a, v8::Object>>,
    pub(super) scope_root: i32,
    pub(super) phase: i32,
    pub(super) capture: bool,
    pub(super) hide_win_event: bool,
    pub(super) dom_mut_unchanged: bool,
}

pub(super) fn invoke_with_cache<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ctx: DispatchCtx<'a, '_>,
    ev: &EventView<'a>,
    step: InvokeStep<'a>,
    run: &mut RunState<'a, '_, '_>,
    list_cache: ListLookupCache<'a, '_>,
) {
    if scope.is_execution_terminating() {
        return;
    }
    let found = invoke_for_type(scope, ctx, ev, step, run, list_cache);
    if !found
        && !scope.is_execution_terminating()
        && let Some(legacy) = legacy_event_type_alias(ctx.ty_s)
        && ev.truthy(scope, S_TRUSTED)
        && !ev.truthy(scope, S_IMMEDIATE)
    {
        let legacy_ty = s(scope, legacy);
        let legacy_on_key = inline_handler_key_fast(legacy);
        let legacy_ctx = DispatchCtx {
            ty: legacy_ty,
            ty_s: legacy,
            ty_ref: EventTypeRef::Utf8(legacy),
            on_key: legacy_on_key.as_deref(),
            ..ctx
        };
        ev.set(scope, S_TYPE, legacy_ty.into());
        let _ = invoke_for_type(scope, legacy_ctx, ev, step, run, ListLookupCache::None);
        if !scope.is_execution_terminating() {
            ev.set(scope, S_TYPE, ctx.ty.into());
        }
    }
}

#[inline]
fn invoke_for_type<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ctx: DispatchCtx<'a, '_>,
    ev: &EventView<'a>,
    step: InvokeStep<'a>,
    run: &mut RunState<'a, '_, '_>,
    list_cache: ListLookupCache<'a, '_>,
) -> bool {
    let (target, kind, capture_pass) = (step.target, step.kind, step.capture);
    let (global_for_ty, h, ty, ty_str, on_key) = (ctx.global, ctx.h, ctx.ty, ctx.ty_s, ctx.on_key);
    let (native_hooks, has_iframes) = (ctx.native_hooks, ctx.has_iframes);
    let bucket = match list_cache {
        ListLookupCache::Reuse(cached) => cached,
        mut mode => {
            let st_opt = listeners::get_store_for_dispatch(
                scope,
                target,
                kind,
                ctx.et_listeners_priv,
                ctx.has_membrane,
            );
            let found_b = st_opt.and_then(|st| st.find_bucket(ctx.ty_ref));
            if let ListLookupCache::Record(slot, is_empty) = &mut mode {
                if found_b.is_none_or(|b| b.live_count() == 0) {
                    **is_empty = true;
                } else {
                    **slot = found_b;
                }
            }
            found_b
        }
    };
    let n_listeners = bucket.map_or(0, |b| b.live_count());
    if capture_pass && n_listeners == 0 {
        return false;
    }
    let legacy_on_handler = ty_str == "error"
        && (matches!(kind, PathTargetKind::MainWin) || target.strict_equals(global_for_ty.into()));
    let mut pre_fallback_handler: Option<Local<'a, v8::Function>> = None;
    let skip_fallback_handler = if capture_pass {
        true
    } else if native_hooks && !legacy_on_handler {
        if let PathTargetKind::IframeWin(raw_iwin) = kind {
            pre_fallback_handler =
                lookup_iframe_win_fallback_fast(scope, global_for_ty, raw_iwin, ty_str, on_key);
            pre_fallback_handler.is_none()
        } else {
            skip_fallback_handler_fast(
                scope,
                global_for_ty,
                target,
                ty_str,
                on_key,
                kind,
                *run.any_listener_ran && !step.dom_mut_unchanged,
            )
        }
    } else {
        false
    };
    if n_listeners == 0 && skip_fallback_handler {
        return false;
    }
    let snapshot = match bucket {
        Some(b) if n_listeners > 0 => ListenerSnap::collect(b, capture_pass),
        _ => ListenerSnap::Empty,
    };
    let snap_slice = snapshot.as_slice();
    if skip_fallback_handler && snap_slice.is_empty() {
        return false;
    }
    // Pin all snapshot entries in Oilpan before any fallback handler or user JS
    // listener executes so mid-dispatch removal + GC can never sweep a snapshot entry.
    let depth_guard = (!snap_slice.is_empty())
        .then(|| bucket.map(|b| DispatchDepthGuard::enter(b.store)))
        .flatten();
    if let Some(rt) = step.retargeted {
        ev.set(scope, S_TARGET, rt.into());
    }
    run.lazy_path
        .materialize_for(scope, ev, target, step.scope_root);
    ev.set_phase(scope, step.phase, target.into());
    let is_beforeunload = ty_str == "beforeunload";
    let mut found_listener = false;
    let mut inc_priv: Option<Local<'a, v8::Private>> = None;
    if !skip_fallback_handler && !ev.truthy(scope, S_IMMEDIATE) {
        let has_synced_on_prop =
            !legacy_on_handler && snap_slice.iter().any(|e| e.is_on_prop() && !e.is_removed());
        let fallback_handler = if has_synced_on_prop {
            None
        } else if pre_fallback_handler.is_some() {
            pre_fallback_handler
        } else if native_hooks {
            event_hooks::eh_lookup_handler_direct(
                scope,
                global_for_ty,
                target,
                ty_str,
                on_key,
                kind,
                *run.any_listener_ran,
                ctx.all_targets_fully_active,
            )
        } else {
            h.and_then(|h_obj| hook_fn(scope, h_obj, "handler").map(|hf| (h_obj, hf)))
                .and_then(|(h_obj, hf)| {
                    let evv: Local<v8::Value> = ev.obj.into();
                    hf.call(scope, h_obj.into(), &[target.into(), evv])
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                })
        };
        if let Some(handler) = fallback_handler {
            let is_win_error = ty_str == "error"
                && (matches!(kind, PathTargetKind::MainWin | PathTargetKind::IframeWin(_))
                    || target.strict_equals(global_for_ty.into())
                    || (has_iframes
                        && matches!(kind, PathTargetKind::Generic)
                        && event_hooks::is_iframe_win_target(scope, global_for_ty, target)));
            let evv: Local<v8::Value> = ev.obj.into();
            found_listener = true;
            let handler_iwin = has_iframes
                .then(|| ictx::object_iframe_win(scope, global_for_ty, handler.into()))
                .flatten();
            let handler_active = !has_iframes
                || (run.active_cache.check_target(scope, global_for_ty, target)
                    && handler_iwin
                        .is_none_or(|cw| run.active_cache.check_cb_win(scope, global_for_ty, cw)));
            if handler_active {
                let inc_override = handler_incumbent(scope, handler.into(), target);
                let global = global_for_ty;
                let prev_inc = push_incumbent_override(scope, global, &mut inc_priv, inc_override);
                run.win_ev
                    .set_for_cb(scope, ctx, step.hide_win_event, handler_iwin, ev.obj);
                let use_5args = is_win_error && is_error_event_obj(scope, global, ev.obj);
                let mut terminated = false;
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
                    *run.any_listener_ran = true;
                    run.active_cache.invalidate();
                    if tc.has_terminated() || tc.is_execution_terminating() || !tc.can_continue() {
                        diting_runtime::tc_reset_safe!(tc);
                        terminated = true;
                    } else {
                        if let Some(r) = ret {
                            if use_5args {
                                if r.is_true()
                                    && ev.truthy(tc, S_CANCELABLE)
                                    && !ev.truthy(tc, S_PASSIVE)
                                {
                                    ev.set_bool(tc, S_PREVENTED, true);
                                }
                            } else {
                                apply_on_prop_return(tc, ev, is_beforeunload, r);
                            }
                        }
                        if tc.has_terminated()
                            || tc.is_execution_terminating()
                            || !tc.can_continue()
                        {
                            diting_runtime::tc_reset_safe!(tc);
                            terminated = true;
                        } else if tc.has_caught() {
                            let (exc, msg) = (tc.exception(), tc.message());
                            diting_runtime::tc_reset_safe!(tc);
                            if let Some(exc) = exc {
                                stamp_caught_err_loc(tc, exc, msg);
                                report_listener_exc(tc, global, h, native_hooks, handler_iwin, exc);
                                if tc.is_execution_terminating() {
                                    terminated = true;
                                }
                            }
                        }
                    }
                }
                restore_incumbent_override(scope, global, prev_inc);
                if terminated || scope.is_execution_terminating() {
                    if let Some(g) = depth_guard {
                        g.finish(scope);
                    }
                    return found_listener;
                }
            }
        }
    }
    if snap_slice.is_empty() {
        if let Some(g) = depth_guard {
            g.finish(scope);
        }
        return found_listener;
    }
    if native_hooks {
        event_hooks::eh_enter_direct(scope, global_for_ty);
    } else {
        call_hook_noarg(scope, h, "enter");
    }
    let need_host_mt_checkpoint = *run.host_empty_stack.get_or_insert_with(|| {
        !scope.is_execution_terminating()
            && v8::StackTrace::current_stack_trace(scope, 1)
                .is_none_or(|st| st.get_frame_count() == 0)
    });
    let dom_or_main_kind = matches!(
        kind,
        PathTargetKind::DomNode { .. }
            | PathTargetKind::MainDoc
            | PathTargetKind::MainWin
            | PathTargetKind::IframeDoc
    );
    for (entry_idx, &entry) in snap_slice.iter().enumerate() {
        if scope.is_execution_terminating() {
            break;
        }
        if entry.is_removed() {
            continue;
        }
        let is_on_prop = entry.is_on_prop();
        if is_on_prop && legacy_on_handler {
            continue;
        }
        let is_once = !is_on_prop && entry.is_once();
        let passive = entry.is_passive();
        let Some(cb) = entry.cb(scope) else {
            continue;
        };
        let entry_inc = entry.incumbent(scope);
        found_listener = true;
        if is_once
            && let Some(b) = bucket
            && b.mark_entry_removed_in_dispatch(scope, entry)
        {
            notify_unregistered_custom(scope, h, native_hooks, target, ty);
        }
        if passive {
            ev.set_bool(scope, S_PASSIVE, true);
        }
        let global = global_for_ty;
        let cb_obj_opt = Local::<v8::Object>::try_from(cb).ok();
        let (cb_iwin, cb_realm_ctx) = if has_iframes {
            cb_obj_opt
                .map(|cbo| cb_iframe_win_and_ctx(scope, global, cbo))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        if has_iframes
            && (!run.active_cache.check_target(scope, global, target)
                || cb_iwin.is_some_and(|cw| !run.active_cache.check_cb_win(scope, global, cw)))
        {
            if passive {
                ev.set_bool(scope, S_PASSIVE, false);
            }
            continue;
        }
        let inc_override = entry_inc
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| {
                let no_stamped = (!ctx.has_stamped_incumbent && !*run.any_listener_ran)
                    || !has_stamped_incumbent_now(scope);
                if dom_or_main_kind && no_stamped {
                    None
                } else if let PathTargetKind::IframeWin(raw_iwin) = kind
                    && no_stamped
                {
                    Some(raw_iwin.into())
                } else {
                    cb_obj_opt.and_then(|co| handler_incumbent(scope, co, target))
                }
            });
        let prev_inc = push_incumbent_override(scope, global, &mut inc_priv, inc_override);
        if cb_obj_opt.is_some() {
            run.win_ev
                .set_for_cb(scope, ctx, step.hide_win_event, cb_iwin, ev.obj);
        }
        let cb_flags = u8::from(is_on_prop) | (u8::from(is_beforeunload) << 1);
        let outcome = match cb_realm_ctx {
            Some(cb_ctx) => {
                v8::scope!(let hs, scope);
                let cs = &mut v8::ContextScope::new(hs, cb_ctx);
                call_listener_cb(cs, ctx, target, ev, cb, cb_iwin, cb_flags)
            }
            None => call_listener_cb(scope, ctx, target, ev, cb, cb_iwin, cb_flags | 4),
        };
        *run.any_listener_ran = true;
        run.active_cache.invalidate();
        let mut terminated = false;
        match outcome {
            CbOutcome::Done => {}
            CbOutcome::Terminated => {
                terminated = true;
            }
            CbOutcome::CrossRealmExc(exc_g) => {
                report_listener_exc(
                    scope,
                    global,
                    h,
                    native_hooks,
                    cb_iwin,
                    Local::new(scope, &exc_g),
                );
                terminated = scope.is_execution_terminating();
            }
            CbOutcome::MissingHandleEventCtx(octx_g) => {
                let ex_g: v8::Global<v8::Value> = {
                    v8::scope!(let hs, scope);
                    let cs = &mut v8::ContextScope::new(hs, Local::new(hs, &octx_g));
                    let m = s(
                        cs,
                        "Failed to execute 'handleEvent' on 'EventListener': The provided callback is not callable.",
                    );
                    v8::Global::new(cs, v8::Exception::type_error(cs, m))
                };
                let cg = Local::new(scope, &octx_g).global(scope);
                let child_win = ictx::win_for_child_global(scope, cg);
                report_listener_exc(
                    scope,
                    global,
                    h,
                    native_hooks,
                    child_win,
                    Local::new(scope, &ex_g),
                );
                terminated = scope.is_execution_terminating();
            }
        }
        restore_incumbent_override(scope, global, prev_inc);
        if passive && !terminated && !scope.is_execution_terminating() {
            ev.set_bool(scope, S_PASSIVE, false);
        }
        if terminated || scope.is_execution_terminating() {
            break;
        }
        if need_host_mt_checkpoint
            && !scope.is_execution_terminating()
            && !is_reporting_error_fast(scope, global)
            && (ctx.has_win_event || !priv_get_bool(scope, global, b"diting#in_w_onerror"))
        {
            run.win_ev.restore(scope);
            let u: Local<v8::Value> = v8::undefined(scope).into();
            let prev_mt = push_incumbent_override(scope, global, &mut inc_priv, Some(u));
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
            restore_incumbent_override(scope, global, prev_mt);
            if scope.is_execution_terminating() {
                break;
            }
        }
        if entry_idx + 1 < snap_slice.len() && ev.truthy(scope, S_IMMEDIATE) {
            break;
        }
    }
    if let Some(g) = depth_guard {
        g.finish(scope);
    }
    if native_hooks {
        event_hooks::eh_exit_direct(scope, global_for_ty);
    } else if !scope.is_execution_terminating() {
        call_hook_noarg(scope, h, "exit");
    }
    found_listener
}

pub(super) fn dispatch_direct<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    evo: Local<'a, v8::Object>,
) -> Option<bool> {
    if scope.is_execution_terminating() {
        return None;
    }
    let prefix = "Failed to execute 'dispatchEvent' on 'EventTarget'";
    let global = scope.get_current_context().global(scope);
    let (
        [_, et_listeners_priv, hooks_priv, cur_ev_priv],
        has_win_event,
        has_stamped_incumbent,
        hooks_nat,
    ) = fast_dispatch_realm_info(scope, global);
    let (h, native_hooks) = resolve_dispatch_hooks(scope, global, hooks_priv, hooks_nat);
    let Some(ev) = EventView::new(scope, evo) else {
        throw_type(
            scope,
            &format!("{prefix}: parameter 1 is not of type 'Event'."),
        );
        return None;
    };
    if ev.truthy(scope, S_DISPATCHED) {
        throw_dom(
            scope,
            &format!("{prefix}: The event is already being dispatched."),
            "InvalidStateError",
        );
        return None;
    }
    if ev.truthy(scope, S_UNINITIALIZED) {
        throw_dom(
            scope,
            &format!("{prefix}: The event provided is uninitialized."),
            "InvalidStateError",
        );
        return None;
    }
    if ev.truthy(scope, S_WAS_DISPATCHED) {
        ev.set_bool(scope, S_TRUSTED, false);
    }
    ev.set_bool(scope, S_WAS_DISPATCHED, true);
    ev.set_bool(scope, S_DISPATCHED, true);

    let ty_raw = ev.get(scope, S_TYPE);
    let ty = Local::<v8::String>::try_from(ty_raw)
        .ok()
        .or_else(|| ty_raw.to_string(scope))?;
    let ty_buf = EventTypeBuf::from_v8_str(scope, ty);
    let ty_ref = ty_buf.as_ref();
    let ty_s: &str = ty_buf.as_str().unwrap_or("");
    let is_trusted = ev.truthy(scope, S_TRUSTED);

    // Inline pre-dispatch DOM/CSS state hook (replaces `cb_dispatch_event_state_hook`).
    let (is_reset, trusted_select_click_nid) =
        crate::webidl::cssom::css_state::on_dispatch_event_state_pre(
            scope, global, target, evo, is_trusted, ty_s,
        );

    ev.set(scope, S_TARGET, target.into());
    // (刀93) Chrome: a synthetic `unload` dispatch fires NOTHING.
    let dead_unload = !is_trusted && ty_s == "unload";
    let mut flip: Option<Local<v8::Value>> = None;
    let mut click_tok: Option<crate::webidl::dom::event_subclasses::ClickActToken<'a>> = None;
    let mut click_in_progress = false;
    let mut clear_targets = false;
    let mut final_rel_override: Option<Local<v8::Object>> = None;
    let mut active_path_guard: Option<ActivePathGuard> = None;
    let mut win_ev = ActiveWinEventGuard::new(cur_ev_priv);
    if !dead_unload {
        // HTML §6.4.4.1: trusted activation-triggering input events trigger user activation.
        if is_trusted {
            let is_act_ev = match ty_s {
                "click" | "mousedown" | "pointerdown" | "pointerup" | "keyup" | "touchend" => true,
                "keydown" => !crate::webidl::dom::uievent_api::keyboard_event_key_fast(scope, evo)
                    .map(|k| k == "Escape")
                    .unwrap_or_else(|| {
                        let kk = crate::webidl::core::v8_util::istr(scope, b"key");
                        evo.get(scope, kk.into())
                            .filter(|v| v.is_string())
                            .is_some_and(|v| v.to_rust_string_lossy(scope) == "Escape")
                    }),
                _ => false,
            };
            if is_act_ev {
                activate_window_user_activation(scope, global, target);
            }
        }

        let composed = ev.truthy(scope, S_COMPOSED);
        let on_key_owned = inline_handler_key_fast(ty_s);
        let on_key = on_key_owned.as_deref();
        let fast_path_opt = if native_hooks {
            build_fast_event_path(scope, global, target, ty_s, on_key, composed)
        } else {
            None
        };

        if native_hooks {
            let start_nid_hint = fast_path_opt.as_ref().and_then(|fp| fp.start_nid);
            event_hooks::eh_origin_direct(scope, global, target, evo, ty_s, start_nid_hint);
        } else if let Some(h) = h
            && let Some(f) = hook_fn(scope, h, "origin")
        {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[target.into(), evo.into()]);
        }

        let used_fast_path = fast_path_opt.is_some();
        let mut fp = fast_path_opt.unwrap_or_else(|| {
            let mut p = vec![target];
            if let Some(pf) = resolve_parent_hook(scope, global, h, hooks_priv) {
                let mut cur = target;
                for _ in 0..4096 {
                    let u = v8::undefined(scope);
                    let next = pf.call(scope, u.into(), &[cur.into(), evo.into(), target.into()]);
                    let Some(n) = next.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                        break;
                    };
                    p.push(n);
                    cur = n;
                }
            }
            let orig_in_s = event_hooks::is_in_shadow_tree(scope, target);
            let p_has_s = orig_in_s || event_hooks::path_has_shadow_root(scope, &p);
            let kinds = vec![PathTargetKind::Generic; p.len()];
            FastEventPath {
                path: p,
                lazy_objs: Vec::new(),
                kinds,
                raw_nids: Vec::new(),
                append_global: false,
                tail_objs: Vec::new(),
                lazy_tail: None,
                meta: Vec::new(),
                shadow_links: Vec::new(),
                has_shadow: p_has_s,
                has_closed_shadow: p_has_s,
                orig_target_in_shadow: orig_in_s,
                all_targets_fully_active: !p_has_s,
                iframe_win: None,
                start_nid: None,
                has_listener_mask: u64::MAX,
                has_listener_overflow: Vec::new(),
                path_listener_epoch: 0,
                path_dom_mut_epoch: 0,
            }
        });

        let any_sr = crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.0.has_shadow_roots())
            .unwrap_or_else(|| event_hooks::any_shadow_roots(scope));
        let rel_obj = if any_sr {
            if let Some(ui_ptr) = ev.ui_ptr() {
                // SAFETY: `evo` is rooted in this scope, keeping `EventCppObj` & `UiEventCppObj` alive.
                let ui = unsafe { ui_ptr.as_ref() };
                if ui.has_related_target() {
                    ui.related_target
                        .get(scope)
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(as_obj)
                } else {
                    let rk = istr(scope, b"relatedTarget");
                    if evo.has_own_property(scope, rk.into()) == Some(true) {
                        evo.get(scope, rk.into())
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(as_obj)
                    } else {
                        None
                    }
                }
            } else if ev.has_no_evx() {
                let rk = istr(scope, b"relatedTarget");
                if evo.has_own_property(scope, rk.into()) == Some(true) {
                    evo.get(scope, rk.into())
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(as_obj)
                } else {
                    None
                }
            } else {
                crate::webidl::dom::event_hooks::raw_event_related_target(scope, global, evo)
            }
        } else {
            None
        };
        let rel_in_shadow =
            rel_obj.is_some_and(|rt| crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, rt));
        let has_shadow = fp.has_shadow || rel_in_shadow;

        ev.set_bool(scope, S_PATH_DONE, false);
        let bubbles = ev.truthy(scope, S_BUBBLES);
        if native_hooks {
            if ty_s == "click" {
                click_in_progress = has_click_in_progress(scope, target);
                let is_click_node = fp.start_nid.is_some()
                    || crate::webidl::core::v8_util::prop_i32(scope, target, "nodeType")
                        .is_some_and(|n| n > 0);
                if is_click_node && !click_in_progress {
                    click_tok = crate::webidl::dom::event_subclasses::act_pre_click_direct(
                        scope, global, target, evo, bubbles, composed,
                    );
                }
            }
        } else {
            flip = h
                .and_then(|h| hook_fn(scope, h, "activationPre"))
                .and_then(|f| {
                    let u = v8::undefined(scope);
                    f.call(scope, u.into(), &[target.into(), ty.into()])
                })
                .filter(|v| !v.is_undefined() && !v.is_null());
        }

        let mut host_empty_stack: Option<bool> = None;
        let mut any_listener_ran = false;
        let any_capture = crate::dom_wrapper::has_capture_listeners(scope);
        let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
        let mut active_cache = ActiveCheckCache::new(
            fp.all_targets_fully_active.then_some(true),
            fp.iframe_win.filter(|_| fp.all_targets_fully_active),
        );
        let dctx = DispatchCtx {
            global,
            h,
            et_listeners_priv,
            ty,
            ty_s,
            ty_ref,
            on_key,
            native_hooks,
            all_targets_fully_active: fp.all_targets_fully_active,
            has_win_event,
            has_iframes,
            has_stamped_incumbent,
            has_membrane: crate::dom_wrapper::has_membrane_objects(scope),
        };

        if !has_shadow {
            let mut lazy_path = if used_fast_path {
                let first_ov = if fp.raw_nids.is_empty() {
                    (!fp.append_global
                        && fp.tail_objs.is_empty()
                        && matches!(
                            fp.lazy_tail,
                            None | Some(super::event_target_shadow::LazyPathTail::None)
                        ))
                    .then_some(target)
                } else {
                    target.is_proxy().then_some(target)
                };
                let (guard, token) = ActivePathGuard::push_fast(
                    scope,
                    first_ov,
                    &fp.raw_nids,
                    fp.lazy_tail,
                    &fp.tail_objs,
                );
                active_path_guard = Some(guard);
                ev.set_path_token(scope, token);
                LazyPath::Token
            } else {
                LazyPath::Shared {
                    path: &fp.path,
                    built: None,
                    stamped: false,
                }
            };
            let n = if used_fast_path {
                fp.lazy_objs.len()
            } else {
                fp.path.len()
            };
            let mut stopped = ev.truthy(scope, S_STOPPED);
            let is_legacy_ev = is_legacy_anim_or_trans_event(ty_s);
            let target_is_proxy = target.is_proxy();
            let cap_listener_epoch = listeners::listener_mut_epoch(scope);
            let mut cap_empty_mask = 0u64;
            let mut cap_lists: [Option<TypeBucketHandle<'a>>; 32] = [None; 32];
            let mut fire = |sc: &mut v8::PinScope<'a, '_>, idx: usize, phase: i32, cap: bool| {
                if sc.is_execution_terminating() {
                    return true;
                }
                let kind = fp.kinds[idx];
                let cur_l_ep = listeners::listener_mut_epoch(sc);
                let dom_unchanged = !any_listener_ran
                    || on_key.is_none()
                    || (fp.path_dom_mut_epoch != 0
                        && dom_mutation_epoch_fast(sc) == fp.path_dom_mut_epoch);
                if used_fast_path
                    && native_hooks
                    && !is_legacy_ev
                    && (idx > 0 || !target_is_proxy)
                    && cur_l_ep == fp.path_listener_epoch
                    && let PathTargetKind::DomNode {
                        has_inline_attr, ..
                    } = kind
                    && !fp.has_listener(idx)
                    && (cap || (!has_inline_attr && dom_unchanged))
                {
                    if cap && idx < 32 {
                        cap_empty_mask |= 1u64 << idx;
                    }
                    return false;
                }
                let cur = if used_fast_path {
                    resolve_lazy_target(
                        sc,
                        global,
                        fp.lazy_objs[idx],
                        fp.raw_nids.get(idx).copied(),
                        any_listener_ran && (cur_l_ep != fp.path_listener_epoch || !dom_unchanged),
                        cap,
                        on_key,
                    )
                } else {
                    Some(fp.path[idx])
                };
                let Some(cur) = cur else { return false };
                let prev_ran = any_listener_ran;
                let step = InvokeStep {
                    target: cur,
                    kind,
                    retargeted: None,
                    scope_root: -1,
                    phase,
                    capture: cap,
                    hide_win_event: false,
                    dom_mut_unchanged: dom_unchanged,
                };
                let cap_cache_valid = any_capture && cur_l_ep == cap_listener_epoch;
                let mut is_empty = false;
                let mode = if !cap_cache_valid || idx >= 32 {
                    ListLookupCache::None
                } else if cap {
                    ListLookupCache::Record(&mut cap_lists[idx], &mut is_empty)
                } else if (cap_empty_mask & (1u64 << idx)) != 0 {
                    ListLookupCache::Reuse(None)
                } else if cap_lists[idx].is_some() {
                    ListLookupCache::Reuse(cap_lists[idx])
                } else {
                    ListLookupCache::None
                };
                let mut run = RunState {
                    lazy_path: &mut lazy_path,
                    host_empty_stack: &mut host_empty_stack,
                    active_cache: &mut active_cache,
                    any_listener_ran: &mut any_listener_ran,
                    win_ev: &mut win_ev,
                };
                invoke_with_cache(sc, dctx, &ev, step, &mut run, mode);
                if sc.is_execution_terminating() {
                    return true;
                }
                if cap
                    && is_empty
                    && idx < 32
                    && listeners::listener_mut_epoch(sc) == cap_listener_epoch
                {
                    cap_empty_mask |= 1u64 << idx;
                }
                (any_listener_ran || prev_ran) && ev.truthy(sc, S_STOPPED)
            };
            if any_capture && !stopped && !scope.is_execution_terminating() {
                stopped = (1..n).rev().any(|i| fire(scope, i, 1, true)) || fire(scope, 0, 2, true);
            }
            if !stopped
                && !scope.is_execution_terminating()
                && !fire(scope, 0, 2, false)
                && bubbles
                && !scope.is_execution_terminating()
            {
                let _ = (1..n).any(|i| fire(scope, i, 3, false));
            }
        } else {
            if used_fast_path && fp.path.is_empty() && !fp.lazy_objs.is_empty() {
                fp.path.reserve(fp.lazy_objs.len());
                for (idx, opt_o) in fp.lazy_objs.iter().enumerate() {
                    if let Some(o) = opt_o {
                        fp.path.push(*o);
                    } else if let Some(&pnid) = fp.raw_nids.get(idx)
                        && let Ok(o) = Local::<v8::Object>::try_from(
                            crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, pnid),
                        )
                    {
                        fp.path.push(o);
                    }
                }
            }
            let outcome = dispatch_shadow(
                scope,
                global,
                dctx,
                &ev,
                target,
                &fp,
                used_fast_path,
                rel_obj,
                any_capture,
                &mut host_empty_stack,
                &mut active_cache,
                &mut any_listener_ran,
                &mut win_ev,
            );
            clear_targets = outcome.clear_targets;
            final_rel_override = outcome.final_rel_override;
        }
    } // !dead_unload
    win_ev.restore(scope);
    if let Some(g) = active_path_guard {
        g.finish(scope);
    }
    if scope.is_execution_terminating() {
        return None;
    }
    ev.finish_dispatch(scope);
    if clear_targets {
        let nul = v8::null(scope);
        ev.set(scope, S_TARGET, nul.into());
        event_hooks::set_event_related_target(scope, evo, nul.into());
    } else if let Some(rel_ov) = final_rel_override {
        event_hooks::set_event_related_target(scope, evo, rel_ov.into());
    }
    let canceled = ev.truthy(scope, S_PREVENTED);
    let mut ret = !canceled;
    if native_hooks {
        if ty_s == "click" {
            if !click_in_progress
                && let Some(override_ret) =
                    crate::webidl::dom::event_subclasses::act_post_click_direct(
                        scope, global, evo, canceled, click_tok,
                    )
            {
                ret = override_ret;
            }
        } else {
            event_hooks::eh_lifecycle_post_direct(scope, global, target, ty_s);
        }
    } else if let Some(h) = h
        && let Some(f) = hook_fn(scope, h, "activationPost")
    {
        let tok = flip.unwrap_or_else(|| v8::undefined(scope).into());
        let u = v8::undefined(scope);
        if let Some(r) = f.call(scope, u.into(), &[target.into(), evo.into(), tok])
            && r.is_boolean()
        {
            ret = r.is_true();
        }
    }
    crate::webidl::cssom::css_state::on_dispatch_event_state_post(
        scope,
        global,
        target,
        is_reset,
        trusted_select_click_nid,
        ret,
    );
    Some(ret)
}

crate::webidl::core::v8_util::webidl_cb!(pub(super) fn dispatch(scope, args, mut rv) {
    let prefix = "Failed to execute 'dispatchEvent' on 'EventTarget'";
    let Some(target) = receiver(scope, args.this().into()) else {
        return throw_type(scope, "Illegal invocation");
    };
    if args.length() < 1 {
        return throw_type(scope, &format!("{prefix}: 1 argument required, but only 0 present."));
    }
    let Ok(evo) = Local::<v8::Object>::try_from(args.get(0)) else {
        return throw_type(scope, &format!("{prefix}: parameter 1 is not of type 'Event'."));
    };
    if let Some(ret) = dispatch_direct(scope, target, evo) {
        rv.set_bool(ret);
    }
});

#[cfg(test)]
mod tests {
    use super::super::event_target_shadow::{ActivePathGuard, materialize_active_path};
    use super::*;

    #[test]
    fn active_path_guard_monotonic_tokens_prevent_stale_slot_resurrection() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let obj_a = v8::Object::new(scope);
            let obj_b = v8::Object::new(scope);
            let obj_c = v8::Object::new(scope);

            let (guard_a, tok_a) =
                ActivePathGuard::push(scope, Some(obj_a), Vec::new(), false, &[]);
            assert!(tok_a > 0, "tokens must be strictly positive");
            let arr_a = materialize_active_path(scope, tok_a).expect("active token resolves");
            assert_eq!(arr_a.length(), 1);
            assert!(
                arr_a
                    .get_index(scope, 0)
                    .unwrap()
                    .strict_equals(obj_a.into())
            );

            // Drop guard_a, then push guard_b at slot 0: stale tok_a must NOT resurrect guard_b.
            drop(guard_a);
            assert!(materialize_active_path(scope, tok_a).is_none());

            let (guard_b, tok_b) =
                ActivePathGuard::push(scope, Some(obj_b), Vec::new(), false, &[]);
            assert_ne!(
                tok_a, tok_b,
                "monotonic generation tokens must not reuse 0-based slot"
            );
            assert!(
                materialize_active_path(scope, tok_a).is_none(),
                "stale token must never resolve to a newer dispatch at slot 0"
            );
            let arr_b = materialize_active_path(scope, tok_b).expect("tok_b resolves");
            assert!(
                arr_b
                    .get_index(scope, 0)
                    .unwrap()
                    .strict_equals(obj_b.into())
            );

            // Out-of-order drop removes only its own token and preserves sibling tokens.
            let (guard_c, tok_c) =
                ActivePathGuard::push(scope, Some(obj_c), Vec::new(), false, &[]);
            assert_ne!(tok_b, tok_c);
            drop(guard_b);
            assert!(materialize_active_path(scope, tok_b).is_none());
            let arr_c = materialize_active_path(scope, tok_c)
                .expect("out-of-order drop of guard_b must not pop guard_c");
            assert!(
                arr_c
                    .get_index(scope, 0)
                    .unwrap()
                    .strict_equals(obj_c.into())
            );
            drop(guard_c);
            assert!(materialize_active_path(scope, tok_c).is_none());
            assert!(materialize_active_path(scope, 0).is_none());
            assert!(materialize_active_path(scope, -1).is_none());
        });
    }

    #[test]
    fn dispatch_propagates_termination_and_never_resurrects_aborted_path_token() {
        fn cb_terminate(
            scope: &mut v8::PinScope<'_, '_>,
            _args: v8::FunctionCallbackArguments<'_>,
            _rv: v8::ReturnValue<'_, v8::Value>,
        ) {
            scope.terminate_execution();
        }

        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            super::super::install(scope, global);
            let f = v8::Function::new(scope, cb_terminate).unwrap();
            let k = v8::String::new(scope, "__term").unwrap();
            global.set(scope, k.into(), f.into());
        });

        vm.eval_string(
            r#"
            globalThis.__ran1 = 0;
            globalThis.__ran2 = 0;
            globalThis.__target = new EventTarget();
            globalThis.__target.addEventListener('ping', () => {
                globalThis.__ran1++;
                __term();
                while (true) {}
            });
            globalThis.__target.addEventListener('ping', () => {
                globalThis.__ran2++;
            });
            globalThis.__abortedEv = new Event('ping');
            "#,
        )
        .unwrap();

        let err = vm
            .eval_string("globalThis.__target.dispatchEvent(globalThis.__abortedEv)")
            .unwrap_err();
        assert!(
            matches!(err, diting_runtime::LoopError::Terminated),
            "dispatchEvent must propagate TerminateExecution, got {err:?}"
        );
        vm.revive();

        assert_eq!(vm.eval_string("String(globalThis.__ran1)").unwrap(), "1");
        assert_eq!(
            vm.eval_string("String(globalThis.__ran2)").unwrap(),
            "0",
            "listeners queued after a terminating listener must not execute"
        );

        // Even while a fresh EventTarget dispatch is active, inspecting the
        // aborted event's composedPath() (or a stale Int32 S_PATH token) must
        // return [] instead of resurrecting the new dispatch's path.
        let stale_len = vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let obj_live = v8::Object::new(scope);
            let (guard_old, tok_old) =
                ActivePathGuard::push(scope, Some(obj_live), Vec::new(), false, &[]);
            drop(guard_old);

            let ev_k = v8::String::new(scope, "__abortedEv").unwrap();
            let ev_obj =
                Local::<v8::Object>::try_from(global.get(scope, ev_k.into()).unwrap()).unwrap();
            let ev_view = EventView::new(scope, ev_obj).unwrap();
            ev_view.set_path_token(scope, tok_old);

            let (_guard_live, _tok_live) =
                ActivePathGuard::push(scope, Some(obj_live), Vec::new(), false, &[]);
            let cp_k = v8::String::new(scope, "composedPath").unwrap();
            let cp_fn =
                Local::<v8::Function>::try_from(ev_obj.get(scope, cp_k.into()).unwrap()).unwrap();
            let res = cp_fn.call(scope, ev_obj.into(), &[]).unwrap();
            Local::<v8::Array>::try_from(res).unwrap().length()
        });
        assert_eq!(
            stale_len, 0,
            "stale S_PATH token must yield empty composedPath() even during another active dispatch"
        );
    }

    #[test]
    fn wave17c_event_dispatch_listener_bits_cache_and_shadow_parity() {
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(
                std::rc::Rc::new(
                    // Minimal noop layout host via iframe_cleanup_extra's default helper
                    NoopEvHost,
                ),
            );

        // 1. React-Complex-DOM pattern: 24-deep DOM tree with capture + bubble delegation
        //    on #app, zero listeners on 22 intermediate nodes, plus dynamic mid-dispatch
        //    addEventListener / removeEventListener / setAttribute('onclick') invalidation!
        let js_react = r#"
        (() => {
            const app = document.createElement('div');
            app.id = 'app';
            document.body.appendChild(app);
            let cur = app;
            const chain = [app];
            for (let i = 0; i < 22; i++) {
                const d = document.createElement('div');
                cur.appendChild(d);
                chain.push(d);
                cur = d;
            }
            const btn = document.createElement('button');
            cur.appendChild(btn);

            const log = [];
            app.addEventListener('click', () => log.push('app-cap'), true);
            app.addEventListener('click', () => log.push('app-bub'), false);
            btn.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            if (log.join(',') !== 'app-cap,app-bub') return 'bad-basic:' + log.join(',');

            // Dynamic mid-dispatch addEventListener + setAttribute('onclick') from capture phase
            // MUST invalidate listener_bits & dom_mut_unchanged and fire during bubble!
            log.length = 0;
            const mid1 = chain[10];
            const mid2 = chain[12];
            const dynFn = () => log.push('mid1-dyn-bub');
            const capMut = () => {
                log.push('cap-mut');
                mid1.addEventListener('click', dynFn, false);
                mid2.setAttribute('onclick', 'globalThis.__inlineLog.push("mid2-inline")');
            };
            globalThis.__inlineLog = log;
            app.addEventListener('click', capMut, true);
            btn.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
            if (log.join(',') !== 'app-cap,cap-mut,mid2-inline,mid1-dyn-bub,app-bub') {
                return 'bad-dyn-add:' + log.join(',');
            }

            // Dynamic mid-dispatch removeEventListener + once:true + onclick=null
            app.removeEventListener('click', capMut, true);
            mid2.removeAttribute('onclick');
            mid1.removeEventListener('click', dynFn, false);
            let onceHits = 0;
            mid1.addEventListener('click', () => { onceHits++; }, { once: true });
            btn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            btn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            if (onceHits !== 1) return 'bad-once:' + onceHits;

            // onclick IDL property set -> clear must toggle listener_bits cleanly
            let propHits = 0;
            mid1.onclick = () => { propHits++; };
            btn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            mid1.onclick = null;
            btn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
            if (propHits !== 1) return 'bad-onprop:' + propHits;

            // 2. Lit-Complex-DOM pattern: nested open + closed Shadow DOM composed dispatch
            //    with capture + bubble + dynamic mid-dispatch shadow listener addition!
            const host1 = document.createElement('div');
            document.body.appendChild(host1);
            const sr1 = host1.attachShadow({ mode: 'open' });
            const wrap = document.createElement('section');
            const host2 = document.createElement('div');
            wrap.appendChild(host2);
            sr1.appendChild(wrap);
            const sr2 = host2.attachShadow({ mode: 'closed' });
            const leaf = document.createElement('span');
            sr2.appendChild(leaf);

            const slog = [];
            host1.addEventListener('lit-ev', (e) => {
                slog.push('h1-cap:' + (e.target === host1) + ':' + e.composedPath().includes(leaf));
                // Dynamically add a bubble listener on wrap during capture!
                wrap.addEventListener('lit-ev', () => slog.push('wrap-dyn-bub'), { once: true });
            }, true);
            host1.addEventListener('lit-ev', (e) => {
                slog.push('h1-bub:' + (e.target === host1));
            }, false);
            leaf.addEventListener('lit-ev', (e) => {
                slog.push('leaf:' + (e.target === leaf) + ':' + e.composedPath().includes(leaf));
            });
            leaf.dispatchEvent(new CustomEvent('lit-ev', { bubbles: true, composed: true }));
            if (slog.join('|') !== 'h1-cap:true:false|leaf:true:true|wrap-dyn-bub|h1-bub:true') {
                return 'bad-shadow:' + slog.join('|');
            }
            return 'ok';
        })()
        "#;
        assert_eq!(vm.eval_string(js_react).unwrap(), "ok");
    }

    #[test]
    fn wave24c_iframe_active_evx_ce_attr_and_append_parity() {
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(
                std::rc::Rc::new(NoopEvHost),
            );
        let js = r#"
        (() => {
            // 1. Iframe WindowProxy / _IframeDocument / ShadowRoot / F_NO_EVX dispatch parity
            const ifr = document.createElement('iframe');
            document.body.appendChild(ifr);
            const iw = ifr.contentWindow;
            const idoc = ifr.contentDocument;

            const host = idoc.createElement('div');
            idoc.body.appendChild(host);
            const sr = host.attachShadow({ mode: 'open' });
            const leaf = idoc.createElement('button');
            const peer = idoc.createElement('span');
            sr.appendChild(leaf);
            sr.appendChild(peer);

            // Verify `isTrusted` getter identity & non-configurable descriptor on iframe events
            const me1 = new iw.MouseEvent('click', { view: iw });
            const me2 = new iw.MouseEvent('click', { view: iw });
            const d1 = Object.getOwnPropertyDescriptor(me1, 'isTrusted');
            const d2 = Object.getOwnPropertyDescriptor(me2, 'isTrusted');
            if (
                !d1 || !d2 || d1.configurable !== false || d1.get !== d2.get
                || typeof d1.get !== 'function' || me1.isTrusted !== false
            ) {
                return 'bad-child-itget';
            }
            const seen = [];
            iw.addEventListener('w24-ping', (e) => {
                const itDesc = Object.getOwnPropertyDescriptor(e, 'isTrusted');
                const descOk = !!(itDesc && typeof itDesc.get === 'function' && itDesc.configurable === false);
                seen.push('win:' + (e.currentTarget === iw) + ':' + e.isTrusted + ':' + descOk);
            });
            idoc.addEventListener('w24-ping', (e) => {
                seen.push('doc:' + (e.currentTarget === idoc));
            });
            sr.addEventListener('w24-ping', (e) => {
                seen.push('sr:' + (e.currentTarget === sr));
            });
            // Dispatch from inside iframe realm (exercises ctx embedder data caches + F_NO_EVX)
            iw.eval(`
                const btn = document.body.firstChild.shadowRoot.firstChild;
                btn.dispatchEvent(new Event('w24-ping', { bubbles: true, composed: true }));
                document.dispatchEvent(new CustomEvent('w24-ping', { bubbles: true, detail: 9 }));
                window.dispatchEvent(new Event('w24-ping'));
            `);
            if (seen.join('|') !== 'sr:true|doc:true|win:true:false:true|doc:true|win:true:false:true|win:true:false:true') {
                return 'bad-iframe-dispatch:' + seen.join('|');
            }

            // MouseEvent & FocusEvent relatedTarget retargeting across ShadowRoot (F_NO_EVX path)
            let mouseRelOk = false;
            let focusRelOk = false;
            idoc.body.addEventListener('mouseover', (e) => {
                mouseRelOk = (e.relatedTarget === host);
            });
            idoc.body.addEventListener('focusin', (e) => {
                focusRelOk = (e.relatedTarget === host);
            });
            const other = idoc.createElement('p');
            idoc.body.appendChild(other);
            other.dispatchEvent(new iw.MouseEvent('mouseover', { bubbles: true, composed: true, relatedTarget: peer }));
            other.dispatchEvent(new iw.FocusEvent('focusin', { bubbles: true, composed: true, relatedTarget: peer }));
            if (!mouseRelOk || !focusRelOk) {
                return 'bad-related-target:' + mouseRelOk + ':' + focusRelOk;
            }

            // TouchEvent clears F_NO_EVX cleanly
            if (typeof iw.TouchEvent === 'function') {
                let touchFired = false;
                leaf.addEventListener('touchstart', () => { touchFired = true; });
                leaf.dispatchEvent(new iw.TouchEvent('touchstart', { bubbles: true, composed: true }));
                if (!touchFired) return 'bad-touch-event';
            }

            // Custom Event subclass still works cleanly
            let subFired = false;
            iw.eval(`
                class SubEv extends Event { constructor(t) { super(t, { bubbles: true, composed: true }); } }
                window.__subEv = new SubEv('w24-sub');
            `);
            iw.addEventListener('w24-sub', () => { subFired = true; });
            leaf.dispatchEvent(iw.__subEv);
            if (!subFired) return 'bad-sub-ev';

            // 2. Custom element setAttribute -> attributeChangedCallback V8 string reuse + cache
            const ceRes = iw.eval(`(() => {
                const log = [];
                class W24Item extends HTMLElement {
                    static get observedAttributes() {
                        return ['completed', 'label', 'count', 'data-id'];
                    }
                    attributeChangedCallback(name, oldVal, newVal) {
                        log.push([name, oldVal, newVal]);
                    }
                }
                customElements.define('w24-item', W24Item);
                const el = document.createElement('w24-item');
                document.body.appendChild(el);
                el.setAttribute('completed', 'true');
                el.setAttribute('completed', 'true'); // oldVal === newVal reuse
                el.setAttribute('completed', 'false');
                el.setAttribute('label', 'café 🚀'); // non-ASCII
                el.setAttribute('count', 42);          // numeric coercion
                el.setAttribute('data-id', null);      // null -> "null"
                el.setAttribute('unobserved', 'x');    // must not fire
                const expected = JSON.stringify([
                    ['completed', null, 'true'],
                    ['completed', 'true', 'true'],
                    ['completed', 'true', 'false'],
                    ['label', null, 'café 🚀'],
                    ['count', null, '42'],
                    ['data-id', null, 'null'],
                ]);
                if (JSON.stringify(log) !== expected) {
                    return 'bad-ce-log:' + JSON.stringify(log);
                }
                // TurboFan 15k loop parity
                let hits = 0;
                let lastPair = '';
                class W24Hot extends HTMLElement {
                    static get observedAttributes() { return ['completed']; }
                    attributeChangedCallback(n, o, v) {
                        hits++;
                        if (hits === 15000) lastPair = n + ':' + o + '->' + v;
                    }
                }
                customElements.define('w24-hot', W24Hot);
                const hot = document.createElement('w24-hot');
                document.body.appendChild(hot);
                for (let i = 0; i < 15000; i++) {
                    hot.setAttribute('completed', (i & 1) ? 'true' : 'false');
                }
                if (hits !== 15000 || lastPair !== 'completed:false->true') {
                    return 'bad-ce-hot:' + hits + ':' + lastPair;
                }
                return 'ok';
            })()`);
            if (ceRes !== 'ok') return ceRes;

            // 3. Fused try_fast_tt_node_append_child inside iframe:
            //    innerHTML-parsed parent + createElement child, SVG, detached->connected,
            //    live Range update, and cross-document move.
            const appRes = iw.eval(`(() => {
                const box = document.createElement('div');
                box.innerHTML = '<ul class="list"></ul>';
                document.body.appendChild(box);
                const ul = box.firstChild;
                const rng = document.createRange();
                rng.setStart(ul, 0);
                rng.setEnd(ul, 0);
                for (let i = 0; i < 10; i++) {
                    const li = document.createElement('li');
                    li.textContent = 'row-' + i;
                    ul.appendChild(li);
                }
                if (ul.childNodes.length !== 10 || ul.firstChild.ownerDocument !== document) {
                    return 'bad-ul:' + ul.childNodes.length;
                }
                if (rng.startOffset !== 0 || rng.endOffset !== 0) {
                    return 'bad-rng:' + rng.startOffset + ':' + rng.endOffset;
                }
                // Re-appending child 0 to the end of ul shifts a live Range spanning [0, 3) -> [0, 2)
                const rng2 = document.createRange();
                rng2.setStart(ul, 0);
                rng2.setEnd(ul, 3);
                ul.appendChild(ul.firstChild);
                if (rng2.endOffset !== 2) {
                    return 'bad-rng2:' + rng2.endOffset;
                }
                // SVG append inside iframe
                const svgNS = 'http://www.w3.org/2000/svg';
                const svg = document.createElementNS(svgNS, 'svg');
                const g = document.createElementNS(svgNS, 'g');
                const rect = document.createElementNS(svgNS, 'rect');
                g.appendChild(rect);
                svg.appendChild(g);
                document.body.appendChild(svg);
                if (svg.firstChild !== g || g.firstChild !== rect) {
                    return 'bad-svg';
                }
                return 'ok';
            })()`);
            if (appRes !== 'ok') return appRes;

            // Cross-document move: main-doc element appended into iframe doc adopts ownerDocument
            const foreign = document.createElement('div');
            idoc.body.appendChild(foreign);
            if (foreign.ownerDocument !== idoc) {
                return 'bad-cross-doc-adopt';
            }

            // 4. Detached iframe active-frame check: listeners on detached iframe
            //    WindowProxy / _IframeDocument / ShadowRoot / elements must NOT fire!
            let detachedHits = 0;
            const bump = () => { detachedHits++; };
            iw.addEventListener('w24-dead', bump);
            idoc.addEventListener('w24-dead', bump);
            sr.addEventListener('w24-dead', bump);
            leaf.addEventListener('w24-dead', bump);
            ifr.remove();
            leaf.dispatchEvent(new iw.Event('w24-dead', { bubbles: true, composed: true }));
            idoc.dispatchEvent(new iw.Event('w24-dead', { bubbles: true }));
            iw.dispatchEvent(new iw.Event('w24-dead'));
            if (detachedHits !== 0) {
                return 'bad-detached-active:' + detachedHits;
            }
            return 'ok';
        })()
        "#;
        assert_eq!(vm.eval_string(js).unwrap(), "ok");
    }

    #[test]
    fn wave25d_composed_path_lazy_reconstruction_dom_iframe_and_non_dom() {
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(
                std::rc::Rc::new(NoopEvHost),
            );
        let js = r#"
        (() => {
            // 1. Main-document DOM tree (lazy nids + MainGlobal tail, zero GlobalHandles)
            const wrap = document.createElement('div');
            const span = document.createElement('span');
            const btn = document.createElement('button');
            wrap.appendChild(span);
            span.appendChild(btn);
            document.body.appendChild(wrap);
            let mainPath = null;
            let mainWinEv = null;
            wrap.addEventListener('click', (e) => {
                mainPath = e.composedPath();
                mainWinEv = window.event;
            });
            const ev1 = new MouseEvent('click', { bubbles: true, cancelable: true });
            btn.dispatchEvent(ev1);
            if (!mainPath || mainPath.length !== 7) {
                return 'bad-main-len:' + (mainPath ? mainPath.length : -1);
            }
            if (
                mainPath[0] !== btn
                || mainPath[1] !== span
                || mainPath[2] !== wrap
                || mainPath[3] !== document.body
                || mainPath[4] !== document.documentElement
                || mainPath[5] !== document
                || mainPath[6] !== window
            ) {
                return 'bad-main-entries';
            }
            if (mainWinEv !== ev1 || window.event !== undefined) {
                return 'bad-main-win-event';
            }
            if (ev1.composedPath().length !== 0) {
                return 'bad-main-post-path';
            }

            // 2. Deep DOM tree (>26 nodes) + nested dispatchEvent verifying window.event depth stack
            let cur = document.body;
            const chain = [];
            for (let i = 0; i < 28; i++) {
                const d = document.createElement('div');
                cur.appendChild(d);
                chain.push(d);
                cur = d;
            }
            let deepLen = -1;
            let innerWinEv = null;
            let outerWinEvAfterInner = null;
            const outerEv = new Event('outer', { bubbles: true });
            const innerEv = new Event('inner', { bubbles: true });
            chain[0].addEventListener('outer', (e) => {
                deepLen = e.composedPath().length;
                btn.dispatchEvent(innerEv);
                outerWinEvAfterInner = window.event;
            });
            btn.addEventListener('inner', () => {
                innerWinEv = window.event;
            });
            cur.dispatchEvent(outerEv);
            if (deepLen !== 28 + 4) {
                return 'bad-deep-len:' + deepLen;
            }
            if (innerWinEv !== innerEv || outerWinEvAfterInner !== outerEv || window.event !== undefined) {
                return 'bad-nested-win-event';
            }

            // 3. Same-origin iframe DOM path (lazy IframeDoc + IframeWin WindowProxy reconstruction)
            const ifr = document.createElement('iframe');
            document.body.appendChild(ifr);
            const idoc = ifr.contentDocument;
            const iwin = ifr.contentWindow;
            const iul = idoc.createElement('ul');
            const ili = idoc.createElement('li');
            const ibtn = idoc.createElement('button');
            iul.appendChild(ili);
            ili.appendChild(ibtn);
            idoc.body.appendChild(iul);
            let ifrPath = null;
            let topWinEv = null;
            iul.addEventListener('click', (e) => {
                ifrPath = e.composedPath();
                topWinEv = window.event;
            });
            iwin.__ifrWinEv = null;
            const ifrListener = iwin.eval('(function(e) { window.__ifrWinEv = window.event; })');
            iul.addEventListener('click', ifrListener);
            const iev = new iwin.MouseEvent('click', { bubbles: true, cancelable: true });
            ibtn.dispatchEvent(iev);
            if (!ifrPath || ifrPath.length !== 7) {
                return 'bad-ifr-len:' + (ifrPath ? ifrPath.length : -1);
            }
            if (
                ifrPath[0] !== ibtn
                || ifrPath[1] !== ili
                || ifrPath[2] !== iul
                || ifrPath[3] !== idoc.body
                || ifrPath[4] !== idoc.documentElement
                || ifrPath[5] !== idoc
                || ifrPath[6] !== iwin
            ) {
                return 'bad-ifr-entries';
            }
            if (topWinEv !== iev || window.event !== undefined) {
                return 'bad-top-win-event';
            }
            if (iwin.__ifrWinEv !== iev || iwin.event !== undefined) {
                return 'bad-ifr-win-event';
            }
            if (iev.composedPath().length !== 0) {
                return 'bad-ifr-post-path';
            }

            // 4. Iframe `load` event on document omits iframe window from composedPath
            let ifrLoadPath = null;
            idoc.addEventListener('load', (e) => {
                ifrLoadPath = e.composedPath();
            });
            idoc.dispatchEvent(new iwin.Event('load'));
            if (!ifrLoadPath || ifrLoadPath.length !== 1 || ifrLoadPath[0] !== idoc) {
                return 'bad-ifr-load-path:' + (ifrLoadPath ? ifrLoadPath.length : -1);
            }

            // 5. Non-DOM EventTarget (first_override Global fallback)
            const et = new EventTarget();
            let nonDomPath = null;
            et.addEventListener('ping', (e) => {
                nonDomPath = e.composedPath();
            });
            const evPing = new Event('ping');
            et.dispatchEvent(evPing);
            if (!nonDomPath || nonDomPath.length !== 1 || nonDomPath[0] !== et) {
                return 'bad-nondom-path';
            }
            if (evPing.composedPath().length !== 0) {
                return 'bad-nondom-post-path';
            }

            return 'ok';
        })()
        "#;
        assert_eq!(vm.eval_string(js).unwrap(), "ok");
    }

    #[test]
    #[ignore]
    fn bench_wave17c_react_and_lit_dispatch() {
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(
                std::rc::Rc::new(NoopEvHost),
            );
        let res = vm
            .eval_string(
                r#"(() => {
                    // React-Complex-DOM: 24-deep tree with capture+bubble on root #app
                    const app = document.createElement('div');
                    document.body.appendChild(app);
                    let cur = app;
                    for (let i = 0; i < 22; i++) {
                        const d = document.createElement('div');
                        cur.appendChild(d);
                        cur = d;
                    }
                    const btn = document.createElement('button');
                    cur.appendChild(btn);
                    let rCount = 0;
                    app.addEventListener('click', () => { rCount++; }, true);
                    app.addEventListener('click', () => { rCount++; }, false);
                    for (let i = 0; i < 500; i++) btn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
                    const t0 = performance.now();
                    for (let i = 0; i < 10000; i++) btn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
                    const reactMs = performance.now() - t0;

                    // Lit-Complex-DOM: 6-deep nested Shadow DOM composed dispatch
                    let parent = document.body;
                    let outerHost = null;
                    for (let d = 0; d < 6; d++) {
                        const h = document.createElement('div');
                        if (!outerHost) outerHost = h;
                        parent.appendChild(h);
                        const sr = h.attachShadow({ mode: 'open' });
                        const inner = document.createElement('div');
                        sr.appendChild(inner);
                        parent = inner;
                    }
                    const leaf = document.createElement('button');
                    parent.appendChild(leaf);
                    let lCount = 0;
                    outerHost.addEventListener('click', () => { lCount++; }, false);
                    for (let i = 0; i < 500; i++) leaf.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
                    const t1 = performance.now();
                    for (let i = 0; i < 10000; i++) leaf.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
                    const litMs = performance.now() - t1;
                    return 'react=' + (reactMs * 100).toFixed(1) + 'ns/ev (hits=' + rCount + '), lit_shadow=' + (litMs * 100).toFixed(1) + 'ns/ev (hits=' + lCount + ')';
                })()"#,
            )
            .unwrap();
        eprintln!("BENCH EVENT DISPATCH: {res}");
    }

    struct NoopEvHost;
    impl crate::layout_host::LayoutStyleHost for NoopEvHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://speedometer.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<crate::layout_host::WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<crate::layout_host::DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(
            &self,
            _: Option<&str>,
        ) -> crate::layout_host::RegisteredPropReply {
            crate::layout_host::RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> crate::layout_host::DomFallbackBoxGeom {
            crate::layout_host::DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<crate::layout_host::DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<crate::layout_host::DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<crate::layout_host::DomFontCssRule> {
            Vec::new()
        }
    }

    #[test]
    fn wpt_c_event_dispatch_non_packed_documents_capture_and_bubble() {
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(
                std::rc::Rc::new(NoopEvHost),
            );
        let js = r#"
        (() => {
            function verifyDoc(label, doc, bubbles) {
                const target = doc.getElementById('target');
                const chain = [
                    doc,
                    doc.documentElement,
                    doc.getElementsByTagName('body')[0],
                    doc.getElementById('parent'),
                    target,
                ];
                const seen = [];
                const phases = [];
                const handler = (e) => {
                    seen.push(e.currentTarget);
                    phases.push(e.eventPhase);
                };
                for (const node of chain) {
                    node.addEventListener('click', handler, true);
                    node.addEventListener('click', handler, false);
                }
                const ev = doc.createEvent('Event');
                ev.initEvent('click', bubbles, true);
                target.dispatchEvent(ev);
                const expected = bubbles ? chain.concat([...chain].reverse()) : chain.concat([target]);
                if (seen.length !== expected.length) {
                    return label + ':len:' + seen.length + '!=' + expected.length;
                }
                for (let i = 0; i < expected.length; i++) {
                    if (seen[i] !== expected[i]) return label + ':target@' + i;
                }
                if (phases[0] !== Event.CAPTURING_PHASE) return label + ':cap0';
                if (bubbles && phases[phases.length - 1] !== Event.BUBBLING_PHASE) {
                    return label + ':bubLast';
                }
                return 'ok';
            }

            const p = document.createElement('div');
            p.id = 'parent';
            const t = document.createElement('span');
            t.id = 'target';
            p.appendChild(t);
            document.body.appendChild(p);

            for (const bubbles of [false, true]) {
                const cloned = document.cloneNode(true);
                let r = verifyDoc('clone:' + bubbles, cloned, bubbles);
                if (r !== 'ok') return r;

                const newDoc = new Document();
                newDoc.appendChild(document.documentElement.cloneNode(true));
                r = verifyDoc('newDoc:' + bubbles, newDoc, bubbles);
                if (r !== 'ok') return r;

                const htmlDoc = document.implementation.createHTMLDocument();
                htmlDoc.body.appendChild(p.cloneNode(true));
                r = verifyDoc('htmlDoc:' + bubbles, htmlDoc, bubbles);
                if (r !== 'ok') return r;
            }
            return 'ok';
        })()
        "#;
        assert_eq!(vm.eval_string(js).unwrap(), "ok");
    }
}
