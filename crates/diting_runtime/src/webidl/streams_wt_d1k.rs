//! Phase D1k (split): Native `WritableStream`, `WritableStreamDefaultController`,
//! and `TransformStream`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{make_native_fn, wm_get, wm_set};
use super::streams_d1k::{
    cb_stream_runtime_cb, ctrl_close_impl, ctrl_enqueue_impl, ctrl_error_impl, illegal_ctor_throw,
    init_reader_closed_resolver, mk_iter_res, rs_cancel_impl, rs_desired_size, rs_finalize_close,
    rs_from_aux, rs_pull_if_needed, rs_rec, st_wm,
};
use super::streams_qs_d1k::{
    compute_chunk_size, convert_queuing_strategy_idl, extract_high_water_mark, mk_promise_box,
    null_proto_obj, p_reject_native, p_then1, p_then2, p_to_promise, settle_box_err,
};
use super::streams_ts_d1k::{
    cb_ts_ctor, rs_has_error, ws_error_stream, ws_has_error, ws_mark_closed, ws_update_backpressure,
};

fn ws_fire_abort_signal(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
    reason: Local<'_, v8::Value>,
) {
    if let Some(ac) = ws_rec
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, ac, "abort", &[reason]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn is_thenable(scope: &mut v8::PinScope<'_, '_>, v: Option<Local<'_, v8::Value>>) -> bool {
    v.and_then(|val| Local::<v8::Object>::try_from(val).ok())
        .and_then(|o| get_prop(scope, o, "then"))
        .is_some_and(|t| t.is_function())
}

fn attach_ws_tail<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ws_rec: Local<'_, v8::Array>,
    ret_v: Option<Local<'s, v8::Value>>,
    chunk_sz: f64,
    is_close: bool,
    track_tail: bool,
) -> Option<Local<'s, v8::Value>> {
    let box_p = v8::Array::new(scope, 1);
    let ok_c = v8::Array::new(scope, 6);
    let k13 = v8::Integer::new(scope, 13);
    let m13 = v8::Integer::new(scope, 13);
    let sz_v = v8::Number::new(scope, chunk_sz);
    let cl_v = v8::Boolean::new(scope, is_close);
    ok_c.set_index(scope, 0, k13.into());
    ok_c.set_index(scope, 1, ws_rec.into());
    ok_c.set_index(scope, 2, m13.into());
    ok_c.set_index(scope, 3, box_p.into());
    ok_c.set_index(scope, 4, sz_v.into());
    ok_c.set_index(scope, 5, cl_v.into());
    let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, ok_c.into());

    let ec = v8::Array::new(scope, 5);
    let m12 = v8::Integer::new(scope, 12);
    ec.set_index(scope, 0, k13.into());
    ec.set_index(scope, 1, ws_rec.into());
    ec.set_index(scope, 2, m12.into());
    ec.set_index(scope, 3, box_p.into());
    ec.set_index(scope, 4, sz_v.into());
    let ef = mk_fn(scope, cb_stream_runtime_cb, "", 1, ec.into());

    let np: Local<v8::Value> = p_then2(scope, ret_v, ok_f, ef)?.into();
    if track_tail {
        box_p.set_index(scope, 0, np);
        ws_rec.set_index(scope, 3, np);
    }
    Some(np)
}

fn ws_dec_queue(scope: &mut v8::PinScope<'_, '_>, ws_rec: Local<'_, v8::Array>, chunk_sz: f64) {
    if chunk_sz >= 0.0 {
        let cur = ws_rec
            .get_index(scope, 8)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let next = (cur - chunk_sz).max(0.0);
        let nv = v8::Number::new(scope, next);
        ws_rec.set_index(scope, 8, nv.into());
    }
}

