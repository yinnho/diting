//! Phase D1k (split): Native `TransformStream` constructor, backpressure,
//! and runtime callback dispatch.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::finalize_window::wm_get;
use super::streams_d1k::{cb_stream_runtime_cb, mk_iter_res, st_ctor, st_wm};
use super::streams_qs_d1k::{
    convert_queuing_strategy_idl, def_data_prop, extract_high_water_mark, mk_promise_box,
    null_proto_obj, p_reject_native, p_then1, p_then2, p_to_promise, settle_box_err, settle_box_ok,
};

pub(crate) fn rs_has_error(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Array>) -> bool {
    rec.get_index(scope, 18)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn rs_desired_size(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Array>,
) -> Option<f64> {
    if rs_has_error(scope, rec) {
        return None;
    }
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
        || rec
            .get_index(scope, 17)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return Some(0.0);
    }
    let hwm = rec
        .get_index(scope, 12)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0);
    let qtot = rec
        .get_index(scope, 15)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    Some(hwm - qtot)
}

pub(crate) fn rs_finalize_close(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Array>) {
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 2, tv.into());
    rec.set_index(scope, 17, tv.into());
    if let Some(pending) = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let fresh = v8::Array::new(scope, 0);
        rec.set_index(scope, 6, fresh.into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        for i in 0..pending.length() {
            if let Some(res) = pending
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|w| w.get_index(scope, 0))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let done_obj = mk_iter_res(scope, undef, true);
                let _ = res.call(scope, undef, &[done_obj.into()]);
            }
        }
    }
    if let Some(res) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 1))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = res.call(scope, undef, &[undef]);
    }
}

pub(crate) fn ctrl_error_impl(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Array>,
    err_in: Local<'_, v8::Value>,
) {
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 3, err_in);
    rec.set_index(scope, 18, tv.into());
    rec.set_index(scope, 2, tv.into());
    let empty_q = v8::Array::new(scope, 0);
    let empty_qs = v8::Array::new(scope, 0);
    let zero = v8::Number::new(scope, 0.0);
    rec.set_index(scope, 1, empty_q.into());
    rec.set_index(scope, 14, empty_qs.into());
    rec.set_index(scope, 15, zero.into());
    if let Some(pending) = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let fresh = v8::Array::new(scope, 0);
        rec.set_index(scope, 6, fresh.into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        for i in 0..pending.length() {
            if let Some(rej) = pending
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|w| w.get_index(scope, 1))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rej.call(scope, undef, &[err_in]);
            }
        }
    }
    if let Some(cbox) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        settle_box_err(scope, cbox, err_in, true);
    }
}

pub(crate) fn ctrl_close_impl(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Array>) {
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
        || rec
            .get_index(scope, 17)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 17, tv.into());
    let q_empty = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_none_or(|q| q.length() == 0);
    if q_empty {
        rs_finalize_close(scope, rec);
    }
}

pub(crate) fn init_reader_closed_resolver(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    let Some(cbox) = mk_promise_box(scope, global) else {
        return;
    };
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        if rs_has_error(scope, rec) {
            let err = rec
                .get_index(scope, 3)
                .unwrap_or_else(|| v8::undefined(scope).into());
            settle_box_err(scope, cbox, err, true);
        } else {
            settle_box_ok(scope, cbox, None);
        }
    }
    rec.set_index(scope, 8, cbox.into());
}

