//! W3C WICG Observable API: `Observable`, `Subscriber`, `EventTarget.prototype.when`.
//!
//! Multicast active-subscriber model (WICG/observable#214), DOM abort-algorithm
//! ordering (#154/#96), `Observable.from()` (Observable/AsyncIterable/Iterable/Promise),
//! detached-iframe gating, per-iframe realms, and `EventTarget.prototype.when`.
//! Operators and Promise consumers live in [`super::observable_ops_d2`].

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute,
    ReturnValue,
};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::{new_dom_exception, throw_type_error};
use super::events_handlers_d1g::iframe_win_is_fully_active;
use super::finalize_window::{make_native_fn, RawCb};
use super::iframe_nav_d1n::{
    active_incumbent_window, restore_incumbent_window, swap_incumbent_window,
};
use super::observable_from_d2::{
    cb_et_when, cb_observable_from, install_iframe_observable_accessors,
    observable_from_external_refs, subscribe_event_target, subscribe_from_async_iter,
    subscribe_from_promise, subscribe_from_sync_iter,
};
use super::observable_ops_d2::{
    install_observable_ops, observable_ops_external_refs, run_operator_subscribe,
};
use super::tail_chrome157::make_ctor;

pub(super) const KIND_USER: i32 = 0;
pub(super) const KIND_FROM_SYNC_ITER: i32 = 1;
pub(super) const KIND_FROM_ASYNC_ITER: i32 = 2;
pub(super) const KIND_FROM_PROMISE: i32 = 3;
pub(super) const KIND_EVENT_TARGET: i32 = 4;
pub(super) const KIND_MAP: i32 = 5;
pub(super) const KIND_FILTER: i32 = 6;
pub(super) const KIND_TAKE: i32 = 7;
pub(super) const KIND_DROP: i32 = 8;
pub(super) const KIND_FLAT_MAP: i32 = 9;
pub(super) const KIND_SWITCH_MAP: i32 = 10;
pub(super) const KIND_CATCH: i32 = 11;
pub(super) const KIND_FINALLY: i32 = 12;
pub(super) const KIND_TAKE_UNTIL: i32 = 13;
pub(super) const KIND_INSPECT: i32 = 14;

pub(super) const OBS_KIND: u32 = 0;
pub(super) const OBS_PAYLOAD: u32 = 1;
pub(super) const OBS_ACTIVE_SUB: u32 = 2;
pub(super) const OBS_OWNER_WIN: u32 = 3;

pub(super) const SUB_ACTIVE: u32 = 0;
pub(super) const SUB_SIGNAL: u32 = 1;
pub(super) const SUB_AC: u32 = 2;
pub(super) const SUB_TEARDOWNS: u32 = 3;
pub(super) const SUB_OBSERVERS: u32 = 4;
pub(super) const SUB_OBS_STATE: u32 = 5;
pub(super) const SUB_OWNER_WIN: u32 = 6;

pub(super) const IO_NEXT: u32 = 0;
pub(super) const IO_ERROR: u32 = 1;
pub(super) const IO_COMPLETE: u32 = 2;
pub(super) const IO_ACTIVE: u32 = 3;
pub(super) const IO_SIGNAL: u32 = 4;
pub(super) const IO_ABORT_ENTRY: u32 = 5;
pub(super) const IO_INCUMBENT: u32 = 6;

pub(crate) fn observable_d2_external_refs() -> Vec<RawCb> {
    let mut refs: Vec<RawCb> = vec![
        cb_observable_ctor,
        cb_observable_subscribe,
        cb_subscriber_ctor,
        cb_sub_getter,
        cb_sub_method,
        cb_as_signal_abort_ext,
        cb_sub_abort_unsubscribe,
    ];
    refs.extend(observable_from_external_refs());
    refs.extend(observable_ops_external_refs());
    refs
}

// ============================================================================
// Private keys, brand checks, error & realm helpers
// ============================================================================

#[inline]
fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &[u8]) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(scope, name, v8::NewStringType::Internalized).unwrap();
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(super) fn arr_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    arr.get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[inline]
pub(super) fn arr_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Array>> {
    arr.get_index(scope, idx)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

#[inline]
pub(super) fn arr_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Function>> {
    arr.get_index(scope, idx)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

#[inline]
pub(super) fn arr_bool(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
) -> bool {
    arr.get_index(scope, idx)
        .is_some_and(|v| v.boolean_value(scope))
}

#[inline]
pub(super) fn mk_type_err<'s>(scope: &mut v8::PinScope<'s, '_>, msg: &str) -> Local<'s, v8::Value> {
    let s = v8_str(scope, msg);
    v8::Exception::type_error(scope, s)
}

#[inline]
pub(super) fn mk_range_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
) -> Local<'s, v8::Value> {
    let s = v8_str(scope, msg);
    v8::Exception::range_error(scope, s)
}

