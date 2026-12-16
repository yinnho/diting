//! WHATWG Streams Reader, Controller, `ReadableStream.from()`, and
//! `%AsyncIteratorPrototype%`-inheriting `ReadableStream.prototype.values()`.
//!
//! Split out of `streams_wt_d1k.rs` and `streams_d1k.rs` to stay under the
//! 1,500-line cap.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::crypto_keys_d1p::as_resolver;
use super::dom_wrap_sel_d1h::mk_fn;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{wm_set, RawCb};
use super::streams_byob_d1k::{byob_reader_read, maybe_setup_auto_allocate};
use super::streams_d1k::{
    cb_stream_runtime_cb, ctrl_close_impl, ctrl_enqueue_impl, ctrl_error_impl, illegal_ctor_throw,
    init_reader_closed_resolver, mk_iter_res, rs_cancel_impl, rs_desired_size, rs_finalize_close,
    rs_from_aux, rs_pull_if_needed, rs_rec, st_ctor, st_wm,
};
use super::streams_qs_d1k::{
    def_data_prop, null_proto_obj, p_reject_native, p_then1, p_then2, p_to_promise,
};
use super::streams_ts_d1k::{reject_pending_byob, rs_has_error, settle_any_box_err};

pub(crate) fn streams_reader_external_refs() -> [RawCb; 3] {
    [cb_rs_from, cb_rs_async_iter_next, cb_rs_async_iter_return]
}

fn reader_closed_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:rs_reader_closed");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn async_iter_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:rs_async_iter");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn reader_cache_closed(
    scope: &mut v8::PinScope<'_, '_>,
    reader: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if let Some(p) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 0))
    {
        let pk = reader_closed_priv_key(scope);
        let _ = reader.set_private(scope, pk, p);
    }
}

pub(crate) fn mk_null_proto_iter_res<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
    done: bool,
) -> Local<'s, v8::Object> {
    let o = null_proto_obj(scope);
    let dv = v8::Boolean::new(scope, done);
    def_data_prop(scope, o, "value", val);
    def_data_prop(scope, o, "done", dv.into());
    o
}

/// Settle a pending read entry from `rec[6]` with `{ value, done }`.
/// Supports both `[PromiseResolver, null, isNullProto]` and legacy `[resFn, rejFn]`.
pub(crate) fn settle_pending_read_ok<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entry: Local<'_, v8::Array>,
    val: Local<'s, v8::Value>,
    done: bool,
) {
    let use_null_proto = entry
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let item = if use_null_proto {
        mk_null_proto_iter_res(scope, val, done)
    } else {
        mk_iter_res(scope, val, done)
    };
    if let Some(first) = entry.get_index(scope, 0) {
        if let Ok(res_fn) = Local::<v8::Function>::try_from(first) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let _ = res_fn.call(scope, undef, &[item.into()]);
            return;
        }
        if let Some(resolver) = as_resolver(first) {
            if resolver.get_promise(scope).state() == v8::PromiseState::Pending {
                let _ = resolver.resolve(scope, item.into());
            }
        }
    }
}

/// Reject a pending read entry from `rec[6]` with `err`.
pub(crate) fn settle_pending_read_err(
    scope: &mut v8::PinScope<'_, '_>,
    entry: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    if let Some(first) = entry.get_index(scope, 0) {
        if !first.is_function() {
            if let Some(resolver) = as_resolver(first) {
                if resolver.get_promise(scope).state() == v8::PromiseState::Pending {
                    let _ = resolver.reject(scope, err);
                }
                return;
            }
        }
    }
    if let Some(rej_fn) = entry
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = rej_fn.call(scope, undef, &[err]);
    }
}

// =========================================================================
// ReadableStreamDefaultController callbacks
// =========================================================================

pub(crate) unsafe extern "C" fn cb_rs_ctrl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    illegal_ctor_throw(scope, &args);
}