pub(crate) fn rs_cancel_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    reason: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if rs_has_error(scope, rec) {
        let err = rec
            .get_index(scope, 3)
            .unwrap_or_else(|| v8::undefined(scope).into());
        return p_reject_native(scope, err).map(Into::into);
    }
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return p_to_promise(scope, None).map(Into::into);
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 10, tv.into());
    let empty_q = v8::Array::new(scope, 0);
    let empty_qs = v8::Array::new(scope, 0);
    let zero = v8::Number::new(scope, 0.0);
    rec.set_index(scope, 1, empty_q.into());
    rec.set_index(scope, 14, empty_qs.into());
    rec.set_index(scope, 15, zero.into());
    rs_finalize_close(scope, rec);
    let cached_cancel = rec
        .get_index(scope, 20)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let Some(src) = rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let cancel_fn = cached_cancel.or_else(|| {
            get_prop(scope, src, "cancel").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        });
        if let Some(cfn) = cancel_fn {
            let outcome = {
                v8::tc_scope!(let tc, scope);
                let ret = cfn.call(tc, src.into(), &[reason]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(ret)
                }
            };
            match outcome {
                Err(Some(ex)) => return p_reject_native(scope, ex).map(Into::into),
                Err(None) => return p_to_promise(scope, None).map(Into::into),
                Ok(Some(ret)) => {
                    let nc = v8::Array::new(scope, 1);
                    let k0 = v8::Integer::new(scope, 0);
                    nc.set_index(scope, 0, k0.into());
                    let noop = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
                    return p_then1(scope, Some(ret), noop).map(Into::into);
                }
                Ok(None) => {}
            }
        }
    }
    p_to_promise(scope, None).map(Into::into)
}

pub(crate) fn ws_has_error(scope: &mut v8::PinScope<'_, '_>, ws_rec: Local<'_, v8::Array>) -> bool {
    ws_rec
        .get_index(scope, 12)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn ws_error_stream(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    if ws_has_error(scope, ws_rec)
        || ws_rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    ws_rec.set_index(scope, 4, err);
    ws_rec.set_index(scope, 12, tv.into());
    if let Some(rbox) = ws_rec
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        settle_box_err(scope, rbox, err, true);
    }
    if let Some(cbox) = ws_rec
        .get_index(scope, 13)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        settle_box_err(scope, cbox, err, true);
    }
}

pub(crate) fn ws_mark_closed(scope: &mut v8::PinScope<'_, '_>, ws_rec: Local<'_, v8::Array>) {
    if ws_has_error(scope, ws_rec)
        || ws_rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    ws_rec.set_index(scope, 11, tv.into());
    if let Some(cbox) = ws_rec
        .get_index(scope, 13)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        settle_box_ok(scope, cbox, None);
    }
    if let Some(rbox) = ws_rec
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let nv = v8::null(scope);
        ws_rec.set_index(scope, 9, nv.into());
        settle_box_ok(scope, rbox, None);
    }
}

pub(crate) fn ws_update_backpressure(
    scope: &mut v8::PinScope<'_, '_>,
    ws_rec: Local<'_, v8::Array>,
) {
    if ws_has_error(scope, ws_rec)
        || ws_rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let hwm = ws_rec
        .get_index(scope, 6)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0);
    let qtot = ws_rec
        .get_index(scope, 8)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if (hwm - qtot) > 0.0 {
        if let Some(rbox) = ws_rec
            .get_index(scope, 9)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let nv = v8::null(scope);
            ws_rec.set_index(scope, 9, nv.into());
            settle_box_ok(scope, rbox, None);
        }
    }
}

