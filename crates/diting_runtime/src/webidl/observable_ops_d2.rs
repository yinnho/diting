//! WICG Observable operators (`map`, `filter`, `take`, `drop`, `flatMap`,
//! `switchMap`, `catch`, `finally`, `takeUntil`, `inspect`) and Promise-returning
//! consumers (`toArray`, `forEach`, `first`, `last`, `find`, `every`, `some`, `reduce`).

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::{make_native_fn, RawCb};
use super::observable_consumers_d2::{
    install_observable_consumers, observable_consumers_external_refs,
};
use super::observable_d2::{
    abort_signal_any, add_abort_algo, arr_arr, arr_bool, arr_fn, arr_obj, make_internal_observer,
    mk_cb, new_abort_controller, new_observable, obs_state_of, owner_win_from_state,
    report_observable_error, sub_add_teardown_fn, sub_is_active, sub_signal, subscribe_internal,
    subscriber_complete, subscriber_error, subscriber_next, KIND_CATCH, KIND_DROP, KIND_FILTER,
    KIND_FINALLY, KIND_FLAT_MAP, KIND_INSPECT, KIND_MAP, KIND_SWITCH_MAP, KIND_TAKE,
    KIND_TAKE_UNTIL, OBS_OWNER_WIN,
};
use super::observable_from_d2::convert_from_value;

pub(super) fn observable_ops_external_refs() -> Vec<RawCb> {
    let mut refs: Vec<RawCb> = vec![
        cb_op_unary_fn,
        cb_op_count,
        cb_op_take_until,
        cb_op_inspect,
        cb_fwd_next,
        cb_fwd_error,
        cb_fwd_complete,
        cb_map_next,
        cb_filter_next,
        cb_take_next,
        cb_drop_next,
        cb_flatmap_outer_next,
        cb_flatmap_outer_complete,
        cb_flatmap_inner_complete,
        cb_switchmap_outer_next,
        cb_switchmap_outer_complete,
        cb_switchmap_inner_complete,
        cb_catch_error,
        cb_takeuntil_notifier_stop,
        cb_inspect_next,
        cb_inspect_error,
        cb_inspect_complete,
        cb_inspect_abort,
    ];
    refs.extend(observable_consumers_external_refs());
    refs
}

// ============================================================================
// Small helpers: Deferred promise (Promise.withResolvers), WebIDL u64, forwarders
// ============================================================================

/// WebIDL `unsigned long long` conversion (modulo 2^64).
fn to_webidl_u64(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Option<u64> {
    let n = val.number_value(scope)?;
    if !n.is_finite() || n == 0.0 {
        return Some(0);
    }
    let t = n.trunc();
    if t < 0.0 {
        // Modulo 2^64 for negative numbers (e.g. -1 -> u64::MAX).
        let abs = (-t) as u128;
        let rem = abs & ((1u128 << 64) - 1);
        Some((0u64).wrapping_sub(rem as u64))
    } else {
        Some((t as u128 & ((1u128 << 64) - 1)) as u64)
    }
}

type OptFn<'s> = Option<Local<'s, v8::Function>>;

fn fwd_cbs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sub_st: Local<'_, v8::Array>,
) -> (OptFn<'s>, OptFn<'s>, OptFn<'s>) {
    let d: Local<v8::Value> = sub_st.into();
    (
        mk_cb(scope, cb_fwd_next, 1, Some(d)),
        mk_cb(scope, cb_fwd_error, 1, Some(d)),
        mk_cb(scope, cb_fwd_complete, 0, Some(d)),
    )
}

unsafe extern "C" fn cb_fwd_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(sub_st) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_next(scope, global, sub_st, args.get(0));
    }
}

unsafe extern "C" fn cb_fwd_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(sub_st) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_error(scope, global, sub_st, args.get(0));
    }
}

unsafe extern "C" fn cb_fwd_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(sub_st) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_complete(scope, global, sub_st);
    }
}

// ============================================================================
// Operator subscribe callbacks
// ============================================================================