pub(crate) unsafe extern "C" fn cb_rs_ctrl_desired(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) {
        match rs_desired_size(scope, rec) {
            None => rv.set(v8::null(scope).into()),
            Some(d) => rv.set(v8::Number::new(scope, d).into()),
        }
        return;
    }
    throw_type_error(scope, "Illegal invocation");
}

pub(crate) unsafe extern "C" fn cb_rs_ctrl_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    match kind {
        0 => {
            if rec
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope))
                || rec
                    .get_index(scope, 17)
                    .is_some_and(|v| v.boolean_value(scope))
            {
                throw_type_error(
                    scope,
                    "Failed to execute 'close' on 'ReadableStreamDefaultController': Cannot close a closed or closing readable stream",
                );
                return;
            }
            ctrl_close_impl(scope, rec);
        }
        1 => ctrl_enqueue_impl(scope, rec, args.get(0)),
        2 => ctrl_error_impl(scope, rec, args.get(0)),
        _ => {}
    }
}

// =========================================================================
// ReadableStreamDefaultReader callbacks & read/release helpers
// =========================================================================

pub(crate) unsafe extern "C" fn cb_rs_reader_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamDefaultReader': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamDefaultReader': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let stream_val = args.get(0);
    let is_rs = get_prop(scope, global, "ReadableStream")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, stream_val, c));
    if !is_rs {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamDefaultReader': parameter 1 is not of type 'ReadableStream'.",
        );
        return;
    }
    let Ok(stream) = Local::<v8::Object>::try_from(stream_val) else {
        return;
    };
    let Some(rec) = rs_rec(scope, global, slot, stream) else {
        return;
    };
    if rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamDefaultReader': ReadableStreamDefaultReader constructor can only accept readable streams that are not yet locked to a reader",
        );
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    init_reader_closed_resolver(scope, global, rec);
    let this = args.this();
    reader_cache_closed(scope, this, rec);
    if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
        wm_set(scope, wm_aux, this.into(), stream.into());
    }
    rv.set(this.into());
}

pub(crate) unsafe extern "C" fn cb_rs_reader_closed(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if let Some((_, rec)) = rs_from_aux(scope, global, slot, this) {
        if let Some(p) = rec
            .get_index(scope, 8)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .and_then(|b| b.get_index(scope, 0))
        {
            reader_cache_closed(scope, this, rec);
            rv.set(p);
            return;
        }
        init_reader_closed_resolver(scope, global, rec);
        reader_cache_closed(scope, this, rec);
        if let Some(p) = rec
            .get_index(scope, 8)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .and_then(|b| b.get_index(scope, 0))
        {
            rv.set(p);
        }
        return;
    }
    let pk = reader_closed_priv_key(scope);
    if let Some(p) = this.get_private(scope, pk).filter(|v| !v.is_undefined()) {
        rv.set(p);
        return;
    }
    let msg = v8_str(scope, "Illegal invocation");
    let err = v8::Exception::type_error(scope, msg);
    if let Some(p) = p_reject_native(scope, err) {
        rv.set(p.into());
    }
}

