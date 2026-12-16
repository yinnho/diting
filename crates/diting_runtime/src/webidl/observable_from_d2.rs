//! WICG Observable `Observable.from()`, `EventTarget.prototype.when()`,
//! and per-iframe lazy realm constructors.

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::{make_native_fn, RawCb};
use super::iframe_nav_d1n::{
    active_incumbent_window, restore_incumbent_window, swap_incumbent_window,
};
use super::iframe_proxy_d1n::unwrap_window_proxy_el;
use super::observable_d2::{
    add_abort_algo, arr_arr, arr_bool, arr_obj, cb_subscriber_ctor, construct_observable,
    is_owner_live, mk_cb, mk_type_err, new_obs_with_proto, new_observable, obs_proto_for_win,
    obs_state_of, sub_is_active, sub_signal, subscriber_complete, subscriber_error,
    subscriber_next, KIND_EVENT_TARGET, KIND_FROM_ASYNC_ITER, KIND_FROM_PROMISE,
    KIND_FROM_SYNC_ITER,
};
use super::tail_chrome157::make_ctor;
use super::v8_util::mark_native_val;

pub(super) fn observable_from_external_refs() -> Vec<RawCb> {
    vec![
        cb_observable_from,
        cb_sync_iter_abort,
        cb_async_iter_abort,
        cb_async_iter_fulfilled,
        cb_async_iter_rejected,
        cb_async_iter_ret_check,
        cb_promise_fulfilled,
        cb_promise_rejected,
        cb_et_when,
        cb_et_when_listener,
        cb_et_when_abort,
        cb_iframe_obs_get,
        cb_iframe_ctor_set,
        cb_iframe_obs_ctor,
        cb_iframe_obs_from,
        cb_iframe_sub_get,
        cb_iframe_et_get,
        cb_iframe_et_ctor,
    ]
}

// ============================================================================
// Observable.from() conversion & subscribe algorithms
// ============================================================================

pub(super) fn convert_from_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    owner_win: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let val_l = Local::new(scope, val);
    if obs_state_of(scope, val_l).is_some() {
        return Local::<v8::Object>::try_from(val_l).ok();
    }
    let Ok(obj) = Local::<v8::Object>::try_from(val_l) else {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'Observable': Cannot convert argument to an Observable.",
        );
        return None;
    };
    let asym = v8::Symbol::get_async_iterator(scope);
    let am_val = obj.get(scope, asym.into())?;
    if !am_val.is_null_or_undefined() {
        if !am_val.is_function() {
            throw_type_error(
                scope,
                "Failed to execute 'from' on 'Observable': Symbol.asyncIterator property is not callable.",
            );
            return None;
        }
        return new_observable(scope, global, KIND_FROM_ASYNC_ITER, val_l, owner_win);
    }
    let sym = v8::Symbol::get_iterator(scope);
    let im_val = obj.get(scope, sym.into())?;
    if !im_val.is_null_or_undefined() {
        if !im_val.is_function() {
            throw_type_error(
                scope,
                "Failed to execute 'from' on 'Observable': Symbol.iterator property is not callable.",
            );
            return None;
        }
        return new_observable(scope, global, KIND_FROM_SYNC_ITER, val_l, owner_win);
    }
    if val_l.is_promise() {
        return new_observable(scope, global, KIND_FROM_PROMISE, val_l, owner_win);
    }
    throw_type_error(
        scope,
        "Failed to execute 'from' on 'Observable': Cannot convert argument to an Observable.",
    );
    None
}

pub(super) unsafe extern "C" fn cb_observable_from(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'Observable': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let inc = active_incumbent_window(scope, global).map(Into::into);
    if let Some(obs) = convert_from_value(scope, global, args.get(0), inc) {
        rv.set(obs.into());
    }
}