unsafe extern "C" fn cb_map_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(sub_st), Some(mapper)) = (arr_arr(scope, st, 0), arr_fn(scope, st, 1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let idx = st
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    st.set_index(scope, 2, v8::Number::new(scope, idx + 1.0).into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let idx_v: Local<v8::Value> = v8::Number::new(scope, idx).into();
    v8::tc_scope!(let tc, scope);
    let res = mapper.call(tc, undef, &[args.get(0), idx_v]);
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        subscriber_error(tc, global, sub_st, ex);
        return;
    }
    let val = res.unwrap_or(undef);
    subscriber_next(tc, global, sub_st, val);
}

unsafe extern "C" fn cb_filter_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(sub_st), Some(pred)) = (arr_arr(scope, st, 0), arr_fn(scope, st, 1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let idx = st
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    st.set_index(scope, 2, v8::Number::new(scope, idx + 1.0).into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let idx_v: Local<v8::Value> = v8::Number::new(scope, idx).into();
    let val = args.get(0);
    v8::tc_scope!(let tc, scope);
    let res = pred.call(tc, undef, &[val, idx_v]);
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        subscriber_error(tc, global, sub_st, ex);
        return;
    }
    if res.is_some_and(|v| v.boolean_value(tc)) {
        subscriber_next(tc, global, sub_st, val);
    }
}

unsafe extern "C" fn cb_take_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(sub_st) = arr_arr(scope, st, 0) else {
        return;
    };
    let rem = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::BigInt>::try_from(v).ok())
        .map(|b| b.u64_value().0)
        .unwrap_or(0);
    if rem == 0 {
        return;
    }
    let next_rem = rem - 1;
    let bv = v8::BigInt::new_from_u64(scope, next_rem);
    st.set_index(scope, 1, bv.into());
    let global = scope.get_current_context().global(scope);
    subscriber_next(scope, global, sub_st, args.get(0));
    if next_rem == 0 {
        subscriber_complete(scope, global, sub_st);
    }
}

unsafe extern "C" fn cb_drop_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(sub_st) = arr_arr(scope, st, 0) else {
        return;
    };
    let rem = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::BigInt>::try_from(v).ok())
        .map(|b| b.u64_value().0)
        .unwrap_or(0);
    if rem > 0 {
        let bv = v8::BigInt::new_from_u64(scope, rem - 1);
        st.set_index(scope, 1, bv.into());
    } else {
        let global = scope.get_current_context().global(scope);
        subscriber_next(scope, global, sub_st, args.get(0));
    }
}

// --- flatMap (sequential / concatMap) ---
// st = [sub_st, mapper_fn, idx_f64, queue_arr, inner_active_bool, outer_done_bool, ow]

fn flatmap_process_value(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    val: Local<'_, v8::Value>,
) {
    let (Some(sub_st), Some(mapper)) = (arr_arr(scope, st, 0), arr_fn(scope, st, 1)) else {
        return;
    };
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let idx = st
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    st.set_index(scope, 2, v8::Number::new(scope, idx + 1.0).into());
    let ow = st.get_index(scope, 6).filter(|v| !v.is_null_or_undefined());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let idx_v: Local<v8::Value> = v8::Number::new(scope, idx).into();

    let inner_st: Local<v8::Array> = {
        v8::tc_scope!(let tc, scope);
        let mapped = mapper.call(tc, undef, &[val, idx_v]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let m_val = mapped.unwrap_or(undef);
        let converted = convert_from_value(tc, global, m_val, ow);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let Some(inner_obs) = converted else {
            return;
        };
        let Some(ist) = obs_state_of(tc, inner_obs.into()) else {
            return;
        };
        ist
    };

    let (nf, ef, _) = fwd_cbs(scope, sub_st);
    let cf = mk_cb(scope, cb_flatmap_inner_complete, 0, Some(st.into()));
    let io = make_internal_observer(scope, nf, ef, cf, None);
    let sig = sub_signal(scope, sub_st);
    subscribe_internal(scope, global, inner_st, io, sig);
}

unsafe extern "C" fn cb_flatmap_outer_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if arr_bool(scope, st, 4) {
        if let Some(q) = arr_arr(scope, st, 3) {
            let len = q.length();
            q.set_index(scope, len, args.get(0));
        }
    } else {
        st.set_index(scope, 4, v8::Boolean::new(scope, true).into());
        flatmap_process_value(scope, global, st, args.get(0));
    }
}