fn ts_get_ws_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rc_box: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Array>> {
    let slot = rc_box
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let writable = rc_box
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    st_wm(scope, global, slot, 2)
        .and_then(|wm| wm_get(scope, wm, writable.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(crate) fn ts_set_backpressure(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rc_box: Local<'_, v8::Array>,
    bp: bool,
) {
    if bp {
        let already = rc_box.get_index(scope, 3).is_some_and(|v| v.is_array());
        if !already {
            if let Some(bp_box) = mk_promise_box(scope, global) {
                rc_box.set_index(scope, 3, bp_box.into());
            }
        }
    } else if let Some(bp_box) = rc_box
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let nv = v8::null(scope);
        rc_box.set_index(scope, 3, nv.into());
        settle_box_ok(scope, bp_box, None);
    }
}

fn ts_reject_backpressure(
    scope: &mut v8::PinScope<'_, '_>,
    rc_box: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) {
    if let Some(bp_box) = rc_box
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let nv = v8::null(scope);
        rc_box.set_index(scope, 3, nv.into());
        settle_box_err(scope, bp_box, err, true);
    }
}

fn ts_perform_transform<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rc_box: Local<'_, v8::Array>,
    tf: Option<Local<'_, v8::Object>>,
    ctrl: Local<'s, v8::Value>,
    chunk: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let get_rc = |sc: &mut v8::PinScope<'s, '_>| {
        rc_box
            .get_index(sc, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let mut tf_ret = None;
    let mut used_identity = false;
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(t) = tf {
            if get_prop(tc, t, "transform").is_some_and(|v| v.is_function()) {
                tf_ret = call_method(tc, t, "transform", &[chunk, ctrl]);
            } else if let Some(rc) = get_rc(tc) {
                used_identity = true;
                let _ = call_method(tc, rc, "enqueue", &[chunk]);
            }
        } else if let Some(rc) = get_rc(tc) {
            used_identity = true;
            let _ = call_method(tc, rc, "enqueue", &[chunk]);
        }
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some(e) = caught {
        if let Some(rc) = get_rc(scope) {
            let _ = call_method(scope, rc, "error", &[e]);
        }
        if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
            ws_error_stream(scope, ws_rec, e);
        }
        ts_reject_backpressure(scope, rc_box, e);
        scope.throw_exception(e);
        return None;
    }
    if used_identity {
        if let Some(rc) = get_rc(scope) {
            let ds = get_prop(scope, rc, "desiredSize")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(1.0);
            if ds <= 0.0 {
                ts_set_backpressure(scope, global, rc_box, true);
            }
        }
    }
    if let Some(ret) = tf_ret {
        let nc = v8::Array::new(scope, 1);
        let k0 = v8::Integer::new(scope, 0);
        nc.set_index(scope, 0, k0.into());
        let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
        let ec = v8::Array::new(scope, 3);
        let k14 = v8::Integer::new(scope, 14);
        let s6 = v8::Integer::new(scope, 6);
        ec.set_index(scope, 0, k14.into());
        ec.set_index(scope, 1, s6.into());
        ec.set_index(scope, 2, rc_box.into());
        let ef = mk_fn(scope, cb_stream_runtime_cb, "", 1, ec.into());
        return p_then2(scope, Some(ret), ok_f, ef).map(Into::into);
    }
    None
}

pub(crate) fn handle_ts_runtime_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Local<'s, v8::Value>> {
    let sub = ctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let rc_box = ctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    fn get_rc<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        rc_box: Local<'_, v8::Array>,
    ) -> Option<Local<'s, v8::Object>> {
        rc_box
            .get_index(sc, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    }
    match sub {
        // 0: start(c) { rc = c }
        0 => {
            rc_box.set_index(scope, 0, args.get(0));
            None
        }
        // 1: controller.enqueue(c2)
        1 => {
            if let Some(rc) = get_rc(scope, rc_box) {
                let caught = {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, rc, "enqueue", &[args.get(0)]);
                    if tc.has_caught() {
                        let ex = tc.exception();
                        tc.reset();
                        ex
                    } else {
                        None
                    }
                };
                if let Some(ex) = caught {
                    let slot = rc_box
                        .get_index(scope, 2)
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(-1);
                    let rs_errored = super::streams_d1k::rs_from_aux(scope, global, slot, rc)
                        .is_some_and(|(_, rec)| rs_has_error(scope, rec));
                    if rs_errored {
                        if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                            ws_error_stream(scope, ws_rec, ex);
                        }
                        ts_reject_backpressure(scope, rc_box, ex);
                    }
                    scope.throw_exception(ex);
                    return None;
                }
                let ds = get_prop(scope, rc, "desiredSize")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(1.0);
                if ds <= 0.0 {
                    ts_set_backpressure(scope, global, rc_box, true);
                }
            }
            None
        }
        // 2: controller.close() / internal flush-done close
        2 => {
            if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                if ws_has_error(scope, ws_rec) {
                    let err = ws_rec
                        .get_index(scope, 4)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    scope.throw_exception(err);
                    return None;
                }
            }
            let slot = rc_box
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if let Some(rc) = get_rc(scope, rc_box) {
                if let Some((_, rs_rec)) = super::streams_d1k::rs_from_aux(scope, global, slot, rc)
                {
                    ctrl_close_impl(scope, rs_rec);
                }
            }
            None
        }
        // 3: controller.error(e)
        3 => {
            let err = args.get(0);
            if let Some(rc) = get_rc(scope, rc_box) {
                let _ = call_method(scope, rc, "error", &[err]);
            }
            if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                ws_error_stream(scope, ws_rec, err);
            }
            ts_reject_backpressure(scope, rc_box, err);
            None
        }
        // 4: writable sink.write(chunk)
        4 => {
            let chunk = args.get(0);
            let tf = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let ctrl = ctx
                .get_index(scope, 4)
                .unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(bp_p) = rc_box
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 0))
            {
                let rc_c = v8::Array::new(scope, 6);
                let k14 = v8::Integer::new(scope, 14);
                let s11 = v8::Integer::new(scope, 11);
                rc_c.set_index(scope, 0, k14.into());
                rc_c.set_index(scope, 1, s11.into());
                rc_c.set_index(scope, 2, rc_box.into());
                if let Some(t) = tf {
                    rc_c.set_index(scope, 3, t.into());
                }
                rc_c.set_index(scope, 4, ctrl);
                rc_c.set_index(scope, 5, chunk);
                let res_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, rc_c.into());

                let er_c = v8::Array::new(scope, 3);
                let s12 = v8::Integer::new(scope, 12);
                er_c.set_index(scope, 0, k14.into());
                er_c.set_index(scope, 1, s12.into());
                er_c.set_index(scope, 2, rc_box.into());
                let er_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, er_c.into());
                return p_then2(scope, Some(bp_p), res_f, er_f).map(Into::into);
            }
            ts_perform_transform(scope, global, rc_box, tf, ctrl, chunk)
        }
        // 5: writable sink.close()
        5 => {
            let tf = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let ctrl = ctx
                .get_index(scope, 4)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let mut fl_ret = None;
            let mut had_flush = false;
            let caught = {
                v8::tc_scope!(let tc, scope);
                if let Some(t) = tf {
                    if get_prop(tc, t, "flush").is_some_and(|v| v.is_function()) {
                        had_flush = true;
                        fl_ret = call_method(tc, t, "flush", &[ctrl]);
                    }
                }
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    ex
                } else {
                    None
                }
            };
            if let Some(e) = caught {
                if let Some(rc) = get_rc(scope, rc_box) {
                    let _ = call_method(scope, rc, "error", &[e]);
                }
                if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                    ws_error_stream(scope, ws_rec, e);
                }
                scope.throw_exception(e);
                return None;
            }
            if had_flush {
                let ok_c = v8::Array::new(scope, 3);
                let k14 = v8::Integer::new(scope, 14);
                let s2 = v8::Integer::new(scope, 2);
                ok_c.set_index(scope, 0, k14.into());
                ok_c.set_index(scope, 1, s2.into());
                ok_c.set_index(scope, 2, rc_box.into());
                let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, ok_c.into());

                let er_c = v8::Array::new(scope, 3);
                let s6 = v8::Integer::new(scope, 6);
                er_c.set_index(scope, 0, k14.into());
                er_c.set_index(scope, 1, s6.into());
                er_c.set_index(scope, 2, rc_box.into());
                let er_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, er_c.into());

                if let Some(p2) = p_then2(scope, fl_ret, ok_f, er_f) {
                    return Some(p2.into());
                }
            }
            if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                if ws_has_error(scope, ws_rec) {
                    let err = ws_rec
                        .get_index(scope, 4)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    scope.throw_exception(err);
                    return None;
                }
            }
            let slot = rc_box
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if let Some(rc) = get_rc(scope, rc_box) {
                if let Some((_, rs_rec)) = super::streams_d1k::rs_from_aux(scope, global, slot, rc)
                {
                    ctrl_close_impl(scope, rs_rec);
                }
            }
            None
        }
        // 6: async transform/flush error -> error readable & writable & rethrow
        6 => {
            let e = args.get(0);
            if let Some(rc) = get_rc(scope, rc_box) {
                let _ = call_method(scope, rc, "error", &[e]);
            }
            if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                ws_error_stream(scope, ws_rec, e);
            }
            scope.throw_exception(e);
            None
        }
        // 7: readable pull() -> relieve writable backpressure
        7 => {
            ts_set_backpressure(scope, global, rc_box, false);
            None
        }
        // 8: controller.desiredSize getter -> delegate to rc.desiredSize
        8 => get_rc(scope, rc_box).and_then(|rc| get_prop(scope, rc, "desiredSize")),
        // 9: controller.terminate()
        9 => {
            let slot = rc_box
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if let Some(rc) = get_rc(scope, rc_box) {
                if let Some((_, rs_rec)) = super::streams_d1k::rs_from_aux(scope, global, slot, rc)
                {
                    ctrl_close_impl(scope, rs_rec);
                }
            }
            if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                let closing = ws_rec
                    .get_index(scope, 15)
                    .is_some_and(|v| v.boolean_value(scope));
                if !closing {
                    let msg = v8_str(scope, "TransformStream has been terminated");
                    let err = v8::Exception::type_error(scope, msg);
                    ws_error_stream(scope, ws_rec, err);
                    ts_reject_backpressure(scope, rc_box, err);
                }
            }
            None
        }
        // 10: readable.cancel(reason)
        10 => {
            let reason = args.get(0);
            let ws_rec_opt = ts_get_ws_rec(scope, global, rc_box);
            let closing_or_closed = ws_rec_opt.is_some_and(|wr| {
                wr.get_index(scope, 15)
                    .is_some_and(|v| v.boolean_value(scope))
                    || wr
                        .get_index(scope, 11)
                        .is_some_and(|v| v.boolean_value(scope))
            });
            if closing_or_closed {
                return None;
            }
            let tf = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let mut cancel_ret = None;
            let caught = {
                v8::tc_scope!(let tc, scope);
                if let Some(t) = tf {
                    if get_prop(tc, t, "cancel").is_some_and(|v| v.is_function()) {
                        cancel_ret = call_method(tc, t, "cancel", &[reason]);
                    }
                }
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    ex
                } else {
                    None
                }
            };
            if let Some(e) = caught {
                if let Some(ws_rec) = ws_rec_opt {
                    ws_error_stream(scope, ws_rec, e);
                }
                ts_reject_backpressure(scope, rc_box, e);
                scope.throw_exception(e);
                return None;
            }
            if let Some(ws_rec) = ws_rec_opt {
                ws_error_stream(scope, ws_rec, reason);
            }
            ts_reject_backpressure(scope, rc_box, reason);
            cancel_ret
        }
        // 11: resume delayed transform after backpressure relieved
        11 => {
            if let Some(ws_rec) = ts_get_ws_rec(scope, global, rc_box) {
                if ws_has_error(scope, ws_rec) {
                    let err = ws_rec
                        .get_index(scope, 4)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    scope.throw_exception(err);
                    return None;
                }
            }
            let tf = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let ctrl = ctx
                .get_index(scope, 4)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let chunk = ctx
                .get_index(scope, 5)
                .unwrap_or_else(|| v8::undefined(scope).into());
            ts_perform_transform(scope, global, rc_box, tf, ctrl, chunk)
        }
        // 12: backpressure rejected (terminate/error) -> rethrow
        12 => {
            scope.throw_exception(args.get(0));
            None
        }
        _ => None,
    }
}

