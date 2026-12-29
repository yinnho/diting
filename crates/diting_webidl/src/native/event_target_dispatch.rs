//! Event dispatch algorithm (DOM Standard §2.9) split out of `event_target.rs`.

use std::borrow::Cow;

use super::event_target::{
    E_CAPTURE, E_CB, E_INCUMBENT, E_ON_PROP, E_ONCE, E_PASSIVE, E_REMOVED, F_CAPTURE, F_HAS_INC,
    F_ONCE, F_PASSIVE, F_REMOVED, ListenerSnap, flag, handler_incumbent, hook_fn, intern_ascii_ty,
    list, private, receiver, remove_entry, s, skip_fallback_handler_fast, store, throw_dom,
    throw_type,
};
use super::event_target_cdp::maybe_pause_event_listener;
use crate::webidl::core::v8_util::{as_fn, as_obj, istr, priv_get_bool, prop_bool};
use crate::webidl::dom::event_hooks::{self, PathTargetKind};
use crate::webidl::iframe::iframe_context as ictx;
use v8::Local;

// ---- Event access (the only place dispatch touches event state) ---------

use super::event::{
    S_BUBBLES, S_CANCELABLE, S_COMPOSED, S_CURRENT, S_DISPATCHED, S_IMMEDIATE, S_PASSIVE, S_PATH,
    S_PATH_DONE, S_PHASE, S_PREVENTED, S_STOPPED, S_TARGET, S_TRUSTED, S_TYPE, S_UNINITIALIZED,
    S_WAS_DISPATCHED, state_of,
};
use super::event_target_shadow::{
    ActiveCheckCache, ActivePathGuard, FastEventPath, LazyPath, build_fast_event_path,
    dispatch_shadow, resolve_lazy_target,
};

/// A branded event, viewed as its state array. Invariants are event.rs':
/// slot presence is the brand, indices are the `S_*` constants.
pub(super) struct EventView<'a> {
    pub(super) obj: Local<'a, v8::Object>,
    st: Local<'a, v8::Array>,
}

impl<'a> EventView<'a> {
    fn new_with_key(
        scope: &mut v8::PinScope<'a, '_>,
        obj: Local<'a, v8::Object>,
        key: Local<'a, v8::Private>,
    ) -> Option<Self> {
        obj.get_private(scope, key)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .or_else(|| state_of(scope, obj))
            .map(|st| EventView { obj, st })
    }
    pub(super) fn get(&self, scope: &mut v8::PinScope<'a, '_>, i: u32) -> Local<'a, v8::Value> {
        self.st
            .get_index(scope, i)
            .unwrap_or_else(|| v8::undefined(scope).into())
    }
    pub(super) fn set(&self, scope: &mut v8::PinScope<'a, '_>, i: u32, v: Local<'a, v8::Value>) {
        self.st.set_index(scope, i, v);
    }
    pub(super) fn truthy(&self, scope: &mut v8::PinScope<'a, '_>, i: u32) -> bool {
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
    let (lk, ck) = (
        private(scope, "diting#err_line"),
        private(scope, "diting#err_col"),
    );
    let _ = err_obj.set_private(scope, lk, v8::Integer::new(scope, line).into());
    let _ = err_obj.set_private(scope, ck, v8::Integer::new(scope, col).into());
}

#[inline]
fn report_listener_exc<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    h: Option<Local<'a, v8::Object>>,
    child_win: Option<Local<'a, v8::Object>>,
    exc: Local<'a, v8::Value>,
) {
    if let Some(cw) = child_win {
        crate::webidl::iframe::iframe_scripts::report_iframe_uncaught_error(scope, global, cw, exc);
    } else {
        report(scope, h, exc);
    }
}

type SavedInc<'a> = (
    Local<'a, v8::Private>,
    Local<'a, v8::Value>,
    Local<'a, v8::Value>,
);

#[inline]
fn restore_incumbent_override<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    prev_inc: Option<SavedInc<'a>>,
) {
    if let Some((ipk, prev_prop, prev_cont)) = prev_inc {
        global.set_private(scope, ipk, prev_prop);
        scope.set_continuation_preserved_embedder_data(prev_cont);
    }
}

#[inline]
fn push_incumbent_override<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    inc_priv: &mut Option<Local<'a, v8::Private>>,
    inc_override: Option<Local<'a, v8::Value>>,
) -> Option<SavedInc<'a>> {
    let inc = inc_override?;
    let ipk = *inc_priv.get_or_insert_with(|| {
        let ik = istr(scope, b"diting#g:incumbentWindow");
        v8::Private::for_api(scope, Some(ik))
    });
    let prev_prop = global
        .get_private(scope, ipk)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let prev_cont = scope.get_continuation_preserved_embedder_data();
    if prev_prop.strict_equals(inc) && prev_cont.strict_equals(inc) {
        return None;
    }
    global.set_private(scope, ipk, inc);
    scope.set_continuation_preserved_embedder_data(inc);
    Some((ipk, prev_prop, prev_cont))
}