unsafe extern "C" fn cb_flatmap_inner_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(q) = arr_arr(scope, st, 3) {
        if q.length() > 0 {
            if let Some(next_val) = call_method(scope, q.into(), "shift", &[]) {
                flatmap_process_value(scope, global, st, next_val);
                return;
            }
        }
    }
    st.set_index(scope, 4, v8::Boolean::new(scope, false).into());
    if arr_bool(scope, st, 5) {
        if let Some(sub_st) = arr_arr(scope, st, 0) {
            subscriber_complete(scope, global, sub_st);
        }
    }
}

unsafe extern "C" fn cb_flatmap_outer_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    st.set_index(scope, 5, v8::Boolean::new(scope, true).into());
    if !arr_bool(scope, st, 4) {
        if let Some(sub_st) = arr_arr(scope, st, 0) {
            let global = scope.get_current_context().global(scope);
            subscriber_complete(scope, global, sub_st);
        }
    }
}

// --- switchMap ---
// st = [sub_st, mapper_fn, idx_f64, active_inner_ac_or_null, outer_done_bool, ow]

unsafe extern "C" fn cb_switchmap_outer_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(sub_st), Some(mapper)) = (arr_arr(scope, st, 0), arr_fn(scope, st, 1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(prev_ac) = arr_obj(scope, st, 3) {
        st.set_index(scope, 3, v8::null(scope).into());
        let _ = call_method(scope, prev_ac, "abort", &[]);
    }
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let idx = st
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    st.set_index(scope, 2, v8::Number::new(scope, idx + 1.0).into());
    let ow = st.get_index(scope, 5).filter(|v| !v.is_null_or_undefined());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let idx_v: Local<v8::Value> = v8::Number::new(scope, idx).into();

    let inner_st: Local<v8::Array> = {
        v8::tc_scope!(let tc, scope);
        let mapped = mapper.call(tc, undef, &[args.get(0), idx_v]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let m_val = mapped.unwrap_or(undef);
        let converted = convert_from_value(tc, global, m_val, ow);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let Some(inner_obs) = converted else {
            return;
        };
        let Some(ist) = obs_state_of(tc, inner_obs.into()) else {
            return;
        };
        ist
    };

    let Some(inner_ac) = new_abort_controller(scope, global) else {
        return;
    };
    let Some(inner_sig) = get_prop(scope, inner_ac, "signal") else {
        return;
    };
    let combined = match sub_signal(scope, sub_st) {
        Some(outer_sig) => abort_signal_any(scope, global, &[outer_sig.into(), inner_sig]),
        None => Local::<v8::Object>::try_from(inner_sig).ok(),
    };
    st.set_index(scope, 3, inner_ac.into());
    let cdata = v8::Array::new(scope, 2);
    cdata.set_index(scope, 0, st.into());
    cdata.set_index(scope, 1, inner_ac.into());
    let (nf, ef, _) = fwd_cbs(scope, sub_st);
    let cf = mk_cb(scope, cb_switchmap_inner_complete, 0, Some(cdata.into()));
    let io = make_internal_observer(scope, nf, ef, cf, None);
    subscribe_internal(scope, global, inner_st, io, combined);
}

unsafe extern "C" fn cb_switchmap_inner_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cdata) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(st), Some(my_ac)) = (arr_arr(scope, cdata, 0), arr_obj(scope, cdata, 1)) else {
        return;
    };
    if st
        .get_index(scope, 3)
        .is_some_and(|v| v.strict_equals(my_ac.into()))
    {
        st.set_index(scope, 3, v8::null(scope).into());
        if arr_bool(scope, st, 4) {
            if let Some(sub_st) = arr_arr(scope, st, 0) {
                let global = scope.get_current_context().global(scope);
                subscriber_complete(scope, global, sub_st);
            }
        }
    }
}

