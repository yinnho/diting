//! Phase D1k (split): Native `TransformStream` constructor, backpressure,
//! and runtime callback dispatch.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::finalize_window::wm_get;
use super::streams_d1k::{cb_stream_runtime_cb, mk_iter_res, p_reject, p_resolve, st_wm};

pub(crate) fn rs_desired_size(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Array>,
) -> Option<f64> {
    if rec
        .get_index(scope, 3)
        .is_some_and(|v| !v.is_null_or_undefined())
    {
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
    let err: Local<v8::Value> = if err_in.boolean_value(scope) {
        err_in
    } else {
        let ms = v8_str(scope, "stream error");
        v8::Exception::error(scope, ms)
    };
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 3, err);
    rec.set_index(scope, 2, tv.into());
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
                let _ = rej.call(scope, undef, &[err]);
            }
        }
    }
    if let Some(cbox) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if let Some(rej) = cbox
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let _ = rej.call(scope, undef, &[err]);
        }
        if let Some(pr) = cbox
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        {
            pr.mark_as_handled();
        }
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
    let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let cbox = v8::Array::new(scope, 3);
    let ec = v8::Array::new(scope, 2);
    let k18 = v8::Integer::new(scope, 18);
    ec.set_index(scope, 0, k18.into());
    ec.set_index(scope, 1, cbox.into());
    let exec = mk_fn(scope, cb_stream_runtime_cb, "", 2, ec.into());
    let Some(p) = pctor.new_instance(scope, &[exec.into()]) else {
        return;
    };
    cbox.set_index(scope, 0, p.into());
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if let Some(err) = rec
            .get_index(scope, 3)
            .filter(|v| !v.is_null_or_undefined())
        {
            if let Some(rej) = cbox
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rej.call(scope, undef, &[err]);
            }
            if let Ok(pr) = Local::<v8::Promise>::try_from(Local::<v8::Value>::from(p)) {
                pr.mark_as_handled();
            }
        } else if let Some(res) = cbox
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = res.call(scope, undef, &[undef]);
        }
    }
    rec.set_index(scope, 8, cbox.into());
}

pub(crate) fn rs_cancel_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    reason: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 10, tv.into());
    let empty_q = v8::Array::new(scope, 0);
    let empty_qs = v8::Array::new(scope, 0);
    let zero = v8::Number::new(scope, 0.0);
    rec.set_index(scope, 1, empty_q.into());
    rec.set_index(scope, 14, empty_qs.into());
    rec.set_index(scope, 15, zero.into());
    rs_finalize_close(scope, rec);
    if let Some(src) = rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, src, "cancel").is_some_and(|v| v.is_function()) {
            let outcome = {
                v8::tc_scope!(let tc, scope);
                let ret = call_method(tc, src, "cancel", &[reason]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(ret)
                }
            };
            match outcome {
                Err(Some(ex)) => return p_reject(scope, global, ex),
                Err(None) => return p_resolve(scope, global, None),
                Ok(Some(ret)) => {
                    if let Some(po) = p_resolve(scope, global, Some(ret))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let nc = v8::Array::new(scope, 1);
                        let k0 = v8::Integer::new(scope, 0);
                        nc.set_index(scope, 0, k0.into());
                        let noop = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
                        return call_method(scope, po, "then", &[noop.into()]);
                    }
                }
                Ok(None) => {}
            }
        }
    }
    p_resolve(scope, global, None)
}