fn rs_read_core<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    null_proto: bool,
) -> Option<Local<'s, v8::Promise>> {
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 10, tv.into());
    if let Some(q) = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if q.length() > 0 {
            let v = call_method(scope, q.into(), "shift", &[])
                .unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(qs) = rec
                .get_index(scope, 14)
                .and_then(|x| Local::<v8::Array>::try_from(x).ok())
            {
                let sz = call_method(scope, qs.into(), "shift", &[])
                    .and_then(|x| x.number_value(scope))
                    .unwrap_or(1.0);
                let cur_tot = rec
                    .get_index(scope, 15)
                    .and_then(|x| x.number_value(scope))
                    .unwrap_or(0.0);
                let nt_v = v8::Number::new(scope, (cur_tot - sz).max(0.0));
                rec.set_index(scope, 15, nt_v.into());
            }
            let obj = if null_proto {
                mk_null_proto_iter_res(scope, v, false)
            } else {
                mk_iter_res(scope, v, false)
            };
            let out = p_to_promise(scope, Some(obj.into()));
            if q.length() == 0
                && rec
                    .get_index(scope, 17)
                    .is_some_and(|x| x.boolean_value(scope))
            {
                rs_finalize_close(scope, rec);
            } else {
                rs_pull_if_needed(scope, global, rec);
            }
            return out;
        }
    }
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        if rs_has_error(scope, rec) {
            let err = rec
                .get_index(scope, 3)
                .unwrap_or_else(|| v8::undefined(scope).into());
            return p_reject_native(scope, err);
        }
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let obj = if null_proto {
            mk_null_proto_iter_res(scope, undef, true)
        } else {
            mk_iter_res(scope, undef, true)
        };
        return p_to_promise(scope, Some(obj.into()));
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let prom = resolver.get_promise(scope);
    if let Some(pending) = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let entry = v8::Array::new(scope, 3);
        let nv = v8::null(scope);
        let np_v = v8::Boolean::new(scope, null_proto);
        entry.set_index(scope, 0, resolver.into());
        entry.set_index(scope, 1, nv.into());
        entry.set_index(scope, 2, np_v.into());
        let len = pending.length();
        pending.set_index(scope, len, entry.into());
    }
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        maybe_setup_auto_allocate(scope, global, rec);
    }
    rs_pull_if_needed(scope, global, rec);
    Some(prom)
}

pub(crate) fn rs_reader_read_default<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    rs_read_core(scope, global, rec, false).map(Into::into)
}

pub(crate) fn rs_read_internal_null_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Promise>> {
    rs_read_core(scope, global, rec, true)
}

/// Synchronously dequeue one buffered chunk from `rec` (for WHATWG Streams
/// §4.2.15 `pipeTo` `chunkSteps`). Returns `Some((chunk, should_finalize_close))`
/// so the caller can enqueue the write BEFORE `rs_finalize_close` settles
/// `reader.closed`.
pub(crate) fn rs_try_dequeue_sync<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) -> Option<(Local<'s, v8::Value>, bool)> {
    let q = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    if q.length() == 0 {
        return None;
    }
    let v = call_method(scope, q.into(), "shift", &[])?;
    if let Some(qs) = rec
        .get_index(scope, 14)
        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
    {
        let sz = call_method(scope, qs.into(), "shift", &[])
            .and_then(|x| x.number_value(scope))
            .unwrap_or(0.0);
        let cur_tot = rec
            .get_index(scope, 15)
            .and_then(|x| x.number_value(scope))
            .unwrap_or(0.0);
        let nt_v = v8::Number::new(scope, (cur_tot - sz).max(0.0));
        rec.set_index(scope, 15, nt_v.into());
    }
    let should_close = q.length() == 0
        && rec
            .get_index(scope, 17)
            .is_some_and(|x| x.boolean_value(scope));
    if !should_close {
        rs_pull_if_needed(scope, global, rec);
    }
    Some((v, should_close))
}

