//! WICG Observable Promise-returning consumers:
//! `toArray`, `forEach`, `first`, `last`, `find`, `every`, `some`, `reduce`.

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::iframe_nav_d1n::active_incumbent_window;
use super::observable_d2::{
    abort_signal_any, add_abort_algo, arr_arr, arr_bool, arr_fn, arr_obj, is_signal_aborted,
    make_internal_observer, mk_cb, mk_range_err, mk_type_err, new_abort_controller, obs_state_of,
    parse_subscribe_options, signal_reason, subscribe_internal,
};

pub(super) fn observable_consumers_external_refs() -> Vec<RawCb> {
    vec![
        cb_consumer_simple,
        cb_consumer_foreach,
        cb_consumer_pred,
        cb_consumer_reduce,
        cb_deferred_reject,
        cb_deferred_reject_reason,
        cb_toarray_next,
        cb_toarray_complete,
        cb_last_next,
        cb_last_complete,
        cb_first_next,
        cb_first_complete,
        cb_foreach_next,
        cb_foreach_complete,
        cb_pred_next,
        cb_pred_complete,
        cb_reduce_next,
        cb_reduce_complete,
    ]
}

fn new_deferred<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>)> {
    let p_ctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let obj = call_method(scope, p_ctor, "withResolvers", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let prom = get_prop(scope, obj, "promise")?;
    let res = get_prop(scope, obj, "resolve")?;
    let rej = get_prop(scope, obj, "reject")?;
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, res);
    pair.set_index(scope, 1, rej);
    Some((prom, pair))
}

fn settle_deferred(
    scope: &mut v8::PinScope<'_, '_>,
    pair: Local<'_, v8::Array>,
    slot: u32,
    val: Local<'_, v8::Value>,
) {
    if let Some(f) = arr_fn(scope, pair, slot) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = f.call(scope, undef, &[val]);
    }
}

fn reject_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p_ctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, p_ctor, "reject", &[err])
}

fn parse_consumer_opts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    method: &str,
) -> Result<Option<Local<'s, v8::Object>>, Local<'s, v8::Value>> {
    v8::tc_scope!(let tc, scope);
    match parse_subscribe_options(tc, global, val, method) {
        Ok(sig) => Ok(sig),
        Err(()) => {
            let ex = tc
                .exception()
                .unwrap_or_else(|| mk_type_err(tc, "Invalid SubscribeOptions"));
            tc.reset();
            Err(ex)
        }
    }
}

/// Builds the combined signal `AbortSignal.any([ac.signal, options.signal?])` and
/// attaches rejection abort-algorithm to `combined` BEFORE subscribing so microtask
/// order is: outer signal 'abort' -> promise rejection -> inner signal 'abort'.
fn build_combined_and_attach_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ac: Local<'_, v8::Object>,
    sig_opt: Option<Local<'_, v8::Object>>,
    pair: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let ac_sig = get_prop(scope, ac, "signal")?;
    let combined = match sig_opt {
        Some(osig) => abort_signal_any(scope, global, &[ac_sig, osig.into()])?,
        None => Local::<v8::Object>::try_from(ac_sig).ok()?,
    };
    if let Some(ab) = mk_cb(scope, cb_deferred_reject_reason, 1, Some(pair.into())) {
        let _ = add_abort_algo(scope, combined, ab);
    }
    Some(combined)
}

unsafe extern "C" fn cb_deferred_reject(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(pair) = Local::<v8::Array>::try_from(args.data()) {
        settle_deferred(scope, pair, 1, args.get(0));
    }
}

unsafe extern "C" fn cb_deferred_reject_reason(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(pair) = Local::<v8::Array>::try_from(args.data()) {
        settle_deferred(scope, pair, 1, args.get(0));
    }
}

unsafe extern "C" fn cb_toarray_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(vals) = arr_arr(scope, st, 1) {
            let len = vals.length();
            vals.set_index(scope, len, args.get(0));
        }
    }
}

unsafe extern "C" fn cb_toarray_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let (Some(pair), Some(vals)) = (arr_arr(scope, st, 0), arr_arr(scope, st, 1)) {
            settle_deferred(scope, pair, 0, vals.into());
        }
    }
}

