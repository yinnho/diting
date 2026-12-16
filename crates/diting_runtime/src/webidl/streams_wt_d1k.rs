//! Phase D1k (split): Native `WritableStream`, `WritableStreamDefaultController`,
//! `TransformStreamDefaultController`, and `TransformStream` installation.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{make_native_fn, wm_get, wm_set};
use super::streams_d1k::{cb_stream_runtime_cb, illegal_ctor_throw, st_wm};
use super::streams_qs_d1k::{
    compute_chunk_size, convert_queuing_strategy_idl, extract_high_water_mark, null_proto_obj,
    p_reject_native, p_resolve_then2, p_then2, p_to_promise,
};
use super::streams_ts_d1k::{
    cb_ts_ctor, mk_resolver_box, settle_any_box_err, settle_any_box_ok, ws_state, WS_CLOSED,
    WS_ERRORED, WS_ERRORING, WS_WRITABLE,
};

// `ws_rec` Array layout (len 24):
//  0: sink (Object)
//  1: locked (bool)
//  2: controller (Object)
//  3: inFlightFlag (true while in-flight, else null)
//  4: storedError (Value)
//  5: abortController (AbortController or null)
//  6: hwm (f64)
//  7: sizeFn (Function or null)
//  8: queueTotal (f64)
//  9: readyBox ([prom, resolver] or null)
// 10: backpressure (bool)
// 11: closed (bool)
// 12: errored (bool)
// 13: closedBox ([prom, resolver] or null)
// 14: activeWriter (Object or null)
// 15: closeRequested (bool)
// 16: state (i32: WS_WRITABLE=0, WS_CLOSED=1, WS_ERRORING=2, WS_ERRORED=3)
// 17: cachedWriteFn (Function or null)
// 18: cachedCloseFn (Function or null)
// 19: cachedAbortFn (Function or null)
// 20: pendingAbortRequest ([pbox, reason, wasAlreadyErroring] or null)
// 21: inFlightKind (i32: 0=idle, 1=start, 2=write, 3=close)
// 22: writeQueue (Array of [is_close, chunk, chunk_sz, op_box])
// 23: inFlightOp ([is_close, chunk_sz, op_box] or null)

pub(crate) fn ws_desired_size_raw(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
) -> Option<f64> {
    match ws_state(scope, ws_rec) {
        WS_ERRORING | WS_ERRORED => None,
        WS_CLOSED => Some(0.0),
        _ => {
            let hwm = ws_rec
                .get_index(scope, 6)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let qtot = ws_rec
                .get_index(scope, 8)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            Some(hwm - qtot)
        }
    }
}

fn box_is_pending(scope: &mut v8::PinScope<'_, '_>, b: Local<'_, v8::Array>) -> bool {
    b.get_index(scope, 0)
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        .is_some_and(|p| p.state() == v8::PromiseState::Pending)
}

fn ws_ensure_ready_rejected(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    let has_writer = ws_rec
        .get_index(scope, 14)
        .is_some_and(|v| !v.is_null_or_undefined());
    if !has_writer {
        return;
    }
    if let Some(rbox) = ws_rec
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if box_is_pending(scope, rbox) {
            settle_any_box_err(scope, rbox, err, true);
            return;
        }
    }
    if let Some(rbox) = mk_resolver_box(scope) {
        settle_any_box_err(scope, rbox, err, true);
        ws_rec.set_index(scope, 9, rbox.into());
    }
}

fn ws_set_backpressure(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
    new_bp: bool,
) {
    let old_bp = ws_rec
        .get_index(scope, 10)
        .is_some_and(|v| v.boolean_value(scope));
    if new_bp == old_bp {
        return;
    }
    ws_rec.set_index(scope, 10, v8::Boolean::new(scope, new_bp).into());
    let has_writer = ws_rec
        .get_index(scope, 14)
        .is_some_and(|v| !v.is_null_or_undefined());
    if !has_writer {
        return;
    }
    if new_bp {
        if let Some(rbox) = mk_resolver_box(scope) {
            ws_rec.set_index(scope, 9, rbox.into());
        }
    } else if let Some(rbox) = ws_rec
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        settle_any_box_ok(scope, rbox, None);
    }
}

fn ws_reject_close_and_closed(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
    queued_close: Option<Local<'_, v8::Array>>,
) {
    let stored = ws_rec
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(cl_box) = queued_close {
        settle_any_box_err(scope, cl_box, stored, true);
    }
    if let Some(cbox) = ws_rec
        .get_index(scope, 13)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        settle_any_box_err(scope, cbox, stored, true);
    }
}