pub(crate) unsafe extern "C" fn cb_rs_reader_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some((_, rec)) = rs_from_aux(scope, global, slot, this) else {
        let pk = reader_closed_priv_key(scope);
        let is_reader = this
            .get_private(scope, pk)
            .is_some_and(|v| !v.is_undefined());
        if !is_reader {
            if matches!(kind, 0 | 2) {
                let msg = v8_str(scope, "Illegal invocation");
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject_native(scope, err) {
                    rv.set(p.into());
                }
            } else {
                throw_type_error(scope, "Illegal invocation");
            }
            return;
        }
        if matches!(kind, 0 | 2) {
            let msg = v8_str(scope, "ReadableStreamReader is not locked to a stream");
            let err = v8::Exception::type_error(scope, msg);
            if let Some(p) = p_reject_native(scope, err) {
                rv.set(p.into());
            }
        }
        return;
    };
    match kind {
        0 => {
            let is_byob = get_prop(scope, this, "_isByob").is_some_and(|v| v.boolean_value(scope));
            if is_byob {
                if let Some(p) = byob_reader_read(scope, global, rec, &args) {
                    rv.set(p);
                }
                return;
            }
            if let Some(p) = rs_reader_read_default(scope, global, rec) {
                rv.set(p);
            }
        }
        1 => {
            rs_reader_release_lock(scope, global, slot, this, rec);
        }
        2 => {
            if let Some(p) = rs_cancel_impl(scope, global, rec, args.get(0)) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

/// WHATWG Streams §4.4.4 `ReadableStreamReaderGenericRelease` +
/// §4.5.3 `ReadableStreamDefaultReaderErrorReadRequests` / BYOB read requests.
pub(crate) fn rs_reader_release_lock(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    reader: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    let read_msg = v8_str(scope, "Reader was released before read settled");
    let read_err = v8::Exception::type_error(scope, read_msg);
    if let Some(pending) = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if pending.length() > 0 {
            let fresh = v8::Array::new(scope, 0);
            rec.set_index(scope, 6, fresh.into());
            for i in 0..pending.length() {
                if let Some(entry) = pending
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    settle_pending_read_err(scope, entry, read_err);
                }
            }
        }
    }
    reject_pending_byob(scope, rec, read_err);

    let closed_msg = v8_str(
        scope,
        "Reader was released and can no longer be used to monitor the stream's closedness",
    );
    let closed_err = v8::Exception::type_error(scope, closed_msg);
    let already_settled = rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let next_closed_p: Option<Local<v8::Value>> = if !already_settled {
        if let Some(cbox) = rec
            .get_index(scope, 8)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            settle_any_box_err(scope, cbox, closed_err, true);
            cbox.get_index(scope, 0)
        } else {
            p_reject_native(scope, closed_err).map(|p| {
                p.mark_as_handled();
                p.into()
            })
        }
    } else {
        p_reject_native(scope, closed_err).map(|p| {
            p.mark_as_handled();
            p.into()
        })
    };
    if let Some(cp) = next_closed_p {
        let pk = reader_closed_priv_key(scope);
        let _ = reader.set_private(scope, pk, cp);
    }

    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 8, nv.into());
    rec.set_index(scope, 4, fv.into());
    if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
        let _ = call_method(scope, wm_aux, "delete", &[reader.into()]);
    }
}

// =========================================================================
// ReadableStream.from(asyncIterable)
// =========================================================================