unsafe extern "C" fn cb_switchmap_outer_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    st.set_index(scope, 4, v8::Boolean::new(scope, true).into());
    if arr_obj(scope, st, 3).is_none() {
        if let Some(sub_st) = arr_arr(scope, st, 0) {
            let global = scope.get_current_context().global(scope);
            subscriber_complete(scope, global, sub_st);
        }
    }
}

// --- catch ---
unsafe extern "C" fn cb_catch_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(sub_st), Some(handler)) = (arr_arr(scope, st, 0), arr_fn(scope, st, 1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let ow = st.get_index(scope, 2).filter(|v| !v.is_null_or_undefined());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let fallback_st: Local<v8::Array> = {
        v8::tc_scope!(let tc, scope);
        let res = handler.call(tc, undef, &[args.get(0)]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let rv = res.unwrap_or(undef);
        let converted = convert_from_value(tc, global, rv, ow);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let Some(fb_obs) = converted else {
            return;
        };
        let Some(fst) = obs_state_of(tc, fb_obs.into()) else {
            return;
        };
        fst
    };
    let (nf, ef, cf) = fwd_cbs(scope, sub_st);
    let io = make_internal_observer(scope, nf, ef, cf, None);
    let sig = sub_signal(scope, sub_st);
    subscribe_internal(scope, global, fallback_st, io, sig);
}

// --- takeUntil ---
unsafe extern "C" fn cb_takeuntil_notifier_stop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(sub_st) = arr_arr(scope, st, 0) else {
        return;
    };
    if let Some(notifier_ac) = arr_obj(scope, st, 1) {
        let _ = call_method(scope, notifier_ac, "abort", &[]);
    }
    let global = scope.get_current_context().global(scope);
    subscriber_complete(scope, global, sub_st);
}

// --- inspect ---
// st = [sub_st, next_fn, error_fn, complete_fn, abort_fn, closed_by_source_bool, ow]

unsafe extern "C" fn cb_inspect_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(sub_st) = arr_arr(scope, st, 0) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let val = args.get(0);
    if let Some(nf) = arr_fn(scope, st, 1) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        v8::tc_scope!(let tc, scope);
        let _ = nf.call(tc, undef, &[val]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            st.set_index(tc, 5, v8::Boolean::new(tc, true).into());
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
    }
    subscriber_next(scope, global, sub_st, val);
}

unsafe extern "C" fn cb_inspect_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(sub_st) = arr_arr(scope, st, 0) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    st.set_index(scope, 5, v8::Boolean::new(scope, true).into());
    let err = args.get(0);
    if let Some(ef) = arr_fn(scope, st, 2) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        v8::tc_scope!(let tc, scope);
        let _ = ef.call(tc, undef, &[err]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
    }
    subscriber_error(scope, global, sub_st, err);
}

unsafe extern "C" fn cb_inspect_complete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(sub_st) = arr_arr(scope, st, 0) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    st.set_index(scope, 5, v8::Boolean::new(scope, true).into());
    if let Some(cf) = arr_fn(scope, st, 3) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        v8::tc_scope!(let tc, scope);
        let _ = cf.call(tc, undef, &[]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
    }
    subscriber_complete(scope, global, sub_st);
}

unsafe extern "C" fn cb_inspect_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if arr_bool(scope, st, 5) {
        return;
    }
    let Some(af) = arr_fn(scope, st, 4) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let ow = st.get_index(scope, 6).filter(|v| !v.is_null_or_undefined());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    v8::tc_scope!(let tc, scope);
    let _ = af.call(tc, undef, &[args.get(0)]);
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        report_observable_error(tc, global, ow, ex);
    }
}

// ============================================================================
// Operator subscribe dispatcher (called from observable_d2::subscribe_internal)
// ============================================================================