pub(crate) fn ws_start_erroring(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    if ws_state(scope, ws_rec) != WS_WRITABLE {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    ws_rec.set_index(scope, 4, err);
    ws_rec.set_index(scope, 12, tv.into());
    ws_rec.set_index(scope, 16, v8::Integer::new(scope, WS_ERRORING).into());
    ws_ensure_ready_rejected(scope, ws_rec, err);
    let in_flight = ws_rec
        .get_index(scope, 21)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if in_flight == 0 {
        ws_finish_erroring(scope, ws_rec);
    }
}

pub(crate) fn ws_finish_erroring(scope: &mut v8::PinScope<'_, '_>, ws_rec: Local<'_, v8::Array>) {
    if ws_state(scope, ws_rec) != WS_ERRORING {
        return;
    }
    let stored = ws_rec
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let tv = v8::Boolean::new(scope, true);
    let nv = v8::null(scope);
    ws_rec.set_index(scope, 12, tv.into());
    ws_rec.set_index(scope, 16, v8::Integer::new(scope, WS_ERRORED).into());
    ws_rec.set_index(scope, 8, v8::Number::new(scope, 0.0).into());

    // Drain writeQueue: reject all queued write ops immediately; save queued close op if any.
    let mut queued_close: Option<Local<v8::Array>> = None;
    if let Some(wq) = ws_rec
        .get_index(scope, 22)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let fresh = v8::Array::new(scope, 0);
        ws_rec.set_index(scope, 22, fresh.into());
        for i in 0..wq.length() {
            if let Some(entry) = wq
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let is_cl = entry
                    .get_index(scope, 0)
                    .is_some_and(|v| v.boolean_value(scope));
                if let Some(op_box) = entry
                    .get_index(scope, 3)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    if is_cl {
                        queued_close = Some(op_box);
                    } else {
                        settle_any_box_err(scope, op_box, stored, true);
                    }
                }
            }
        }
    }

    let pending_abort = ws_rec
        .get_index(scope, 20)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let Some(ab_req) = pending_abort else {
        ws_reject_close_and_closed(scope, ws_rec, queued_close);
        return;
    };
    ws_rec.set_index(scope, 20, nv.into());
    let pbox = ab_req
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let reason = ab_req
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let was_already_erroring = ab_req
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    if was_already_erroring {
        if let Some(pb) = pbox {
            settle_any_box_err(scope, pb, stored, true);
        }
        ws_reject_close_and_closed(scope, ws_rec, queued_close);
        return;
    }

    // Invoke underlying sink.abort(reason).
    let cached_abort = ws_rec
        .get_index(scope, 19)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let mut ret_v: Option<Local<v8::Value>> = None;
    let mut caught_err: Option<Local<v8::Value>> = None;
    if let Some(sink) = ws_rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let afn = cached_abort.or_else(|| {
            get_prop(scope, sink, "abort").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        });
        if let Some(f) = afn {
            v8::tc_scope!(let tc, scope);
            ret_v = f.call(tc, sink.into(), &[reason]);
            if tc.has_caught() {
                caught_err = tc.exception();
                tc.reset();
            }
        }
    }
    let ab_prom: Option<Local<v8::Value>> = if let Some(e) = caught_err {
        p_reject_native(scope, e).map(Into::into)
    } else {
        ret_v
    };
    let ok_c = v8::Array::new(scope, 5);
    ok_c.set_index(scope, 0, v8::Integer::new(scope, 13).into());
    ok_c.set_index(scope, 1, ws_rec.into());
    ok_c.set_index(scope, 2, v8::Integer::new(scope, 18).into());
    if let Some(pb) = pbox {
        ok_c.set_index(scope, 3, pb.into());
    }
    if let Some(clb) = queued_close {
        ok_c.set_index(scope, 4, clb.into());
    }
    let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, ok_c.into());

    let er_c = v8::Array::new(scope, 5);
    er_c.set_index(scope, 0, v8::Integer::new(scope, 13).into());
    er_c.set_index(scope, 1, ws_rec.into());
    er_c.set_index(scope, 2, v8::Integer::new(scope, 19).into());
    if let Some(pb) = pbox {
        er_c.set_index(scope, 3, pb.into());
    }
    if let Some(clb) = queued_close {
        er_c.set_index(scope, 4, clb.into());
    }
    let er_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, er_c.into());
    if let Some(p) = p_then2(scope, ab_prom, ok_f, er_f) {
        p.mark_as_handled();
    }
}

