//! WICG Observable `Observable.from()`, `EventTarget.prototype.when()`,
//! and per-iframe lazy realm constructors.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::priv_get_arr;
use v8::{self, Local, PropertyAttribute};

use super::convert::throw_type_error;
use super::observable::{
    KIND_EVENT_TARGET, KIND_FROM_ASYNC_ITER, KIND_FROM_PROMISE, KIND_FROM_SYNC_ITER,
    add_abort_algo, arr_arr, arr_bool, arr_obj, construct_observable, is_owner_live, mk_cb,
    mk_type_err, new_obs_with_proto, new_observable, obs_proto_for_win, obs_state_of,
    sub_is_active, sub_signal, subscriber_complete, subscriber_error, subscriber_next,
};
use super::v8_util::{
    as_arr, as_fn, as_obj, mark_native_val, prop_bool, prop_fn, prop_obj, set_prop_bool, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};
use crate::webidl::iframe::iframe_nav::{
    active_incumbent_window, restore_incumbent_window, swap_incumbent_window,
};
use crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el;
use crate::webidl::window::tail_chrome157::make_ctor;

crate::webidl::core::v8_util::ext_refs!(pub(crate) EXTERNAL_REFS =>
    cb_observable_from, cb_sync_iter_abort, cb_async_iter_abort, cb_async_iter_fulfilled,
    cb_async_iter_rejected, cb_async_iter_ret_check, cb_promise_fulfilled, cb_promise_rejected,
    cb_et_when, cb_et_when_listener, cb_et_when_abort, cb_iframe_obs_get, cb_iframe_ctor_set,
    cb_iframe_obs_ctor, cb_iframe_obs_from, cb_iframe_sub_get, cb_iframe_et_get,
    cb_iframe_et_ctor,
);

// ============================================================================
// Observable.from() conversion & subscribe algorithms
// ============================================================================

pub(crate) fn convert_from_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    owner_win: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let val_l = Local::new(scope, val);
    if obs_state_of(scope, val_l).is_some() {
        return as_obj(val_l);
    }
    let Some(obj) = as_obj(val_l) else {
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

webidl_cb!(pub(crate) fn cb_observable_from(scope, args, mut rv) {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'Observable': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let inc = active_incumbent_window(scope, global).map(Into::into);
    rv_opt(&mut rv, convert_from_value(scope, global, args.get(0), inc));
});

webidl_cb!(fn cb_sync_iter_abort(scope, args) -> Option<()> {
    let data = as_arr(args.data())?;
    let (Some(iter_obj), Some(state_box)) = (arr_obj(scope, data, 0), arr_arr(scope, data, 1))
    else {
        return None;
    };
    if arr_bool(scope, state_box, 0) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let inc = data
        .get_index(scope, 2)
        .filter(|v| !v.is_null_or_undefined());
    if inc.is_some() && !is_owner_live(scope, global, inc) {
        return None;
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
        return None;
    }
    let Some(rv) = ret_val.filter(|v| !v.is_null_or_undefined()) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        return None;
    };
    let Some(ret_fn) = as_fn(rv) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        throw_type_error(tc, "Iterator return() method is not callable");
        tc.rethrow();
        return None;
    };
    let call_res = ret_fn.call(tc, iter_obj.into(), &[]);
    if let Some(sv) = saved {
        restore_incumbent_window(tc, global, sv);
    }
    if tc.has_caught() {
        tc.rethrow();
        return None;
    }
    if call_res.is_some_and(|r| !r.is_object()) {
        throw_type_error(tc, "Iterator result from return() is not an Object");
        tc.rethrow();
    }
});