#[inline]
pub(super) fn mk_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    arity: i32,
    data: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let d = data.map(|v| Local::new(scope, v));
    make_native_fn(scope, cb, "", arity, d)
}

pub(super) fn obs_state_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    let key = priv_key(scope, b"diting:obs_state");
    Local::<v8::Array>::try_from(obj.get_private(scope, key)?).ok()
}

pub(super) fn sub_state_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    let key = priv_key(scope, b"diting:sub_state");
    Local::<v8::Array>::try_from(obj.get_private(scope, key)?).ok()
}

pub(super) fn is_owner_live(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_win: Option<Local<'_, v8::Value>>,
) -> bool {
    let Some(ow) = owner_win.and_then(|v| {
        if v.is_null_or_undefined() || v.strict_equals(global.into()) {
            None
        } else {
            Local::<v8::Object>::try_from(v).ok()
        }
    }) else {
        return true;
    };
    iframe_win_is_fully_active(scope, global, ow)
}

pub(super) fn owner_win_from_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Value>> {
    state
        .get_index(scope, idx)
        .filter(|v| !v.is_null_or_undefined())
}

pub(super) fn new_obs_with_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    kind: i32,
    payload: Local<'_, v8::Value>,
    owner_win: Option<Local<'_, v8::Value>>,
) -> Local<'s, v8::Object> {
    let p_l = Local::new(scope, proto);
    let obj = v8::Object::with_prototype_and_properties(scope, p_l.into(), &[], &[]);
    let state = v8::Array::new(scope, 4);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    state.set_index(scope, OBS_KIND, v8::Integer::new(scope, kind).into());
    state.set_index(scope, OBS_PAYLOAD, payload);
    state.set_index(scope, OBS_ACTIVE_SUB, null_v);
    state.set_index(scope, OBS_OWNER_WIN, owner_win.unwrap_or(null_v));
    let key = priv_key(scope, b"diting:obs_state");
    let _ = obj.set_private(scope, key, state.into());
    obj
}

pub(super) fn obs_proto_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let target = win
        .filter(|v| !v.is_null_or_undefined() && !v.strict_equals(global.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(w_obj) = target {
        if let Some(p) = get_prop(scope, w_obj, "Observable")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(p);
        }
    }
    get_prop(scope, global, "Observable")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn new_observable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    payload: Local<'_, v8::Value>,
    owner_win: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let proto = obs_proto_for_win(scope, global, owner_win)?;
    Some(new_obs_with_proto(scope, proto, kind, payload, owner_win))
}

fn parse_error_location(stack: &str) -> Option<(String, i32, i32)> {
    for line in stack.lines().skip(1) {
        let trimmed = line.trim();
        let rest = if let Some(idx) = trimmed.rfind('(') {
            trimmed[idx + 1..].trim_end_matches(')')
        } else if let Some(r) = trimmed.strip_prefix("at ") {
            r.trim()
        } else {
            continue;
        };
        let mut parts = rest.rsplitn(3, ':');
        let (col_s, line_s, file_s) = (parts.next()?, parts.next()?, parts.next()?);
        if let (Ok(ln), Ok(col)) = (line_s.parse::<i32>(), col_s.parse::<i32>()) {
            if ln > 0 {
                return Some((file_s.to_string(), ln, col));
            }
        }
    }
    None
}