fn ws_deal_with_rejection(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    if ws_state(scope, ws_rec) == WS_WRITABLE {
        ws_start_erroring(scope, ws_rec, err);
    } else {
        ws_finish_erroring(scope, ws_rec);
    }
}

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
        if reason.is_undefined() {
            let _ = call_method(tc, ac, "abort", &[]);
        } else {
            let _ = call_method(tc, ac, "abort", &[reason]);
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub(crate) fn ws_abort_internal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ws_rec: Local<'_, v8::Array>,
    reason: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let st = ws_state(scope, ws_rec);
    if st == WS_CLOSED || st == WS_ERRORED {
        return p_to_promise(scope, None).map(Into::into);
    }
    ws_fire_abort_signal(scope, ws_rec, reason);
    let st = ws_state(scope, ws_rec);
    if st == WS_CLOSED || st == WS_ERRORED {
        return p_to_promise(scope, None).map(Into::into);
    }
    if let Some(existing) = ws_rec
        .get_index(scope, 20)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|pb| pb.get_index(scope, 0))
    {
        return Some(existing);
    }
    let was_already_erroring = st == WS_ERRORING;
    let pbox = mk_resolver_box(scope)?;
    let ab_req = v8::Array::new(scope, 3);
    ab_req.set_index(scope, 0, pbox.into());
    ab_req.set_index(scope, 1, reason);
    ab_req.set_index(
        scope,
        2,
        v8::Boolean::new(scope, was_already_erroring).into(),
    );
    ws_rec.set_index(scope, 20, ab_req.into());
    if !was_already_erroring {
        ws_start_erroring(scope, ws_rec, reason);
    }
    pbox.get_index(scope, 0)
}

fn ws_dec_queue(scope: &mut v8::PinScope<'_, '_>, ws_rec: Local<'_, v8::Array>, chunk_sz: f64) {
    if chunk_sz >= 0.0 {
        let cur = ws_rec
            .get_index(scope, 8)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let next = (cur - chunk_sz).max(0.0);
        ws_rec.set_index(scope, 8, v8::Number::new(scope, next).into());
    }
}

/// Returns true if the `WritableStream` owning `ws_ctrl` has an in-flight write
/// or any queued write operation (excluding close requests).
pub(crate) fn ws_ctrl_has_queued_writes(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ws_ctrl: Local<'_, v8::Object>,
) -> bool {
    let pk_s = v8_str(scope, "diting:ws_ctrl_rec");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(ws_rec) = ws_ctrl
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return false;
    };
    if ws_rec
        .get_index(scope, 21)
        .and_then(|v| v.int32_value(scope))
        == Some(2)
    {
        return true;
    }
    ws_rec
        .get_index(scope, 22)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|wq| {
            (0..wq.length()).any(|i| {
                wq.get_index(scope, i)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .is_some_and(|e| {
                        !e.get_index(scope, 0)
                            .is_some_and(|v| v.boolean_value(scope))
                    })
            })
        })
}