pub(super) fn run_operator_subscribe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    sub_st: Local<'_, v8::Array>,
    payload: Local<'_, v8::Value>,
    ow: Option<Local<'_, v8::Value>>,
) {
    let Ok(arr) = Local::<v8::Array>::try_from(payload) else {
        return;
    };
    let Some(src_val) = arr.get_index(scope, 0) else {
        return;
    };
    let Some(src_st) = obs_state_of(scope, src_val) else {
        return;
    };
    let sig = sub_signal(scope, sub_st);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let ow_v = ow.unwrap_or(null_v);

    match kind {
        KIND_MAP | KIND_FILTER => {
            let Some(cb) = arr.get_index(scope, 1) else {
                return;
            };
            let st = v8::Array::new(scope, 3);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, cb);
            st.set_index(scope, 2, v8::Number::new(scope, 0.0).into());
            let next_cb = if kind == KIND_MAP {
                cb_map_next
            } else {
                cb_filter_next
            };
            let (_, ef, cf) = fwd_cbs(scope, sub_st);
            let nf = mk_cb(scope, next_cb, 1, Some(st.into()));
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        KIND_TAKE => {
            let cnt = arr
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::BigInt>::try_from(v).ok())
                .map(|b| b.u64_value().0)
                .unwrap_or(0);
            if cnt == 0 {
                subscriber_complete(scope, global, sub_st);
                return;
            }
            let st = v8::Array::new(scope, 2);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, v8::BigInt::new_from_u64(scope, cnt).into());
            let (_, ef, cf) = fwd_cbs(scope, sub_st);
            let nf = mk_cb(scope, cb_take_next, 1, Some(st.into()));
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        KIND_DROP => {
            let cnt = arr
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::BigInt>::try_from(v).ok())
                .map(|b| b.u64_value().0)
                .unwrap_or(0);
            let st = v8::Array::new(scope, 2);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, v8::BigInt::new_from_u64(scope, cnt).into());
            let (_, ef, cf) = fwd_cbs(scope, sub_st);
            let nf = mk_cb(scope, cb_drop_next, 1, Some(st.into()));
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        KIND_FLAT_MAP => {
            let Some(mapper) = arr.get_index(scope, 1) else {
                return;
            };
            let st = v8::Array::new(scope, 7);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, mapper);
            st.set_index(scope, 2, v8::Number::new(scope, 0.0).into());
            st.set_index(scope, 3, v8::Array::new(scope, 0).into());
            st.set_index(scope, 4, fv);
            st.set_index(scope, 5, fv);
            st.set_index(scope, 6, ow_v);
            let (_, ef, _) = fwd_cbs(scope, sub_st);
            let nf = mk_cb(scope, cb_flatmap_outer_next, 1, Some(st.into()));
            let cf = mk_cb(scope, cb_flatmap_outer_complete, 0, Some(st.into()));
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        KIND_SWITCH_MAP => {
            let Some(mapper) = arr.get_index(scope, 1) else {
                return;
            };
            let st = v8::Array::new(scope, 6);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, mapper);
            st.set_index(scope, 2, v8::Number::new(scope, 0.0).into());
            st.set_index(scope, 3, null_v);
            st.set_index(scope, 4, fv);
            st.set_index(scope, 5, ow_v);
            let (_, ef, _) = fwd_cbs(scope, sub_st);
            let nf = mk_cb(scope, cb_switchmap_outer_next, 1, Some(st.into()));
            let cf = mk_cb(scope, cb_switchmap_outer_complete, 0, Some(st.into()));
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        KIND_CATCH => {
            let Some(cb) = arr.get_index(scope, 1) else {
                return;
            };
            let st = v8::Array::new(scope, 3);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, cb);
            st.set_index(scope, 2, ow_v);
            let (nf, _, cf) = fwd_cbs(scope, sub_st);
            let ef = mk_cb(scope, cb_catch_error, 1, Some(st.into()));
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        KIND_FINALLY => {
            if let Some(cb) = arr_fn(scope, arr, 1) {
                sub_add_teardown_fn(scope, global, sub_st, cb);
            }
            let (nf, ef, cf) = fwd_cbs(scope, sub_st);
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        KIND_TAKE_UNTIL => {
            let Some(notifier_st) = arr.get_index(scope, 1).and_then(|v| obs_state_of(scope, v))
            else {
                return;
            };
            let Some(notifier_ac) = new_abort_controller(scope, global) else {
                return;
            };
            let Some(n_ac_sig) = get_prop(scope, notifier_ac, "signal") else {
                return;
            };
            // Wrap both notifier and source as dependent signals of `sig` in order so
            // outer abort tears down notifier BEFORE source (observable-takeUntil.any.js).
            let notifier_sig = match sig {
                Some(s) => abort_signal_any(scope, global, &[s.into(), n_ac_sig]),
                None => Local::<v8::Object>::try_from(n_ac_sig).ok(),
            };
            let st = v8::Array::new(scope, 2);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, notifier_ac.into());
            let stop_n = mk_cb(scope, cb_takeuntil_notifier_stop, 1, Some(st.into()));
            let stop_e = mk_cb(scope, cb_takeuntil_notifier_stop, 1, Some(st.into()));
            let n_io = make_internal_observer(scope, stop_n, stop_e, None, None);
            subscribe_internal(scope, global, notifier_st, n_io, notifier_sig);
            if !sub_is_active(scope, sub_st) {
                return;
            }
            let src_sig = match sig {
                Some(s) => abort_signal_any(scope, global, &[s.into()]),
                None => None,
            };
            let (nf, ef, cf) = fwd_cbs(scope, sub_st);
            let s_io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, s_io, src_sig);
        }
        KIND_INSPECT => {
            if let Some(sub_fn) = arr_fn(scope, arr, 1) {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                v8::tc_scope!(let tc, scope);
                let _ = sub_fn.call(tc, undef, &[]);
                if tc.has_caught() {
                    let ex = tc.exception().unwrap();
                    tc.reset();
                    subscriber_error(tc, global, sub_st, ex);
                    return;
                }
            }
            let st = v8::Array::new(scope, 7);
            st.set_index(scope, 0, sub_st.into());
            st.set_index(scope, 1, arr.get_index(scope, 2).unwrap_or(null_v));
            st.set_index(scope, 2, arr.get_index(scope, 3).unwrap_or(null_v));
            st.set_index(scope, 3, arr.get_index(scope, 4).unwrap_or(null_v));
            st.set_index(scope, 4, arr.get_index(scope, 5).unwrap_or(null_v));
            st.set_index(scope, 5, fv);
            st.set_index(scope, 6, ow_v);
            if arr_fn(scope, arr, 5).is_some() {
                if let Some(s) = sig {
                    if let Some(ab) = mk_cb(scope, cb_inspect_abort, 1, Some(st.into())) {
                        let _ = add_abort_algo(scope, s, ab);
                    }
                }
            }
            let nf = mk_cb(scope, cb_inspect_next, 1, Some(st.into()));
            let ef = mk_cb(scope, cb_inspect_error, 1, Some(st.into()));
            let cf = mk_cb(scope, cb_inspect_complete, 0, Some(st.into()));
            let io = make_internal_observer(scope, nf, ef, cf, None);
            subscribe_internal(scope, global, src_st, io, sig);
        }
        _ => {}
    }
}