unsafe extern "C" fn cb_last_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        st.set_index(scope, 1, v8::Boolean::new(scope, true).into());
        st.set_index(scope, 2, args.get(0));
    }
}

unsafe extern "C" fn cb_last_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(pair) = arr_arr(scope, st, 0) {
            if arr_bool(scope, st, 1) {
                let v = st
                    .get_index(scope, 2)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                settle_deferred(scope, pair, 0, v);
            } else {
                let e = mk_range_err(scope, "No values in Observable");
                settle_deferred(scope, pair, 1, e);
            }
        }
    }
}

unsafe extern "C" fn cb_first_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(pair) = arr_arr(scope, st, 0) {
            settle_deferred(scope, pair, 0, args.get(0));
        }
        if let Some(ac) = arr_obj(scope, st, 1) {
            let _ = call_method(scope, ac, "abort", &[]);
        }
    }
}

unsafe extern "C" fn cb_first_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(pair) = arr_arr(scope, st, 0) {
            let e = mk_range_err(scope, "No values in Observable");
            settle_deferred(scope, pair, 1, e);
        }
    }
}

unsafe extern "C" fn cb_foreach_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(pair), Some(ac), Some(cb)) = (
        arr_arr(scope, st, 0),
        arr_obj(scope, st, 1),
        arr_fn(scope, st, 2),
    ) else {
        return;
    };
    let idx = st
        .get_index(scope, 3)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    st.set_index(scope, 3, v8::Number::new(scope, idx + 1.0).into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let idx_v: Local<v8::Value> = v8::Number::new(scope, idx).into();
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, undef, &[args.get(0), idx_v]);
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        settle_deferred(tc, pair, 1, ex);
        let _ = call_method(tc, ac, "abort", &[ex]);
    }
}

unsafe extern "C" fn cb_foreach_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(pair) = arr_arr(scope, st, 0) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            settle_deferred(scope, pair, 0, undef);
        }
    }
}

unsafe extern "C" fn cb_pred_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(pair), Some(ac), Some(pred)) = (
        arr_arr(scope, st, 0),
        arr_obj(scope, st, 1),
        arr_fn(scope, st, 2),
    ) else {
        return;
    };
    let mode = st
        .get_index(scope, 3)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let idx = st
        .get_index(scope, 4)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    st.set_index(scope, 4, v8::Number::new(scope, idx + 1.0).into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let idx_v: Local<v8::Value> = v8::Number::new(scope, idx).into();
    let val = args.get(0);
    v8::tc_scope!(let tc, scope);
    let res = pred.call(tc, undef, &[val, idx_v]);
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        settle_deferred(tc, pair, 1, ex);
        let _ = call_method(tc, ac, "abort", &[ex]);
        return;
    }
    let passed = res.is_some_and(|v| v.boolean_value(tc));
    match mode {
        0 if passed => {
            settle_deferred(tc, pair, 0, val);
            let _ = call_method(tc, ac, "abort", &[]);
        }
        1 if !passed => {
            let fv: Local<v8::Value> = v8::Boolean::new(tc, false).into();
            settle_deferred(tc, pair, 0, fv);
            let _ = call_method(tc, ac, "abort", &[]);
        }
        2 if passed => {
            let tv: Local<v8::Value> = v8::Boolean::new(tc, true).into();
            settle_deferred(tc, pair, 0, tv);
            let _ = call_method(tc, ac, "abort", &[]);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_pred_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(pair) = arr_arr(scope, st, 0) else {
        return;
    };
    let mode = st
        .get_index(scope, 3)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let out: Local<v8::Value> = match mode {
        0 => v8::undefined(scope).into(),
        1 => v8::Boolean::new(scope, true).into(),
        _ => v8::Boolean::new(scope, false).into(),
    };
    settle_deferred(scope, pair, 0, out);
}

unsafe extern "C" fn cb_reduce_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(pair), Some(ac), Some(reducer)) = (
        arr_arr(scope, st, 0),
        arr_obj(scope, st, 1),
        arr_fn(scope, st, 2),
    ) else {
        return;
    };
    let idx = st
        .get_index(scope, 5)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    st.set_index(scope, 5, v8::Number::new(scope, idx + 1.0).into());
    let val = args.get(0);
    if !arr_bool(scope, st, 3) {
        st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
        st.set_index(scope, 4, val);
        return;
    }
    let acc = st
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let idx_v: Local<v8::Value> = v8::Number::new(scope, idx).into();
    v8::tc_scope!(let tc, scope);
    let res = reducer.call(tc, undef, &[acc, val, idx_v]);
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        settle_deferred(tc, pair, 1, ex);
        let _ = call_method(tc, ac, "abort", &[ex]);
        return;
    }
    st.set_index(tc, 4, res.unwrap_or(undef));
}