fn ws_advance_queue_if_needed(scope: &mut v8::PinScope<'_, '_>, ws_rec: Local<'_, v8::Array>) {
    let in_flight = ws_rec
        .get_index(scope, 21)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if in_flight != 0 {
        return;
    }
    let st = ws_state(scope, ws_rec);
    if st == WS_ERRORING {
        ws_finish_erroring(scope, ws_rec);
        return;
    }
    if st != WS_WRITABLE {
        return;
    }
    let Some(wq) = ws_rec
        .get_index(scope, 22)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if wq.length() == 0 {
        return;
    }
    let Some(entry) = call_method(scope, wq.into(), "shift", &[])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_close = entry
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope));
    let chunk = entry
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let chunk_sz = entry
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let op_box = entry
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::null(scope).into());

    let kind_val = if is_close { 3 } else { 2 };
    ws_rec.set_index(scope, 21, v8::Integer::new(scope, kind_val).into());
    ws_rec.set_index(scope, 3, v8::Boolean::new(scope, true).into());
    let if_op = v8::Array::new(scope, 3);
    if_op.set_index(scope, 0, v8::Boolean::new(scope, is_close).into());
    if_op.set_index(scope, 1, v8::Number::new(scope, chunk_sz).into());
    if_op.set_index(scope, 2, op_box);
    ws_rec.set_index(scope, 23, if_op.into());

    let mut ret_v: Option<Local<v8::Value>> = None;
    let mut caught_err: Option<Local<v8::Value>> = None;
    let cached_fn = ws_rec
        .get_index(scope, if is_close { 18 } else { 17 })
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let Some(sink) = ws_rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let mname = if is_close { "close" } else { "write" };
        let mfn = cached_fn.or_else(|| {
            get_prop(scope, sink, mname).and_then(|v| Local::<v8::Function>::try_from(v).ok())
        });
        if let Some(f) = mfn {
            let ctrl = ws_rec
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::undefined(scope).into());
            v8::tc_scope!(let tc, scope);
            ret_v = if is_close {
                f.call(tc, sink.into(), &[])
            } else {
                f.call(tc, sink.into(), &[chunk, ctrl])
            };
            if tc.has_caught() {
                caught_err = tc.exception();
                tc.reset();
            }
        }
    }
    let is_native_sync = !is_close
        && caught_err.is_none()
        && ret_v.is_none_or(|v| v.is_undefined())
        && ws_rec
            .get_index(scope, 24)
            .is_some_and(|v| v.boolean_value(scope));
    if is_native_sync {
        ws_rec.set_index(scope, 23, v8::null(scope).into());
        ws_rec.set_index(scope, 21, v8::Integer::new(scope, 0).into());
        ws_rec.set_index(scope, 3, v8::null(scope).into());
        if let Ok(ob) = Local::<v8::Array>::try_from(op_box) {
            settle_any_box_ok(scope, ob, None);
        }
        ws_dec_queue(scope, ws_rec, chunk_sz);
        let st = ws_state(scope, ws_rec);
        if st == WS_ERRORING {
            ws_finish_erroring(scope, ws_rec);
        } else if st == WS_WRITABLE
            && !ws_rec
                .get_index(scope, 15)
                .is_some_and(|v| v.boolean_value(scope))
        {
            let hwm = ws_rec
                .get_index(scope, 6)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            let qtot = ws_rec
                .get_index(scope, 8)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            ws_set_backpressure(scope, ws_rec, (hwm - qtot) <= 0.0);
        }
        return;
    }
    let op_prom: Option<Local<v8::Value>> = if let Some(e) = caught_err {
        p_reject_native(scope, e).map(Into::into)
    } else {
        ret_v
    };
    let ok_c = v8::Array::new(scope, 3);
    ok_c.set_index(scope, 0, v8::Integer::new(scope, 13).into());
    ok_c.set_index(scope, 1, ws_rec.into());
    ok_c.set_index(scope, 2, v8::Integer::new(scope, 16).into());
    let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, ok_c.into());

    let er_c = v8::Array::new(scope, 3);
    er_c.set_index(scope, 0, v8::Integer::new(scope, 13).into());
    er_c.set_index(scope, 1, ws_rec.into());
    er_c.set_index(scope, 2, v8::Integer::new(scope, 17).into());
    let er_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, er_c.into());
    if let Some(p) = p_then2(scope, op_prom, ok_f, er_f) {
        p.mark_as_handled();
    }
}