enum CbOutcome {
    Done,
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
    let (is_on_prop, is_beforeunload, same_realm) =
        ((flags & 1) != 0, (flags & 2) != 0, (flags & 4) != 0);
    v8::tc_scope!(let tc, scope);
    let (recv, evv): (Local<v8::Value>, Local<v8::Value>) = (target.into(), ev.obj.into());
    let mut missing_ctx = None;
    if let Ok(f) = Local::<v8::Function>::try_from(cb) {
        maybe_pause_event_listener(tc, target, ctx.ty, cb);
        let ret = diting_runtime::vm::without_cdp_bridge_privileged(|| f.call(tc, recv, &[evv]));
        if is_on_prop && let Some(r) = ret {
            apply_on_prop_return(tc, ev, is_beforeunload, r);
        }
    } else if let Ok(o) = Local::<v8::Object>::try_from(cb) {
        let k = istr(tc, b"handleEvent");
        if let Some(hf) = o.get(tc, k.into()).and_then(as_fn) {
            maybe_pause_event_listener(tc, target, ctx.ty, cb);
            diting_runtime::vm::without_cdp_bridge_privileged(|| {
                hf.call(tc, o.into(), &[evv]);
            });
        } else if !tc.has_caught() {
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
    if tc.has_caught() && !tc.has_terminated() {
        let (exc, msg) = (tc.exception(), tc.message());
        tc.reset();
        if let Some(exc) = exc {
            stamp_caught_err_loc(tc, exc, msg);
            if same_realm {
                report_listener_exc(tc, ctx.global, ctx.h, cb_iwin, exc);
            } else {
                return CbOutcome::CrossRealmExc(v8::Global::new(tc, exc));
            }
        }
    }
    missing_ctx.map_or(CbOutcome::Done, CbOutcome::MissingHandleEventCtx)
}

fn mql_owner_type_error<'a>(
    tc: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    target: Local<'a, v8::Object>,
    m: Local<'a, v8::String>,
) -> Option<Local<'a, v8::Value>> {
    let w = crate::webidl::core::v8_util::priv_get(tc, target, b"diting#mql:ownerWin")
        .and_then(as_obj)?;
    let raw_w = ictx::unwrap_iframe_win(tc, w);
    let g = ictx::existing_child_global_for_win(tc, raw_w)
        .or_else(|| ictx::child_global_for_win(tc, global, raw_w))
        .unwrap_or(w);
    let te = g.get(tc, istr(tc, b"TypeError").into()).and_then(as_fn)?;
    te.new_instance(tc, &[m.into()]).map(Into::into)
}