pub(crate) unsafe extern "C" fn cb_rs_from(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'ReadableStream': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let raw_iter = args.get(0);
    if !raw_iter.is_object() && !raw_iter.is_function() {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'ReadableStream': parameter 1 is not iterable.",
        );
        return;
    }
    let Some(obj) = raw_iter.to_object(scope) else {
        return;
    };
    let async_sym = v8::Symbol::get_async_iterator(scope);
    let Some(async_method) = obj.get(scope, async_sym.into()) else {
        return;
    };
    let (method_fn, is_async) = if !async_method.is_null_or_undefined() {
        let Ok(f) = Local::<v8::Function>::try_from(async_method) else {
            throw_type_error(
                scope,
                "Failed to execute 'from' on 'ReadableStream': @@asyncIterator is not callable.",
            );
            return;
        };
        (f, true)
    } else {
        let sync_sym = v8::Symbol::get_iterator(scope);
        let Some(sync_method) = obj.get(scope, sync_sym.into()) else {
            return;
        };
        let Ok(f) = Local::<v8::Function>::try_from(sync_method) else {
            throw_type_error(
                scope,
                "Failed to execute 'from' on 'ReadableStream': parameter 1 is not iterable.",
            );
            return;
        };
        (f, false)
    };
    let Some(iter_val) = method_fn.call(scope, raw_iter, &[]) else {
        return;
    };
    if !iter_val.is_object() && !iter_val.is_function() {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'ReadableStream': Iterator result is not an object.",
        );
        return;
    }
    let Ok(iter_obj) = Local::<v8::Object>::try_from(iter_val) else {
        return;
    };
    let next_k = v8_str(scope, "next");
    let Some(next_v) = iter_obj.get(scope, next_k.into()) else {
        return;
    };
    let Ok(next_fn) = Local::<v8::Function>::try_from(next_v) else {
        throw_type_error(
            scope,
            "Failed to execute 'from' on 'ReadableStream': Iterator next is not callable.",
        );
        return;
    };

    let from_st = v8::Array::new(scope, 3);
    from_st.set_index(scope, 0, iter_obj.into());
    from_st.set_index(scope, 1, next_fn.into());
    from_st.set_index(scope, 2, v8::Boolean::new(scope, is_async).into());

    fn mk_from_cb<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        from_st: Local<'_, v8::Array>,
        sub: i32,
        name: &str,
        len: i32,
    ) -> Local<'s, v8::Function> {
        let c = v8::Array::new(sc, 3);
        c.set_index(sc, 0, v8::Integer::new(sc, 23).into());
        c.set_index(sc, 1, v8::Integer::new(sc, sub).into());
        c.set_index(sc, 2, from_st.into());
        mk_fn(sc, cb_stream_runtime_cb, name, len, c.into())
    }
    let pull_fn = mk_from_cb(scope, from_st, 0, "pull", 1);
    let cancel_fn = mk_from_cb(scope, from_st, 2, "cancel", 1);

    let src = null_proto_obj(scope);
    def_data_prop(scope, src, "pull", pull_fn.into());
    def_data_prop(scope, src, "cancel", cancel_fn.into());

    let strat = null_proto_obj(scope);
    let zero_v = v8::Number::new(scope, 0.0);
    def_data_prop(scope, strat, "highWaterMark", zero_v.into());

    let Some(rs_ctor) = st_ctor(scope, global, slot, 3) else {
        return;
    };
    if let Some(rs) = rs_ctor.new_instance(scope, &[src.into(), strat.into()]) {
        rv.set(rs.into());
    }
}