unsafe extern "C" fn cb_reduce_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(pair) = arr_arr(scope, st, 0) else {
        return;
    };
    if arr_bool(scope, st, 3) {
        let acc = st
            .get_index(scope, 4)
            .unwrap_or_else(|| v8::undefined(scope).into());
        settle_deferred(scope, pair, 0, acc);
    } else {
        let e = mk_type_err(scope, "Reduce of empty Observable with no initial value");
        settle_deferred(scope, pair, 1, e);
    }
}

// data: 0 = toArray, 1 = last, 2 = first
unsafe extern "C" fn cb_consumer_simple(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        let e = mk_type_err(scope, "Illegal invocation");
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    };
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let name = match mode {
        0 => "toArray",
        1 => "last",
        _ => "first",
    };
    let sig_opt = match parse_consumer_opts(scope, global, args.get(0), name) {
        Ok(s) => s,
        Err(ex) => {
            if let Some(p) = reject_promise(scope, global, ex) {
                rv.set(p);
            }
            return;
        }
    };
    if let Some(sig) = sig_opt {
        if is_signal_aborted(scope, sig) {
            let reason = signal_reason(scope, sig);
            if let Some(p) = reject_promise(scope, global, reason) {
                rv.set(p);
            }
            return;
        }
    }
    let Some((prom, pair)) = new_deferred(scope, global) else {
        return;
    };
    let inc = active_incumbent_window(scope, global);
    let ef = mk_cb(scope, cb_deferred_reject, 1, Some(pair.into()));

    if mode == 2 {
        let Some(ac) = new_abort_controller(scope, global) else {
            return;
        };
        let Some(combined) = build_combined_and_attach_reject(scope, global, ac, sig_opt, pair)
        else {
            return;
        };
        let st = v8::Array::new(scope, 2);
        st.set_index(scope, 0, pair.into());
        st.set_index(scope, 1, ac.into());
        let nf = mk_cb(scope, cb_first_next, 1, Some(st.into()));
        let cf = mk_cb(scope, cb_first_complete, 0, Some(st.into()));
        let io = make_internal_observer(scope, nf, ef, cf, inc);
        subscribe_internal(scope, global, src_st, io, Some(combined));
    } else {
        let st = v8::Array::new(scope, 3);
        st.set_index(scope, 0, pair.into());
        let (nf, cf) = if mode == 0 {
            st.set_index(scope, 1, v8::Array::new(scope, 0).into());
            (
                mk_cb(scope, cb_toarray_next, 1, Some(st.into())),
                mk_cb(scope, cb_toarray_complete, 0, Some(st.into())),
            )
        } else {
            st.set_index(scope, 1, v8::Boolean::new(scope, false).into());
            st.set_index(scope, 2, v8::undefined(scope).into());
            (
                mk_cb(scope, cb_last_next, 1, Some(st.into())),
                mk_cb(scope, cb_last_complete, 0, Some(st.into())),
            )
        };
        let io = make_internal_observer(scope, nf, ef, cf, inc);
        subscribe_internal(scope, global, src_st, io, sig_opt);
        if let Some(osig) = sig_opt {
            if let Some(ab) = mk_cb(scope, cb_deferred_reject_reason, 1, Some(pair.into())) {
                let _ = add_abort_algo(scope, osig, ab);
            }
        }
    }
    rv.set(prom);
}

