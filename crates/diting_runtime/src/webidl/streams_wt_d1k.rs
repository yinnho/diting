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
    init_reader_closed_resolver, mk_iter_res, p_reject, p_resolve, rs_cancel_impl, rs_desired_size,
    rs_finalize_close, rs_from_aux, rs_pull_if_needed, rs_rec, st_wm,
};

use super::streams_ts_d1k::cb_ts_ctor;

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
    global: Local<'_, v8::Object>,
    ws_rec: Local<'_, v8::Array>,
    ret_v: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let po = p_resolve(scope, global, ret_v).and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let box_p = v8::Array::new(scope, 1);
    let ok_c = v8::Array::new(scope, 4);
    let k13 = v8::Integer::new(scope, 13);
    let m13 = v8::Integer::new(scope, 13);
    ok_c.set_index(scope, 0, k13.into());
    ok_c.set_index(scope, 1, ws_rec.into());
    ok_c.set_index(scope, 2, m13.into());
    ok_c.set_index(scope, 3, box_p.into());
    let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, ok_c.into());

    let ec = v8::Array::new(scope, 4);
    let m12 = v8::Integer::new(scope, 12);
    ec.set_index(scope, 0, k13.into());
    ec.set_index(scope, 1, ws_rec.into());
    ec.set_index(scope, 2, m12.into());
    ec.set_index(scope, 3, box_p.into());
    let ef = mk_fn(scope, cb_stream_runtime_cb, "", 1, ec.into());

    let np = call_method(scope, po, "then", &[ok_f.into(), ef.into()])?;
    box_p.set_index(scope, 0, np);
    ws_rec.set_index(scope, 3, np);
    Some(np)
}