pub(crate) fn enqueue_ws_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ws_rec: Local<'_, v8::Array>,
    is_close: bool,
    chunk: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if ws_has_error(scope, ws_rec) {
        let err = ws_rec
            .get_index(scope, 4)
            .unwrap_or_else(|| v8::undefined(scope).into());
        return p_reject_native(scope, err).map(Into::into);
    }
    if ws_rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
        || ws_rec
            .get_index(scope, 15)
            .is_some_and(|v| v.boolean_value(scope))
    {
        let msg = v8_str(
            scope,
            "Cannot write to or close a closing or closed WritableStream",
        );
        let err = v8::Exception::type_error(scope, msg);
        return p_reject_native(scope, err).map(Into::into);
    }
    let chunk_sz = if is_close {
        let tv = v8::Boolean::new(scope, true);
        ws_rec.set_index(scope, 15, tv.into());
        -1.0_f64
    } else {
        let sfn = ws_rec
            .get_index(scope, 7)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        match compute_chunk_size(scope, sfn, chunk) {
            Ok(sz) => {
                let cur = ws_rec
                    .get_index(scope, 8)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let nv = v8::Number::new(scope, cur + sz);
                ws_rec.set_index(scope, 8, nv.into());
                sz
            }
            Err(e) => {
                ws_error_stream(scope, ws_rec, e);
                return p_reject_native(scope, e).map(Into::into);
            }
        }
    };
    let tail_opt = ws_rec
        .get_index(scope, 3)
        .filter(|v| !v.is_null_or_undefined());
    if let Some(tail) = tail_opt {
        let box_p = v8::Array::new(scope, 1);
        let sc = v8::Array::new(scope, 6);
        let k13 = v8::Integer::new(scope, 13);
        let sub_k = v8::Integer::new(scope, if is_close { 11 } else { 10 });
        let sz_v = v8::Number::new(scope, chunk_sz);
        sc.set_index(scope, 0, k13.into());
        sc.set_index(scope, 1, ws_rec.into());
        sc.set_index(scope, 2, sub_k.into());
        sc.set_index(scope, 3, chunk);
        sc.set_index(scope, 4, box_p.into());
        sc.set_index(scope, 5, sz_v.into());
        let step = mk_fn(scope, cb_stream_runtime_cb, "", 0, sc.into());
        let np: Local<v8::Value> = p_then2(scope, Some(tail), step, step)?.into();
        box_p.set_index(scope, 0, np);
        ws_rec.set_index(scope, 3, np);
        return Some(np);
    }
    let mut ret_v = None;
    if let Some(sink) = ws_rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let mname = if is_close { "close" } else { "write" };
        if get_prop(scope, sink, mname).is_some_and(|v| v.is_function()) {
            let ctrl = ws_rec
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let caught = {
                v8::tc_scope!(let tc, scope);
                ret_v = if is_close {
                    call_method(tc, sink, "close", &[])
                } else {
                    call_method(tc, sink, "write", &[chunk, ctrl])
                };
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    ex
                } else {
                    None
                }
            };
            if let Some(e) = caught {
                ws_dec_queue(scope, ws_rec, chunk_sz);
                ws_error_stream(scope, ws_rec, e);
                return p_reject_native(scope, e).map(Into::into);
            }
        }
    }
    let track_tail = is_thenable(scope, ret_v);
    attach_ws_tail(scope, ws_rec, ret_v, chunk_sz, is_close, track_tail)
}

fn ws_writer_is_released<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ws_rec: Local<'_, v8::Array>,
    ctx: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let w = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let active = ws_rec.get_index(scope, 14);
    if active.is_some_and(|a| a.strict_equals(w.into())) {
        None
    } else {
        Some(w)
    }
}