unsafe extern "C" fn cb_sync_iter_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(iter_obj), Some(state_box)) = (arr_obj(scope, data, 0), arr_arr(scope, data, 1))
    else {
        return;
    };
    if arr_bool(scope, state_box, 0) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let inc = data
        .get_index(scope, 2)
        .filter(|v| !v.is_null_or_undefined());
    if inc.is_some() && !is_owner_live(scope, global, inc) {
        return;
    }
    let saved = inc.map(|iw| swap_incumbent_window(scope, global, iw));
    let ret_key = v8_str(scope, "return");
    v8::tc_scope!(let tc, scope);
    let ret_val = iter_obj.get(tc, ret_key.into());
    if tc.has_caught() {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        tc.rethrow();
        return;
    }
    let Some(rv) = ret_val.filter(|v| !v.is_null_or_undefined()) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        return;
    };
    let Ok(ret_fn) = Local::<v8::Function>::try_from(rv) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        throw_type_error(tc, "Iterator return() method is not callable");
        tc.rethrow();
        return;
    };
    let call_res = ret_fn.call(tc, iter_obj.into(), &[]);
    if let Some(sv) = saved {
        restore_incumbent_window(tc, global, sv);
    }
    if tc.has_caught() {
        tc.rethrow();
        return;
    }
    if call_res.is_some_and(|r| !r.is_object()) {
        throw_type_error(tc, "Iterator result from return() is not an Object");
        tc.rethrow();
    }
}

pub(super) fn subscribe_from_sync_iter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sub_st: Local<'_, v8::Array>,
    raw_val: Local<'_, v8::Value>,
) {
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let Ok(iterable) = Local::<v8::Object>::try_from(raw_val) else {
        let e = mk_type_err(scope, "Value is not iterable");
        subscriber_error(scope, global, sub_st, e);
        return;
    };
    let inc = active_incumbent_window(scope, global);
    let (iter_obj, next_fn) = {
        v8::tc_scope!(let tc, scope);
        let sym = v8::Symbol::get_iterator(tc);
        let m_opt = iterable.get(tc, sym.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let Ok(m_fn) = m_opt
            .ok_or(())
            .and_then(|v| Local::<v8::Function>::try_from(v).map_err(|_| ()))
        else {
            let e = mk_type_err(tc, "Result of Symbol.iterator is not callable");
            subscriber_error(tc, global, sub_st, e);
            return;
        };
        let it_opt = m_fn.call(tc, iterable.into(), &[]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let Ok(it_obj) = it_opt
            .ok_or(())
            .and_then(|v| Local::<v8::Object>::try_from(v).map_err(|_| ()))
        else {
            let e = mk_type_err(tc, "Result of Symbol.iterator is not an object");
            subscriber_error(tc, global, sub_st, e);
            return;
        };
        let nk = v8_str(tc, "next");
        let n_opt = it_obj.get(tc, nk.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let Ok(n_fn) = n_opt
            .ok_or(())
            .and_then(|v| Local::<v8::Function>::try_from(v).map_err(|_| ()))
        else {
            let e = mk_type_err(tc, "Iterator next is not callable");
            subscriber_error(tc, global, sub_st, e);
            return;
        };
        (it_obj, n_fn)
    };
    if !sub_is_active(scope, sub_st) {
        return;
    }

    let state_box = v8::Array::new(scope, 1);
    state_box.set_index(scope, 0, v8::Boolean::new(scope, false).into());
    if let Some(sig) = sub_signal(scope, sub_st) {
        let data = v8::Array::new(scope, 3);
        data.set_index(scope, 0, iter_obj.into());
        data.set_index(scope, 1, state_box.into());
        data.set_index(
            scope,
            2,
            inc.map(Into::into)
                .unwrap_or_else(|| v8::null(scope).into()),
        );
        if let Some(ab) = mk_cb(scope, cb_sync_iter_abort, 1, Some(data.into())) {
            let _ = add_abort_algo(scope, sig, ab);
        }
    }

    let (dk, vk) = (v8_str(scope, "done"), v8_str(scope, "value"));
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    while sub_is_active(scope, sub_st) {
        let step_val = {
            v8::tc_scope!(let tc, scope);
            let res = next_fn.call(tc, iter_obj.into(), &[]);
            if tc.has_caught() {
                let ex = tc.exception().unwrap();
                tc.reset();
                state_box.set_index(tc, 0, tv);
                subscriber_error(tc, global, sub_st, ex);
                return;
            }
            match res {
                Some(v) => v,
                None => return,
            }
        };
        let Ok(step_obj) = Local::<v8::Object>::try_from(step_val) else {
            state_box.set_index(scope, 0, tv);
            let e = mk_type_err(scope, "Iterator result is not an object");
            subscriber_error(scope, global, sub_st, e);
            return;
        };
        let done = {
            v8::tc_scope!(let tc, scope);
            let dv = step_obj.get(tc, dk.into());
            if tc.has_caught() {
                let ex = tc.exception().unwrap();
                tc.reset();
                state_box.set_index(tc, 0, tv);
                subscriber_error(tc, global, sub_st, ex);
                return;
            }
            dv.is_some_and(|v| v.boolean_value(tc))
        };
        if done {
            state_box.set_index(scope, 0, tv);
            subscriber_complete(scope, global, sub_st);
            return;
        }
        let val = {
            v8::tc_scope!(let tc, scope);
            let vv = step_obj.get(tc, vk.into());
            if tc.has_caught() {
                let ex = tc.exception().unwrap();
                tc.reset();
                state_box.set_index(tc, 0, tv);
                subscriber_error(tc, global, sub_st, ex);
                return;
            }
            vv.unwrap_or_else(|| v8::undefined(tc).into())
        };
        subscriber_next(scope, global, sub_st, val);
    }
}

unsafe extern "C" fn cb_async_iter_ret_check(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.get(0).is_object() {
        throw_type_error(scope, "Iterator result from return() is not an Object");
    }
}

unsafe extern "C" fn cb_async_iter_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(iter_obj), Some(state_box)) = (arr_obj(scope, data, 0), arr_arr(scope, data, 1))
    else {
        return;
    };
    if arr_bool(scope, state_box, 0) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let inc = data
        .get_index(scope, 2)
        .filter(|v| !v.is_null_or_undefined());
    if inc.is_some() && !is_owner_live(scope, global, inc) {
        return;
    }
    let reason = args.get(0);
    let saved = inc.map(|iw| swap_incumbent_window(scope, global, iw));
    let reject_p = |s: &mut v8::PinScope<'_, '_>, err: Local<'_, v8::Value>| {
        if let Some(res) = v8::PromiseResolver::new(s) {
            let _ = res.reject(s, err);
        }
    };
    v8::tc_scope!(let tc, scope);
    let ret_key = v8_str(tc, "return");
    let ret_val = iter_obj.get(tc, ret_key.into());
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        reject_p(tc, ex);
        return;
    }
    let Some(rv) = ret_val.filter(|v| !v.is_null_or_undefined()) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        return;
    };
    let Ok(ret_fn) = Local::<v8::Function>::try_from(rv) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        let e = mk_type_err(tc, "Iterator return() method is not callable");
        reject_p(tc, e);
        return;
    };
    let call_res = ret_fn.call(tc, iter_obj.into(), &[reason]);
    if let Some(sv) = saved {
        restore_incumbent_window(tc, global, sv);
    }
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        tc.reset();
        reject_p(tc, ex);
        return;
    }
    if let Some(val) = call_res {
        if let Some(p_ctor) =
            get_prop(tc, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(prom) = call_method(tc, p_ctor, "resolve", &[val])
                .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
            {
                if let Some(chk) = mk_cb(tc, cb_async_iter_ret_check, 1, None) {
                    let _ = prom.then(tc, chk);
                }
            }
        }
    }
}