fn report<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    err: Local<'a, v8::Value>,
) {
    if let Some(h) = h
        && let Some(f) = hook_fn(scope, h, "report")
    {
        let u = v8::undefined(scope);
        f.call(scope, u.into(), &[err]);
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
    let (nav_k, ua_k, hba_k, ia_k, par_k) = (
        istr(scope, b"navigator"),
        istr(scope, b"userActivation"),
        istr(scope, b"_hasBeenActive"),
        istr(scope, b"_isActive"),
        istr(scope, b"parent"),
    );
    let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let mut cur: Option<Local<v8::Object>> =
        crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, target)
            .and_then(|doc| {
                let dvk = istr(scope, b"defaultView");
                doc.get(scope, dvk.into())
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or(Some(global));
    for _ in 0..32 {
        let Some(win) = cur else { break };
        if let Some(ua) = win
            .get(scope, nav_k.into())
            .and_then(as_obj)
            .and_then(|nav| nav.get(scope, ua_k.into()))
            .and_then(as_obj)
        {
            let _ = ua.set(scope, hba_k.into(), tr);
            let _ = ua.set(scope, ia_k.into(), tr);
        }
        if win.strict_equals(global.into()) {
            break;
        }
        let next = win
            .get(scope, par_k.into())
            .and_then(as_obj)
            .filter(|p| !p.strict_equals(win.into()));
        cur = next.or(Some(global));
    }
}

fn is_error_event_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    evo: Local<'_, v8::Object>,
) -> bool {
    let (ek, pk) = (istr(scope, b"ErrorEvent"), istr(scope, b"prototype"));
    let Some(ee_proto) = global
        .get(scope, ek.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
    else {
        return false;
    };
    let mut cur = evo.get_prototype(scope);
    for _ in 0..16 {
        let Some(p) = cur else { break };
        if crate::webidl::iframe::iframe_proto::proto_matches(scope, p, ee_proto) {
            return true;
        }
        cur = as_obj(p).and_then(|o| o.get_prototype(scope));
    }
    false
}

fn call_on_error_5args<'s>(
    tc: &mut v8::PinScope<'s, '_>,
    handler: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    evo: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let empty: Local<v8::Value> = s(tc, "").into();
    let zero: Local<v8::Value> = v8::Integer::new(tc, 0).into();
    let nul: Local<v8::Value> = v8::null(tc).into();
    let get_or =
        |k: &[u8], def: Local<'s, v8::Value>| evo.get(tc, istr(tc, k).into()).unwrap_or(def);
    let args = [
        get_or(b"message", empty),
        get_or(b"filename", empty),
        get_or(b"lineno", zero),
        get_or(b"colno", zero),
        get_or(b"error", nul),
    ];
    handler.call(tc, target.into(), &args)
}

fn push_cb_win_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: DispatchCtx<'s, '_>,
    hide_win_event: bool,
    cb_iwin: Option<Local<'s, v8::Object>>,
    evo: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Value>)> {
    let ev_win = cb_iwin.or_else(|| ctx.has_win_event.then_some(ctx.global))?;
    let prev = ev_win
        .get_private(scope, ctx.cur_ev_priv)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let next: Local<v8::Value> = if hide_win_event {
        v8::undefined(scope).into()
    } else {
        evo.into()
    };
    (!prev.strict_equals(next)).then(|| {
        let _ = ev_win.set_private(scope, ctx.cur_ev_priv, next);
        (ev_win, prev)
    })
}

fn restore_cb_win_event(
    scope: &mut v8::PinScope<'_, '_>,
    cur_ev_priv: Local<'_, v8::Private>,
    saved: Option<(Local<'_, v8::Object>, Local<'_, v8::Value>)>,
) {
    if let Some((ev_win, prev)) = saved {
        let _ = ev_win.set_private(scope, cur_ev_priv, prev);
    }
}

type RealmEvInfo<'a> = ([Local<'a, v8::Private>; 4], bool, bool);

/// Zero-TLS single-borrow resolution of hot per-realm event private keys and flags.
#[inline]
fn fast_dispatch_realm_info<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
) -> RealmEvInfo<'a> {
    let mut fast_res = None;
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            let st = unsafe { &*rp };
            let cache = st.ev_priv_cache.borrow();
            if let [Some(p0), Some(p1), Some(p2), Some(p3), _] = &*cache {
                fast_res = Some((
                    [
                        Local::new(scope, p0),
                        Local::new(scope, p1),
                        Local::new(scope, p2),
                        Local::new(scope, p3),
                    ],
                    st.is_window_realm.get(),
                    st.has_stamped_incumbent.get(),
                ));
            }
        }
    }
    let (privs, win_cached, has_stamped) = fast_res.unwrap_or_else(|| {
        let ps = [
            crate::realm_state::cached_ev_priv(scope, 0, b"diting#ev-state"),
            crate::realm_state::cached_ev_priv(scope, 1, b"diting#et-listeners"),
            crate::realm_state::cached_ev_priv(scope, 2, b"diting#event-hooks"),
            crate::realm_state::cached_ev_priv(scope, 3, b"diting#current-event"),
        ];
        let (wc, hs) = crate::realm_state::with_active_realm_ref(scope, |st| {
            (st.is_window_realm.get(), st.has_stamped_incumbent.get())
        })
        .unwrap_or((-1, true));
        (ps, wc, hs)
    });
    let has_win = if win_cached >= 0 {
        win_cached != 0
    } else {
        let wkey = istr(scope, b"Window");
        let has = global.has_own_property(scope, wkey.into()) == Some(true);
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.is_window_realm.set(i8::from(has));
        });
        has
    };
    (privs, has_win, has_stamped)
}