pub(super) fn report_observable_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_win: Option<Local<'_, v8::Value>>,
    err: Local<'_, v8::Value>,
) {
    if !is_owner_live(scope, global, owner_win) {
        return;
    }
    let target = owner_win
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or(global);

    let (message, mut filename, mut lineno, mut colno) = {
        v8::tc_scope!(let tc, scope);
        let eo = Local::<v8::Object>::try_from(err).ok();
        let nm = eo
            .and_then(|o| get_prop(tc, o, "name"))
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc));
        let ms = eo
            .and_then(|o| get_prop(tc, o, "message"))
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc));
        let full = match (nm, ms) {
            (Some(n), Some(m)) if !m.is_empty() => format!("Uncaught {n}: {m}"),
            (Some(n), _) => format!("Uncaught {n}"),
            _ => {
                let s = err
                    .to_string(tc)
                    .map(|s| s.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| "Error".to_string());
                format!("Uncaught {s}")
            }
        };
        let loc = eo
            .and_then(|o| get_prop(tc, o, "stack"))
            .filter(|v| v.is_string())
            .and_then(|v| parse_error_location(&v.to_rust_string_lossy(tc)))
            .unwrap_or_else(|| (String::new(), 0, 0));
        if tc.has_caught() {
            tc.reset();
        }
        (full, loc.0, loc.1, loc.2)
    };

    if lineno == 0 {
        if let Some(st) = v8::StackTrace::current_stack_trace(scope, 10) {
            for i in 0..st.get_frame_count() {
                if let Some(frame) = st.get_frame(scope, i) {
                    let ln = frame.get_line_number() as i32;
                    let col = frame.get_column() as i32;
                    if ln > 0 {
                        lineno = ln;
                        colno = if col > 0 { col } else { 1 };
                        filename = frame
                            .get_script_name(scope)
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        break;
                    }
                }
            }
        }
    }

    v8::tc_scope!(let tc, scope);
    if let Some(ee_ctor) =
        get_prop(tc, global, "ErrorEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ev_name = v8_str(tc, "error");
        let init = v8::Object::new(tc);
        let tr = v8::Boolean::new(tc, true);
        let mv = v8_str(tc, &message);
        let fv = v8_str(tc, &filename);
        let lv = v8::Integer::new(tc, lineno);
        let cv = v8::Integer::new(tc, colno);
        set_prop(tc, init, "message", mv.into());
        set_prop(tc, init, "filename", fv.into());
        set_prop(tc, init, "lineno", lv.into());
        set_prop(tc, init, "colno", cv.into());
        set_prop(tc, init, "error", err);
        set_prop(tc, init, "cancelable", tr.into());
        if let Some(ev) = ee_ctor.new_instance(tc, &[ev_name.into(), init.into()]) {
            if let Some(st) = crate::native::event::state_of(tc, ev) {
                let _ = st.set_index(tc, crate::native::event::S_TRUSTED, tr.into());
            }
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

// ============================================================================
// AbortSignal abort-algorithm extension
// ============================================================================

pub(super) fn new_abort_controller<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = get_prop(scope, global, "AbortController")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    ctor.new_instance(scope, &[])
}

pub(super) fn abort_signal_any<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    signals: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Object>> {
    let as_ctor = get_prop(scope, global, "AbortSignal")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let arr = v8::Array::new(scope, signals.len() as i32);
    for (i, &s) in signals.iter().enumerate() {
        arr.set_index(scope, i as u32, s);
    }
    call_method(scope, as_ctor, "any", &[arr.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn is_signal_aborted(
    scope: &mut v8::PinScope<'_, '_>,
    sig: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, sig, "aborted").is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn signal_reason<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sig: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    get_prop(scope, sig, "reason").unwrap_or_else(|| v8::undefined(scope).into())
}

pub(super) fn add_abort_algo<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sig: Local<'_, v8::Object>,
    algo_fn: Local<'_, v8::Function>,
) -> Local<'s, v8::Array> {
    let key = priv_key(scope, b"diting:abort_algos");
    let arr = sig
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            let _ = sig.set_private(scope, key, a.into());
            a
        });
    let entry = v8::Array::new(scope, 2);
    entry.set_index(scope, 0, v8::Boolean::new(scope, true).into());
    entry.set_index(scope, 1, algo_fn.into());
    let len = arr.length();
    arr.set_index(scope, len, entry.into());
    entry
}

pub(super) fn remove_abort_algo(scope: &mut v8::PinScope<'_, '_>, entry_val: Local<'_, v8::Value>) {
    if let Ok(entry) = Local::<v8::Array>::try_from(entry_val) {
        entry.set_index(scope, 0, v8::Boolean::new(scope, false).into());
    }
}

fn run_signal_abort_algos(
    scope: &mut v8::PinScope<'_, '_>,
    sig: Local<'_, v8::Object>,
    reason: Local<'_, v8::Value>,
) -> bool {
    let key = priv_key(scope, b"diting:abort_algos");
    let Some(arr) = sig
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return true;
    };
    let len = arr.length();
    let mut entries = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(e) = arr_arr(scope, arr, i) {
            entries.push(e);
        }
    }
    let _ = sig.set_private(scope, key, v8::Array::new(scope, 0).into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    for entry in entries {
        if !arr_bool(scope, entry, 0) {
            continue;
        }
        entry.set_index(scope, 0, fv);
        if let Some(func) = arr_fn(scope, entry, 1) {
            v8::tc_scope!(let tc, scope);
            let _ = func.call(tc, undef, &[reason]);
            if tc.has_caught() {
                tc.rethrow();
                return false;
            }
        }
    }
    true
}

fn dispatch_trusted_abort_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ab = v8_str(scope, "abort");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ab.into()]) {
            if let Some(st) = crate::native::event::state_of(scope, ev) {
                let _ = st.set_index(
                    scope,
                    crate::native::event::S_TRUSTED,
                    v8::Boolean::new(scope, true).into(),
                );
            }
            let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
        }
    }
}