pub(crate) fn handle_ws_runtime_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Local<'s, v8::Value>> {
    let ws_rec = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let mkind = ctx
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    match mkind {
        0 | 1 => {
            if ws_writer_is_released(scope, ws_rec, ctx).is_some() {
                let msg = v8_str(scope, "Cannot use a released WritableStreamDefaultWriter");
                let err = v8::Exception::type_error(scope, msg);
                return p_reject_native(scope, err).map(Into::into);
            }
            enqueue_ws_op(scope, global, ws_rec, mkind == 1, args.get(0))
        }
        2 => {
            if ws_writer_is_released(scope, ws_rec, ctx).is_some() {
                let msg = v8_str(scope, "Cannot abort a released WritableStreamDefaultWriter");
                let err = v8::Exception::type_error(scope, msg);
                return p_reject_native(scope, err).map(Into::into);
            }
            if ws_has_error(scope, ws_rec) {
                let err = ws_rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                return p_reject_native(scope, err).map(Into::into);
            }
            if ws_rec
                .get_index(scope, 11)
                .is_some_and(|v| v.boolean_value(scope))
            {
                return p_to_promise(scope, None).map(Into::into);
            }
            let reason = args.get(0);
            ws_error_stream(scope, ws_rec, reason);
            ws_fire_abort_signal(scope, ws_rec, reason);
            let mut ret_v = None;
            if let Some(sink) = ws_rec
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if get_prop(scope, sink, "abort").is_some_and(|v| v.is_function()) {
                    let caught = {
                        v8::tc_scope!(let tc, scope);
                        ret_v = call_method(tc, sink, "abort", &[reason]);
                        if tc.has_caught() {
                            let ex = tc.exception();
                            tc.reset();
                            ex
                        } else {
                            None
                        }
                    };
                    if let Some(e) = caught {
                        return p_reject_native(scope, e).map(Into::into);
                    }
                }
            }
            let nc = v8::Array::new(scope, 1);
            let k0 = v8::Integer::new(scope, 0);
            nc.set_index(scope, 0, k0.into());
            let noop = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
            p_then1(scope, ret_v, noop).map(Into::into)
        }
        4 => {
            if let Some(w) = ws_writer_is_released(scope, ws_rec, ctx) {
                let pk_s = v8_str(scope, "diting:w_ready");
                let pk = v8::Private::for_api(scope, Some(pk_s));
                return w.get_private(scope, pk);
            }
            if let Some(p) = ws_rec
                .get_index(scope, 9)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 0))
            {
                return Some(p);
            }
            if ws_has_error(scope, ws_rec) {
                let err = ws_rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                return p_reject_native(scope, err).map(Into::into);
            }
            if ws_rec
                .get_index(scope, 11)
                .is_some_and(|v| v.boolean_value(scope))
            {
                return p_to_promise(scope, None).map(Into::into);
            }
            let hwm = ws_rec
                .get_index(scope, 6)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let qtot = ws_rec
                .get_index(scope, 8)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            if (hwm - qtot) <= 0.0 {
                if let Some(rbox) = mk_promise_box(scope, global) {
                    ws_rec.set_index(scope, 9, rbox.into());
                    return rbox.get_index(scope, 0);
                }
            }
            p_to_promise(scope, None).map(Into::into)
        }
        5 => {
            if let Some(w) = ws_writer_is_released(scope, ws_rec, ctx) {
                let pk_s = v8_str(scope, "diting:w_closed");
                let pk = v8::Private::for_api(scope, Some(pk_s));
                return w.get_private(scope, pk);
            }
            if let Some(p) = ws_rec
                .get_index(scope, 13)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 0))
            {
                return Some(p);
            }
            p_to_promise(scope, None).map(Into::into)
        }
        3 => {
            if ws_writer_is_released(scope, ws_rec, ctx).is_some() {
                return None;
            }
            let w = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let fv = v8::Boolean::new(scope, false);
            let nv = v8::null(scope);
            ws_rec.set_index(scope, 1, fv.into());
            ws_rec.set_index(scope, 14, nv.into());
            let msg = v8_str(
                scope,
                "Writer was released and can no longer be used to monitor the stream's closedness",
            );
            let rel_err = v8::Exception::type_error(scope, msg);
            let settled = ws_has_error(scope, ws_rec)
                || ws_rec
                    .get_index(scope, 11)
                    .is_some_and(|v| v.boolean_value(scope));
            let ready_p: Option<Local<v8::Value>> = if !settled {
                if let Some(rbox) = ws_rec
                    .get_index(scope, 9)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    settle_box_err(scope, rbox, rel_err, true);
                    rbox.get_index(scope, 0)
                } else {
                    p_reject_native(scope, rel_err).map(|p| {
                        p.mark_as_handled();
                        p.into()
                    })
                }
            } else {
                p_reject_native(scope, rel_err).map(|p| {
                    p.mark_as_handled();
                    p.into()
                })
            };
            ws_rec.set_index(scope, 9, nv.into());
            let closed_p: Option<Local<v8::Value>> = if !settled {
                if let Some(cbox) = ws_rec
                    .get_index(scope, 13)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    settle_box_err(scope, cbox, rel_err, true);
                    cbox.get_index(scope, 0)
                } else {
                    p_reject_native(scope, rel_err).map(|p| {
                        p.mark_as_handled();
                        p.into()
                    })
                }
            } else {
                p_reject_native(scope, rel_err).map(|p| {
                    p.mark_as_handled();
                    p.into()
                })
            };
            ws_rec.set_index(scope, 13, nv.into());
            if let Some(cp) = closed_p {
                let pk_s = v8_str(scope, "diting:w_closed");
                let pk = v8::Private::for_api(scope, Some(pk_s));
                let _ = w.set_private(scope, pk, cp);
            }
            if let Some(rp) = ready_p {
                let pk_s = v8_str(scope, "diting:w_ready");
                let pk = v8::Private::for_api(scope, Some(pk_s));
                let _ = w.set_private(scope, pk, rp);
            }
            None
        }
        6 => {
            if ws_writer_is_released(scope, ws_rec, ctx).is_some() {
                throw_type_error(scope, "Cannot get desiredSize of a released writer");
                return None;
            }
            if ws_has_error(scope, ws_rec) {
                return Some(v8::null(scope).into());
            }
            if ws_rec
                .get_index(scope, 11)
                .is_some_and(|v| v.boolean_value(scope))
            {
                return Some(v8::Number::new(scope, 0.0).into());
            }
            let hwm = ws_rec
                .get_index(scope, 6)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let qtot = ws_rec
                .get_index(scope, 8)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            Some(v8::Number::new(scope, hwm - qtot).into())
        }
        10 | 11 => {
            let box_p = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            let chunk_sz = ctx
                .get_index(scope, 5)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(-1.0);
            if ws_has_error(scope, ws_rec) {
                ws_dec_queue(scope, ws_rec, chunk_sz);
                let err = ws_rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(bp) = box_p.and_then(|b| b.get_index(scope, 0)) {
                    if ws_rec
                        .get_index(scope, 3)
                        .is_some_and(|t| t.strict_equals(bp))
                    {
                        let nv = v8::null(scope);
                        ws_rec.set_index(scope, 3, nv.into());
                    }
                }
                scope.throw_exception(err);
                return None;
            }
            let chunk = ctx
                .get_index(scope, 3)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let mut ret_v = None;
            if let Some(sink) = ws_rec
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let mname = if mkind == 11 { "close" } else { "write" };
                if get_prop(scope, sink, mname).is_some_and(|v| v.is_function()) {
                    let ctrl = ws_rec
                        .get_index(scope, 2)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let caught = {
                        v8::tc_scope!(let tc, scope);
                        ret_v = if mkind == 11 {
                            call_method(tc, sink, "close", &[])
                        } else {
                            call_method(tc, sink, "write", &[chunk, ctrl])
                        };
                        if tc.has_caught() {
                            let ex = tc.exception();
                            tc.reset();
                            ex
                        } else {
                            None
                        }
                    };
                    if let Some(e) = caught {
                        ws_dec_queue(scope, ws_rec, chunk_sz);
                        ws_error_stream(scope, ws_rec, e);
                        if let Some(bp) = box_p.and_then(|b| b.get_index(scope, 0)) {
                            if ws_rec
                                .get_index(scope, 3)
                                .is_some_and(|t| t.strict_equals(bp))
                            {
                                let nv = v8::null(scope);
                                ws_rec.set_index(scope, 3, nv.into());
                            }
                        }
                        scope.throw_exception(e);
                        return None;
                    }
                }
            }
            let ok_c = v8::Array::new(scope, 6);
            let k13 = v8::Integer::new(scope, 13);
            let m13 = v8::Integer::new(scope, 13);
            let sz_v = v8::Number::new(scope, chunk_sz);
            let cl_v = v8::Boolean::new(scope, mkind == 11);
            ok_c.set_index(scope, 0, k13.into());
            ok_c.set_index(scope, 1, ws_rec.into());
            ok_c.set_index(scope, 2, m13.into());
            if let Some(bp) = box_p {
                ok_c.set_index(scope, 3, bp.into());
            }
            ok_c.set_index(scope, 4, sz_v.into());
            ok_c.set_index(scope, 5, cl_v.into());
            let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, ok_c.into());

            let ec = v8::Array::new(scope, 5);
            let m12 = v8::Integer::new(scope, 12);
            ec.set_index(scope, 0, k13.into());
            ec.set_index(scope, 1, ws_rec.into());
            ec.set_index(scope, 2, m12.into());
            if let Some(bp) = box_p {
                ec.set_index(scope, 3, bp.into());
            }
            ec.set_index(scope, 4, sz_v.into());
            let ef = mk_fn(scope, cb_stream_runtime_cb, "", 1, ec.into());
            p_then2(scope, ret_v, ok_f, ef).map(Into::into)
        }
        12 => {
            let e = args.get(0);
            let chunk_sz = ctx
                .get_index(scope, 4)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(-1.0);
            ws_dec_queue(scope, ws_rec, chunk_sz);
            ws_error_stream(scope, ws_rec, e);
            if let Some(bp) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 0))
            {
                if ws_rec
                    .get_index(scope, 3)
                    .is_some_and(|t| t.strict_equals(bp))
                {
                    let nv = v8::null(scope);
                    ws_rec.set_index(scope, 3, nv.into());
                }
            }
            scope.throw_exception(e);
            None
        }
        13 => {
            let chunk_sz = ctx
                .get_index(scope, 4)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(-1.0);
            ws_dec_queue(scope, ws_rec, chunk_sz);
            if ctx
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope))
            {
                ws_mark_closed(scope, ws_rec);
            } else {
                ws_update_backpressure(scope, ws_rec);
            }
            if let Some(bp) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 0))
            {
                if ws_rec
                    .get_index(scope, 3)
                    .is_some_and(|t| t.strict_equals(bp))
                {
                    let nv = v8::null(scope);
                    ws_rec.set_index(scope, 3, nv.into());
                }
            }
            Some(v8::undefined(scope).into())
        }
        _ => None,
    }
}