unsafe extern "C" fn cb_consumer_foreach(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        let e = mk_type_err(scope, "Illegal invocation");
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    };
    if args.length() < 1 {
        let e = mk_type_err(
            scope,
            "Failed to execute 'forEach' on 'Observable': 1 argument required, but only 0 present.",
        );
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    }
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        let e = mk_type_err(
            scope,
            "Failed to execute 'forEach' on 'Observable': parameter 1 is not of type 'Function'.",
        );
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    };
    let sig_opt = match parse_consumer_opts(scope, global, args.get(1), "forEach") {
        Ok(s) => s,
        Err(ex) => {
            if let Some(p) = reject_promise(scope, global, ex) {
                rv.set(p);
            }
            return;
        }
    };
    if let Some(sig) = sig_opt {
        if is_signal_aborted(scope, sig) {
            let reason = signal_reason(scope, sig);
            if let Some(p) = reject_promise(scope, global, reason) {
                rv.set(p);
            }
            return;
        }
    }
    let (Some((prom, pair)), Some(ac)) = (
        new_deferred(scope, global),
        new_abort_controller(scope, global),
    ) else {
        return;
    };
    let Some(combined) = build_combined_and_attach_reject(scope, global, ac, sig_opt, pair) else {
        return;
    };
    let st = v8::Array::new(scope, 4);
    st.set_index(scope, 0, pair.into());
    st.set_index(scope, 1, ac.into());
    st.set_index(scope, 2, cb.into());
    st.set_index(scope, 3, v8::Number::new(scope, 0.0).into());
    let inc = active_incumbent_window(scope, global);
    let nf = mk_cb(scope, cb_foreach_next, 1, Some(st.into()));
    let ef = mk_cb(scope, cb_deferred_reject, 1, Some(pair.into()));
    let cf = mk_cb(scope, cb_foreach_complete, 0, Some(st.into()));
    let io = make_internal_observer(scope, nf, ef, cf, inc);
    subscribe_internal(scope, global, src_st, io, Some(combined));
    rv.set(prom);
}

// data: 0 = find, 1 = every, 2 = some
unsafe extern "C" fn cb_consumer_pred(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        let e = mk_type_err(scope, "Illegal invocation");
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    };
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let name = match mode {
        0 => "find",
        1 => "every",
        _ => "some",
    };
    if args.length() < 1 {
        let e = mk_type_err(
            scope,
            &format!(
                "Failed to execute '{name}' on 'Observable': 1 argument required, but only 0 present."
            ),
        );
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    }
    let Ok(pred) = Local::<v8::Function>::try_from(args.get(0)) else {
        let e = mk_type_err(
            scope,
            &format!(
                "Failed to execute '{name}' on 'Observable': parameter 1 is not of type 'Function'."
            ),
        );
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    };
    let sig_opt = match parse_consumer_opts(scope, global, args.get(1), name) {
        Ok(s) => s,
        Err(ex) => {
            if let Some(p) = reject_promise(scope, global, ex) {
                rv.set(p);
            }
            return;
        }
    };
    if let Some(sig) = sig_opt {
        if is_signal_aborted(scope, sig) {
            let reason = signal_reason(scope, sig);
            if let Some(p) = reject_promise(scope, global, reason) {
                rv.set(p);
            }
            return;
        }
    }
    let (Some((prom, pair)), Some(ac)) = (
        new_deferred(scope, global),
        new_abort_controller(scope, global),
    ) else {
        return;
    };
    let Some(combined) = build_combined_and_attach_reject(scope, global, ac, sig_opt, pair) else {
        return;
    };
    let st = v8::Array::new(scope, 5);
    st.set_index(scope, 0, pair.into());
    st.set_index(scope, 1, ac.into());
    st.set_index(scope, 2, pred.into());
    st.set_index(scope, 3, v8::Integer::new(scope, mode).into());
    st.set_index(scope, 4, v8::Number::new(scope, 0.0).into());
    let inc = active_incumbent_window(scope, global);
    let nf = mk_cb(scope, cb_pred_next, 1, Some(st.into()));
    let ef = mk_cb(scope, cb_deferred_reject, 1, Some(pair.into()));
    let cf = mk_cb(scope, cb_pred_complete, 0, Some(st.into()));
    let io = make_internal_observer(scope, nf, ef, cf, inc);
    subscribe_internal(scope, global, src_st, io, Some(combined));
    rv.set(prom);
}