unsafe extern "C" fn cb_as_signal_abort_ext(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if get_prop(scope, this, "_aborted").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let reason_arg = args.get(0);
    let realm_win =
        get_prop(scope, this, "_realmWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let reason: Local<'_, v8::Value> = if !reason_arg.is_undefined() {
        reason_arg
    } else if let Some(rw) = realm_win.filter(|w| !w.strict_equals(global.into())) {
        get_prop(scope, rw, "DOMException")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|ctor| {
                let mv = v8_str(scope, "The operation was aborted.");
                let nv = v8_str(scope, "AbortError");
                ctor.new_instance(scope, &[mv.into(), nv.into()])
                    .map(Into::into)
            })
            .unwrap_or_else(|| new_dom_exception(scope, "The operation was aborted.", "AbortError"))
    } else {
        new_dom_exception(scope, "The operation was aborted.", "AbortError")
    };

    let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    set_prop(scope, this, "_aborted", tr);
    set_prop(scope, this, "_reason", reason);

    let mut deps_to_fire = Vec::new();
    if let Some(deps) =
        get_prop(scope, this, "_depSignals").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..deps.length() {
            if let Some(dep) = arr_obj(scope, deps, i) {
                if !get_prop(scope, dep, "_aborted").is_some_and(|v| v.boolean_value(scope)) {
                    set_prop(scope, dep, "_aborted", tr);
                    set_prop(scope, dep, "_reason", reason);
                    deps_to_fire.push(dep);
                }
            }
        }
    }

    if !run_signal_abort_algos(scope, this, reason) {
        return;
    }
    dispatch_trusted_abort_ev(scope, global, this);
    for dep in deps_to_fire {
        if !run_signal_abort_algos(scope, dep, reason) {
            return;
        }
        dispatch_trusted_abort_ev(scope, global, dep);
    }
}

// ============================================================================
// Subscriber
// ============================================================================

pub(super) fn create_subscriber<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obs_state: Local<'_, v8::Array>,
    owner_win: Option<Local<'_, v8::Value>>,
    pre_aborted_reason: Option<Local<'_, v8::Value>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Array>)> {
    let sub_proto = get_prop(scope, global, "Subscriber")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ac = new_abort_controller(scope, global)?;
    let sig = get_prop(scope, ac, "signal").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if let Some(reason) = pre_aborted_reason {
        set_prop(scope, sig, "_aborted", v8::Boolean::new(scope, true).into());
        set_prop(scope, sig, "_reason", reason);
    }
    let sub_obj = v8::Object::with_prototype_and_properties(scope, sub_proto.into(), &[], &[]);
    let st = v8::Array::new(scope, 7);
    let ow = owner_win.unwrap_or_else(|| v8::null(scope).into());
    st.set_index(
        scope,
        SUB_ACTIVE,
        v8::Boolean::new(scope, pre_aborted_reason.is_none()).into(),
    );
    st.set_index(scope, SUB_SIGNAL, sig.into());
    st.set_index(scope, SUB_AC, ac.into());
    st.set_index(scope, SUB_TEARDOWNS, v8::Array::new(scope, 0).into());
    st.set_index(scope, SUB_OBSERVERS, v8::Array::new(scope, 0).into());
    st.set_index(scope, SUB_OBS_STATE, obs_state.into());
    st.set_index(scope, SUB_OWNER_WIN, ow);
    let key = priv_key(scope, b"diting:sub_state");
    let _ = sub_obj.set_private(scope, key, st.into());
    Some((sub_obj, st))
}

#[inline]
pub(super) fn sub_is_active(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) -> bool {
    arr_bool(scope, st, SUB_ACTIVE)
}

#[inline]
pub(super) fn sub_signal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    arr_obj(scope, st, SUB_SIGNAL)
}

pub(super) fn sub_add_teardown_fn(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    fn_val: Local<'_, v8::Function>,
) {
    let ow = owner_win_from_state(scope, st, SUB_OWNER_WIN);
    if !is_owner_live(scope, global, ow) {
        return;
    }
    if sub_is_active(scope, st) {
        if let Some(tds) = arr_arr(scope, st, SUB_TEARDOWNS) {
            let len = tds.length();
            tds.set_index(scope, len, fn_val.into());
        }
    } else {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        v8::tc_scope!(let tc, scope);
        let _ = fn_val.call(tc, undef, &[]);
        if tc.has_caught() {
            if let Some(ex) = tc.exception() {
                tc.reset();
                report_observable_error(tc, global, ow, ex);
            }
        }
    }
}