pub(crate) unsafe extern "C" fn cb_ws_ctrl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    illegal_ctor_throw(scope, &args);
}

pub(crate) unsafe extern "C" fn cb_ws_ctrl_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(ws_rec) = st_wm(scope, global, slot, 5)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    ws_error_stream(scope, ws_rec, args.get(0));
}

pub(crate) unsafe extern "C" fn cb_ws_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some((hwm_opt, size_opt)) =
        convert_queuing_strategy_idl(scope, args.get(1), "WritableStream", 2)
    else {
        return;
    };
    let raw_sink = args.get(0);
    if !raw_sink.is_undefined() && !raw_sink.is_object() && !raw_sink.is_function() {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStream': parameter 1 is not of type 'Object'.",
        );
        return;
    }
    let sink = if raw_sink.is_undefined() {
        null_proto_obj(scope)
    } else {
        match Local::<v8::Object>::try_from(raw_sink) {
            Ok(o) => o,
            Err(_) => return,
        }
    };
    let mut start_fn: Option<Local<v8::Function>> = None;
    if !raw_sink.is_undefined() {
        for mname in ["abort", "close", "start", "write"] {
            let mk = v8_str(scope, mname);
            let Some(mv) = sink.get(scope, mk.into()) else {
                return;
            };
            if !mv.is_undefined() {
                let Ok(f) = Local::<v8::Function>::try_from(mv) else {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to construct 'WritableStream': Failed to read the '{mname}' property from 'UnderlyingSink': The provided value is not a function."
                        ),
                    );
                    return;
                };
                if mname == "start" {
                    start_fn = Some(f);
                }
            }
        }
        let tk = v8_str(scope, "type");
        let Some(tv) = sink.get(scope, tk.into()) else {
            return;
        };
        if !tv.is_undefined() {
            let msg = v8_str(scope, "Invalid type is specified");
            let err = v8::Exception::range_error(scope, msg);
            scope.throw_exception(err);
            return;
        }
    }
    let Some(hwm) = extract_high_water_mark(scope, hwm_opt, 1.0) else {
        return;
    };
    let ctrl = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "WritableStreamDefaultController")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ctrl.set_prototype(scope, p);
    }
    let rec = v8::Array::new(scope, 16);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let undef = v8::undefined(scope);
    let size_fn: Local<v8::Value> = size_opt.map(Into::into).unwrap_or_else(|| nv.into());
    let ac_val: Local<v8::Value> = get_prop(scope, global, "AbortController")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))
        .map(|ac| {
            if let Some(sig) = get_prop(scope, ac, "signal") {
                let pk_s = v8_str(scope, "diting:ws_ctrl_signal");
                let pk = v8::Private::for_api(scope, Some(pk_s));
                let _ = ctrl.set_private(scope, pk, sig);
            }
            ac.into()
        })
        .unwrap_or_else(|| nv.into());
    let hwm_v = v8::Number::new(scope, hwm);
    let zero_v = v8::Number::new(scope, 0.0);
    rec.set_index(scope, 0, sink.into());
    rec.set_index(scope, 1, fv.into());
    rec.set_index(scope, 2, ctrl.into());
    rec.set_index(scope, 3, nv.into());
    rec.set_index(scope, 4, undef.into());
    rec.set_index(scope, 5, ac_val);
    rec.set_index(scope, 6, hwm_v.into());
    rec.set_index(scope, 7, size_fn);
    rec.set_index(scope, 8, zero_v.into());
    rec.set_index(scope, 9, nv.into());
    rec.set_index(scope, 10, fv.into());
    rec.set_index(scope, 11, fv.into());
    rec.set_index(scope, 12, fv.into());
    rec.set_index(scope, 13, nv.into());
    rec.set_index(scope, 14, nv.into());
    rec.set_index(scope, 15, fv.into());
    if let Some(wm_ctrl) = st_wm(scope, global, slot, 5) {
        wm_set(scope, wm_ctrl, ctrl.into(), rec.into());
    }
    if let Some(sf) = start_fn {
        let Some(start_ret) = sf.call(scope, sink.into(), &[ctrl.into()]) else {
            return;
        };
        if is_thenable(scope, Some(start_ret)) {
            let _ = attach_ws_tail(scope, rec, Some(start_ret), -1.0, false, true);
        }
    }
    if let Some(wm) = st_wm(scope, global, slot, 2) {
        wm_set(scope, wm, args.this().into(), rec.into());
    }
    rv.set(args.this().into());
}

