//! Pure helper functions split out of `event_target_dispatch.rs` to keep the
//! core DOM §2.9 dispatch state machine focused and well below the module cap.

use std::borrow::Cow;

use super::event::{S_CANCELABLE, S_PASSIVE, S_PREVENTED};
use super::event_target::{E_CAPTURE, E_CB, flag, hook_fn, private, remove_entry, s};
use super::event_target_dispatch::{DispatchCtx, EventView};
use crate::webidl::core::v8_util::{as_fn, as_obj, istr, priv_get_bool, prop_bool};
use crate::webidl::iframe::iframe_context as ictx;
use v8::Local;

pub(super) fn stamp_caught_err_loc<'a>(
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
pub(super) fn report_listener_exc<'a>(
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

pub(super) type SavedInc<'a> = (
    Local<'a, v8::Private>,
    Local<'a, v8::Value>,
    Local<'a, v8::Value>,
);

#[inline]
pub(super) fn restore_incumbent_override<'a>(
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
pub(super) fn push_incumbent_override<'a>(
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

pub(super) fn mql_owner_type_error<'a>(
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

pub(super) fn report<'a>(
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

pub(super) fn activate_window_user_activation(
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

pub(super) fn is_error_event_obj(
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

pub(super) fn call_on_error_5args<'s>(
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

pub(super) fn push_cb_win_event<'s>(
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

pub(super) fn restore_cb_win_event(
    scope: &mut v8::PinScope<'_, '_>,
    cur_ev_priv: Local<'_, v8::Private>,
    saved: Option<(Local<'_, v8::Object>, Local<'_, v8::Value>)>,
) {
    if let Some((ev_win, prev)) = saved {
        let _ = ev_win.set_private(scope, cur_ev_priv, prev);
    }
}

pub(super) type RealmEvInfo<'a> = ([Local<'a, v8::Private>; 4], bool, bool);

/// Zero-TLS single-borrow resolution of hot per-realm event private keys and flags.
#[inline]
pub(super) fn fast_dispatch_realm_info<'a>(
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
pub(super) fn inline_handler_key_fast(ty_s: &str) -> Option<Cow<'static, str>> {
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

pub(super) fn legacy_event_type_alias(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "animationstart" => "webkitAnimationStart",
        "animationiteration" => "webkitAnimationIteration",
        "animationend" => "webkitAnimationEnd",
        "transitionend" => "webkitTransitionEnd",
        _ => return None,
    })
}

pub(super) fn apply_on_prop_return<'a>(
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
pub(super) fn cb_iframe_win_and_ctx<'s>(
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

#[inline]
pub(super) fn lookup_iframe_win_fallback_fast<'a>(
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
pub(super) fn call_hook_noarg<'a>(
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

pub(super) fn remove_entry_by<'a>(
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
pub(super) fn has_click_in_progress(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
) -> bool {
    let k = istr(scope, b"_ditingClickInProgress");
    target.has_own_property(scope, k.into()) == Some(true)
        && target
            .get(scope, k.into())
            .is_some_and(|v| v.boolean_value(scope))
}