// ============================================================================
// Operator prototype methods
// ============================================================================

// data = KIND_MAP / KIND_FILTER / KIND_FLAT_MAP / KIND_SWITCH_MAP / KIND_CATCH / KIND_FINALLY
unsafe extern "C" fn cb_op_unary_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let name = match kind {
        KIND_MAP => "map",
        KIND_FILTER => "filter",
        KIND_FLAT_MAP => "flatMap",
        KIND_SWITCH_MAP => "switchMap",
        KIND_CATCH => "catch",
        KIND_FINALLY => "finally",
        _ => return,
    };
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{name}' on 'Observable': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{name}' on 'Observable': parameter 1 is not of type 'Function'."
            ),
        );
        return;
    };
    let global = scope.get_current_context().global(scope);
    let ow = owner_win_from_state(scope, src_st, OBS_OWNER_WIN);
    let payload = v8::Array::new(scope, 2);
    payload.set_index(scope, 0, args.this().into());
    payload.set_index(scope, 1, cb.into());
    if let Some(obs) = new_observable(scope, global, kind, payload.into(), ow) {
        rv.set(obs.into());
    }
}

// data = KIND_TAKE / KIND_DROP
unsafe extern "C" fn cb_op_count(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let name = if kind == KIND_TAKE { "take" } else { "drop" };
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{name}' on 'Observable': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let Some(cnt) = to_webidl_u64(scope, args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let ow = owner_win_from_state(scope, src_st, OBS_OWNER_WIN);
    let payload = v8::Array::new(scope, 2);
    payload.set_index(scope, 0, args.this().into());
    payload.set_index(scope, 1, v8::BigInt::new_from_u64(scope, cnt).into());
    if let Some(obs) = new_observable(scope, global, kind, payload.into(), ow) {
        rv.set(obs.into());
    }
}