pub(crate) fn ts_set_backpressure(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rc_box: Local<'_, v8::Array>,
    bp: bool,
) {
    let slot = rc_box
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(writable) = rc_box
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ws_rec) = st_wm(scope, global, slot, 2)
        .and_then(|wm| wm_get(scope, wm, writable.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let bv = v8::Boolean::new(scope, bp);
    ws_rec.set_index(scope, 10, bv.into());
    if !bp {
        if let Some(rbox) = ws_rec
            .get_index(scope, 9)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let nv = v8::null(scope);
            ws_rec.set_index(scope, 9, nv.into());
            if let Some(res) = rbox
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = res.call(scope, undef, &[undef]);
            }
        }
    }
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
                let _ = call_method(scope, rc, "enqueue", &[args.get(0)]);
                let ds = get_prop(scope, rc, "desiredSize")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(1.0);
                if ds <= 0.0 {
                    ts_set_backpressure(scope, global, rc_box, true);
                }
            }
            None
        }
        // 2: controller.close()
        2 => {
            if let Some(rc) = get_rc(scope, rc_box) {
                let _ = call_method(scope, rc, "close", &[]);
            }
            None
        }
        // 3: controller.error(e)
        3 => {
            if let Some(rc) = get_rc(scope, rc_box) {
                let _ = call_method(scope, rc, "error", &[args.get(0)]);
            }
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
            let mut tf_ret = None;
            let caught = {
                v8::tc_scope!(let tc, scope);
                if let Some(t) = tf {
                    if get_prop(tc, t, "transform").is_some_and(|v| v.is_function()) {
                        tf_ret = call_method(tc, t, "transform", &[chunk, ctrl]);
                    } else if let Some(rc) = get_rc(tc, rc_box) {
                        let _ = call_method(tc, rc, "enqueue", &[chunk]);
                    }
                } else if let Some(rc) = get_rc(tc, rc_box) {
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
                if let Some(rc) = get_rc(scope, rc_box) {
                    let _ = call_method(scope, rc, "error", &[e]);
                }
                scope.throw_exception(e);
                return None;
            }
            if let Some(ret) = tf_ret {
                if let Some(po) = p_resolve(scope, global, Some(ret))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let ec = v8::Array::new(scope, 3);
                    let k14 = v8::Integer::new(scope, 14);
                    let s6 = v8::Integer::new(scope, 6);
                    ec.set_index(scope, 0, k14.into());
                    ec.set_index(scope, 1, s6.into());
                    ec.set_index(scope, 2, rc_box.into());
                    let ef = mk_fn(scope, cb_stream_runtime_cb, "", 1, ec.into());
                    return call_method(scope, po, "catch", &[ef.into()]);
                }
            }
            None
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
                scope.throw_exception(e);
                return None;
            }
            if had_flush {
                if let Some(po) = p_resolve(scope, global, fl_ret)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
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

                    if let Some(p2) = call_method(scope, po, "then", &[ok_f.into(), er_f.into()]) {
                        return Some(p2);
                    }
                }
            }
            if let Some(rc) = get_rc(scope, rc_box) {
                let _ = call_method(scope, rc, "close", &[]);
            }
            None
        }
        // 6: async transform/flush error -> error readable & rethrow
        6 => {
            let e = args.get(0);
            if let Some(rc) = get_rc(scope, rc_box) {
                let _ = call_method(scope, rc, "error", &[e]);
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
    let rc_box = v8::Array::new(scope, 3);
    let nv = v8::null(scope);
    let slot_v = v8::Integer::new(scope, slot);
    rc_box.set_index(scope, 0, nv.into());
    rc_box.set_index(scope, 1, nv.into());
    rc_box.set_index(scope, 2, slot_v.into());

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
    set_prop(scope, ctrl, "enqueue", c_enq.into());
    set_prop(scope, ctrl, "close", c_cls.into());
    set_prop(scope, ctrl, "error", c_err.into());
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

    let rs_src = v8::Object::new(scope);
    let s_fn = mk_cb(scope, rc_box, transformer, 0, "start", 1, None);
    let p_fn = mk_cb(scope, rc_box, transformer, 7, "pull", 1, None);
    set_prop(scope, rs_src, "start", s_fn.into());
    set_prop(scope, rs_src, "pull", p_fn.into());

    let ws_sink = v8::Object::new(scope);
    let w_fn = mk_cb(scope, rc_box, transformer, 4, "write", 1, Some(ctrl));
    let cl_fn = mk_cb(scope, rc_box, transformer, 5, "close", 0, Some(ctrl));
    set_prop(scope, ws_sink, "write", w_fn.into());
    set_prop(scope, ws_sink, "close", cl_fn.into());

    let (Some(rs_ctor), Some(ws_ctor)) = (
        get_prop(scope, global, "ReadableStream")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        get_prop(scope, global, "WritableStream")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let r_eff = v8::Object::new(scope);
    let mut r_hwm: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    if let Ok(ro) = Local::<v8::Object>::try_from(r_strat) {
        let hk = super::blob_form_d1e::v8_str(scope, "highWaterMark");
        let Some(hv) = ro.get(scope, hk.into()) else {
            return;
        };
        if !hv.is_undefined() {
            r_hwm = hv;
        }
        let sk = super::blob_form_d1e::v8_str(scope, "size");
        let Some(sv) = ro.get(scope, sk.into()) else {
            return;
        };
        if !sv.is_undefined() {
            set_prop(scope, r_eff, "size", sv);
        }
    }
    set_prop(scope, r_eff, "highWaterMark", r_hwm);
    let readable = rs_ctor.new_instance(scope, &[rs_src.into(), r_eff.into()]);
    let writable = if w_strat.is_undefined() {
        ws_ctor.new_instance(scope, &[ws_sink.into()])
    } else {
        ws_ctor.new_instance(scope, &[ws_sink.into(), w_strat])
    };
    if let Some(w) = writable {
        rc_box.set_index(scope, 1, w.into());
    }
    if get_prop(scope, transformer, "start").is_some_and(|v| v.is_function()) {
        let _ = call_method(scope, transformer, "start", &[ctrl.into()]);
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