fn async_iter_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    let (Some(sub_st), Some(iter_obj)) = (arr_arr(scope, ctx, 0), arr_obj(scope, ctx, 1)) else {
        return;
    };
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let Some(p_ctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let next_prom: Option<Local<v8::Promise>> = {
        v8::tc_scope!(let tc, scope);
        let nk = v8_str(tc, "next");
        let n_val = iter_obj.get(tc, nk.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            call_method(tc, p_ctor, "reject", &[ex])
                .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        } else if let Some(Ok(n_fn)) = n_val.map(Local::<v8::Function>::try_from) {
            let res = n_fn.call(tc, iter_obj.into(), &[]);
            if tc.has_caught() {
                let ex = tc.exception().unwrap();
                tc.reset();
                call_method(tc, p_ctor, "reject", &[ex])
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
            } else {
                let v = res.unwrap_or_else(|| v8::undefined(tc).into());
                call_method(tc, p_ctor, "resolve", &[v])
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
            }
        } else {
            let e = mk_type_err(tc, "Iterator next is not callable");
            call_method(tc, p_ctor, "reject", &[e])
                .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        }
    };
    if let Some(prom) = next_prom {
        if let (Some(on_ful), Some(on_rej)) = (
            mk_cb(scope, cb_async_iter_fulfilled, 1, Some(ctx.into())),
            mk_cb(scope, cb_async_iter_rejected, 1, Some(ctx.into())),
        ) {
            let _ = prom.then2(scope, on_ful, on_rej);
        }
    }
}