/// Runtime callback dispatcher for `ReadableStream.from` and async iterator cleanup (kind 23).
pub(crate) fn handle_rs_from_runtime_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Local<'s, v8::Value>> {
    let sub = ctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    match sub {
        // 0: from pull(controller)
        0 => {
            let from_st = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            let iter_obj = from_st
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let next_fn = from_st
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let ctrl = args.get(0);
            let next_res = {
                v8::tc_scope!(let tc, scope);
                let r = next_fn.call(tc, iter_obj.into(), &[]);
                if tc.has_caught() {
                    let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(r)
                }
            };
            let next_res = match next_res {
                Ok(r) => r,
                Err(ex) => return p_reject_native(scope, ex).map(Into::into),
            };
            let is_async = from_st
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope));
            let c1 = v8::Array::new(scope, 4);
            c1.set_index(scope, 0, v8::Integer::new(scope, 23).into());
            c1.set_index(scope, 1, v8::Integer::new(scope, 1).into());
            c1.set_index(scope, 2, ctrl);
            c1.set_index(scope, 3, v8::Boolean::new(scope, is_async).into());
            let on_next = mk_fn(scope, cb_stream_runtime_cb, "", 1, c1.into());
            p_then1(scope, next_res, on_next).map(Into::into)
        }
        // 1: from pull.then(iterResult)
        1 => {
            let res_v = args.get(0);
            if !res_v.is_object() && !res_v.is_function() {
                throw_type_error(scope, "Iterator result is not an object");
                return None;
            }
            let Ok(res_obj) = Local::<v8::Object>::try_from(res_v) else {
                return None;
            };
            let done_k = v8_str(scope, "done");
            let done = res_obj.get(scope, done_k.into())?.boolean_value(scope);
            let ctrl = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            if done {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, ctrl, "close", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
                return None;
            }
            let val_k = v8_str(scope, "value");
            let val = res_obj.get(scope, val_k.into())?;
            let is_async = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            if !is_async
                && Local::<v8::Object>::try_from(val)
                    .ok()
                    .and_then(|o| get_prop(scope, o, "then"))
                    .is_some_and(|t| t.is_function())
            {
                let c6 = v8::Array::new(scope, 3);
                c6.set_index(scope, 0, v8::Integer::new(scope, 23).into());
                c6.set_index(scope, 1, v8::Integer::new(scope, 6).into());
                c6.set_index(scope, 2, ctrl.into());
                let on_val = mk_fn(scope, cb_stream_runtime_cb, "", 1, c6.into());
                return p_then1(scope, Some(val), on_val).map(Into::into);
            }
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, ctrl, "enqueue", &[val]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            None
        }
        // 6: sync-iterable yielded thenable resolved -> enqueue(val)
        6 => {
            if let Some(ctrl) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, ctrl, "enqueue", &[args.get(0)]);
            }
            None
        }
        // 2: from cancel(reason)
        2 => {
            let from_st = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            let iter_obj = from_st
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let reason = args.get(0);
            let ret_prop = {
                v8::tc_scope!(let tc, scope);
                let rk = v8_str(tc, "return");
                let rv = iter_obj.get(tc, rk.into());
                if tc.has_caught() {
                    let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(rv)
                }
            };
            let ret_prop = match ret_prop {
                Ok(rv) => rv,
                Err(ex) => return p_reject_native(scope, ex).map(Into::into),
            };
            let Some(ret_v) = ret_prop.filter(|v| !v.is_null_or_undefined()) else {
                return p_to_promise(scope, None).map(Into::into);
            };
            let Ok(ret_fn) = Local::<v8::Function>::try_from(ret_v) else {
                let msg = v8_str(scope, "Iterator return is not callable");
                let err = v8::Exception::type_error(scope, msg);
                return p_reject_native(scope, err).map(Into::into);
            };
            let call_res = {
                v8::tc_scope!(let tc, scope);
                let r = ret_fn.call(tc, iter_obj.into(), &[reason]);
                if tc.has_caught() {
                    let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(r)
                }
            };
            let call_res = match call_res {
                Ok(r) => r,
                Err(ex) => return p_reject_native(scope, ex).map(Into::into),
            };
            let c3 = v8::Array::new(scope, 2);
            c3.set_index(scope, 0, v8::Integer::new(scope, 23).into());
            c3.set_index(scope, 1, v8::Integer::new(scope, 3).into());
            let on_ret = mk_fn(scope, cb_stream_runtime_cb, "", 1, c3.into());
            p_then1(scope, call_res, on_ret).map(Into::into)
        }
        // 3: from cancel.then(retResult)
        3 => {
            let res_v = args.get(0);
            if !res_v.is_object() && !res_v.is_function() {
                throw_type_error(scope, "Iterator result is not an object");
                return None;
            }
            Some(v8::undefined(scope).into())
        }
        // 4: async iterator next() resolved -> releaseLock & mark finished if done
        4 => {
            let res_v = args.get(0);
            let done = Local::<v8::Object>::try_from(res_v)
                .ok()
                .and_then(|o| get_prop(scope, o, "done"))
                .is_some_and(|v| v.boolean_value(scope));
            if done {
                if let Some(st) = ctx
                    .get_index(scope, 4)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    st.set_index(scope, 4, v8::Boolean::new(scope, true).into());
                }
                let slot = ctx
                    .get_index(scope, 2)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(-1);
                if let Some(reader) = ctx
                    .get_index(scope, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some((_, rec)) = rs_from_aux(scope, global, slot, reader) {
                        rs_reader_release_lock(scope, global, slot, reader, rec);
                    }
                }
            }
            Some(res_v)
        }
        // 5: async iterator next() rejected -> releaseLock, mark finished & rethrow
        5 => {
            let err = args.get(0);
            if let Some(st) = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                st.set_index(scope, 4, v8::Boolean::new(scope, true).into());
            }
            let slot = ctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if let Some(reader) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some((_, rec)) = rs_from_aux(scope, global, slot, reader) {
                    rs_reader_release_lock(scope, global, slot, reader, rec);
                }
            }
            scope.throw_exception(err);
            None
        }
        // 7: queued async iterator next() step after previous ongoingPromise settled
        7 => {
            let st = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            async_iter_run_next(scope, global, st)
        }
        // 8: queued async iterator return(val) step after previous ongoingPromise settled
        8 => {
            let st = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            let val = ctx
                .get_index(scope, 3)
                .unwrap_or_else(|| v8::undefined(scope).into());
            async_iter_run_return(scope, global, st, val)
        }
        // 9: clear st[3] ongoingPromise if still matching this step
        9 => {
            if let (Some(st), Some(my_p)) = (
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                ctx.get_index(scope, 3),
            ) {
                if st
                    .get_index(scope, 3)
                    .is_some_and(|c| c.strict_equals(my_p))
                {
                    st.set_index(scope, 3, v8::null(scope).into());
                }
            }
            None
        }
        _ => None,
    }
}