pub(super) fn close_subscription(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    abort_reason: Option<Local<'_, v8::Value>>,
) -> bool {
    if !sub_is_active(scope, st) {
        return true;
    }
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    st.set_index(scope, SUB_ACTIVE, fv);

    if let Some(obs_st) = arr_arr(scope, st, SUB_OBS_STATE) {
        if obs_st
            .get_index(scope, OBS_ACTIVE_SUB)
            .is_some_and(|v| v.strict_equals(st.into()))
        {
            obs_st.set_index(scope, OBS_ACTIVE_SUB, v8::null(scope).into());
        }
    }
    if let Some(obs_list) = arr_arr(scope, st, SUB_OBSERVERS) {
        for i in 0..obs_list.length() {
            if let Some(io) = arr_arr(scope, obs_list, i) {
                io.set_index(scope, IO_ACTIVE, fv);
                if let Some(entry) = io.get_index(scope, IO_ABORT_ENTRY) {
                    remove_abort_algo(scope, entry);
                }
            }
        }
        st.set_index(scope, SUB_OBSERVERS, v8::Array::new(scope, 0).into());
    }
    if let Some(ac) = arr_obj(scope, st, SUB_AC) {
        let r_arg = abort_reason.unwrap_or_else(|| v8::undefined(scope).into());
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, ac, "abort", &[r_arg]);
        if tc.has_caught() {
            tc.rethrow();
            return false;
        }
    }
    let ow = owner_win_from_state(scope, st, SUB_OWNER_WIN);
    if let Some(tds) = arr_arr(scope, st, SUB_TEARDOWNS) {
        let mut list = Vec::with_capacity(tds.length() as usize);
        for i in 0..tds.length() {
            if let Some(f) = arr_fn(scope, tds, i) {
                list.push(f);
            }
        }
        st.set_index(scope, SUB_TEARDOWNS, v8::Array::new(scope, 0).into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        for f in list.into_iter().rev() {
            v8::tc_scope!(let tc, scope);
            let _ = f.call(tc, undef, &[]);
            if tc.has_caught() {
                if let Some(ex) = tc.exception() {
                    tc.reset();
                    report_observable_error(tc, global, ow, ex);
                }
            }
        }
    }
    true
}

fn snapshot_observers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
) -> Vec<Local<'s, v8::Array>> {
    let Some(obs_list) = arr_arr(scope, st, SUB_OBSERVERS) else {
        return Vec::new();
    };
    (0..obs_list.length())
        .filter_map(|i| arr_arr(scope, obs_list, i))
        .collect()
}

fn invoke_io_callback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ow: Option<Local<'_, v8::Value>>,
    io: Local<'_, v8::Array>,
    slot: u32,
    arg: Option<Local<'_, v8::Value>>,
    report_missing_err: Option<Local<'_, v8::Value>>,
) {
    let inc = io
        .get_index(scope, IO_INCUMBENT)
        .filter(|v| !v.is_null_or_undefined());
    if let Some(inc_v) = inc {
        if !is_owner_live(scope, global, Some(inc_v)) {
            return;
        }
    }
    let Some(func) = arr_fn(scope, io, slot) else {
        if let Some(err) = report_missing_err {
            report_observable_error(scope, global, ow, err);
        }
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let saved = inc.map(|iw| swap_incumbent_window(scope, global, iw));
    v8::tc_scope!(let tc, scope);
    let _ = match arg {
        Some(a) => func.call(tc, undef, &[a]),
        None => func.call(tc, undef, &[]),
    };
    let caught = if tc.has_caught() {
        let ex = tc.exception();
        tc.reset();
        ex
    } else {
        None
    };
    if let Some(sv) = saved {
        restore_incumbent_window(tc, global, sv);
    }
    if let Some(ex) = caught {
        report_observable_error(tc, global, ow, ex);
    }
}

pub(super) fn subscriber_next(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    value: Local<'_, v8::Value>,
) {
    let ow = owner_win_from_state(scope, st, SUB_OWNER_WIN);
    if !is_owner_live(scope, global, ow) || !sub_is_active(scope, st) {
        return;
    }
    for io in snapshot_observers(scope, st) {
        if !arr_bool(scope, io, IO_ACTIVE) {
            continue;
        }
        if !is_owner_live(scope, global, ow) {
            return;
        }
        invoke_io_callback(scope, global, ow, io, IO_NEXT, Some(value), None);
    }
}

pub(super) fn subscriber_complete(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    let ow = owner_win_from_state(scope, st, SUB_OWNER_WIN);
    if !is_owner_live(scope, global, ow) || !sub_is_active(scope, st) {
        return;
    }
    let snap = snapshot_observers(scope, st);
    if !close_subscription(scope, global, st, None) {
        return;
    }
    for io in snap {
        if !is_owner_live(scope, global, ow) {
            return;
        }
        invoke_io_callback(scope, global, ow, io, IO_COMPLETE, None, None);
    }
}

pub(super) fn subscriber_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    let ow = owner_win_from_state(scope, st, SUB_OWNER_WIN);
    if !is_owner_live(scope, global, ow) {
        return;
    }
    if !sub_is_active(scope, st) {
        report_observable_error(scope, global, ow, err);
        return;
    }
    let snap = snapshot_observers(scope, st);
    if !close_subscription(scope, global, st, Some(err)) {
        return;
    }
    for io in snap {
        if !is_owner_live(scope, global, ow) {
            return;
        }
        invoke_io_callback(scope, global, ow, io, IO_ERROR, Some(err), Some(err));
    }
}

pub(super) unsafe extern "C" fn cb_subscriber_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    throw_type_error(
        scope,
        "Failed to construct 'Subscriber': Illegal constructor",
    );
}