#[rustfmt::skip]
#[inline]
fn inline_handler_key_fast(ty_s: &str) -> Option<Cow<'static, str>> {
    let k = match ty_s {
        "click" => "onclick", "dblclick" => "ondblclick",
        "mousedown" => "onmousedown", "mouseup" => "onmouseup", "mousemove" => "onmousemove",
        "mouseover" => "onmouseover", "mouseout" => "onmouseout",
        "mouseenter" => "onmouseenter", "mouseleave" => "onmouseleave",
        "pointerdown" => "onpointerdown", "pointerup" => "onpointerup", "pointermove" => "onpointermove",
        "input" => "oninput", "change" => "onchange",
        "keydown" => "onkeydown", "keyup" => "onkeyup", "keypress" => "onkeypress",
        "focus" => "onfocus", "blur" => "onblur", "focusin" => "onfocusin", "focusout" => "onfocusout",
        "submit" => "onsubmit", "reset" => "onreset", "scroll" => "onscroll", "resize" => "onresize",
        "load" => "onload", "error" => "onerror", "message" => "onmessage", "wheel" => "onwheel",
        "contextmenu" => "oncontextmenu", "beforeunload" => "onbeforeunload",
        "touchstart" => "ontouchstart", "touchend" => "ontouchend", "touchmove" => "ontouchmove",
        "hashchange" => "onhashchange", "popstate" => "onpopstate", "select" => "onselect",
        "toggle" => "ontoggle", "close" => "onclose", "cancel" => "oncancel",
        "transitionend" => "ontransitionend", "animationend" => "onanimationend",
        "animationstart" => "onanimationstart", "animationiteration" => "onanimationiteration",
        "webkitAnimationEnd" => "onwebkitanimationend", "webkitTransitionEnd" => "onwebkittransitionend",
        "webkitAnimationStart" => "onwebkitanimationstart", "webkitAnimationIteration" => "onwebkitanimationiteration",
        _ => return crate::webidl::dom::event_hooks::eh_inline_handler_key(ty_s).map(Cow::Owned),
    };
    Some(Cow::Borrowed(k))
}

fn legacy_event_type_alias(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "animationstart" => "webkitAnimationStart",
        "animationiteration" => "webkitAnimationIteration",
        "animationend" => "webkitAnimationEnd",
        "transitionend" => "webkitTransitionEnd",
        _ => return None,
    })
}

fn apply_on_prop_return<'a>(
    tc: &mut v8::PinScope<'a, '_>,
    ev: &EventView<'a>,
    is_beforeunload: bool,
    r: Local<'a, v8::Value>,
) {
    if is_beforeunload {
        if !r.is_null_or_undefined()
            && let Some(coerced) = r.to_string(tc)
        {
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
    } else if r.is_boolean()
        && !r.is_true()
        && ev.truthy(tc, S_CANCELABLE)
        && !ev.truthy(tc, S_PASSIVE)
    {
        ev.set_bool(tc, S_PREVENTED, true);
    }
}

/// Resolve both a callback object's iframe window AND its non-current realm
/// `v8::Context` in a SINGLE `get_creation_context` call (non-proxy fast path).
#[inline]
fn cb_iframe_win_and_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cbo: Local<'_, v8::Object>,
) -> (
    Option<Local<'s, v8::Object>>,
    Option<Local<'s, v8::Context>>,
) {
    if cbo.is_proxy() {
        let cur = scope.get_current_context();
        let cw = ictx::object_iframe_win(scope, global, cbo);
        let ctx = ictx::object_realm_context(scope, global, cbo).filter(|c| *c != cur);
        return (cw, ctx);
    }
    let Some(ctx) = cbo.get_creation_context(scope) else {
        return (None, None);
    };
    if ctx == scope.get_current_context() {
        return (None, None);
    }
    (
        ictx::win_for_child_global(scope, ctx.global(scope)),
        Some(ctx),
    )
}

/// Invariant per-dispatch context shared across every `invoke()` call in a
/// single `dispatchEvent` (keeps `invoke()` compact and under rustfmt's
/// god-file cap).
#[derive(Clone, Copy)]
pub(super) struct DispatchCtx<'a, 's> {
    pub(super) global: Local<'a, v8::Object>,
    pub(super) h: Option<Local<'a, v8::Object>>,
    pub(super) et_listeners_priv: Local<'a, v8::Private>,
    pub(super) cur_ev_priv: Local<'a, v8::Private>,
    pub(super) ty: Local<'a, v8::String>,
    pub(super) ty_s: &'s str,
    pub(super) on_key: Option<&'s str>,
    pub(super) native_hooks: bool,
    pub(super) all_targets_fully_active: bool,
    pub(super) has_win_event: bool,
    pub(super) has_iframes: bool,
    pub(super) has_stamped_incumbent: bool,
    pub(super) has_membrane: bool,
}

struct RunState<'a, 'b, 'p> {
    lazy_path: &'b mut LazyPath<'a, 'p>,
    host_empty_stack: &'b mut Option<bool>,
    active_cache: &'b mut ActiveCheckCache<'a>,
    any_listener_ran: &'b mut bool,
}