unsafe extern "C" fn cb_async_iter_fulfilled(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(sub_st), Some(state_box)) = (arr_arr(scope, ctx, 0), arr_arr(scope, ctx, 2)) else {
        return;
    };
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let Ok(res_obj) = Local::<v8::Object>::try_from(args.get(0)) else {
        if sub_is_active(scope, sub_st) {
            state_box.set_index(scope, 0, tv);
            let e = mk_type_err(scope, "Iterator result is not an object");
            subscriber_error(scope, global, sub_st, e);
        }
        return;
    };
    let done = {
        v8::tc_scope!(let tc, scope);
        let dk = v8_str(tc, "done");
        let dv = res_obj.get(tc, dk.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            if sub_is_active(tc, sub_st) {
                state_box.set_index(tc, 0, tv);
                subscriber_error(tc, global, sub_st, ex);
            }
            return;
        }
        dv.is_some_and(|v| v.boolean_value(tc))
    };
    if !sub_is_active(scope, sub_st) {
        return;
    }
    if done {
        state_box.set_index(scope, 0, tv);
        subscriber_complete(scope, global, sub_st);
        return;
    }
    let val = {
        v8::tc_scope!(let tc, scope);
        let vk = v8_str(tc, "value");
        let vv = res_obj.get(tc, vk.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            state_box.set_index(tc, 0, tv);
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        vv.unwrap_or_else(|| v8::undefined(tc).into())
    };
    subscriber_next(scope, global, sub_st, val);
    async_iter_step(scope, global, ctx);
}

unsafe extern "C" fn cb_async_iter_rejected(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(sub_st) = arr_arr(scope, ctx, 0) else {
        return;
    };
    if !sub_is_active(scope, sub_st) {
        return;
    }
    if let Some(sb) = arr_arr(scope, ctx, 2) {
        sb.set_index(scope, 0, v8::Boolean::new(scope, true).into());
    }
    subscriber_error(scope, global, sub_st, args.get(0));
}

pub(super) fn subscribe_from_async_iter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sub_st: Local<'_, v8::Array>,
    raw_val: Local<'_, v8::Value>,
) {
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let Ok(iterable) = Local::<v8::Object>::try_from(raw_val) else {
        let e = mk_type_err(scope, "Value is not async iterable");
        subscriber_error(scope, global, sub_st, e);
        return;
    };
    let inc = active_incumbent_window(scope, global);
    let iter_obj: Local<v8::Object> = {
        v8::tc_scope!(let tc, scope);
        let asym = v8::Symbol::get_async_iterator(tc);
        let am_opt = iterable.get(tc, asym.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        let Some(am_val) = am_opt else {
            return;
        };
        let method_fn = if am_val.is_null_or_undefined() {
            let ssym = v8::Symbol::get_iterator(tc);
            let sm_opt = iterable.get(tc, ssym.into());
            if tc.has_caught() {
                let ex = tc.exception().unwrap();
                tc.reset();
                subscriber_error(tc, global, sub_st, ex);
                return;
            }
            match sm_opt.and_then(|v| Local::<v8::Function>::try_from(v).ok()) {
                Some(f) => f,
                None => {
                    let e = mk_type_err(tc, "Object is not async iterable");
                    subscriber_error(tc, global, sub_st, e);
                    return;
                }
            }
        } else {
            match Local::<v8::Function>::try_from(am_val) {
                Ok(f) => f,
                Err(_) => {
                    let e = mk_type_err(tc, "Symbol.asyncIterator is not callable");
                    subscriber_error(tc, global, sub_st, e);
                    return;
                }
            }
        };
        let it_opt = method_fn.call(tc, iterable.into(), &[]);
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            tc.reset();
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        match it_opt.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            Some(o) => o,
            None => {
                let e = mk_type_err(tc, "Result of async iterator method is not an object");
                subscriber_error(tc, global, sub_st, e);
                return;
            }
        }
    };
    if !sub_is_active(scope, sub_st) {
        return;
    }

    let state_box = v8::Array::new(scope, 1);
    state_box.set_index(scope, 0, v8::Boolean::new(scope, false).into());
    if let Some(sig) = sub_signal(scope, sub_st) {
        let data = v8::Array::new(scope, 3);
        data.set_index(scope, 0, iter_obj.into());
        data.set_index(scope, 1, state_box.into());
        data.set_index(
            scope,
            2,
            inc.map(Into::into)
                .unwrap_or_else(|| v8::null(scope).into()),
        );
        if let Some(ab) = mk_cb(scope, cb_async_iter_abort, 1, Some(data.into())) {
            let _ = add_abort_algo(scope, sig, ab);
        }
    }
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, sub_st.into());
    ctx.set_index(scope, 1, iter_obj.into());
    ctx.set_index(scope, 2, state_box.into());
    async_iter_step(scope, global, ctx);
}