pub(crate) unsafe extern "C" fn cb_ts_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let raw_tf = args.get(0);
    if !raw_tf.is_null_or_undefined() && !raw_tf.is_object() && !raw_tf.is_function() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'TransformStream': parameter 1 is not of type 'Object'.",
        );
        return;
    }
    let w_strat = args.get(1);
    if !w_strat.is_null_or_undefined() && !w_strat.is_object() && !w_strat.is_function() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'TransformStream': parameter 2 is not of type 'QueuingStrategy'.",
        );
        return;
    }
    let r_strat = args.get(2);
    if !r_strat.is_null_or_undefined() && !r_strat.is_object() && !r_strat.is_function() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'TransformStream': parameter 3 is not of type 'QueuingStrategy'.",
        );
        return;
    }
    let transformer =
        Local::<v8::Object>::try_from(raw_tf).unwrap_or_else(|_| v8::Object::new(scope));
    let rc_box = v8::Array::new(scope, 4);
    let nv = v8::null(scope);
    let slot_v = v8::Integer::new(scope, slot);
    rc_box.set_index(scope, 0, nv.into());
    rc_box.set_index(scope, 1, nv.into());
    rc_box.set_index(scope, 2, slot_v.into());
    rc_box.set_index(scope, 3, nv.into());

    fn mk_cb<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        rc_box: Local<'_, v8::Array>,
        transformer: Local<'_, v8::Object>,
        sub: i32,
        name: &str,
        len: i32,
        ctrl: Option<Local<'_, v8::Object>>,
    ) -> Local<'s, v8::Function> {
        let c = v8::Array::new(sc, 5);
        let k14 = v8::Integer::new(sc, 14);
        let sv = v8::Integer::new(sc, sub);
        c.set_index(sc, 0, k14.into());
        c.set_index(sc, 1, sv.into());
        c.set_index(sc, 2, rc_box.into());
        c.set_index(sc, 3, transformer.into());
        if let Some(co) = ctrl {
            c.set_index(sc, 4, co.into());
        }
        mk_fn(sc, cb_stream_runtime_cb, name, len, c.into())
    }

    let ctrl = v8::Object::new(scope);
    let c_enq = mk_cb(scope, rc_box, transformer, 1, "enqueue", 1, None);
    let c_cls = mk_cb(scope, rc_box, transformer, 2, "close", 0, None);
    let c_err = mk_cb(scope, rc_box, transformer, 3, "error", 1, None);
    let c_term = mk_cb(scope, rc_box, transformer, 9, "terminate", 0, None);
    def_data_prop(scope, ctrl, "enqueue", c_enq.into());
    def_data_prop(scope, ctrl, "close", c_cls.into());
    def_data_prop(scope, ctrl, "error", c_err.into());
    def_data_prop(scope, ctrl, "terminate", c_term.into());
    let ds_c = v8::Array::new(scope, 4);
    let k14 = v8::Integer::new(scope, 14);
    let s8 = v8::Integer::new(scope, 8);
    ds_c.set_index(scope, 0, k14.into());
    ds_c.set_index(scope, 1, s8.into());
    ds_c.set_index(scope, 2, rc_box.into());
    ds_c.set_index(scope, 3, transformer.into());
    def_acc_data(
        scope,
        ctrl,
        "desiredSize",
        cb_stream_runtime_cb,
        None,
        Some(ds_c.into()),
    );

    let rs_src = null_proto_obj(scope);
    let s_fn = mk_cb(scope, rc_box, transformer, 0, "start", 1, None);
    let p_fn = mk_cb(scope, rc_box, transformer, 7, "pull", 1, None);
    let cn_fn = mk_cb(scope, rc_box, transformer, 10, "cancel", 1, None);
    def_data_prop(scope, rs_src, "start", s_fn.into());
    def_data_prop(scope, rs_src, "pull", p_fn.into());
    def_data_prop(scope, rs_src, "cancel", cn_fn.into());

    let ws_sink = null_proto_obj(scope);
    let w_fn = mk_cb(scope, rc_box, transformer, 4, "write", 1, Some(ctrl));
    let cl_fn = mk_cb(scope, rc_box, transformer, 5, "close", 0, Some(ctrl));
    def_data_prop(scope, ws_sink, "write", w_fn.into());
    def_data_prop(scope, ws_sink, "close", cl_fn.into());

    let Some((w_hwm_opt, w_size_opt)) =
        convert_queuing_strategy_idl(scope, w_strat, "TransformStream", 2)
    else {
        return;
    };
    let Some((r_hwm_opt, r_size_opt)) =
        convert_queuing_strategy_idl(scope, r_strat, "TransformStream", 3)
    else {
        return;
    };
    let Some(w_hwm_val) = extract_high_water_mark(scope, w_hwm_opt, 1.0) else {
        return;
    };
    let Some(r_hwm_val) = extract_high_water_mark(scope, r_hwm_opt, 0.0) else {
        return;
    };
    let (Some(rs_ctor), Some(ws_ctor)) = (
        st_ctor(scope, global, slot, 3),
        st_ctor(scope, global, slot, 4),
    ) else {
        return;
    };
    let r_eff = null_proto_obj(scope);
    let r_hwm_num = v8::Number::new(scope, r_hwm_val);
    def_data_prop(scope, r_eff, "highWaterMark", r_hwm_num.into());
    if let Some(sf) = r_size_opt {
        def_data_prop(scope, r_eff, "size", sf.into());
    }
    let w_eff = null_proto_obj(scope);
    let w_hwm_num = v8::Number::new(scope, w_hwm_val);
    def_data_prop(scope, w_eff, "highWaterMark", w_hwm_num.into());
    if let Some(sf) = w_size_opt {
        def_data_prop(scope, w_eff, "size", sf.into());
    }
    let readable = rs_ctor.new_instance(scope, &[rs_src.into(), r_eff.into()]);
    let writable = ws_ctor.new_instance(scope, &[ws_sink.into(), w_eff.into()]);
    if let Some(w) = writable {
        rc_box.set_index(scope, 1, w.into());
    }
    if r_hwm_val <= 0.0 {
        ts_set_backpressure(scope, global, rc_box, true);
    }
    if !raw_tf.is_null_or_undefined() {
        let sk = v8_str(scope, "start");
        let Some(sv) = transformer.get(scope, sk.into()) else {
            return;
        };
        if let Ok(sf) = Local::<v8::Function>::try_from(sv) {
            let Some(start_ret) = sf.call(scope, transformer.into(), &[ctrl.into()]) else {
                return;
            };
            if start_ret.is_object() {
                let nc = v8::Array::new(scope, 1);
                let k0 = v8::Integer::new(scope, 0);
                nc.set_index(scope, 0, k0.into());
                let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
                let ec = v8::Array::new(scope, 3);
                let s6 = v8::Integer::new(scope, 6);
                ec.set_index(scope, 0, k14.into());
                ec.set_index(scope, 1, s6.into());
                ec.set_index(scope, 2, rc_box.into());
                let ef = mk_fn(scope, cb_stream_runtime_cb, "", 1, ec.into());
                let _ = p_then2(scope, Some(start_ret), ok_f, ef);
            }
        }
    }
    let this = args.this();
    if let Some(ls) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(r) = readable {
            set_prop(scope, ls, "readable", r.into());
        }
        if let Some(w) = writable {
            set_prop(scope, ls, "writable", w.into());
        }
    }
    rv.set(this.into());
}