enum ListLookupCache<'a, 'b> {
    None,
    Record(&'b mut Option<Local<'a, v8::Array>>, &'b mut bool),
    Reuse(Option<Local<'a, v8::Array>>),
}

#[inline]
fn lookup_iframe_win_fallback_fast<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    raw_iwin: Local<'a, v8::Object>,
    ty_str: &str,
    on_key: Option<&str>,
) -> Option<Local<'a, v8::Function>> {
    let key = on_key?;
    if ty_str == "error"
        && (priv_get_bool(scope, global, b"diting#g:reporting")
            || prop_bool(scope, raw_iwin, "_ditingIframeReportingError"))
    {
        return None;
    }
    let ks = if key.is_ascii() {
        istr(scope, key.as_bytes())
    } else {
        s(scope, key)
    };
    let own_fn = |sc: &mut v8::PinScope<'a, '_>, o: Local<'a, v8::Object>| {
        o.get(sc, ks.into())
            .and_then(as_fn)
            .filter(|_| o.has_own_property(sc, ks.into()) == Some(true))
    };
    let fo_pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#frameOn");
    if let Some(m) = raw_iwin.get_private(scope, fo_pk).and_then(as_obj)
        && let Some(f) = own_fn(scope, m)
    {
        return Some(f);
    }
    let wh_k = istr(scope, b"__windowOnHandlers");
    if let Some(st) = raw_iwin
        .get(scope, wh_k.into())
        .and_then(as_obj)
        .filter(|_| raw_iwin.has_own_property(scope, wh_k.into()) == Some(true))
        && let Some(f) = own_fn(scope, st)
    {
        return Some(f);
    }
    (!crate::webidl::dom::events_handlers::is_window_event_name(ty_str))
        .then(|| own_fn(scope, raw_iwin))
        .flatten()
}

#[inline]
fn call_hook_noarg<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    name: &str,
) {
    if let Some(h) = h
        && let Some(f) = hook_fn(scope, h, name)
    {
        let u = v8::undefined(scope);
        f.call(scope, u.into(), &[]);
    }
}

#[derive(Clone, Copy)]
struct InvokeStep<'a> {
    target: Local<'a, v8::Object>,
    kind: PathTargetKind<'a>,
    retargeted: Option<Local<'a, v8::Object>>,
    scope_root: i32,
    phase: i32,
    capture: bool,
    hide_win_event: bool,
}

#[allow(clippy::too_many_arguments)] // DOM §2.9 inner invoke carries phase, capture, and shadow window.event visibility flags
pub(super) fn invoke<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ctx: DispatchCtx<'a, '_>,
    ev: &EventView<'a>,
    target: Local<'a, v8::Object>,
    kind: PathTargetKind<'a>,
    retargeted: Option<Local<'a, v8::Object>>,
    scope_root: i32,
    lazy_path: &mut LazyPath<'a, '_>,
    phase: i32,
    capture: bool,
    hide_win_event: bool,
    host_empty_stack: &mut Option<bool>,
    active_cache: &mut ActiveCheckCache<'a>,
    any_listener_ran: &mut bool,
) {
    let step = InvokeStep {
        target,
        kind,
        retargeted,
        scope_root,
        phase,
        capture,
        hide_win_event,
    };
    let mut run = RunState {
        lazy_path,
        host_empty_stack,
        active_cache,
        any_listener_ran,
    };
    invoke_with_cache(scope, ctx, ev, step, &mut run, ListLookupCache::None);
}