unsafe extern "C" fn cb_promise_fulfilled(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(sub_st) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_next(scope, global, sub_st, args.get(0));
        subscriber_complete(scope, global, sub_st);
    }
}

unsafe extern "C" fn cb_promise_rejected(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(sub_st) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_error(scope, global, sub_st, args.get(0));
    }
}

pub(super) fn subscribe_from_promise(
    scope: &mut v8::PinScope<'_, '_>,
    sub_st: Local<'_, v8::Array>,
    raw_val: Local<'_, v8::Value>,
) {
    if let Ok(prom) = Local::<v8::Promise>::try_from(raw_val) {
        if let (Some(on_ful), Some(on_rej)) = (
            mk_cb(scope, cb_promise_fulfilled, 1, Some(sub_st.into())),
            mk_cb(scope, cb_promise_rejected, 1, Some(sub_st.into())),
        ) {
            let _ = prom.then2(scope, on_ful, on_rej);
        }
    }
}

// ============================================================================
// EventTarget.prototype.when(type, options)
// ============================================================================

unsafe extern "C" fn cb_et_when_listener(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(sub_st) = Local::<v8::Array>::try_from(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_next(scope, global, sub_st, args.get(0));
    }
}

unsafe extern "C" fn cb_et_when_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(target), Some(ty), Some(listener)) = (
        arr_obj(scope, data, 0),
        data.get_index(scope, 1),
        data.get_index(scope, 2),
    ) else {
        return;
    };
    let cap = data
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, target, "removeEventListener", &[ty, listener, cap]);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn subscribe_event_target(
    scope: &mut v8::PinScope<'_, '_>,
    sub_st: Local<'_, v8::Array>,
    payload: Local<'_, v8::Value>,
) {
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let Ok(arr) = Local::<v8::Array>::try_from(payload) else {
        return;
    };
    let (Some(target), Some(ty)) = (arr_obj(scope, arr, 0), arr.get_index(scope, 1)) else {
        return;
    };
    let cap = arr
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    let pas = arr.get_index(scope, 3);
    let Some(listener) = mk_cb(scope, cb_et_when_listener, 1, Some(sub_st.into())) else {
        return;
    };
    let opts = v8::Object::new(scope);
    set_prop(scope, opts, "capture", cap);
    if let Some(pv) = pas.filter(|v| !v.is_undefined()) {
        set_prop(scope, opts, "passive", pv);
    }
    if let Some(sig) = sub_signal(scope, sub_st) {
        let ab_data = v8::Array::new(scope, 4);
        ab_data.set_index(scope, 0, target.into());
        ab_data.set_index(scope, 1, ty);
        ab_data.set_index(scope, 2, listener.into());
        ab_data.set_index(scope, 3, cap);
        if let Some(ab) = mk_cb(scope, cb_et_when_abort, 1, Some(ab_data.into())) {
            let _ = add_abort_algo(scope, sig, ab);
        }
    }
    v8::tc_scope!(let tc, scope);
    let _ = call_method(
        tc,
        target,
        "addEventListener",
        &[ty, listener.into(), opts.into()],
    );
    if tc.has_caught() {
        tc.reset();
    }
}