unsafe extern "C" fn cb_consumer_reduce(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        let e = mk_type_err(scope, "Illegal invocation");
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    };
    if args.length() < 1 {
        let e = mk_type_err(
            scope,
            "Failed to execute 'reduce' on 'Observable': 1 argument required, but only 0 present.",
        );
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    }
    let Ok(reducer) = Local::<v8::Function>::try_from(args.get(0)) else {
        let e = mk_type_err(
            scope,
            "Failed to execute 'reduce' on 'Observable': parameter 1 is not of type 'Function'.",
        );
        if let Some(p) = reject_promise(scope, global, e) {
            rv.set(p);
        }
        return;
    };
    let has_init = args.length() >= 2;
    let init_val = if has_init {
        args.get(1)
    } else {
        v8::undefined(scope).into()
    };
    let sig_opt = match parse_consumer_opts(scope, global, args.get(2), "reduce") {
        Ok(s) => s,
        Err(ex) => {
            if let Some(p) = reject_promise(scope, global, ex) {
                rv.set(p);
            }
            return;
        }
    };
    if let Some(sig) = sig_opt {
        if is_signal_aborted(scope, sig) {
            let reason = signal_reason(scope, sig);
            if let Some(p) = reject_promise(scope, global, reason) {
                rv.set(p);
            }
            return;
        }
    }
    let (Some((prom, pair)), Some(ac)) = (
        new_deferred(scope, global),
        new_abort_controller(scope, global),
    ) else {
        return;
    };
    let Some(combined) = build_combined_and_attach_reject(scope, global, ac, sig_opt, pair) else {
        return;
    };
    let st = v8::Array::new(scope, 6);
    st.set_index(scope, 0, pair.into());
    st.set_index(scope, 1, ac.into());
    st.set_index(scope, 2, reducer.into());
    st.set_index(scope, 3, v8::Boolean::new(scope, has_init).into());
    st.set_index(scope, 4, init_val);
    st.set_index(scope, 5, v8::Number::new(scope, 0.0).into());
    let inc = active_incumbent_window(scope, global);
    let nf = mk_cb(scope, cb_reduce_next, 1, Some(st.into()));
    let ef = mk_cb(scope, cb_deferred_reject, 1, Some(pair.into()));
    let cf = mk_cb(scope, cb_reduce_complete, 0, Some(st.into()));
    let io = make_internal_observer(scope, nf, ef, cf, inc);
    subscribe_internal(scope, global, src_st, io, Some(combined));
    rv.set(prom);
}

fn def_c(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    cb: RawCb,
    arity: i32,
    data: Option<i32>,
) {
    let d: Option<Local<v8::Value>> = data.map(|v| v8::Integer::new(scope, v).into());
    if let Some(f) = make_native_fn(scope, cb, name, arity, d) {
        let k = v8_str(scope, name);
        let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
    }
}

pub(super) fn install_observable_consumers(
    scope: &mut v8::PinScope<'_, '_>,
    obs_proto: Local<'_, v8::Object>,
) {
    def_c(scope, obs_proto, "toArray", cb_consumer_simple, 0, Some(0));
    def_c(scope, obs_proto, "last", cb_consumer_simple, 0, Some(1));
    def_c(scope, obs_proto, "first", cb_consumer_simple, 0, Some(2));
    def_c(scope, obs_proto, "forEach", cb_consumer_foreach, 1, None);
    def_c(scope, obs_proto, "find", cb_consumer_pred, 1, Some(0));
    def_c(scope, obs_proto, "every", cb_consumer_pred, 1, Some(1));
    def_c(scope, obs_proto, "some", cb_consumer_pred, 1, Some(2));
    def_c(scope, obs_proto, "reduce", cb_consumer_reduce, 1, None);
}