fn enqueue_ws_op_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ws_rec: Local<'_, v8::Array>,
    is_close: bool,
    chunk: Local<'s, v8::Value>,
    writer_opt: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Value>> {
    if is_close {
        let st = ws_state(scope, ws_rec);
        let close_req = ws_rec
            .get_index(scope, 15)
            .is_some_and(|v| v.boolean_value(scope));
        if st == WS_CLOSED || st == WS_ERRORED || close_req {
            let msg = v8_str(
                scope,
                "Cannot close a closing, closed, or errored WritableStream",
            );
            return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
        }
        ws_rec.set_index(scope, 15, v8::Boolean::new(scope, true).into());
        if st == WS_WRITABLE
            && ws_rec
                .get_index(scope, 10)
                .is_some_and(|v| v.boolean_value(scope))
        {
            ws_set_backpressure(scope, ws_rec, false);
        }
        let op_box = mk_resolver_box(scope)?;
        if let Some(wq) = ws_rec
            .get_index(scope, 22)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let entry = v8::Array::new(scope, 4);
            entry.set_index(scope, 0, v8::Boolean::new(scope, true).into());
            entry.set_index(scope, 1, v8::undefined(scope).into());
            entry.set_index(scope, 2, v8::Number::new(scope, -1.0).into());
            entry.set_index(scope, 3, op_box.into());
            let idx = wq.length();
            wq.set_index(scope, idx, entry.into());
        }
        ws_advance_queue_if_needed(scope, ws_rec);
        return op_box.get_index(scope, 0);
    }

    // Write path: run strategy.size() first, then re-check writer release & stream state.
    let sfn = ws_rec
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let chunk_sz = match compute_chunk_size(scope, sfn, chunk) {
        Ok(sz) => sz,
        Err(e) => {
            ws_start_erroring(scope, ws_rec, e);
            return p_reject_native(scope, e).map(Into::into);
        }
    };
    if let Some(w) = writer_opt {
        let still_active = ws_rec
            .get_index(scope, 14)
            .is_some_and(|a| a.strict_equals(w.into()));
        if !still_active {
            let msg = v8_str(
                scope,
                "Cannot write to a released WritableStreamDefaultWriter",
            );
            return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
        }
    }
    let st = ws_state(scope, ws_rec);
    if st == WS_ERRORED || st == WS_ERRORING {
        let err = ws_rec
            .get_index(scope, 4)
            .unwrap_or_else(|| v8::undefined(scope).into());
        return p_reject_native(scope, err).map(Into::into);
    }
    if st == WS_CLOSED
        || ws_rec
            .get_index(scope, 15)
            .is_some_and(|v| v.boolean_value(scope))
    {
        let msg = v8_str(scope, "Cannot write to a closing or closed WritableStream");
        return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
    }

    let op_box = mk_resolver_box(scope)?;
    let cur = ws_rec
        .get_index(scope, 8)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let next_tot = cur + chunk_sz;
    ws_rec.set_index(scope, 8, v8::Number::new(scope, next_tot).into());
    if let Some(wq) = ws_rec
        .get_index(scope, 22)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let entry = v8::Array::new(scope, 4);
        entry.set_index(scope, 0, v8::Boolean::new(scope, false).into());
        entry.set_index(scope, 1, chunk);
        entry.set_index(scope, 2, v8::Number::new(scope, chunk_sz).into());
        entry.set_index(scope, 3, op_box.into());
        let idx = wq.length();
        wq.set_index(scope, idx, entry.into());
    }
    if !ws_rec
        .get_index(scope, 15)
        .is_some_and(|v| v.boolean_value(scope))
        && ws_state(scope, ws_rec) == WS_WRITABLE
    {
        let hwm = ws_rec
            .get_index(scope, 6)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(1.0);
        ws_set_backpressure(scope, ws_rec, (hwm - next_tot) <= 0.0);
    }
    ws_advance_queue_if_needed(scope, ws_rec);
    op_box.get_index(scope, 0)
}