// data: 0 = active, 1 = signal
unsafe extern "C" fn cb_sub_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(st) = sub_state_of(scope, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => rv.set_bool(sub_is_active(scope, st)),
        1 => {
            if let Some(sig) = st.get_index(scope, SUB_SIGNAL) {
                rv.set(sig);
            }
        }
        _ => {}
    }
}

// data: 0 = next, 1 = error, 2 = complete, 3 = addTeardown
unsafe extern "C" fn cb_sub_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) = sub_state_of(scope, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let global = scope.get_current_context().global(scope);
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'next' on 'Subscriber': 1 argument required, but only 0 present.",
                );
                return;
            }
            subscriber_next(scope, global, st, args.get(0));
        }
        1 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'error' on 'Subscriber': 1 argument required, but only 0 present.",
                );
                return;
            }
            subscriber_error(scope, global, st, args.get(0));
        }
        2 => subscriber_complete(scope, global, st),
        3 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'addTeardown' on 'Subscriber': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Ok(fn_val) = Local::<v8::Function>::try_from(args.get(0)) else {
                throw_type_error(
                    scope,
                    "Failed to execute 'addTeardown' on 'Subscriber': parameter 1 is not of type 'Function'.",
                );
                return;
            };
            sub_add_teardown_fn(scope, global, st, fn_val);
        }
        _ => {}
    }
}

// ============================================================================
// Core subscribe algorithm + InternalObserver
// ============================================================================

pub(super) fn make_internal_observer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    next_fn: Option<Local<'_, v8::Function>>,
    error_fn: Option<Local<'_, v8::Function>>,
    complete_fn: Option<Local<'_, v8::Function>>,
    incumbent: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Array> {
    let io = v8::Array::new(scope, 7);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    io.set_index(scope, IO_NEXT, next_fn.map(Into::into).unwrap_or(null_v));
    io.set_index(scope, IO_ERROR, error_fn.map(Into::into).unwrap_or(null_v));
    io.set_index(
        scope,
        IO_COMPLETE,
        complete_fn.map(Into::into).unwrap_or(null_v),
    );
    io.set_index(scope, IO_ACTIVE, v8::Boolean::new(scope, true).into());
    io.set_index(scope, IO_SIGNAL, null_v);
    io.set_index(scope, IO_ABORT_ENTRY, null_v);
    io.set_index(
        scope,
        IO_INCUMBENT,
        incumbent.map(Into::into).unwrap_or(null_v),
    );
    io
}

pub(super) fn parse_subscribe_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    method_name: &str,
) -> Result<Option<Local<'s, v8::Object>>, ()> {
    if val.is_null_or_undefined() {
        return Ok(None);
    }
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{method_name}' on 'Observable': cannot convert to dictionary."
            ),
        );
        return Err(());
    };
    let k = v8_str(scope, "signal");
    let Some(sv) = obj.get(scope, k.into()) else {
        return Err(());
    };
    if sv.is_undefined() {
        return Ok(None);
    }
    let is_as = Local::<v8::Object>::try_from(sv).ok().filter(|sig_obj| {
        get_prop(scope, global, "AbortSignal")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| sig_obj.instance_of(scope, c))
            .unwrap_or(false)
    });
    match is_as {
        Some(sig_obj) => Ok(Some(sig_obj)),
        None => {
            throw_type_error(
                scope,
                &format!(
                    "Failed to execute '{method_name}' on 'Observable': Failed to read the 'signal' property from 'SubscribeOptions': Failed to convert value to 'AbortSignal'."
                ),
            );
            Err(())
        }
    }
}

unsafe extern "C" fn cb_sub_abort_unsubscribe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(sub_st), Some(io)) = (arr_arr(scope, data, 0), arr_arr(scope, data, 1)) else {
        return;
    };
    io.set_index(scope, IO_ACTIVE, v8::Boolean::new(scope, false).into());
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let mut remaining = 0u32;
    if let Some(obs_list) = arr_arr(scope, sub_st, SUB_OBSERVERS) {
        let next_list = v8::Array::new(scope, 0);
        for i in 0..obs_list.length() {
            if let Some(item) = obs_list.get_index(scope, i) {
                if !item.strict_equals(io.into()) {
                    next_list.set_index(scope, remaining, item);
                    remaining += 1;
                }
            }
        }
        sub_st.set_index(scope, SUB_OBSERVERS, next_list.into());
    }
    if remaining == 0 {
        let global = scope.get_current_context().global(scope);
        let _ = close_subscription(scope, global, sub_st, Some(args.get(0)));
    }
}

fn attach_io_signal(
    scope: &mut v8::PinScope<'_, '_>,
    sub_st: Local<'_, v8::Array>,
    io: Local<'_, v8::Array>,
    sig: Local<'_, v8::Object>,
) {
    io.set_index(scope, IO_SIGNAL, sig.into());
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, sub_st.into());
    data.set_index(scope, 1, io.into());
    if let Some(cb) = mk_cb(scope, cb_sub_abort_unsubscribe, 1, Some(data.into())) {
        let entry = add_abort_algo(scope, sig, cb);
        io.set_index(scope, IO_ABORT_ENTRY, entry.into());
    }
}