// =========================================================================
// ReadableStreamAsyncIteratorPrototype (%AsyncIteratorPrototype% subclass)
// =========================================================================

fn async_iter_track_ongoing(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    p: Local<'_, v8::Promise>,
) {
    st.set_index(scope, 3, p.into());
    let clr_c = v8::Array::new(scope, 4);
    clr_c.set_index(scope, 0, v8::Integer::new(scope, 23).into());
    clr_c.set_index(scope, 1, v8::Integer::new(scope, 9).into());
    clr_c.set_index(scope, 2, st.into());
    clr_c.set_index(scope, 3, p.into());
    let clr_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, clr_c.into());
    if let Some(tp) = p.then2(scope, clr_f, clr_f) {
        tp.mark_as_handled();
    }
}

fn async_iter_run_next<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if st
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let done_o = mk_iter_res(scope, undef, true);
        return p_to_promise(scope, Some(done_o.into())).map(Into::into);
    }
    let slot = st
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let reader = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if let Some((_, rec)) = rs_from_aux(scope, global, slot, reader) {
        let read_p = rs_reader_read_default(scope, global, rec)?;
        let ok_c = v8::Array::new(scope, 5);
        ok_c.set_index(scope, 0, v8::Integer::new(scope, 23).into());
        ok_c.set_index(scope, 1, v8::Integer::new(scope, 4).into());
        ok_c.set_index(scope, 2, v8::Integer::new(scope, slot).into());
        ok_c.set_index(scope, 3, reader.into());
        ok_c.set_index(scope, 4, st.into());
        let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, ok_c.into());

        let er_c = v8::Array::new(scope, 5);
        er_c.set_index(scope, 0, v8::Integer::new(scope, 23).into());
        er_c.set_index(scope, 1, v8::Integer::new(scope, 5).into());
        er_c.set_index(scope, 2, v8::Integer::new(scope, slot).into());
        er_c.set_index(scope, 3, reader.into());
        er_c.set_index(scope, 4, st.into());
        let er_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, er_c.into());

        p_then2(scope, Some(read_p), ok_f, er_f).map(Into::into)
    } else {
        st.set_index(scope, 4, v8::Boolean::new(scope, true).into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let done_o = mk_iter_res(scope, undef, true);
        p_to_promise(scope, Some(done_o.into())).map(Into::into)
    }
}