pub(crate) fn enqueue_ws_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ws_rec: Local<'_, v8::Array>,
    is_close: bool,
    chunk: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    enqueue_ws_op_inner(scope, ws_rec, is_close, chunk, None)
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
            let w_opt = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            enqueue_ws_op_inner(scope, ws_rec, mkind == 1, args.get(0), w_opt)
        }
        2 => {
            if ws_writer_is_released(scope, ws_rec, ctx).is_some() {
                let msg = v8_str(scope, "Cannot abort a released WritableStreamDefaultWriter");
                let err = v8::Exception::type_error(scope, msg);
                return p_reject_native(scope, err).map(Into::into);
            }
            ws_abort_internal(scope, global, ws_rec, args.get(0))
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
            let ready_p: Option<Local<v8::Value>> = if let Some(rbox) = ws_rec
                .get_index(scope, 9)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .filter(|b| box_is_pending(scope, *b))
            {
                settle_any_box_err(scope, rbox, rel_err, true);
                rbox.get_index(scope, 0)
            } else {
                p_reject_native(scope, rel_err).map(|p| {
                    p.mark_as_handled();
                    p.into()
                })
            };
            ws_rec.set_index(scope, 9, nv.into());
            let closed_p: Option<Local<v8::Value>> = if let Some(cbox) = ws_rec
                .get_index(scope, 13)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .filter(|b| box_is_pending(scope, *b))
            {
                settle_any_box_err(scope, cbox, rel_err, true);
                cbox.get_index(scope, 0)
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
            match ws_desired_size_raw(scope, ws_rec) {
                None => Some(v8::null(scope).into()),
                Some(d) => Some(v8::Number::new(scope, d).into()),
            }
        }
        // 14: sink.start() fulfilled
        14 => {
            ws_rec.set_index(scope, 21, v8::Integer::new(scope, 0).into());
            ws_rec.set_index(scope, 3, v8::null(scope).into());
            ws_advance_queue_if_needed(scope, ws_rec);
            None
        }
        // 15: sink.start() rejected
        15 => {
            let e = args.get(0);
            ws_rec.set_index(scope, 21, v8::Integer::new(scope, 0).into());
            ws_rec.set_index(scope, 3, v8::null(scope).into());
            ws_deal_with_rejection(scope, ws_rec, e);
            None
        }
        // 16: in-flight write or close fulfilled
        16 => {
            let if_op = ws_rec
                .get_index(scope, 23)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            ws_rec.set_index(scope, 23, v8::null(scope).into());
            ws_rec.set_index(scope, 21, v8::Integer::new(scope, 0).into());
            ws_rec.set_index(scope, 3, v8::null(scope).into());
            let op = if_op?;
            let is_close = op
                .get_index(scope, 0)
                .is_some_and(|v| v.boolean_value(scope));
            let chunk_sz = op
                .get_index(scope, 1)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(-1.0);
            let op_box = op
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            if is_close {
                // WHATWG WritableStreamFinishInFlightClose:
                // close succeeds even if controller.error() or abort() arrived mid-close.
                if let Some(ob) = op_box {
                    settle_any_box_ok(scope, ob, None);
                }
                if let Some(ab_req) = ws_rec
                    .get_index(scope, 20)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    ws_rec.set_index(scope, 20, v8::null(scope).into());
                    if let Some(pb) = ab_req
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        settle_any_box_ok(scope, pb, None);
                    }
                }
                ws_rec.set_index(scope, 11, v8::Boolean::new(scope, true).into());
                ws_rec.set_index(scope, 12, v8::Boolean::new(scope, false).into());
                ws_rec.set_index(scope, 16, v8::Integer::new(scope, WS_CLOSED).into());
                if let Some(cbox) = ws_rec
                    .get_index(scope, 13)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    settle_any_box_ok(scope, cbox, None);
                }
            } else {
                // WHATWG WritableStreamFinishInFlightWrite:
                // resolve writePromise BEFORE updating backpressure (writer.ready).
                if let Some(ob) = op_box {
                    settle_any_box_ok(scope, ob, None);
                }
                ws_dec_queue(scope, ws_rec, chunk_sz);
                let st = ws_state(scope, ws_rec);
                if st == WS_ERRORING {
                    ws_finish_erroring(scope, ws_rec);
                } else if st == WS_WRITABLE {
                    if !ws_rec
                        .get_index(scope, 15)
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        let hwm = ws_rec
                            .get_index(scope, 6)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(1.0);
                        let qtot = ws_rec
                            .get_index(scope, 8)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(0.0);
                        ws_set_backpressure(scope, ws_rec, (hwm - qtot) <= 0.0);
                    }
                    ws_advance_queue_if_needed(scope, ws_rec);
                }
            }
            None
        }
        // 17: in-flight write or close rejected
        17 => {
            let e = args.get(0);
            let if_op = ws_rec
                .get_index(scope, 23)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            ws_rec.set_index(scope, 23, v8::null(scope).into());
            ws_rec.set_index(scope, 21, v8::Integer::new(scope, 0).into());
            ws_rec.set_index(scope, 3, v8::null(scope).into());
            if let Some(op) = if_op {
                let is_close = op
                    .get_index(scope, 0)
                    .is_some_and(|v| v.boolean_value(scope));
                let chunk_sz = op
                    .get_index(scope, 1)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(-1.0);
                let op_box = op
                    .get_index(scope, 2)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok());
                if is_close {
                    if let Some(ob) = op_box {
                        settle_any_box_err(scope, ob, e, true);
                    }
                    if let Some(ab_req) = ws_rec
                        .get_index(scope, 20)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        ws_rec.set_index(scope, 20, v8::null(scope).into());
                        if let Some(pb) = ab_req
                            .get_index(scope, 0)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            settle_any_box_err(scope, pb, e, true);
                        }
                    }
                } else {
                    ws_dec_queue(scope, ws_rec, chunk_sz);
                    if let Some(ob) = op_box {
                        settle_any_box_err(scope, ob, e, true);
                    }
                }
            }
            ws_deal_with_rejection(scope, ws_rec, e);
            None
        }
        // 18: sink.abort() fulfilled
        18 => {
            if let Some(pb) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                settle_any_box_ok(scope, pb, None);
            }
            let qcl = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            ws_reject_close_and_closed(scope, ws_rec, qcl);
            None
        }
        // 19: sink.abort() rejected
        19 => {
            let r = args.get(0);
            if let Some(pb) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                settle_any_box_err(scope, pb, r, true);
            }
            let qcl = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            ws_reject_close_and_closed(scope, ws_rec, qcl);
            None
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
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    ws_start_erroring(scope, ws_rec, args.get(0));
}