pub(super) fn subscribe_internal(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obs_state: Local<'_, v8::Array>,
    io: Local<'_, v8::Array>,
    options_signal: Option<Local<'_, v8::Object>>,
) {
    let ow = owner_win_from_state(scope, obs_state, OBS_OWNER_WIN);
    if !is_owner_live(scope, global, ow) {
        return;
    }
    let pre_aborted = options_signal
        .filter(|&sig| is_signal_aborted(scope, sig))
        .map(|sig| signal_reason(scope, sig));

    if let Some(active_st) = arr_arr(scope, obs_state, OBS_ACTIVE_SUB) {
        if sub_is_active(scope, active_st) {
            if pre_aborted.is_some() {
                io.set_index(scope, IO_ACTIVE, v8::Boolean::new(scope, false).into());
                return;
            }
            if let Some(obs_list) = arr_arr(scope, active_st, SUB_OBSERVERS) {
                let len = obs_list.length();
                obs_list.set_index(scope, len, io.into());
            }
            if let Some(sig) = options_signal {
                attach_io_signal(scope, active_st, io, sig);
            }
            return;
        }
    }

    let Some((sub_obj, sub_st)) = create_subscriber(scope, global, obs_state, ow, pre_aborted)
    else {
        return;
    };
    if pre_aborted.is_none() {
        obs_state.set_index(scope, OBS_ACTIVE_SUB, sub_st.into());
        if let Some(obs_list) = arr_arr(scope, sub_st, SUB_OBSERVERS) {
            obs_list.set_index(scope, 0, io.into());
        }
        if let Some(sig) = options_signal {
            attach_io_signal(scope, sub_st, io, sig);
        }
    } else {
        io.set_index(scope, IO_ACTIVE, v8::Boolean::new(scope, false).into());
    }

    let kind = obs_state
        .get_index(scope, OBS_KIND)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(KIND_USER);
    let payload = obs_state
        .get_index(scope, OBS_PAYLOAD)
        .unwrap_or_else(|| v8::undefined(scope).into());

    match kind {
        KIND_USER => {
            if let Ok(cb) = Local::<v8::Function>::try_from(payload) {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                v8::tc_scope!(let tc, scope);
                let _ = cb.call(tc, undef, &[sub_obj.into()]);
                if tc.has_caught() {
                    if let Some(ex) = tc.exception() {
                        tc.reset();
                        subscriber_error(tc, global, sub_st, ex);
                    }
                }
            }
        }
        KIND_FROM_SYNC_ITER => subscribe_from_sync_iter(scope, global, sub_st, payload),
        KIND_FROM_ASYNC_ITER => subscribe_from_async_iter(scope, global, sub_st, payload),
        KIND_FROM_PROMISE => subscribe_from_promise(scope, sub_st, payload),
        KIND_EVENT_TARGET => subscribe_event_target(scope, sub_st, payload),
        _ => run_operator_subscribe(scope, global, kind, sub_st, payload, ow),
    }
}

// ============================================================================
// Observable constructor, Observable.from, Observable.prototype.subscribe
// ============================================================================

pub(super) fn construct_observable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &FunctionCallbackArguments<'s>,
    proto: Option<Local<'_, v8::Object>>,
    owner_win: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'Observable': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'Observable': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        throw_type_error(
            scope,
            "Failed to construct 'Observable': parameter 1 is not of type 'Function'.",
        );
        return None;
    };
    let this = args.this();
    if let Some(p) = proto {
        let _ = this.set_prototype(scope, p.into());
    }
    let state = v8::Array::new(scope, 4);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    state.set_index(scope, OBS_KIND, v8::Integer::new(scope, KIND_USER).into());
    state.set_index(scope, OBS_PAYLOAD, cb.into());
    state.set_index(scope, OBS_ACTIVE_SUB, null_v);
    state.set_index(scope, OBS_OWNER_WIN, owner_win.unwrap_or(null_v));
    let key = priv_key(scope, b"diting:obs_state");
    let _ = this.set_private(scope, key, state.into());
    Some(this)
}

unsafe extern "C" fn cb_observable_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let inc = active_incumbent_window(scope, global).map(Into::into);
    if let Some(inst) = construct_observable(scope, &args, None, inc) {
        rv.set(inst.into());
    }
}