pub(crate) unsafe extern "C" fn cb_ws_locked(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(r) = st_wm(scope, global, slot, 2)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let locked = r
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    rv.set(v8::Boolean::new(scope, locked).into());
}

pub(crate) unsafe extern "C" fn cb_ws_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    match kind {
        // 0: getWriter()
        0 => {
            let Some(rec) = st_wm(scope, global, slot, 2)
                .and_then(|wm| wm_get(scope, wm, args.this().into()))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if rec
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope))
            {
                throw_type_error(
                    scope,
                    "Failed to execute 'getWriter' on 'WritableStream': Cannot create writer when WritableStream is locked",
                );
                return;
            }
            let w = v8::Object::new(scope);
            if let Some(p) = get_prop(scope, global, "WritableStreamDefaultWriter")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
            {
                w.set_prototype(scope, p);
            }
            super::streams_qs_d1k::ws_init_writer(scope, global, rec, w);
            rv.set(w.into());
        }
        // 1: close() / 2: abort()
        1 | 2 => {
            let Some(rec) = st_wm(scope, global, slot, 2)
                .and_then(|wm| wm_get(scope, wm, args.this().into()))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if rec
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope))
            {
                let mname = if kind == 1 { "close" } else { "abort" };
                let msg = super::blob_form_d1e::v8_str(
                    scope,
                    &format!("Failed to execute '{mname}' on 'WritableStream': Cannot {mname} a locked stream"),
                );
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject_native(scope, err) {
                    rv.set(p.into());
                }
                return;
            }
            if kind == 1 {
                let u = v8::undefined(scope);
                if let Some(np) = enqueue_ws_op(scope, global, rec, true, u.into()) {
                    rv.set(np);
                }
            } else {
                if ws_has_error(scope, rec) {
                    let err = rec
                        .get_index(scope, 4)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(p) = p_reject_native(scope, err) {
                        rv.set(p.into());
                    }
                    return;
                }
                if rec
                    .get_index(scope, 11)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    if let Some(p) = p_to_promise(scope, None) {
                        rv.set(p.into());
                    }
                    return;
                }
                let reason = args.get(0);
                ws_error_stream(scope, rec, reason);
                ws_fire_abort_signal(scope, rec, reason);
                let mut ret_v = None;
                if let Some(sink) = rec
                    .get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_prop(scope, sink, "abort").is_some_and(|v| v.is_function()) {
                        let caught = {
                            v8::tc_scope!(let tc, scope);
                            ret_v = call_method(tc, sink, "abort", &[reason]);
                            if tc.has_caught() {
                                let ex = tc.exception();
                                tc.reset();
                                ex
                            } else {
                                None
                            }
                        };
                        if let Some(e) = caught {
                            if let Some(p) = p_reject_native(scope, e) {
                                rv.set(p.into());
                            }
                            return;
                        }
                    }
                }
                let nc = v8::Array::new(scope, 1);
                let k0 = v8::Integer::new(scope, 0);
                nc.set_index(scope, 0, k0.into());
                let noop = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
                if let Some(p) = p_then1(scope, ret_v, noop) {
                    rv.set(p.into());
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn install_writable_transform<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    slot_v: Local<'s, v8::Value>,
    undef: Local<'s, v8::Value>,
) {
    // WritableStreamDefaultController
    {
        let ctor = mk_ctor(
            scope,
            cb_ws_ctrl_ctor,
            "WritableStreamDefaultController",
            0,
            undef,
        );
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        let f_err = make_native_fn(scope, cb_ws_ctrl_error, "error", 0, Some(slot_v)).unwrap();
        set_prop(scope, proto, "error", f_err.into());
        set_prop(
            scope,
            global,
            "WritableStreamDefaultController",
            ctor.into(),
        );
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // WritableStream
    if get_prop(scope, global, "WritableStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_ws_ctor, "WritableStream", 0, slot_v);
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        def_acc_data(scope, proto, "locked", cb_ws_locked, None, Some(slot_v));
        for (name, k) in [("getWriter", 0), ("close", 1), ("abort", 2)] {
            let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
            let f = mk_fn(scope, cb_ws_method, name, 0, d);
            set_prop(scope, proto, name, f.into());
        }
        if let Some(st) = super::v8_util::read_slot_arr(scope, global, slot) {
            st.set_index(scope, 4, ctor.into());
        }
        set_prop(scope, global, "WritableStream", ctor.into());
    }

    // TransformStream
    if get_prop(scope, global, "TransformStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_ts_ctor, "TransformStream", 0, slot_v);
        set_prop(scope, global, "TransformStream", ctor.into());
    }

    super::streams_qs_d1k::install_ws_writer(scope, global, slot_v);
}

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
    let is_byte =
        get_prop(scope, args.this(), "_isByteCtrl").is_some_and(|v| v.boolean_value(scope));
    rv.set(v8::Integer::new(scope, if is_byte { 0 } else { 1 }).into());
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

pub(crate) unsafe extern "C" fn cb_rs_reader_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
    if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
        wm_set(scope, wm_aux, args.this().into(), stream.into());
    }
    rv.set(args.this().into());
}