pub(crate) unsafe extern "C" fn cb_ws_ctrl_signal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let pk_s = v8_str(scope, "diting:ws_ctrl_signal");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(sig) = args
        .this()
        .get_private(scope, pk)
        .filter(|v| !v.is_undefined())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(sig);
}

pub(crate) unsafe extern "C" fn cb_ts_ctrl_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let sub = args.data().int32_value(scope).unwrap_or(0);
    let pk_s = v8_str(scope, "diting:ts_ctrl_state");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(st) = args
        .this()
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let Some(rc_box) = st.get_index(scope, 0) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let tf = st
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 14).into());
    ctx.set_index(scope, 1, v8::Integer::new(scope, sub).into());
    ctx.set_index(scope, 2, rc_box);
    ctx.set_index(scope, 3, tf);
    let global = scope.get_current_context().global(scope);
    if let Some(res) = super::streams_ts_d1k::handle_ts_runtime_cb(scope, global, ctx, &args) {
        rv.set(res);
    }
}

pub(crate) unsafe extern "C" fn cb_ws_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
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
    let mut abort_fn: Option<Local<v8::Function>> = None;
    let mut close_fn: Option<Local<v8::Function>> = None;
    let mut start_fn: Option<Local<v8::Function>> = None;
    let mut write_fn: Option<Local<v8::Function>> = None;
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
                match mname {
                    "abort" => abort_fn = Some(f),
                    "close" => close_fn = Some(f),
                    "start" => start_fn = Some(f),
                    "write" => write_fn = Some(f),
                    _ => {}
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
    let is_native_sync_write = start_fn.is_none()
        && close_fn.is_none()
        && abort_fn.is_none()
        && size_opt.is_none()
        && hwm_opt.is_none()
        && write_fn.is_some_and(|wf| {
            wf.script_id() <= 0
                && wf.get_script_line_number().is_none()
                && wf.get_name(scope).to_rust_string_lossy(scope) == "write"
        });
    let rec = v8::Array::new(scope, 25);
    let fv = v8::Boolean::new(scope, false);
    let tv = v8::Boolean::new(scope, true);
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
    let init_bp = v8::Boolean::new(scope, hwm <= 0.0);
    let wq = v8::Array::new(scope, 0);
    rec.set_index(scope, 0, sink.into());
    rec.set_index(scope, 1, fv.into());
    rec.set_index(scope, 2, ctrl.into());
    rec.set_index(
        scope,
        3,
        if is_native_sync_write {
            nv.into()
        } else {
            tv.into()
        },
    );
    rec.set_index(scope, 4, undef.into());
    rec.set_index(scope, 5, ac_val);
    rec.set_index(scope, 6, hwm_v.into());
    rec.set_index(scope, 7, size_fn);
    rec.set_index(scope, 8, zero_v.into());
    rec.set_index(scope, 9, nv.into());
    rec.set_index(scope, 10, init_bp.into());
    rec.set_index(scope, 11, fv.into());
    rec.set_index(scope, 12, fv.into());
    rec.set_index(scope, 13, nv.into());
    rec.set_index(scope, 14, nv.into());
    rec.set_index(scope, 15, fv.into());
    rec.set_index(scope, 16, v8::Integer::new(scope, WS_WRITABLE).into());
    rec.set_index(
        scope,
        17,
        write_fn.map(Into::into).unwrap_or_else(|| nv.into()),
    );
    rec.set_index(
        scope,
        18,
        close_fn.map(Into::into).unwrap_or_else(|| nv.into()),
    );
    rec.set_index(
        scope,
        19,
        abort_fn.map(Into::into).unwrap_or_else(|| nv.into()),
    );
    rec.set_index(scope, 20, nv.into());
    rec.set_index(
        scope,
        21,
        v8::Integer::new(scope, if is_native_sync_write { 0 } else { 1 }).into(),
    );
    rec.set_index(scope, 22, wq.into());
    rec.set_index(scope, 23, nv.into());
    rec.set_index(
        scope,
        24,
        v8::Boolean::new(scope, is_native_sync_write).into(),
    );
    if let Some(wm_ctrl) = st_wm(scope, global, slot, 5) {
        wm_set(scope, wm_ctrl, ctrl.into(), rec.into());
    }
    {
        let pk_s = v8_str(scope, "diting:ws_ctrl_rec");
        let pk = v8::Private::for_api(scope, Some(pk_s));
        let _ = ctrl.set_private(scope, pk, rec.into());
    }
    if !is_native_sync_write {
        let start_ret = if let Some(sf) = start_fn {
            let Some(r) = sf.call(scope, sink.into(), &[ctrl.into()]) else {
                return;
            };
            Some(r)
        } else {
            None
        };
        let ok_c = v8::Array::new(scope, 3);
        ok_c.set_index(scope, 0, v8::Integer::new(scope, 13).into());
        ok_c.set_index(scope, 1, rec.into());
        ok_c.set_index(scope, 2, v8::Integer::new(scope, 14).into());
        let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, ok_c.into());

        let er_c = v8::Array::new(scope, 3);
        er_c.set_index(scope, 0, v8::Integer::new(scope, 13).into());
        er_c.set_index(scope, 1, rec.into());
        er_c.set_index(scope, 2, v8::Integer::new(scope, 15).into());
        let er_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, er_c.into());
        if let Some(p) = p_resolve_then2(scope, start_ret, ok_f, er_f) {
            p.mark_as_handled();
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
                throw_type_error(scope, "Illegal invocation");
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
                let msg = v8_str(scope, "Illegal invocation");
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject_native(scope, err) {
                    rv.set(p.into());
                }
                return;
            };
            if rec
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope))
            {
                let mname = if kind == 1 { "close" } else { "abort" };
                let msg = v8_str(
                    scope,
                    &format!(
                        "Failed to execute '{mname}' on 'WritableStream': Cannot {mname} a locked stream"
                    ),
                );
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject_native(scope, err) {
                    rv.set(p.into());
                }
                return;
            }
            if kind == 1 {
                let u = v8::undefined(scope);
                if let Some(np) = enqueue_ws_op_inner(scope, rec, true, u.into(), None) {
                    rv.set(np);
                }
            } else if let Some(p) = ws_abort_internal(scope, global, rec, args.get(0)) {
                rv.set(p);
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
        def_acc_data(scope, proto, "signal", cb_ws_ctrl_signal, None, None);
        set_prop(
            scope,
            global,
            "WritableStreamDefaultController",
            ctor.into(),
        );
        super::streams_qs_d1k::seal_ctor_proto(scope, global, ctor.into());
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // TransformStreamDefaultController prototype members
    {
        let proto = get_prop(scope, global, "TransformStreamDefaultController")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or_else(|| {
                let ctor = mk_ctor(
                    scope,
                    cb_ws_ctrl_ctor,
                    "TransformStreamDefaultController",
                    0,
                    undef,
                );
                let p = get_prop(scope, ctor.into(), "prototype")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap();
                super::streams_qs_d1k::seal_ctor_proto(scope, global, ctor.into());
                set_prop(
                    scope,
                    global,
                    "TransformStreamDefaultController",
                    ctor.into(),
                );
                let _ = call_global(scope, global, "_markNativeProto", &[p.into()]);
                p
            });
        let s8: Local<v8::Value> = v8::Integer::new(scope, 8).into();
        def_acc_data(
            scope,
            proto,
            "desiredSize",
            cb_ts_ctrl_member,
            None,
            Some(s8),
        );
        for (name, sub) in [("enqueue", 1), ("error", 3), ("terminate", 9)] {
            let sv: Local<v8::Value> = v8::Integer::new(scope, sub).into();
            let f = mk_fn(scope, cb_ts_ctrl_member, name, 0, sv);
            set_prop(scope, proto, name, f.into());
        }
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
        super::streams_qs_d1k::seal_ctor_proto(scope, global, ctor.into());
        set_prop(scope, global, "WritableStream", ctor.into());
    }

    // TransformStream
    if get_prop(scope, global, "TransformStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_ts_ctor, "TransformStream", 0, slot_v);
        super::streams_qs_d1k::seal_ctor_proto(scope, global, ctor.into());
        set_prop(scope, global, "TransformStream", ctor.into());
    }

    super::streams_qs_d1k::install_ws_writer(scope, global, slot_v);
}