unsafe extern "C" fn cb_observable_subscribe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(obs_st) = obs_state_of(scope, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let global = scope.get_current_context().global(scope);
    let obs_arg = args.get(0);
    let (mut next_fn, mut error_fn, mut complete_fn) = (None, None, None);
    if obs_arg.is_function() {
        next_fn = Local::<v8::Function>::try_from(obs_arg).ok();
    } else if !obs_arg.is_null_or_undefined() {
        let Ok(obj) = Local::<v8::Object>::try_from(obs_arg) else {
            throw_type_error(
                scope,
                "Failed to execute 'subscribe' on 'Observable': parameter 1 is not an object or function.",
            );
            return;
        };
        for (prop, slot) in [
            ("next", &mut next_fn),
            ("error", &mut error_fn),
            ("complete", &mut complete_fn),
        ] {
            let k = v8_str(scope, prop);
            let Some(v) = obj.get(scope, k.into()) else {
                return;
            };
            if !v.is_undefined() {
                match Local::<v8::Function>::try_from(v) {
                    Ok(f) => *slot = Some(f),
                    Err(_) => {
                        throw_type_error(
                            scope,
                            &format!(
                                "Failed to execute 'subscribe' on 'Observable': Failed to read the '{prop}' property from 'Observer': The provided value is not of type 'Function'."
                            ),
                        );
                        return;
                    }
                }
            }
        }
    }
    let Ok(sig_opt) = parse_subscribe_options(scope, global, args.get(1), "subscribe") else {
        return;
    };
    let inc = active_incumbent_window(scope, global);
    let io = make_internal_observer(scope, next_fn, error_fn, complete_fn, inc);
    subscribe_internal(scope, global, obs_st, io, sig_opt);
}

// ============================================================================
// Installer
// ============================================================================

fn define_proto_method_data(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    cb: RawCb,
    arity: i32,
    data: Option<Local<'_, v8::Value>>,
) {
    let d = data.map(|v| Local::new(scope, v));
    if let Some(f) = make_native_fn(scope, cb, name, arity, d) {
        let k = v8_str(scope, name);
        let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
    }
}

pub fn install_observable(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(as_proto) = get_prop(scope, global, "AbortSignal")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(f) = make_native_fn(scope, cb_as_signal_abort_ext, "_signalAbort", 1, None) {
            let k = v8_str(scope, "_signalAbort");
            let _ = as_proto.define_own_property(
                scope,
                k.into(),
                f.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    if let Some(sub_ctor) = make_ctor(scope, cb_subscriber_ctor, "Subscriber", 0, None) {
        let sub_proto = v8::Object::new(scope);
        let pk = v8_str(scope, "prototype");
        let _ = sub_ctor.define_own_property(
            scope,
            pk.into(),
            sub_proto.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        let ck = v8_str(scope, "constructor");
        let _ = sub_proto.define_own_property(
            scope,
            ck.into(),
            sub_ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
        let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
        let tag_v = v8_str(scope, "Subscriber");
        let _ = sub_proto.define_own_property(
            scope,
            tag_sym,
            tag_v.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        for (idx, name) in [(0, "active"), (1, "signal")] {
            let id_v = v8::Integer::new(scope, idx);
            if let Some(g) = make_native_fn(
                scope,
                cb_sub_getter,
                &format!("get {name}"),
                0,
                Some(id_v.into()),
            ) {
                let k: Local<Name> = v8_str(scope, name).into();
                super::tail_dom_canvas::define_accessor(scope, sub_proto, k, Some(g), None);
            }
        }
        for (idx, name, arity) in [
            (3, "addTeardown", 1),
            (2, "complete", 0),
            (1, "error", 1),
            (0, "next", 1),
        ] {
            let id_v = v8::Integer::new(scope, idx);
            define_proto_method_data(
                scope,
                sub_proto,
                name,
                cb_sub_method,
                arity,
                Some(id_v.into()),
            );
        }
        let sk = v8_str(scope, "Subscriber");
        let _ = global.define_own_property(
            scope,
            sk.into(),
            sub_ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }

    if let Some(obs_ctor) = make_ctor(scope, cb_observable_ctor, "Observable", 1, None) {
        let obs_proto = v8::Object::new(scope);
        let pk = v8_str(scope, "prototype");
        let _ = obs_ctor.define_own_property(
            scope,
            pk.into(),
            obs_proto.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        let ck = v8_str(scope, "constructor");
        let _ = obs_proto.define_own_property(
            scope,
            ck.into(),
            obs_ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
        let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
        let tag_v = v8_str(scope, "Observable");
        let _ = obs_proto.define_own_property(
            scope,
            tag_sym,
            tag_v.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        if let Some(from_fn) = make_native_fn(scope, cb_observable_from, "from", 1, None) {
            let fk = v8_str(scope, "from");
            let _ = obs_ctor.define_own_property(
                scope,
                fk.into(),
                from_fn.into(),
                PropertyAttribute::NONE,
            );
        }
        define_proto_method_data(
            scope,
            obs_proto,
            "subscribe",
            cb_observable_subscribe,
            0,
            None,
        );
        install_observable_ops(scope, obs_proto);
        let ok = v8_str(scope, "Observable");
        let _ = global.define_own_property(
            scope,
            ok.into(),
            obs_ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }

    if let Some(et_proto) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        define_proto_method_data(scope, et_proto, "when", cb_et_when, 1, None);
    }

    install_iframe_observable_accessors(scope, global);
}