pub(crate) unsafe extern "C" fn cb_rs_reader_closed(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        return;
    };
    if let Some(p) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 0))
    {
        rv.set(p);
        return;
    }
    init_reader_closed_resolver(scope, global, rec);
    if let Some(p) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 0))
    {
        rv.set(p);
    }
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
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        if matches!(kind, 0 | 2) {
            let msg = super::blob_form_d1e::v8_str(
                scope,
                "ReadableStreamDefaultReader is not locked to a stream",
            );
            let err = v8::Exception::type_error(scope, msg);
            if let Some(p) = p_reject_native(scope, err) {
                rv.set(p.into());
            }
        }
        return;
    };
    match kind {
        0 => {
            let tv = v8::Boolean::new(scope, true);
            rec.set_index(scope, 10, tv.into());
            let is_byob =
                get_prop(scope, args.this(), "_isByob").is_some_and(|v| v.boolean_value(scope));
            if is_byob {
                if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(args.get(0)) {
                    let off = view.byte_offset();
                    let cap = view.byte_length();
                    let new_ab = view.buffer(scope).and_then(|ab| {
                        call_method(scope, ab.into(), "transfer", &[])
                            .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
                    });
                    if let Some(ab_out) = new_ab {
                        if let Some(q) = rec
                            .get_index(scope, 1)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            if q.length() > 0 {
                                let mut taken: Vec<u8> = Vec::with_capacity(cap.min(65_536));
                                let mut prev_qlen = u32::MAX;
                                while taken.len() < cap && q.length() > 0 {
                                    let qlen = q.length();
                                    if qlen >= prev_qlen || scope.is_execution_terminating() {
                                        break;
                                    }
                                    prev_qlen = qlen;
                                    let Some(head) = call_method(scope, q.into(), "shift", &[])
                                    else {
                                        break;
                                    };
                                    if let Some(qs) = rec
                                        .get_index(scope, 14)
                                        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
                                    {
                                        let _ = call_method(scope, qs.into(), "shift", &[]);
                                    }
                                    let chunk_bytes = if let Ok(abv) =
                                        Local::<v8::ArrayBufferView>::try_from(head)
                                    {
                                        let mut tmp = vec![0u8; abv.byte_length()];
                                        abv.copy_contents(&mut tmp);
                                        tmp
                                    } else {
                                        Vec::new()
                                    };
                                    let need = cap - taken.len();
                                    if chunk_bytes.len() <= need {
                                        taken.extend_from_slice(&chunk_bytes);
                                    } else {
                                        taken.extend_from_slice(&chunk_bytes[..need]);
                                        let rem = &chunk_bytes[need..];
                                        let rem_ab = v8::ArrayBuffer::new(scope, rem.len());
                                        let bs = rem_ab.get_backing_store();
                                        for (i, &b) in rem.iter().enumerate() {
                                            bs[i].set(b);
                                        }
                                        if let Some(rem_u8) =
                                            v8::Uint8Array::new(scope, rem_ab, 0, rem.len())
                                        {
                                            let _ = call_method(
                                                scope,
                                                q.into(),
                                                "unshift",
                                                &[rem_u8.into()],
                                            );
                                            if let Some(qs) = rec
                                                .get_index(scope, 14)
                                                .and_then(|x| Local::<v8::Array>::try_from(x).ok())
                                            {
                                                let rsz = v8::Number::new(scope, rem.len() as f64);
                                                let _ = call_method(
                                                    scope,
                                                    qs.into(),
                                                    "unshift",
                                                    &[rsz.into()],
                                                );
                                            }
                                        }
                                    }
                                }
                                if q.length() == 0 {
                                    let zv = v8::Number::new(scope, 0.0);
                                    rec.set_index(scope, 15, zv.into());
                                }
                                let bs = ab_out.get_backing_store();
                                for (i, &b) in taken.iter().enumerate() {
                                    if off + i < bs.len() {
                                        bs[off + i].set(b);
                                    }
                                }
                                if let Some(out_u8) =
                                    v8::Uint8Array::new(scope, ab_out, off, taken.len())
                                {
                                    let obj = mk_iter_res(scope, out_u8.into(), false);
                                    if let Some(p) = p_to_promise(scope, Some(obj.into())) {
                                        rv.set(p.into());
                                    }
                                    if q.length() == 0
                                        && rec
                                            .get_index(scope, 17)
                                            .is_some_and(|x| x.boolean_value(scope))
                                    {
                                        rs_finalize_close(scope, rec);
                                    } else {
                                        rs_pull_if_needed(scope, global, rec);
                                    }
                                    return;
                                }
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
                                if let Some(p) = p_reject_native(scope, err) {
                                    rv.set(p.into());
                                }
                                return;
                            }
                            let zero_v: Local<v8::Value> =
                                v8::Uint8Array::new(scope, ab_out, off, 0)
                                    .map(Into::into)
                                    .unwrap_or_else(|| v8::undefined(scope).into());
                            let obj = mk_iter_res(scope, zero_v, true);
                            if let Some(p) = p_to_promise(scope, Some(obj.into())) {
                                rv.set(p.into());
                            }
                            return;
                        }
                    }
                }
            }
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
                        let next_tot = (cur_tot - sz).max(0.0);
                        let nt_v = v8::Number::new(scope, next_tot);
                        rec.set_index(scope, 15, nt_v.into());
                    }
                    let obj = mk_iter_res(scope, v, false);
                    if let Some(p) = p_to_promise(scope, Some(obj.into())) {
                        rv.set(p.into());
                    }
                    if q.length() == 0
                        && rec
                            .get_index(scope, 17)
                            .is_some_and(|x| x.boolean_value(scope))
                    {
                        rs_finalize_close(scope, rec);
                    } else {
                        rs_pull_if_needed(scope, global, rec);
                    }
                    return;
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
                    if let Some(p) = p_reject_native(scope, err) {
                        rv.set(p.into());
                    }
                    return;
                }
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let obj = mk_iter_res(scope, undef, true);
                if let Some(p) = p_to_promise(scope, Some(obj.into())) {
                    rv.set(p.into());
                }
                return;
            }
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let c4 = v8::Array::new(scope, 2);
                let k4 = v8::Integer::new(scope, 4);
                c4.set_index(scope, 0, k4.into());
                c4.set_index(scope, 1, rec.into());
                let exec = mk_fn(scope, cb_stream_runtime_cb, "", 2, c4.into());
                if let Some(p) = pctor.new_instance(scope, &[exec.into()]) {
                    rv.set(p.into());
                }
            }
            rs_pull_if_needed(scope, global, rec);
        }
        1 => {
            rs_reader_release_lock(scope, global, slot, args.this(), rec);
        }
        2 => {
            if let Some(p) = rs_cancel_impl(scope, global, rec, args.get(0)) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

pub(crate) fn rs_reader_read_default<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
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
            let obj = mk_iter_res(scope, v, false);
            let out = p_to_promise(scope, Some(obj.into())).map(Into::into);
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
            return p_reject_native(scope, err).map(Into::into);
        }
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let obj = mk_iter_res(scope, undef, true);
        return p_to_promise(scope, Some(obj.into())).map(Into::into);
    }
    let out = get_prop(scope, global, "Promise")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|pctor| {
            let c4 = v8::Array::new(scope, 2);
            let k4 = v8::Integer::new(scope, 4);
            c4.set_index(scope, 0, k4.into());
            c4.set_index(scope, 1, rec.into());
            let exec = mk_fn(scope, cb_stream_runtime_cb, "", 2, c4.into());
            pctor.new_instance(scope, &[exec.into()]).map(Into::into)
        });
    rs_pull_if_needed(scope, global, rec);
    out
}

pub(crate) fn rs_reader_release_lock(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    reader: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if let Some(pending) = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if pending.length() > 0 {
            let fresh = v8::Array::new(scope, 0);
            rec.set_index(scope, 6, fresh.into());
            let msg =
                super::blob_form_d1e::v8_str(scope, "Reader was released before read settled");
            let err = v8::Exception::type_error(scope, msg);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            for i in 0..pending.length() {
                if let Some(rej) = pending
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|w| w.get_index(scope, 1))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = rej.call(scope, undef, &[err]);
                }
            }
        }
    }
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 4, fv.into());
    if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
        let _ = call_method(scope, wm_aux, "delete", &[reader.into()]);
    }
}