fn async_iter_run_return<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let o = mk_iter_res(scope, val, true);
    if st
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return p_to_promise(scope, Some(o.into())).map(Into::into);
    }
    st.set_index(scope, 4, v8::Boolean::new(scope, true).into());
    let slot = st
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let prevent_cancel = st
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let mut cancel_p = None;
    if let Some(reader) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some((_, rec)) = rs_from_aux(scope, global, slot, reader) {
            if !prevent_cancel {
                cancel_p = rs_cancel_impl(scope, global, rec, val);
            }
            rs_reader_release_lock(scope, global, slot, reader, rec);
        }
    }
    if let Some(cp) = cancel_p {
        let rc = v8::Array::new(scope, 2);
        rc.set_index(scope, 0, v8::Integer::new(scope, 21).into());
        rc.set_index(scope, 1, o.into());
        let rf = mk_fn(scope, cb_stream_runtime_cb, "", 0, rc.into());
        p_then1(scope, Some(cp), rf).map(Into::into)
    } else {
        p_to_promise(scope, Some(o.into())).map(Into::into)
    }
}

pub(crate) unsafe extern "C" fn cb_rs_async_iter_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let pk = async_iter_priv_key(scope);
    let Some(st) = args
        .this()
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        let msg = v8_str(scope, "Illegal invocation");
        let err = v8::Exception::type_error(scope, msg);
        if let Some(p) = p_reject_native(scope, err) {
            rv.set(p.into());
        }
        return;
    };
    let next_p = if let Some(ongoing) = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    {
        let q_c = v8::Array::new(scope, 3);
        q_c.set_index(scope, 0, v8::Integer::new(scope, 23).into());
        q_c.set_index(scope, 1, v8::Integer::new(scope, 7).into());
        q_c.set_index(scope, 2, st.into());
        let q_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, q_c.into());
        ongoing.then2(scope, q_f, q_f)
    } else {
        async_iter_run_next(scope, global, st).and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    };
    if let Some(p) = next_p {
        async_iter_track_ongoing(scope, st, p);
        rv.set(p.into());
    }
}

pub(crate) unsafe extern "C" fn cb_rs_async_iter_return(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let pk = async_iter_priv_key(scope);
    let Some(st) = args
        .this()
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        let msg = v8_str(scope, "Illegal invocation");
        let err = v8::Exception::type_error(scope, msg);
        if let Some(p) = p_reject_native(scope, err) {
            rv.set(p.into());
        }
        return;
    };
    let val = args.get(0);
    let ret_p = if let Some(ongoing) = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    {
        let q_c = v8::Array::new(scope, 4);
        q_c.set_index(scope, 0, v8::Integer::new(scope, 23).into());
        q_c.set_index(scope, 1, v8::Integer::new(scope, 8).into());
        q_c.set_index(scope, 2, st.into());
        q_c.set_index(scope, 3, val);
        let q_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, q_c.into());
        ongoing.then2(scope, q_f, q_f)
    } else {
        async_iter_run_return(scope, global, st, val)
            .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    };
    if let Some(p) = ret_p {
        async_iter_track_ongoing(scope, st, p);
        rv.set(p.into());
    }
}

/// Build the `%ReadableStreamAsyncIteratorPrototype%` inheriting directly from
/// ECMAScript `%AsyncIteratorPrototype%`.
pub(crate) fn create_rs_async_iter_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Object> {
    let proto = v8::Object::new(scope);
    let src = v8_str(
        scope,
        "Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf((async function*(){})())))",
    );
    if let Some(script) = v8::Script::compile(scope, src, None) {
        if let Some(async_iter_proto) = script.run(scope) {
            let _ = proto.set_prototype(scope, async_iter_proto);
        }
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let next_f = mk_fn(scope, cb_rs_async_iter_next, "next", 0, undef);
    let ret_f = mk_fn(scope, cb_rs_async_iter_return, "return", 1, undef);
    set_prop(scope, proto, "next", next_f.into());
    set_prop(scope, proto, "return", ret_f.into());
    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    let tag_val = v8_str(scope, "ReadableStream AsyncIterator");
    let _ = proto.define_own_property(
        scope,
        tag_sym.into(),
        tag_val.into(),
        v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_ENUM,
    );
    proto
}