pub(crate) fn enqueue_ws_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ws_rec: Local<'_, v8::Array>,
    is_close: bool,
    chunk: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let tail_opt = ws_rec
        .get_index(scope, 3)
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(tail) = tail_opt {
        let box_p = v8::Array::new(scope, 1);
        let sc = v8::Array::new(scope, 5);
        let k13 = v8::Integer::new(scope, 13);
        let sub_k = v8::Integer::new(scope, if is_close { 11 } else { 10 });
        sc.set_index(scope, 0, k13.into());
        sc.set_index(scope, 1, ws_rec.into());
        sc.set_index(scope, 2, sub_k.into());
        sc.set_index(scope, 3, chunk);
        sc.set_index(scope, 4, box_p.into());
        let step = mk_fn(scope, cb_stream_runtime_cb, "", 0, sc.into());
        let np = call_method(scope, tail, "then", &[step.into(), step.into()])?;
        box_p.set_index(scope, 0, np);
        ws_rec.set_index(scope, 3, np);
        return Some(np);
    }
    if let Some(err) = ws_rec.get_index(scope, 4).filter(|v| !v.is_undefined()) {
        return p_reject(scope, global, err);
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
                ws_rec.set_index(scope, 4, e);
                return p_reject(scope, global, e);
            }
        }
    }
    if is_thenable(scope, ret_v) {
        attach_ws_tail(scope, global, ws_rec, ret_v)
    } else {
        p_resolve(scope, global, ret_v)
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
        0 | 1 => enqueue_ws_op(scope, global, ws_rec, mkind == 1, args.get(0)),
        2 => {
            let reason = args.get(0);
            let stored = if reason.is_undefined() {
                let msg = v8_str(scope, "WritableStream aborted");
                v8::Exception::error(scope, msg)
            } else {
                reason
            };
            ws_rec.set_index(scope, 4, stored);
            ws_fire_abort_signal(scope, ws_rec, reason);
            if let Some(rbox) = ws_rec
                .get_index(scope, 9)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let nv = v8::null(scope);
                ws_rec.set_index(scope, 9, nv.into());
                if let Some(rej) = rbox
                    .get_index(scope, 2)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    let _ = rej.call(scope, undef, &[stored]);
                }
            }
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
                        return p_reject(scope, global, e);
                    }
                }
            }
            p_resolve(scope, global, ret_v)
        }
        4 => {
            if let Some(err) = ws_rec.get_index(scope, 4).filter(|v| !v.is_undefined()) {
                return p_reject(scope, global, err);
            }
            if ws_rec
                .get_index(scope, 10)
                .is_some_and(|v| v.boolean_value(scope))
            {
                if let Some(p) = ws_rec
                    .get_index(scope, 9)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|b| b.get_index(scope, 0))
                {
                    return Some(p);
                }
                if let Some(pctor) = get_prop(scope, global, "Promise")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let rbox = v8::Array::new(scope, 3);
                    let ec = v8::Array::new(scope, 2);
                    let k18 = v8::Integer::new(scope, 18);
                    ec.set_index(scope, 0, k18.into());
                    ec.set_index(scope, 1, rbox.into());
                    let exec = mk_fn(scope, cb_stream_runtime_cb, "", 2, ec.into());
                    if let Some(p) = pctor.new_instance(scope, &[exec.into()]) {
                        rbox.set_index(scope, 0, p.into());
                        ws_rec.set_index(scope, 9, rbox.into());
                        return Some(p.into());
                    }
                }
            }
            p_resolve(scope, global, None)
        }
        5 => {
            if let Some(err) = ws_rec.get_index(scope, 4).filter(|v| !v.is_undefined()) {
                p_reject(scope, global, err)
            } else {
                p_resolve(scope, global, None)
            }
        }
        3 => {
            let fv = v8::Boolean::new(scope, false);
            ws_rec.set_index(scope, 1, fv.into());
            None
        }
        6 => {
            if ws_rec
                .get_index(scope, 4)
                .is_some_and(|v| !v.is_undefined())
            {
                return Some(v8::null(scope).into());
            }
            if ws_rec
                .get_index(scope, 11)
                .is_some_and(|v| v.boolean_value(scope))
                || ws_rec
                    .get_index(scope, 10)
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
            if let Some(err) = ws_rec.get_index(scope, 4).filter(|v| !v.is_undefined()) {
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
                        ws_rec.set_index(scope, 4, e);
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
            let po = p_resolve(scope, global, ret_v)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let ok_c = v8::Array::new(scope, 4);
            let k13 = v8::Integer::new(scope, 13);
            let m13 = v8::Integer::new(scope, 13);
            ok_c.set_index(scope, 0, k13.into());
            ok_c.set_index(scope, 1, ws_rec.into());
            ok_c.set_index(scope, 2, m13.into());
            if let Some(bp) = box_p {
                ok_c.set_index(scope, 3, bp.into());
            }
            let ok_f = mk_fn(scope, cb_stream_runtime_cb, "", 1, ok_c.into());

            let ec = v8::Array::new(scope, 4);
            let m12 = v8::Integer::new(scope, 12);
            ec.set_index(scope, 0, k13.into());
            ec.set_index(scope, 1, ws_rec.into());
            ec.set_index(scope, 2, m12.into());
            if let Some(bp) = box_p {
                ec.set_index(scope, 3, bp.into());
            }
            let ef = mk_fn(scope, cb_stream_runtime_cb, "", 1, ec.into());
            call_method(scope, po, "then", &[ok_f.into(), ef.into()])
        }
        12 => {
            let e = args.get(0);
            ws_rec.set_index(scope, 4, e);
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
            Some(args.get(0))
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

pub(crate) unsafe extern "C" fn cb_ws_ctrl_error(_: *const FunctionCallbackInfo) {}

pub(crate) unsafe extern "C" fn cb_ws_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let raw_sink = args.get(0);
    if !raw_sink.is_null_or_undefined() && !raw_sink.is_object() && !raw_sink.is_function() {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStream': parameter 1 is not of type 'Object'.",
        );
        return;
    }
    let raw_strat = args.get(1);
    if !raw_strat.is_null_or_undefined() && !raw_strat.is_object() && !raw_strat.is_function() {
        throw_type_error(
            scope,
            "Failed to construct 'WritableStream': parameter 2 is not of type 'QueuingStrategy'.",
        );
        return;
    }
    let sink = Local::<v8::Object>::try_from(raw_sink).unwrap_or_else(|_| v8::Object::new(scope));
    let ctrl = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "WritableStreamDefaultController")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ctrl.set_prototype(scope, p);
    }
    let rec = v8::Array::new(scope, 12);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let undef = v8::undefined(scope);
    let strat = Local::<v8::Object>::try_from(args.get(1)).ok();
    let hwm = strat
        .and_then(|s| get_prop(scope, s, "highWaterMark"))
        .filter(|v| !v.is_undefined())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0);
    let size_fn: Local<v8::Value> = strat
        .and_then(|s| get_prop(scope, s, "size"))
        .filter(|v| v.is_function())
        .unwrap_or_else(|| nv.into());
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
    if get_prop(scope, sink, "start").is_some_and(|v| v.is_function()) {
        let (start_ret, caught) = {
            v8::tc_scope!(let tc, scope);
            let sr = call_method(tc, sink, "start", &[ctrl.into()]);
            let ex = if tc.has_caught() {
                let e = tc.exception();
                tc.reset();
                e
            } else {
                None
            };
            (sr, ex)
        };
        if let Some(e) = caught {
            scope.throw_exception(e);
            return;
        }
        if is_thenable(scope, start_ret) {
            let _ = attach_ws_tail(scope, global, rec, start_ret);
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
    let locked = st_wm(scope, global, slot, 2)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|r| r.get_index(scope, 1))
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
            let tv = v8::Boolean::new(scope, true);
            rec.set_index(scope, 1, tv.into());
            let w = v8::Object::new(scope);
            for (name, len, mk) in [
                ("write", 1, 0),
                ("close", 0, 1),
                ("abort", 0, 2),
                ("releaseLock", 0, 3),
            ] {
                let c = v8::Array::new(scope, 3);
                let k13 = v8::Integer::new(scope, 13);
                let kv = v8::Integer::new(scope, mk);
                c.set_index(scope, 0, k13.into());
                c.set_index(scope, 1, rec.into());
                c.set_index(scope, 2, kv.into());
                let f = mk_fn(scope, cb_stream_runtime_cb, name, len, c.into());
                set_prop(scope, w, name, f.into());
            }
            for (name, mk) in [("ready", 4), ("closed", 5), ("desiredSize", 6)] {
                let c = v8::Array::new(scope, 3);
                let k13 = v8::Integer::new(scope, 13);
                let kv = v8::Integer::new(scope, mk);
                c.set_index(scope, 0, k13.into());
                c.set_index(scope, 1, rec.into());
                c.set_index(scope, 2, kv.into());
                def_acc_data(scope, w, name, cb_stream_runtime_cb, None, Some(c.into()));
            }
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
                if let Some(p) = p_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            if kind == 1 {
                let u = v8::undefined(scope);
                if let Some(np) = enqueue_ws_op(scope, global, rec, true, u.into()) {
                    rv.set(np);
                }
            } else {
                let reason = args.get(0);
                let stored = if reason.is_undefined() {
                    let msg = super::blob_form_d1e::v8_str(scope, "WritableStream aborted");
                    v8::Exception::error(scope, msg)
                } else {
                    reason
                };
                rec.set_index(scope, 4, stored);
                ws_fire_abort_signal(scope, rec, reason);
                let mut ret_v = None;
                if let Some(sink) = rec
                    .get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_prop(scope, sink, "abort").is_some_and(|v| v.is_function()) {
                        v8::tc_scope!(let tc, scope);
                        ret_v = call_method(tc, sink, "abort", &[reason]);
                        if tc.has_caught() {
                            if let Some(e) = tc.exception() {
                                tc.reset();
                                if let Some(p) = p_reject(tc, global, e) {
                                    rv.set(p);
                                }
                                return;
                            }
                        }
                    }
                }
                if let Some(p) = p_resolve(scope, global, ret_v) {
                    rv.set(p);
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
        let f_err = make_native_fn(scope, cb_ws_ctrl_error, "error", 0, None).unwrap();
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
        set_prop(scope, global, "WritableStream", ctor.into());
    }

    // TransformStream
    if get_prop(scope, global, "TransformStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_ts_ctor, "TransformStream", 0, slot_v);
        set_prop(scope, global, "TransformStream", ctor.into());
    }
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
        0 => ctrl_close_impl(scope, rec),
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
            if let Some(p) = p_reject(scope, global, err) {
                rv.set(p);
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
                                    if let Some(p) = p_resolve(scope, global, Some(obj.into())) {
                                        rv.set(p);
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
                            if let Some(err) = rec
                                .get_index(scope, 3)
                                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                            {
                                if let Some(p) = p_reject(scope, global, err) {
                                    rv.set(p);
                                }
                                return;
                            }
                            let zero_v: Local<v8::Value> =
                                v8::Uint8Array::new(scope, ab_out, off, 0)
                                    .map(Into::into)
                                    .unwrap_or_else(|| v8::undefined(scope).into());
                            let obj = mk_iter_res(scope, zero_v, true);
                            if let Some(p) = p_resolve(scope, global, Some(obj.into())) {
                                rv.set(p);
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
                        let next_tot = if q.length() == 0 {
                            0.0
                        } else {
                            (cur_tot - sz).max(0.0)
                        };
                        let nt_v = v8::Number::new(scope, next_tot);
                        rec.set_index(scope, 15, nt_v.into());
                    }
                    let obj = mk_iter_res(scope, v, false);
                    if let Some(p) = p_resolve(scope, global, Some(obj.into())) {
                        rv.set(p);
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
                if let Some(err) = rec
                    .get_index(scope, 3)
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                {
                    if let Some(p) = p_reject(scope, global, err) {
                        rv.set(p);
                    }
                    return;
                }
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let obj = mk_iter_res(scope, undef, true);
                if let Some(p) = p_resolve(scope, global, Some(obj.into())) {
                    rv.set(p);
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
            if let Some(pending) = rec
                .get_index(scope, 6)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if pending.length() > 0 {
                    let fresh = v8::Array::new(scope, 0);
                    rec.set_index(scope, 6, fresh.into());
                    let msg = super::blob_form_d1e::v8_str(
                        scope,
                        "Reader was released before read settled",
                    );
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
                let _ = call_method(scope, wm_aux, "delete", &[args.this().into()]);
            }
        }
        2 => {
            if let Some(p) = rs_cancel_impl(scope, global, rec, args.get(0)) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

fn tee_pull_step<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ts: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if ts
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let tv = v8::Boolean::new(scope, true);
        ts.set_index(scope, 4, tv.into());
        return p_resolve(scope, global, None);
    }
    let reader = ts
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    ts.set_index(scope, 3, tv.into());
    ts.set_index(scope, 4, fv.into());
    let rp = call_method(scope, reader, "read", &[])
        .and_then(|v| p_resolve(scope, global, Some(v)))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let c_ok = v8::Array::new(scope, 2);
    let k16 = v8::Integer::new(scope, 16);
    c_ok.set_index(scope, 0, k16.into());
    c_ok.set_index(scope, 1, ts.into());
    let f_ok = mk_fn(scope, cb_stream_runtime_cb, "", 1, c_ok.into());

    let c_er = v8::Array::new(scope, 2);
    let k17 = v8::Integer::new(scope, 17);
    c_er.set_index(scope, 0, k17.into());
    c_er.set_index(scope, 1, ts.into());
    let f_er = mk_fn(scope, cb_stream_runtime_cb, "", 1, c_er.into());

    call_method(scope, rp, "then", &[f_ok.into(), f_er.into()])
}

fn clone_uint8_chunk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(u8a) = Local::<v8::Uint8Array>::try_from(val) else {
        return val;
    };
    let len = u8a.byte_length();
    let mut buf = vec![0u8; len];
    u8a.copy_contents(&mut buf);
    let store = v8::ArrayBuffer::new_backing_store_from_vec(buf).make_shared();
    let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
    v8::Uint8Array::new(scope, ab, 0, len)
        .map(Into::into)
        .unwrap_or(val)
}

pub(crate) fn handle_tee_runtime_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    kind: i32,
    args: &FunctionCallbackArguments,
) -> Option<Local<'s, v8::Value>> {
    let ts = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    match kind {
        15 => tee_pull_step(scope, global, ts),
        16 => {
            let fv = v8::Boolean::new(scope, false);
            let was_read_again = ts
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            ts.set_index(scope, 3, fv.into());
            ts.set_index(scope, 4, fv.into());
            let canceled1 = ts
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope));
            let canceled2 = ts
                .get_index(scope, 6)
                .is_some_and(|v| v.boolean_value(scope));
            let res_o = Local::<v8::Object>::try_from(args.get(0)).ok();
            let done = res_o
                .and_then(|o| get_prop(scope, o, "done"))
                .is_some_and(|v| v.boolean_value(scope));
            let c1 = ts
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let c2 = ts
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if done {
                if !canceled1 {
                    if let Some(c) = c1 {
                        let _ = call_method(scope, c, "close", &[]);
                    }
                }
                if !canceled2 {
                    if let Some(c) = c2 {
                        let _ = call_method(scope, c, "close", &[]);
                    }
                }
                if !ts
                    .get_index(scope, 12)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    let tv = v8::Boolean::new(scope, true);
                    ts.set_index(scope, 12, tv.into());
                    if let Some(res_fn) = ts
                        .get_index(scope, 9)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .and_then(|b| b.get_index(scope, 1))
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let undef: Local<v8::Value> = v8::undefined(scope).into();
                        let _ = res_fn.call(scope, undef, &[undef]);
                    }
                }
            } else {
                let val = res_o
                    .and_then(|o| get_prop(scope, o, "value"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let val2 = if !canceled1 && !canceled2 && val.is_uint8_array() {
                    clone_uint8_chunk(scope, val)
                } else {
                    val
                };
                if !canceled1 {
                    if let Some(c) = c1 {
                        let _ = call_method(scope, c, "enqueue", &[val]);
                    }
                }
                if !canceled2 {
                    if let Some(c) = c2 {
                        let _ = call_method(scope, c, "enqueue", &[val2]);
                    }
                }
                if was_read_again && (!canceled1 || !canceled2) {
                    let slot = ts
                        .get_index(scope, 13)
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(-1);
                    let still_demanded = [10u32, 11u32].into_iter().any(|bi| {
                        let c_flag = if bi == 10 { canceled1 } else { canceled2 };
                        !c_flag
                            && ts
                                .get_index(scope, bi)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|rs| rs_rec(scope, global, slot, rs))
                                .and_then(|r| r.get_index(scope, 6))
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                                .is_some_and(|p| p.length() > 0)
                    });
                    if still_demanded {
                        let _ = tee_pull_step(scope, global, ts);
                    }
                }
            }
            None
        }
        17 => {
            let fv = v8::Boolean::new(scope, false);
            ts.set_index(scope, 3, fv.into());
            ts.set_index(scope, 4, fv.into());
            let err = args.get(0);
            for i in [1u32, 2u32] {
                if let Some(c) = ts
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, c, "error", &[err]);
                }
            }
            None
        }
        19 => {
            let bidx = ctx
                .get_index(scope, 2)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let tv = v8::Boolean::new(scope, true);
            ts.set_index(scope, 5 + bidx, tv.into());
            ts.set_index(scope, 7 + bidx, args.get(0));
            let c1 = ts
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope));
            let c2 = ts
                .get_index(scope, 6)
                .is_some_and(|v| v.boolean_value(scope));
            let settled = ts
                .get_index(scope, 12)
                .is_some_and(|v| v.boolean_value(scope));
            if c1 && c2 && !settled {
                ts.set_index(scope, 12, tv.into());
                let reasons = v8::Array::new(scope, 2);
                let r1 = ts
                    .get_index(scope, 7)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let r2 = ts
                    .get_index(scope, 8)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                reasons.set_index(scope, 0, r1);
                reasons.set_index(scope, 1, r2);
                if let (Some(reader), Some(cbox)) = (
                    ts.get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ts.get_index(scope, 9)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                ) {
                    if let (Some(cp), Some(res_f), Some(rej_f)) = (
                        call_method(scope, reader, "cancel", &[reasons.into()])
                            .and_then(|v| p_resolve(scope, global, Some(v)))
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                        cbox.get_index(scope, 1),
                        cbox.get_index(scope, 2),
                    ) {
                        let _ = call_method(scope, cp, "then", &[res_f, rej_f]);
                    }
                }
            }
            ts.get_index(scope, 9)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 0))
        }
        _ => None,
    }
}