fn invoke_with_cache<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ctx: DispatchCtx<'a, '_>,
    ev: &EventView<'a>,
    step: InvokeStep<'a>,
    run: &mut RunState<'a, '_, '_>,
    list_cache: ListLookupCache<'a, '_>,
) {
    let found = invoke_for_type(scope, ctx, ev, step, run, list_cache);
    if !found
        && let Some(legacy) = legacy_event_type_alias(ctx.ty_s)
        && ev.truthy(scope, S_TRUSTED)
        && !ev.truthy(scope, S_IMMEDIATE)
    {
        let legacy_ty = s(scope, legacy);
        let legacy_on_key = inline_handler_key_fast(legacy);
        let legacy_ctx = DispatchCtx {
            ty: legacy_ty,
            ty_s: legacy,
            on_key: legacy_on_key.as_deref(),
            ..ctx
        };
        ev.set(scope, S_TYPE, legacy_ty.into());
        let _ = invoke_for_type(scope, legacy_ctx, ev, step, run, ListLookupCache::None);
        ev.set(scope, S_TYPE, ctx.ty.into());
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
    let l = match list_cache {
        ListLookupCache::Reuse(cached) => cached,
        mut mode => {
            let st_opt = if (!target.is_proxy()
                && (matches!(
                    kind,
                    PathTargetKind::MainWin | PathTargetKind::MainDoc | PathTargetKind::IframeDoc
                ) || crate::dom_wrapper::dom_node_brand_fast(target).is_some()))
                || (!ctx.has_membrane && matches!(kind, PathTargetKind::IframeWin(_)))
            {
                target
                    .get_private(scope, ctx.et_listeners_priv)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            } else {
                store(scope, target, false)
            };
            let found_l = st_opt.and_then(|st| list(scope, st, ty, false));
            if let ListLookupCache::Record(slot, is_empty) = &mut mode {
                if found_l.as_ref().is_none_or(|a| a.length() == 0) {
                    **is_empty = true;
                } else {
                    **slot = found_l;
                }
            }
            found_l
        }
    };
    let n_listeners = l.map_or(0, |arr| arr.length());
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
                *run.any_listener_ran,
            )
        }
    } else {
        false
    };
    if n_listeners == 0 && skip_fallback_handler {
        return false;
    }
    let (snapshot, first_entry_verified) = match l {
        Some(l) if n_listeners > 0 => {
            let Some(res) =
                ListenerSnap::collect(scope, l, n_listeners, skip_fallback_handler, capture_pass)
            else {
                return false;
            };
            res
        }
        _ => (ListenerSnap::Empty, false),
    };
    let snap_slice = snapshot.as_slice();
    if skip_fallback_handler
        && !first_entry_verified
        && !snap_slice.iter().any(|&(e, f)| {
            if f >= 0 {
                (f & F_REMOVED) == 0 && ((f & F_CAPTURE) != 0) == capture_pass
            } else {
                !flag(scope, e, E_REMOVED) && flag(scope, e, E_CAPTURE) == capture_pass
            }
        })
    {
        return false;
    }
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
        let has_synced_on_prop = !legacy_on_handler
            && snap_slice
                .iter()
                .any(|&(e, f)| f < 0 && flag(scope, e, E_ON_PROP) && !flag(scope, e, E_REMOVED));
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
                let saved_ev =
                    push_cb_win_event(scope, ctx, step.hide_win_event, handler_iwin, ev.obj);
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
                    *run.any_listener_ran = true;
                    run.active_cache.invalidate();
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
                    if tc.has_caught() && !tc.has_terminated() {
                        let (exc, msg) = (tc.exception(), tc.message());
                        tc.reset();
                        if let Some(exc) = exc {
                            stamp_caught_err_loc(tc, exc, msg);
                            report_listener_exc(tc, global, h, handler_iwin, exc);
                        }
                    }
                }
                restore_cb_win_event(scope, ctx.cur_ev_priv, saved_ev);
                restore_incumbent_override(scope, global, prev_inc);
            }
        }
    }
    if snap_slice.is_empty() {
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
    for (entry_idx, &(e, f)) in snap_slice.iter().enumerate() {
        let (is_on_prop, is_once, passive, has_inc) = if f >= 0 {
            let removed = (f & F_REMOVED) != 0
                || ((entry_idx > 0 || !skip_fallback_handler)
                    && *run.any_listener_ran
                    && flag(scope, e, E_REMOVED));
            if removed || ((f & F_CAPTURE) != 0) != capture_pass {
                continue;
            }
            let (once, pas, inc) = (
                (f & F_ONCE) != 0,
                (f & F_PASSIVE) != 0,
                (f & F_HAS_INC) != 0,
            );
            (false, once, pas, inc)
        } else {
            if !(entry_idx == 0 && first_entry_verified)
                && (flag(scope, e, E_REMOVED) || flag(scope, e, E_CAPTURE) != capture_pass)
            {
                continue;
            }
            let op = flag(scope, e, E_ON_PROP);
            if op && legacy_on_handler {
                continue;
            }
            let (once, pas) = (!op && flag(scope, e, E_ONCE), flag(scope, e, E_PASSIVE));
            (op, once, pas, true)
        };
        found_listener = true;
        if is_once {
            remove_entry_by(scope, target, ty, e);
        }
        if passive {
            ev.set_bool(scope, S_PASSIVE, true);
        }
        let Some(cb) = e.get_index(scope, E_CB) else {
            continue;
        };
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
        let inc_override = if has_inc {
            e.get_index(scope, E_INCUMBENT)
                .filter(|v| v.is_object() && !v.is_null())
        } else {
            None
        }
        .or_else(|| {
            if !ctx.has_stamped_incumbent && !*run.any_listener_ran && dom_or_main_kind {
                None
            } else {
                cb_obj_opt.and_then(|co| handler_incumbent(scope, co, target))
            }
        });
        let prev_inc = push_incumbent_override(scope, global, &mut inc_priv, inc_override);
        let saved_ev = cb_obj_opt
            .and_then(|_| push_cb_win_event(scope, ctx, step.hide_win_event, cb_iwin, ev.obj));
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
        match outcome {
            CbOutcome::Done => {}
            CbOutcome::CrossRealmExc(exc_g) => {
                report_listener_exc(scope, global, h, cb_iwin, Local::new(scope, &exc_g));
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
                report_listener_exc(scope, global, h, child_win, Local::new(scope, &ex_g));
            }
        }
        restore_cb_win_event(scope, ctx.cur_ev_priv, saved_ev);
        restore_incumbent_override(scope, global, prev_inc);
        if passive {
            ev.set_bool(scope, S_PASSIVE, false);
        }
        if need_host_mt_checkpoint
            && !scope.is_execution_terminating()
            && !priv_get_bool(scope, global, b"diting#g:reporting")
            && !priv_get_bool(scope, global, b"diting#in_w_onerror")
        {
            let u: Local<v8::Value> = v8::undefined(scope).into();
            let prev_mt = push_incumbent_override(scope, global, &mut inc_priv, Some(u));
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
            restore_incumbent_override(scope, global, prev_mt);
        }
        if entry_idx + 1 < snap_slice.len() && ev.truthy(scope, S_IMMEDIATE) {
            break;
        }
    }
    if native_hooks {
        event_hooks::eh_exit_direct(scope, global_for_ty);
    } else {
        call_hook_noarg(scope, h, "exit");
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

#[inline]
fn has_click_in_progress(scope: &mut v8::PinScope<'_, '_>, target: Local<'_, v8::Object>) -> bool {
    let k = istr(scope, b"_ditingClickInProgress");
    target.has_own_property(scope, k.into()) == Some(true)
        && target
            .get(scope, k.into())
            .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn dispatch_direct<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    evo: Local<'a, v8::Object>,
) -> Option<bool> {
    let prefix = "Failed to execute 'dispatchEvent' on 'EventTarget'";
    let global = scope.get_current_context().global(scope);
    let (
        [ev_state_priv, et_listeners_priv, hooks_priv, cur_ev_priv],
        has_win_event,
        has_stamped_incumbent,
    ) = fast_dispatch_realm_info(scope, global);
    let h = global.get_private(scope, hooks_priv).and_then(as_obj);
    let Some(ev) = EventView::new_with_key(scope, evo, ev_state_priv) else {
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
    let bool_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let bool_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    if ev.truthy(scope, S_WAS_DISPATCHED) {
        ev.set(scope, S_TRUSTED, bool_false);
    }
    ev.set(scope, S_WAS_DISPATCHED, bool_true);
    ev.set(scope, S_DISPATCHED, bool_true);

    let ty_raw = ev.get(scope, S_TYPE);
    let ty = Local::<v8::String>::try_from(ty_raw)
        .ok()
        .or_else(|| ty_raw.to_string(scope))?;
    let mut ty_ascii_buf = [0u8; 64];
    let mut ty_buf = [std::mem::MaybeUninit::<u8>::uninit(); 64];
    let ty_cow;
    let ty_s: &str =
        if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, ty, &mut ty_ascii_buf) {
            a
        } else {
            ty_cow = ty.to_rust_cow_lossy(scope, &mut ty_buf);
            ty_cow.as_ref()
        };
    let ty = intern_ascii_ty(scope, ty, ty_s);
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
    let mut saved_iwin_ev: Option<(Local<v8::Object>, Local<v8::Value>)> = None;
    let mut active_path_guard: Option<ActivePathGuard> = None;
    let native_hooks =
        h.is_some_and(|h_obj| crate::webidl::dom::event_hooks::is_native_event_hooks(scope, h_obj));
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
            let (start_nid_hint, iwin_hint) = match fast_path_opt.as_ref() {
                Some(fp) => (fp.start_nid, fp.iframe_win),
                None => (
                    None,
                    crate::webidl::dom::event_hooks::iframe_win_for_target(scope, global, target),
                ),
            };
            saved_iwin_ev = event_hooks::eh_origin_direct(
                scope,
                global,
                target,
                evo,
                ty_s,
                start_nid_hint,
                iwin_hint,
            );
        } else if let Some(h) = h
            && let Some(f) = hook_fn(scope, h, "origin")
        {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[target.into(), evo.into()]);
        }

        let used_fast_path = fast_path_opt.is_some();
        let mut fp = fast_path_opt.unwrap_or_else(|| {
            let mut p = vec![target];
            if let Some(pf) = h.and_then(|h| hook_fn(scope, h, "parent")) {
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
                meta: Vec::new(),
                shadow_links: Vec::new(),
                has_shadow: p_has_s,
                has_closed_shadow: p_has_s,
                orig_target_in_shadow: orig_in_s,
                all_targets_fully_active: !p_has_s,
                iframe_win: None,
                start_nid: None,
            }
        });

        let any_sr = crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.0.has_shadow_roots())
            .unwrap_or_else(|| event_hooks::any_shadow_roots(scope));
        let rel_obj = if any_sr {
            crate::webidl::dom::event_hooks::raw_event_related_target(scope, global, evo)
        } else {
            None
        };
        let rel_in_shadow =
            rel_obj.is_some_and(|rt| crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, rt));
        let has_shadow = fp.has_shadow || rel_in_shadow;

        ev.set(scope, S_PATH_DONE, bool_false);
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
            cur_ev_priv,
            ty,
            ty_s,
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
                    (!fp.append_global).then_some(target)
                } else {
                    target.is_proxy().then_some(target)
                };
                let pass_nids = if fp.lazy_objs.iter().all(Option::is_some) {
                    std::mem::take(&mut fp.raw_nids)
                } else {
                    fp.raw_nids.clone()
                };
                let (guard, token) = ActivePathGuard::push(
                    scope,
                    first_ov,
                    pass_nids,
                    fp.append_global,
                    &fp.tail_objs,
                );
                active_path_guard = Some(guard);
                let tv: Local<v8::Value> = v8::Integer::new(scope, token).into();
                ev.set(scope, S_PATH, tv);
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
            let mut cap_cache_valid = any_capture;
            let mut cap_empty_mask = 0u64;
            let mut cap_lists: [Option<Local<'a, v8::Array>>; 32] = [None; 32];
            let mut fire = |sc: &mut v8::PinScope<'a, '_>, idx: usize, phase: i32, cap: bool| {
                let cur = if used_fast_path {
                    resolve_lazy_target(
                        sc,
                        global,
                        fp.lazy_objs[idx],
                        fp.raw_nids.get(idx).copied(),
                        any_listener_ran,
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
                    kind: fp.kinds[idx],
                    retargeted: None,
                    scope_root: -1,
                    phase,
                    capture: cap,
                    hide_win_event: false,
                };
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
                };
                invoke_with_cache(sc, dctx, &ev, step, &mut run, mode);
                if any_listener_ran {
                    cap_cache_valid = false;
                } else if cap && is_empty && idx < 32 {
                    cap_empty_mask |= 1u64 << idx;
                }
                (any_listener_ran || prev_ran) && ev.truthy(sc, S_STOPPED)
            };
            if any_capture && !stopped {
                stopped = (1..n).rev().any(|i| fire(scope, i, 1, true)) || fire(scope, 0, 2, true);
            }
            if !stopped && !fire(scope, 0, 2, false) && bubbles {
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
                &fp.path,
                &fp.kinds,
                used_fast_path.then_some(fp.meta.as_slice()),
                &fp.shadow_links,
                fp.has_closed_shadow,
                fp.orig_target_in_shadow,
                rel_obj,
                any_capture,
                &mut host_empty_stack,
                &mut active_cache,
                &mut any_listener_ran,
            );
            clear_targets = outcome.clear_targets;
            final_rel_override = outcome.final_rel_override;
        }
    } // !dead_unload
    let nul = v8::null(scope);
    ev.set_phase(scope, 0, nul.into());
    for (slot, val) in [
        (S_STOPPED, bool_false),
        (S_IMMEDIATE, bool_false),
        (S_PATH, nul.into()),
        (S_PATH_DONE, bool_true),
        (S_DISPATCHED, bool_false),
    ] {
        ev.set(scope, slot, val);
    }
    drop(active_path_guard);
    if clear_targets {
        ev.set(scope, S_TARGET, nul.into());
        event_hooks::set_event_related_target(scope, evo, nul.into());
    } else if let Some(rel_ov) = final_rel_override {
        event_hooks::set_event_related_target(scope, evo, rel_ov.into());
    }
    let canceled = ev.truthy(scope, S_PREVENTED);
    let mut ret = !canceled;
    if native_hooks {
        if let Some(saved) = saved_iwin_ev {
            event_hooks::restore_iframe_ev(scope, saved);
        }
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