fn receiver_window_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if this.strict_equals(global.into()) {
        return None;
    }
    if let Some(el) = unwrap_window_proxy_el(scope, global, this) {
        if let Some(w) =
            get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(w);
        }
    }
    if get_prop(scope, this, "frameElement").is_some_and(|v| v.is_object() && !v.is_null())
        || get_prop(scope, this, "_isIframeWin").is_some_and(|v| v.boolean_value(scope))
    {
        return Some(Local::new(scope, this));
    }
    if let Some(rw) = get_prop(scope, this, "_realmWin")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|w| !w.strict_equals(global.into()))
    {
        return Some(rw);
    }
    let doc = get_prop(scope, this, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| Local::new(scope, this));
    get_prop(scope, doc, "defaultView")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|w| !w.strict_equals(global.into()))
}

pub(super) unsafe extern "C" fn cb_et_when(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let is_et = this.strict_equals(global.into())
        || unwrap_window_proxy_el(scope, global, this).is_some()
        || get_prop(scope, global, "EventTarget")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| this.instance_of(scope, c))
            .unwrap_or(false);
    if !is_et {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'when' on 'EventTarget': 1 argument required, but only 0 present.",
        );
        return;
    }
    let recv_win_val: Option<Local<v8::Value>> =
        receiver_window_of(scope, global, this).map(Into::into);
    let Some(obs_proto) = obs_proto_for_win(scope, global, recv_win_val) else {
        return;
    };
    let Some(ty_str) = args.get(0).to_string(scope) else {
        return;
    };
    let opts_val = args.get(1);
    let mut capture = false;
    let mut passive_val: Local<v8::Value> = v8::undefined(scope).into();
    if !opts_val.is_null_or_undefined() {
        let Ok(opts_obj) = Local::<v8::Object>::try_from(opts_val) else {
            throw_type_error(
                scope,
                "Failed to execute 'when' on 'EventTarget': parameter 2 is not an object.",
            );
            return;
        };
        let ck = v8_str(scope, "capture");
        let Some(cv) = opts_obj.get(scope, ck.into()) else {
            return;
        };
        capture = cv.boolean_value(scope);
        let pk = v8_str(scope, "passive");
        let Some(pv) = opts_obj.get(scope, pk.into()) else {
            return;
        };
        if !pv.is_undefined() {
            passive_val = v8::Boolean::new(scope, pv.boolean_value(scope)).into();
        }
    }
    let payload = v8::Array::new(scope, 4);
    payload.set_index(scope, 0, this.into());
    payload.set_index(scope, 1, ty_str.into());
    payload.set_index(scope, 2, v8::Boolean::new(scope, capture).into());
    payload.set_index(scope, 3, passive_val);
    let obs = new_obs_with_proto(
        scope,
        obs_proto,
        KIND_EVENT_TARGET,
        payload.into(),
        recv_win_val,
    );
    rv.set(obs.into());
}

// ============================================================================
// Per-iframe lazy realm constructors
// ============================================================================

unsafe extern "C" fn cb_iframe_obs_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let ow = data.get_index(scope, 0);
    let proto = arr_obj(scope, data, 1);
    if let Some(inst) = construct_observable(scope, &args, proto, ow) {
        rv.set(inst.into());
    }
}

unsafe extern "C" fn cb_iframe_obs_from(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'Observable': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(obs) = convert_from_value(scope, global, args.get(0), Some(args.data())) {
        rv.set(obs.into());
    }
}

unsafe extern "C" fn cb_iframe_ctor_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let name = match args.data().int32_value(scope).unwrap_or(-1) {
        0 => "Observable",
        1 => "Subscriber",
        2 => "EventTarget",
        _ => return,
    };
    let k = v8_str(scope, name);
    let _ =
        args.this()
            .define_own_property(scope, k.into(), args.get(0), PropertyAttribute::DONT_ENUM);
}