unsafe extern "C" fn cb_op_take_until(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'takeUntil' on 'Observable': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ow = owner_win_from_state(scope, src_st, OBS_OWNER_WIN);
    let Some(notifier_obs) = convert_from_value(scope, global, args.get(0), ow) else {
        return;
    };
    let payload = v8::Array::new(scope, 2);
    payload.set_index(scope, 0, args.this().into());
    payload.set_index(scope, 1, notifier_obs.into());
    if let Some(obs) = new_observable(scope, global, KIND_TAKE_UNTIL, payload.into(), ow) {
        rv.set(obs.into());
    }
}

unsafe extern "C" fn cb_op_inspect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(src_st) = obs_state_of(scope, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let arg0 = args.get(0);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let mut slots: [Local<v8::Value>; 5] = [null_v; 5]; // subscribe, next, error, complete, abort
    if arg0.is_function() {
        slots[1] = arg0;
    } else if !arg0.is_null_or_undefined() {
        let Ok(obj) = Local::<v8::Object>::try_from(arg0) else {
            throw_type_error(
                scope,
                "Failed to execute 'inspect' on 'Observable': parameter 1 is not an object or function.",
            );
            return;
        };
        for (i, prop) in ["subscribe", "next", "error", "complete", "abort"]
            .iter()
            .enumerate()
        {
            let k = v8_str(scope, prop);
            let Some(v) = obj.get(scope, k.into()) else {
                return;
            };
            if !v.is_undefined() {
                if !v.is_function() {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to execute 'inspect' on 'Observable': Failed to read the '{prop}' property from 'ObservableInspector': The provided value is not of type 'Function'."
                        ),
                    );
                    return;
                }
                slots[i] = v;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let ow = owner_win_from_state(scope, src_st, OBS_OWNER_WIN);
    let payload = v8::Array::new(scope, 6);
    payload.set_index(scope, 0, args.this().into());
    for (i, v) in slots.into_iter().enumerate() {
        payload.set_index(scope, (i + 1) as u32, v);
    }
    if let Some(obs) = new_observable(scope, global, KIND_INSPECT, payload.into(), ow) {
        rv.set(obs.into());
    }
}

// ============================================================================
// Installer
// ============================================================================

fn def_op(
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

pub(super) fn install_observable_ops(
    scope: &mut v8::PinScope<'_, '_>,
    obs_proto: Local<'_, v8::Object>,
) {
    def_op(scope, obs_proto, "map", cb_op_unary_fn, 1, Some(KIND_MAP));
    def_op(
        scope,
        obs_proto,
        "filter",
        cb_op_unary_fn,
        1,
        Some(KIND_FILTER),
    );
    def_op(
        scope,
        obs_proto,
        "flatMap",
        cb_op_unary_fn,
        1,
        Some(KIND_FLAT_MAP),
    );
    def_op(
        scope,
        obs_proto,
        "switchMap",
        cb_op_unary_fn,
        1,
        Some(KIND_SWITCH_MAP),
    );
    def_op(
        scope,
        obs_proto,
        "catch",
        cb_op_unary_fn,
        1,
        Some(KIND_CATCH),
    );
    def_op(
        scope,
        obs_proto,
        "finally",
        cb_op_unary_fn,
        1,
        Some(KIND_FINALLY),
    );
    def_op(scope, obs_proto, "take", cb_op_count, 1, Some(KIND_TAKE));
    def_op(scope, obs_proto, "drop", cb_op_count, 1, Some(KIND_DROP));
    def_op(scope, obs_proto, "takeUntil", cb_op_take_until, 1, None);
    def_op(scope, obs_proto, "inspect", cb_op_inspect, 0, None);

    install_observable_consumers(scope, obs_proto);
}