pub(crate) fn subscribe_from_sync_iter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sub_st: Local<'_, v8::Array>,
    raw_val: Local<'_, v8::Value>,
) {
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let Some(iterable) = as_obj(raw_val) else {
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
            diting_runtime::tc_reset_safe!(tc);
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
            diting_runtime::tc_reset_safe!(tc);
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
            diting_runtime::tc_reset_safe!(tc);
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
                if tc.has_terminated() {
                    return;
                }
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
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
        let Some(step_obj) = as_obj(step_val) else {
            state_box.set_index(scope, 0, tv);
            let e = mk_type_err(scope, "Iterator result is not an object");
            subscriber_error(scope, global, sub_st, e);
            return;
        };
        let done = {
            v8::tc_scope!(let tc, scope);
            let dv = step_obj.get(tc, dk.into());
            if tc.has_caught() {
                if tc.has_terminated() {
                    return;
                }
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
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
                if tc.has_terminated() {
                    return;
                }
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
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

webidl_cb!(fn cb_async_iter_ret_check(scope, args) {
    if !args.get(0).is_object() {
        throw_type_error(scope, "Iterator result from return() is not an Object");
    }
});

webidl_cb!(fn cb_async_iter_abort(scope, args) -> Option<()> {
    let data = as_arr(args.data())?;
    let (Some(iter_obj), Some(state_box)) = (arr_obj(scope, data, 0), arr_arr(scope, data, 1))
    else {
        return None;
    };
    if arr_bool(scope, state_box, 0) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let inc = data
        .get_index(scope, 2)
        .filter(|v| !v.is_null_or_undefined());
    if inc.is_some() && !is_owner_live(scope, global, inc) {
        return None;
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
        diting_runtime::tc_reset_safe!(tc);
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        reject_p(tc, ex);
        return None;
    }
    let Some(rv) = ret_val.filter(|v| !v.is_null_or_undefined()) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        return None;
    };
    let Some(ret_fn) = as_fn(rv) else {
        if let Some(sv) = saved {
            restore_incumbent_window(tc, global, sv);
        }
        let e = mk_type_err(tc, "Iterator return() method is not callable");
        reject_p(tc, e);
        return None;
    };
    let call_res = ret_fn.call(tc, iter_obj.into(), &[reason]);
    if let Some(sv) = saved {
        restore_incumbent_window(tc, global, sv);
    }
    if tc.has_caught() {
        let ex = tc.exception().unwrap();
        diting_runtime::tc_reset_safe!(tc);
        reject_p(tc, ex);
        return None;
    }
    if let Some(val) = call_res
        && let Some(p_ctor) = prop_obj(tc, global, "Promise")
            && let Some(prom) = call_method(tc, p_ctor, "resolve", &[val])
                .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
                && let Some(chk) = mk_cb(tc, cb_async_iter_ret_check, 1, None) {
                    let _ = prom.then(tc, chk);
                }
});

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
    let Some(p_ctor) = prop_obj(scope, global, "Promise") else {
        return;
    };
    let next_prom: Option<Local<v8::Promise>> = {
        v8::tc_scope!(let tc, scope);
        let nk = v8_str(tc, "next");
        let n_val = iter_obj.get(tc, nk.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            diting_runtime::tc_reset_safe!(tc);
            call_method(tc, p_ctor, "reject", &[ex])
                .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        } else if let Some(Ok(n_fn)) = n_val.map(Local::<v8::Function>::try_from) {
            let res = n_fn.call(tc, iter_obj.into(), &[]);
            if tc.has_caught() {
                let ex = tc.exception().unwrap();
                diting_runtime::tc_reset_safe!(tc);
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
    if let Some(prom) = next_prom
        && let (Some(on_ful), Some(on_rej)) = (
            mk_cb(scope, cb_async_iter_fulfilled, 1, Some(ctx.into())),
            mk_cb(scope, cb_async_iter_rejected, 1, Some(ctx.into())),
        )
    {
        let _ = prom.then2(scope, on_ful, on_rej);
    }
}

webidl_cb!(fn cb_async_iter_fulfilled(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(sub_st), Some(state_box)) = (arr_arr(scope, ctx, 0), arr_arr(scope, ctx, 2)) else {
        return None;
    };
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let Some(res_obj) = as_obj(args.get(0)) else {
        if sub_is_active(scope, sub_st) {
            state_box.set_index(scope, 0, tv);
            let e = mk_type_err(scope, "Iterator result is not an object");
            subscriber_error(scope, global, sub_st, e);
        }
        return None;
    };
    let done = {
        v8::tc_scope!(let tc, scope);
        let dk = v8_str(tc, "done");
        let dv = res_obj.get(tc, dk.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            diting_runtime::tc_reset_safe!(tc);
            if sub_is_active(tc, sub_st) {
                state_box.set_index(tc, 0, tv);
                subscriber_error(tc, global, sub_st, ex);
            }
            return None;
        }
        dv.is_some_and(|v| v.boolean_value(tc))
    };
    if !sub_is_active(scope, sub_st) {
        return None;
    }
    if done {
        state_box.set_index(scope, 0, tv);
        subscriber_complete(scope, global, sub_st);
        return None;
    }
    let val = {
        v8::tc_scope!(let tc, scope);
        let vk = v8_str(tc, "value");
        let vv = res_obj.get(tc, vk.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap();
            diting_runtime::tc_reset_safe!(tc);
            state_box.set_index(tc, 0, tv);
            subscriber_error(tc, global, sub_st, ex);
            return None;
        }
        vv.unwrap_or_else(|| v8::undefined(tc).into())
    };
    subscriber_next(scope, global, sub_st, val);
    async_iter_step(scope, global, ctx);
});

webidl_cb!(fn cb_async_iter_rejected(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let sub_st = arr_arr(scope, ctx, 0)?;
    if !sub_is_active(scope, sub_st) {
        return None;
    }
    if let Some(sb) = arr_arr(scope, ctx, 2) {
        sb.set_index(scope, 0, v8::Boolean::new(scope, true).into());
    }
    subscriber_error(scope, global, sub_st, args.get(0));
});

pub(crate) fn subscribe_from_async_iter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sub_st: Local<'_, v8::Array>,
    raw_val: Local<'_, v8::Value>,
) {
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let Some(iterable) = as_obj(raw_val) else {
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
            diting_runtime::tc_reset_safe!(tc);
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
                diting_runtime::tc_reset_safe!(tc);
                subscriber_error(tc, global, sub_st, ex);
                return;
            }
            match sm_opt.and_then(as_fn) {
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
            diting_runtime::tc_reset_safe!(tc);
            subscriber_error(tc, global, sub_st, ex);
            return;
        }
        match it_opt.and_then(as_obj) {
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

webidl_cb!(fn cb_promise_fulfilled(scope, args) {
    if let Some(sub_st) = as_arr(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_next(scope, global, sub_st, args.get(0));
        subscriber_complete(scope, global, sub_st);
    }
});

webidl_cb!(fn cb_promise_rejected(scope, args) {
    if let Some(sub_st) = as_arr(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_error(scope, global, sub_st, args.get(0));
    }
});

pub(crate) fn subscribe_from_promise(
    scope: &mut v8::PinScope<'_, '_>,
    sub_st: Local<'_, v8::Array>,
    raw_val: Local<'_, v8::Value>,
) {
    if let Ok(prom) = Local::<v8::Promise>::try_from(raw_val)
        && let (Some(on_ful), Some(on_rej)) = (
            mk_cb(scope, cb_promise_fulfilled, 1, Some(sub_st.into())),
            mk_cb(scope, cb_promise_rejected, 1, Some(sub_st.into())),
        )
    {
        let _ = prom.then2(scope, on_ful, on_rej);
    }
}

// ============================================================================
// EventTarget.prototype.when(type, options)
// ============================================================================

webidl_cb!(fn cb_et_when_listener(scope, args) {
    if let Some(sub_st) = as_arr(args.data()) {
        let global = scope.get_current_context().global(scope);
        subscriber_next(scope, global, sub_st, args.get(0));
    }
});

webidl_cb!(fn cb_et_when_abort(scope, args) -> Option<()> {
    let data = as_arr(args.data())?;
    let (Some(target), Some(ty), Some(listener)) = (
        arr_obj(scope, data, 0),
        data.get_index(scope, 1),
        data.get_index(scope, 2),
    ) else {
        return None;
    };
    let cap = data
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, target, "removeEventListener", &[ty, listener, cap]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
});

pub(crate) fn subscribe_event_target(
    scope: &mut v8::PinScope<'_, '_>,
    sub_st: Local<'_, v8::Array>,
    payload: Local<'_, v8::Value>,
) {
    if !sub_is_active(scope, sub_st) {
        return;
    }
    let Some(arr) = as_arr(payload) else {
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
        diting_runtime::tc_reset_safe!(tc);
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
    if let Some(el) = unwrap_window_proxy_el(scope, global, this)
        && let Some(w) = prop_obj(scope, el, "_iframeWin")
    {
        return Some(w);
    }
    if get_prop(scope, this, "frameElement").is_some_and(|v| v.is_object() && !v.is_null())
        || prop_bool(scope, this, "_isIframeWin")
    {
        return Some(Local::new(scope, this));
    }
    if let Some(rw) = prop_obj(scope, this, "_realmWin").filter(|w| !w.strict_equals(global.into()))
    {
        return Some(rw);
    }
    let doc = prop_obj(scope, this, "ownerDocument").unwrap_or_else(|| Local::new(scope, this));
    prop_obj(scope, doc, "defaultView").filter(|w| !w.strict_equals(global.into()))
}

webidl_cb!(pub(crate) fn cb_et_when(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let is_et = this.strict_equals(global.into())
        || unwrap_window_proxy_el(scope, global, this).is_some()
        || super::value_families::is_instance_of_global(scope, global, this.into(), "EventTarget");
    if !is_et {
        throw_type_error(scope, "Illegal invocation");
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'when' on 'EventTarget': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let recv_win_val: Option<Local<v8::Value>> =
        receiver_window_of(scope, global, this).map(Into::into);
    let obs_proto = obs_proto_for_win(scope, global, recv_win_val)?;
    let ty_str = args.get(0).to_string(scope)?;
    let opts_val = args.get(1);
    let mut capture = false;
    let mut passive_val: Local<v8::Value> = v8::undefined(scope).into();
    if !opts_val.is_null_or_undefined() {
        let Some(opts_obj) = as_obj(opts_val) else {
            throw_type_error(
                scope,
                "Failed to execute 'when' on 'EventTarget': parameter 2 is not an object.",
            );
            return None;
        };
        let ck = v8_str(scope, "capture");
        let cv = opts_obj.get(scope, ck.into())?;
        capture = cv.boolean_value(scope);
        let pk = v8_str(scope, "passive");
        let pv = opts_obj.get(scope, pk.into())?;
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
});

// ============================================================================
// Per-iframe lazy realm constructors
// ============================================================================

webidl_cb!(fn cb_iframe_obs_ctor(scope, args, mut rv) -> Option<()> {
    let data = as_arr(args.data())?;
    let ow = data.get_index(scope, 0);
    let proto = arr_obj(scope, data, 1);
    rv_opt(&mut rv, construct_observable(scope, &args, proto, ow));
});

webidl_cb!(fn cb_iframe_obs_from(scope, args, mut rv) {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'Observable': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    rv_opt(&mut rv, convert_from_value(scope, global, args.get(0), Some(args.data())));
});

webidl_cb!(fn cb_iframe_ctor_set(scope, args) {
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
});

webidl_cb!(fn cb_iframe_obs_get(scope, global, args, mut rv) -> Option<()> {
    let win = args.this();
    let host_proto = obs_proto_for_win(scope, global, None)?;
    let child_proto =
        crate::webidl::iframe::iframe_proto::win_child_proto(scope, global, win, host_proto);
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, win.into());
    data.set_index(scope, 1, child_proto.into());
    let ctor = make_ctor(
        scope,
        cb_iframe_obs_ctor,
        "Observable",
        1,
        Some(data.into()),
    )?;
    let pk = v8_str(scope, "prototype");
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        child_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    crate::webidl::iframe::iframe_proto::set_child_proto_ctor_if_not_busy(
        scope,
        child_proto,
        ctor.into(),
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
});

webidl_cb!(fn cb_iframe_sub_get(scope, global, args, mut rv) -> Option<()> {
    let win = args.this();
    let host_proto = prop_obj(scope, global, "Subscriber")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let child_proto =
        crate::webidl::iframe::iframe_proto::win_child_proto(scope, global, win, host_proto);
    let _cb_d_0: v8::Local<v8::Value> = super::v8_util::istr(scope, b"Subscriber").into();
    let ctor = make_ctor(
        scope,
        super::v8_util::cb_illegal_ctor_named,
        "Subscriber",
        0,
        Some(_cb_d_0),
    )?;
    let pk = v8_str(scope, "prototype");
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        child_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    crate::webidl::iframe::iframe_proto::set_child_proto_ctor_if_not_busy(
        scope,
        child_proto,
        ctor.into(),
    );
    mark_native_val(scope, global, ctor.into());
    let sk = v8_str(scope, "Subscriber");
    let _ = win.define_own_property(scope, sk.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    rv.set(ctor.into());
});

webidl_cb!(fn cb_iframe_et_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'EventTarget': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let host_et = prop_fn(scope, global, "EventTarget")?;
    let data_arr = as_arr(args.data());
    let realm_win: Local<v8::Value> = data_arr
        .and_then(|a| a.get_index(scope, 0))
        .unwrap_or_else(|| args.data());
    let child_proto = data_arr.and_then(|a| a.get_index(scope, 1));
    let self_ctor = data_arr.and_then(|a| a.get_index(scope, 2));
    let nt = args.new_target();
    let is_direct = self_ctor.is_some_and(|sc| nt.strict_equals(sc));
    let inst = if !is_direct
        && !nt.is_undefined()
        && let Some(reflect) = prop_obj(scope, global, "Reflect")
    {
        let empty = v8::Array::new(scope, 0);
        call_method(
            scope,
            reflect,
            "construct",
            &[host_et.into(), empty.into(), nt],
        )
        .and_then(as_obj)
    } else {
        host_et.new_instance(scope, &[])
    };
    if let Some(inst) = inst {
        if is_direct
            && let Some(cp) = child_proto.filter(|v| v.is_object())
        {
            let _ = inst.set_prototype(scope, cp);
        }
        let k = v8_str(scope, "_realmWin");
        let _ = inst.define_own_property(scope, k.into(), realm_win, PropertyAttribute::DONT_ENUM);
        rv.set(inst.into());
    }
});

webidl_cb!(fn cb_iframe_et_get(scope, global, args, mut rv) -> Option<()> {
    let win = args.this();
    let host_proto = prop_obj(scope, global, "EventTarget")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let child_proto =
        crate::webidl::iframe::iframe_proto::win_child_proto(scope, global, win, host_proto);
    let data = v8::Array::new(scope, 3);
    data.set_index(scope, 0, win.into());
    data.set_index(scope, 1, child_proto.into());
    let ctor = make_ctor(scope, cb_iframe_et_ctor, "EventTarget", 0, Some(data.into()))?;
    data.set_index(scope, 2, ctor.into());
    let tr = v8::Boolean::new(scope, true);
    let ik = v8_str(scope, "_isChildRealmCtor");
    let _ = ctor.define_own_property(
        scope,
        ik.into(),
        tr.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let pk = v8_str(scope, "prototype");
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        child_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    crate::webidl::iframe::iframe_proto::set_child_proto_ctor_if_not_busy(
        scope,
        child_proto,
        ctor.into(),
    );
    mark_native_val(scope, global, ctor.into());
    let ek = v8_str(scope, "EventTarget");
    let _ = win.define_own_property(scope, ek.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    rv.set(ctor.into());
});

fn upsert_frame_global_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    getter: RawCb,
    set_id: i32,
) {
    let Some(fg) = priv_get_arr(scope, global, b"diting#g:frame_globals") else {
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
    set_prop_bool(scope, desc, "enumerable", false);
    set_prop_bool(scope, desc, "configurable", true);

    let name_v = v8_str(scope, name);
    let len = fg.length();
    for i in 0..len {
        if let Some(pair) = arr_arr(scope, fg, i)
            && pair
                .get_index(scope, 0)
                .is_some_and(|v| v.to_rust_string_lossy(scope) == name)
        {
            pair.set_index(scope, 1, desc.into());
            return;
        }
    }
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, name_v.into());
    pair.set_index(scope, 1, desc.into());
    fg.set_index(scope, len, pair.into());
}

pub(crate) fn install_iframe_observable_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    upsert_frame_global_accessor(scope, global, "Observable", cb_iframe_obs_get, 0);
    upsert_frame_global_accessor(scope, global, "Subscriber", cb_iframe_sub_get, 1);
    upsert_frame_global_accessor(scope, global, "EventTarget", cb_iframe_et_get, 2);
}