unsafe extern "C" fn cb_iframe_obs_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let win = args.this();
    let Some(host_proto) = obs_proto_for_win(scope, global, None) else {
        return;
    };
    let child_proto = v8::Object::with_prototype_and_properties(scope, host_proto.into(), &[], &[]);
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, win.into());
    data.set_index(scope, 1, child_proto.into());
    let Some(ctor) = make_ctor(
        scope,
        cb_iframe_obs_ctor,
        "Observable",
        1,
        Some(data.into()),
    ) else {
        return;
    };
    let pk = v8_str(scope, "prototype");
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        child_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let ck = v8_str(scope, "constructor");
    let _ = child_proto.define_own_property(
        scope,
        ck.into(),
        ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    if let Some(from_fn) = make_native_fn(scope, cb_iframe_obs_from, "from", 1, Some(win.into())) {
        let fk = v8_str(scope, "from");
        let _ = ctor.define_own_property(scope, fk.into(), from_fn.into(), PropertyAttribute::NONE);
        mark_native_val(scope, global, from_fn.into());
    }
    mark_native_val(scope, global, ctor.into());
    let ok = v8_str(scope, "Observable");
    let _ = win.define_own_property(scope, ok.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    rv.set(ctor.into());
}

unsafe extern "C" fn cb_iframe_sub_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let win = args.this();
    let Some(host_proto) = get_prop(scope, global, "Subscriber")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let child_proto = v8::Object::with_prototype_and_properties(scope, host_proto.into(), &[], &[]);
    let Some(ctor) = make_ctor(scope, cb_subscriber_ctor, "Subscriber", 0, None) else {
        return;
    };
    let pk = v8_str(scope, "prototype");
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        child_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let ck = v8_str(scope, "constructor");
    let _ = child_proto.define_own_property(
        scope,
        ck.into(),
        ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    mark_native_val(scope, global, ctor.into());
    let sk = v8_str(scope, "Subscriber");
    let _ = win.define_own_property(scope, sk.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    rv.set(ctor.into());
}

unsafe extern "C" fn cb_iframe_et_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'EventTarget': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(host_et) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(inst) = host_et.new_instance(scope, &[]) {
        let k = v8_str(scope, "_realmWin");
        let _ =
            inst.define_own_property(scope, k.into(), args.data(), PropertyAttribute::DONT_ENUM);
        rv.set(inst.into());
    }
}

unsafe extern "C" fn cb_iframe_et_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let win = args.this();
    let Some(host_proto) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ctor) = make_ctor(scope, cb_iframe_et_ctor, "EventTarget", 0, Some(win.into())) else {
        return;
    };
    let pk = v8_str(scope, "prototype");
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        host_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    mark_native_val(scope, global, ctor.into());
    let ek = v8_str(scope, "EventTarget");
    let _ = win.define_own_property(scope, ek.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    rv.set(ctor.into());
}

fn upsert_frame_global_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    getter: RawCb,
    set_id: i32,
) {
    let Some(fg) = get_prop(scope, global, "__diting_frame_globals")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(gf) = make_native_fn(scope, getter, &format!("get {name}"), 0, None) else {
        return;
    };
    let sid = v8::Integer::new(scope, set_id);
    let Some(sf) = make_native_fn(
        scope,
        cb_iframe_ctor_set,
        &format!("set {name}"),
        1,
        Some(sid.into()),
    ) else {
        return;
    };
    let desc = v8::Object::new(scope);
    set_prop(scope, desc, "get", gf.into());
    set_prop(scope, desc, "set", sf.into());
    set_prop(
        scope,
        desc,
        "enumerable",
        v8::Boolean::new(scope, false).into(),
    );
    set_prop(
        scope,
        desc,
        "configurable",
        v8::Boolean::new(scope, true).into(),
    );

    let name_v = v8_str(scope, name);
    let len = fg.length();
    for i in 0..len {
        if let Some(pair) = arr_arr(scope, fg, i) {
            if pair
                .get_index(scope, 0)
                .is_some_and(|v| v.to_rust_string_lossy(scope) == name)
            {
                pair.set_index(scope, 1, desc.into());
                return;
            }
        }
    }
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, name_v.into());
    pair.set_index(scope, 1, desc.into());
    fg.set_index(scope, len, pair.into());
}

pub(super) fn install_iframe_observable_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    upsert_frame_global_accessor(scope, global, "Observable", cb_iframe_obs_get, 0);
    upsert_frame_global_accessor(scope, global, "Subscriber", cb_iframe_sub_get, 1);
    upsert_frame_global_accessor(scope, global, "EventTarget", cb_iframe_et_get, 2);
}
