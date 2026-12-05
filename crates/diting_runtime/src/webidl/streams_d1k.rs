//! Phase D1k: Native `ReadableStream`, `ReadableStreamDefaultController`,
//! `ReadableStreamDefaultReader`, `WritableStream`, `WritableStreamDefaultController`,
//! `TransformStream`.
//!
//! Replaces: `streams.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::streams_wt_d1k::{
    cb_rs_ctrl_ctor, cb_rs_ctrl_desired, cb_rs_ctrl_method, cb_rs_reader_closed, cb_rs_reader_ctor,
    cb_rs_reader_method, cb_ts_ctor, cb_ws_ctor, cb_ws_ctrl_ctor, cb_ws_ctrl_error, cb_ws_locked,
    cb_ws_method, install_writable_transform,
};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn streams_d1k_external_refs() -> [RawCb; 16] {
    [
        cb_rs_ctor,
        cb_rs_locked,
        cb_rs_method,
        cb_rs_ctrl_ctor,
        cb_rs_ctrl_desired,
        cb_rs_ctrl_method,
        cb_rs_reader_ctor,
        cb_rs_reader_closed,
        cb_rs_reader_method,
        cb_ws_ctrl_ctor,
        cb_ws_ctrl_error,
        cb_ws_ctor,
        cb_ws_locked,
        cb_ws_method,
        cb_ts_ctor,
        cb_stream_runtime_cb,
    ]
}

// Shared Streams WeakMap slot layout (Array len 3):
// 0: rs_state WeakMap (ReadableStream -> Array[source, queue, closed, errored, locked, pullBusy, pendingReads, controller])
// 1: rs_stream WeakMap (Controller | Reader -> ReadableStream)
// 2: ws_state WeakMap (WritableStream -> Array[sink, locked, controller])

fn st_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(crate) fn st_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    st_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, idx))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(crate) fn rs_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    stream: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let wm = st_wm(scope, global, slot, 0)?;
    wm_get(scope, wm, stream.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(crate) fn rs_from_aux<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    aux: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Array>)> {
    let wm_aux = st_wm(scope, global, slot, 1)?;
    let stream =
        wm_get(scope, wm_aux, aux.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let rec = rs_rec(scope, global, slot, stream)?;
    Some((stream, rec))
}

pub(crate) fn mk_iter_res<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
    done: bool,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    let dv = v8::Boolean::new(scope, done);
    set_prop(scope, o, "value", val);
    set_prop(scope, o, "done", dv.into());
    o
}

pub(crate) fn p_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    match val {
        Some(v) => call_method(scope, pctor, "resolve", &[v]),
        None => call_method(scope, pctor, "resolve", &[]),
    }
}

pub(crate) fn p_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, pctor, "reject", &[err])
}

pub(crate) fn illegal_ctor_throw(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments,
) {
    let name = Local::<v8::Object>::try_from(args.new_target())
        .ok()
        .and_then(|nt| get_prop(scope, nt, "name"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    let msg = format!("Failed to construct '{name}': Illegal constructor");
    throw_type_error(scope, &msg);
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
    if let Some(rej) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 2))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = rej.call(scope, undef, &[err]);
    }
}

pub(crate) fn ctrl_close_impl(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Array>) {
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 2, tv.into());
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
    let empty_q = v8::Array::new(scope, 0);
    rec.set_index(scope, 1, empty_q.into());
    ctrl_close_impl(scope, rec);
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

pub(crate) fn ctrl_enqueue_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Array>,
    chunk: Local<'s, v8::Value>,
) {
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if let Some(pending) = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if pending.length() > 0 {
            if let Some(w) = call_method(scope, pending.into(), "shift", &[])
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if let Some(res) = w
                    .get_index(scope, 0)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let item = mk_iter_res(scope, chunk, false);
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    let _ = res.call(scope, undef, &[item.into()]);
                    return;
                }
            }
        }
    }
    if let Some(q) = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = q.length();
        q.set_index(scope, len, chunk);
    }
}

// Runtime callback dispatcher (all runtime-created closures):
//  0: noop
//  1: pull step 1 -> ctx = [1, rec]
//  2: pull step 2 ok -> ctx = [2, rec]
//  3: pull step 2 err -> ctx = [3, rec]
//  4: park pending read executor -> ctx = [4, rec]
//  5: values().next -> ctx = [5, reader]
//  6: values().return -> ctx = [6, reader]
//  7: values()[Symbol.asyncIterator] -> returns this
//  8: tee start -> ctx = [8, chunksArr, wasClosed, wasErr]
//  9: pipeTo loop step -> ctx = [9, reader, writer]
// 10: pipeTo write->next -> ctx = [10, reader, writer]
// 11: pipeTo catch -> ctx = [11, reader, writer]
// 12: pipeTo finally ok/err -> ctx = [12, reader, writer, isErr]
// 13: writer methods -> ctx = [13, wsRec, mkind] (0=write,1=close,2=abort,3=releaseLock,4=ready,5=closed,6=desiredSize)
// 14: TransformStream inner controller/sink -> ctx = [14, kind, rcBox, transformer]
pub(crate) unsafe extern "C" fn cb_stream_runtime_cb(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        0 => {}
        1 => {
            let Some(rec) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if let (Some(src), Some(ctrl)) = (
                rec.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rec.get_index(scope, 7),
            ) {
                if let Some(res) = call_method(scope, src, "pull", &[ctrl]) {
                    rv.set(res);
                }
            }
        }
        2 => {
            let Some(rec) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let fv = v8::Boolean::new(scope, false);
            rec.set_index(scope, 5, fv.into());
            if let Some(q) = rec
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if q.length() > 0 {
                    let v = call_method(scope, q.into(), "shift", &[])
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    rv.set(mk_iter_res(scope, v, false).into());
                    return;
                }
            }
            if let Some(err) = rec
                .get_index(scope, 3)
                .filter(|v| !v.is_null_or_undefined())
            {
                scope.throw_exception(err);
                return;
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            rv.set(mk_iter_res(scope, undef, true).into());
        }
        3 => {
            let Some(rec) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let fv = v8::Boolean::new(scope, false);
            rec.set_index(scope, 5, fv.into());
            ctrl_error_impl(scope, rec, args.get(0));
            if let Some(err) = rec.get_index(scope, 3) {
                scope.throw_exception(err);
            }
        }
        4 => {
            let Some(rec) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if let Some(pending) = rec
                .get_index(scope, 6)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, args.get(0));
                pair.set_index(scope, 1, args.get(1));
                let len = pending.length();
                pending.set_index(scope, len, pair.into());
            }
        }
        5 => {
            if let Some(reader) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = call_method(scope, reader, "read", &[]) {
                    rv.set(p);
                }
            }
        }
        6 => {
            if let Some(reader) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, reader, "releaseLock", &[]);
            }
            let o = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, o, "done", tv.into());
            if let Some(p) = p_resolve(scope, global, Some(o.into())) {
                rv.set(p);
            }
        }
        7 => rv.set(args.this().into()),
        8 => {
            // tee branch start(c): ctx = [8, teeState, branchIdx]
            let Some(tee_st) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let bidx = ctx
                .get_index(scope, 2)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            tee_st.set_index(scope, 1 + bidx, args.get(0));
        }
        9 => {
            let (Some(reader), Some(writer)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            let done = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|r| get_prop(scope, r, "done"))
                .is_some_and(|v| v.boolean_value(scope));
            if done {
                if let Some(cp) = call_method(scope, writer, "close", &[]) {
                    rv.set(cp);
                }
                return;
            }
            let val = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|r| get_prop(scope, r, "value"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let Some(wp) = call_method(scope, writer, "write", &[val]) else {
                return;
            };
            if let Some(wp_p) = p_resolve(scope, global, Some(wp))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let next_ctx = v8::Array::new(scope, 3);
                let k10 = v8::Integer::new(scope, 10);
                next_ctx.set_index(scope, 0, k10.into());
                next_ctx.set_index(scope, 1, reader.into());
                next_ctx.set_index(scope, 2, writer.into());
                let next_fn = mk_fn(scope, cb_stream_runtime_cb, "", 0, next_ctx.into());
                if let Some(res) = call_method(scope, wp_p, "then", &[next_fn.into()]) {
                    rv.set(res);
                }
            }
        }
        10 => {
            let (Some(reader), Some(writer)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            let Some(rp) = call_method(scope, reader, "read", &[]) else {
                return;
            };
            if let Some(rp_p) = p_resolve(scope, global, Some(rp))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let step_ctx = v8::Array::new(scope, 3);
                let k9 = v8::Integer::new(scope, 9);
                step_ctx.set_index(scope, 0, k9.into());
                step_ctx.set_index(scope, 1, reader.into());
                step_ctx.set_index(scope, 2, writer.into());
                let step_fn = mk_fn(scope, cb_stream_runtime_cb, "", 1, step_ctx.into());
                if let Some(res) = call_method(scope, rp_p, "then", &[step_fn.into()]) {
                    rv.set(res);
                }
            }
        }
        11 => {
            let err = args.get(0);
            if let Some(writer) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, writer, "abort", &[err]);
            }
            scope.throw_exception(err);
        }
        12 => {
            if let Some(reader) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, reader, "releaseLock", &[]);
            }
            if let Some(writer) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, writer, "releaseLock", &[]);
            }
            if ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope))
            {
                scope.throw_exception(args.get(0));
            } else {
                rv.set(args.get(0));
            }
        }
        13 => {
            let Some(ws_rec) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let mkind = ctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            match mkind {
                0 => {
                    let mut ret_v = None;
                    if let Some(sink) = ws_rec
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, sink, "write").is_some_and(|v| v.is_function()) {
                            let ctrl = ws_rec
                                .get_index(scope, 2)
                                .unwrap_or_else(|| v8::undefined(scope).into());
                            let caught = {
                                v8::tc_scope!(let tc, scope);
                                ret_v = call_method(tc, sink, "write", &[args.get(0), ctrl]);
                                if tc.has_caught() {
                                    let ex = tc.exception();
                                    tc.reset();
                                    ex
                                } else {
                                    None
                                }
                            };
                            if let Some(e) = caught {
                                if let Some(p) = p_reject(scope, global, e) {
                                    rv.set(p);
                                }
                                return;
                            }
                        }
                    }
                    if let Some(p) = p_resolve(scope, global, ret_v) {
                        rv.set(p);
                    }
                }
                1 => {
                    let mut ret_v = None;
                    if let Some(sink) = ws_rec
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, sink, "close").is_some_and(|v| v.is_function()) {
                            let caught = {
                                v8::tc_scope!(let tc, scope);
                                ret_v = call_method(tc, sink, "close", &[]);
                                if tc.has_caught() {
                                    let ex = tc.exception();
                                    tc.reset();
                                    ex
                                } else {
                                    None
                                }
                            };
                            if let Some(e) = caught {
                                if let Some(p) = p_reject(scope, global, e) {
                                    rv.set(p);
                                }
                                return;
                            }
                        }
                    }
                    if let Some(p) = p_resolve(scope, global, ret_v) {
                        rv.set(p);
                    }
                }
                2 | 4 | 5 => {
                    if let Some(p) = p_resolve(scope, global, None) {
                        rv.set(p);
                    }
                }
                3 => {
                    let fv = v8::Boolean::new(scope, false);
                    ws_rec.set_index(scope, 1, fv.into());
                }
                6 => rv.set(v8::Integer::new(scope, 1).into()),
                _ => {}
            }
        }
        14 => {
            let sub = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let Some(rc_box) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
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
                }
                // 1: controller.enqueue(c2)
                1 => {
                    if let Some(rc) = get_rc(scope, rc_box) {
                        let _ = call_method(scope, rc, "enqueue", &[args.get(0)]);
                    }
                }
                // 2: controller.close()
                2 => {
                    if let Some(rc) = get_rc(scope, rc_box) {
                        let _ = call_method(scope, rc, "close", &[]);
                    }
                }
                // 3: controller.error(e)
                3 => {
                    if let Some(rc) = get_rc(scope, rc_box) {
                        let _ = call_method(scope, rc, "error", &[args.get(0)]);
                    }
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
                        return;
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
                            if let Some(p2) = call_method(scope, po, "catch", &[ef.into()]) {
                                rv.set(p2);
                            }
                        }
                    }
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
                        return;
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

                            if let Some(p2) =
                                call_method(scope, po, "then", &[ok_f.into(), er_f.into()])
                            {
                                rv.set(p2);
                                return;
                            }
                        }
                    }
                    if let Some(rc) = get_rc(scope, rc_box) {
                        let _ = call_method(scope, rc, "close", &[]);
                    }
                }
                // 6: async transform/flush error -> error readable & rethrow
                6 => {
                    let e = args.get(0);
                    if let Some(rc) = get_rc(scope, rc_box) {
                        let _ = call_method(scope, rc, "error", &[e]);
                    }
                    scope.throw_exception(e);
                }
                _ => {}
            }
        }
        15 => {
            // tee branch pull: ctx = [15, teeState]
            let Some(ts) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if ts
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope))
            {
                if let Some(p) = p_resolve(scope, global, None) {
                    rv.set(p);
                }
                return;
            }
            let Some(reader) = ts
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let tv = v8::Boolean::new(scope, true);
            ts.set_index(scope, 3, tv.into());
            let Some(rp) = call_method(scope, reader, "read", &[])
                .and_then(|v| p_resolve(scope, global, Some(v)))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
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

            if let Some(p2) = call_method(scope, rp, "then", &[f_ok.into(), f_er.into()]) {
                rv.set(p2);
            }
        }
        16 => {
            // tee read fulfilled: ctx = [16, teeState]
            let Some(ts) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let fv = v8::Boolean::new(scope, false);
            ts.set_index(scope, 3, fv.into());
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
                if let Some(c) = c1 {
                    let _ = call_method(scope, c, "close", &[]);
                }
                if let Some(c) = c2 {
                    let _ = call_method(scope, c, "close", &[]);
                }
            } else {
                let val = res_o
                    .and_then(|o| get_prop(scope, o, "value"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(c) = c1 {
                    let _ = call_method(scope, c, "enqueue", &[val]);
                }
                if let Some(c) = c2 {
                    let _ = call_method(scope, c, "enqueue", &[val]);
                }
            }
        }
        17 => {
            // tee read rejected: ctx = [17, teeState]
            let Some(ts) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let fv = v8::Boolean::new(scope, false);
            ts.set_index(scope, 3, fv.into());
            let err = args.get(0);
            for i in [1u32, 2u32] {
                if let Some(c) = ts
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, c, "error", &[err]);
                }
            }
        }
        18 => {
            // reader.closed executor: ctx = [18, closedBox]
            if let Some(cbox) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                cbox.set_index(scope, 1, args.get(0));
                cbox.set_index(scope, 2, args.get(1));
            }
        }
        _ => {}
    }
}

// =========================================================================
// ReadableStream
// =========================================================================

unsafe extern "C" fn cb_rs_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let source =
        Local::<v8::Object>::try_from(args.get(0)).unwrap_or_else(|_| v8::Object::new(scope));
    let this = args.this();

    let ctrl = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "ReadableStreamDefaultController")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ctrl.set_prototype(scope, p);
    }

    let rec = v8::Array::new(scope, 9);
    let q = v8::Array::new(scope, 0);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let pend = v8::Array::new(scope, 0);
    rec.set_index(scope, 0, source.into());
    rec.set_index(scope, 1, q.into());
    rec.set_index(scope, 2, fv.into());
    rec.set_index(scope, 3, nv.into());
    rec.set_index(scope, 4, fv.into());
    rec.set_index(scope, 5, fv.into());
    rec.set_index(scope, 6, pend.into());
    rec.set_index(scope, 7, ctrl.into());
    rec.set_index(scope, 8, nv.into());

    if let (Some(wm_rs), Some(wm_aux)) =
        (st_wm(scope, global, slot, 0), st_wm(scope, global, slot, 1))
    {
        wm_set(scope, wm_rs, this.into(), rec.into());
        wm_set(scope, wm_aux, ctrl.into(), this.into());
    }

    if get_prop(scope, source, "start").is_some_and(|v| v.is_function()) {
        let caught = {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, source, "start", &[ctrl.into()]);
            if tc.has_caught() {
                let ex = tc.exception();
                tc.reset();
                ex
            } else {
                None
            }
        };
        if let Some(e) = caught {
            ctrl_error_impl(scope, rec, e);
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_rs_locked(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let locked = rs_rec(scope, global, slot, args.this())
        .and_then(|r| r.get_index(scope, 4))
        .is_some_and(|v| v.boolean_value(scope));
    rv.set(v8::Boolean::new(scope, locked).into());
}

unsafe extern "C" fn cb_rs_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 3, packed & 7);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = rs_rec(scope, global, slot, this) else {
        return;
    };
    match kind {
        // 0: getReader()
        0 => {
            if rec
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope))
            {
                throw_type_error(
                    scope,
                    "Failed to execute 'getReader' on 'ReadableStream': ReadableStreamDefaultReader constructor can only accept readable streams that are not yet locked to a reader",
                );
                return;
            }
            let tv = v8::Boolean::new(scope, true);
            rec.set_index(scope, 4, tv.into());
            init_reader_closed_resolver(scope, global, rec);
            let reader = v8::Object::new(scope);
            if let Some(p) = get_prop(scope, global, "ReadableStreamDefaultReader")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
            {
                reader.set_prototype(scope, p);
            }
            if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
                wm_set(scope, wm_aux, reader.into(), this.into());
            }
            rv.set(reader.into());
        }
        // 1: cancel()
        1 => {
            if rec
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope))
            {
                let msg = v8_str(scope, "Cannot cancel a locked ReadableStream");
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            if let Some(p) = rs_cancel_impl(scope, global, rec, args.get(0)) {
                rv.set(p);
            }
        }
        // 2: pipeTo(dest)
        2 => {
            let Some(reader) = call_method(scope, this, "getReader", &[]) else {
                return;
            };
            let Ok(dest) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let Some(writer) = call_method(scope, dest, "getWriter", &[]) else {
                return;
            };
            let Some(start_p) =
                p_resolve(scope, global, None).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let go_ctx = v8::Array::new(scope, 3);
            let k10 = v8::Integer::new(scope, 10);
            go_ctx.set_index(scope, 0, k10.into());
            go_ctx.set_index(scope, 1, reader);
            go_ctx.set_index(scope, 2, writer);
            let go_fn = mk_fn(scope, cb_stream_runtime_cb, "", 0, go_ctx.into());

            let catch_ctx = v8::Array::new(scope, 3);
            let k11 = v8::Integer::new(scope, 11);
            catch_ctx.set_index(scope, 0, k11.into());
            catch_ctx.set_index(scope, 1, reader);
            catch_ctx.set_index(scope, 2, writer);
            let catch_fn = mk_fn(scope, cb_stream_runtime_cb, "", 1, catch_ctx.into());

            let fin_ok_ctx = v8::Array::new(scope, 4);
            let k12 = v8::Integer::new(scope, 12);
            let fv = v8::Boolean::new(scope, false);
            fin_ok_ctx.set_index(scope, 0, k12.into());
            fin_ok_ctx.set_index(scope, 1, reader);
            fin_ok_ctx.set_index(scope, 2, writer);
            fin_ok_ctx.set_index(scope, 3, fv.into());
            let fin_ok = mk_fn(scope, cb_stream_runtime_cb, "", 1, fin_ok_ctx.into());

            let fin_err_ctx = v8::Array::new(scope, 4);
            let tv = v8::Boolean::new(scope, true);
            fin_err_ctx.set_index(scope, 0, k12.into());
            fin_err_ctx.set_index(scope, 1, reader);
            fin_err_ctx.set_index(scope, 2, writer);
            fin_err_ctx.set_index(scope, 3, tv.into());
            let fin_err = mk_fn(scope, cb_stream_runtime_cb, "", 1, fin_err_ctx.into());

            if let Some(p1) = call_method(scope, start_p, "then", &[go_fn.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p2) = call_method(scope, p1, "catch", &[catch_fn.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(p3) =
                        call_method(scope, p2, "then", &[fin_ok.into(), fin_err.into()])
                    {
                        rv.set(p3);
                    }
                }
            }
        }
        // 3: pipeThrough(transform)
        3 => {
            let tf = Local::<v8::Object>::try_from(args.get(0)).ok();
            let out = tf
                .and_then(|t| get_prop(scope, t, "readable"))
                .filter(|v| v.boolean_value(scope));
            let Some(out) = out else {
                if let Some(ctor) = get_prop(scope, global, "ReadableStream")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    if let Some(rs) = ctor.new_instance(scope, &[]) {
                        rv.set(rs.into());
                    }
                }
                return;
            };
            let writable = tf
                .and_then(|t| get_prop(scope, t, "writable"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(p) = call_method(scope, this, "pipeTo", &[writable])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let nc = v8::Array::new(scope, 1);
                let k0 = v8::Integer::new(scope, 0);
                nc.set_index(scope, 0, k0.into());
                let noop = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
                let _ = call_method(scope, p, "catch", &[noop.into()]);
            }
            rv.set(out);
        }
        // 4: tee()
        4 => {
            let Some(rs_ctor) = get_prop(scope, global, "ReadableStream")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(reader) = call_method(scope, this, "getReader", &[]) else {
                return;
            };
            let tee_st = v8::Array::new(scope, 4);
            let nv = v8::null(scope);
            let fv = v8::Boolean::new(scope, false);
            tee_st.set_index(scope, 0, reader);
            tee_st.set_index(scope, 1, nv.into());
            tee_st.set_index(scope, 2, nv.into());
            tee_st.set_index(scope, 3, fv.into());
            let pair = v8::Array::new(scope, 2);
            for i in 0..2 {
                let sctx = v8::Array::new(scope, 3);
                let k8 = v8::Integer::new(scope, 8);
                let bi = v8::Integer::new_from_unsigned(scope, i);
                sctx.set_index(scope, 0, k8.into());
                sctx.set_index(scope, 1, tee_st.into());
                sctx.set_index(scope, 2, bi.into());
                let pctx = v8::Array::new(scope, 2);
                let k15 = v8::Integer::new(scope, 15);
                pctx.set_index(scope, 0, k15.into());
                pctx.set_index(scope, 1, tee_st.into());
                let src = v8::Object::new(scope);
                let sf = mk_fn(scope, cb_stream_runtime_cb, "start", 1, sctx.into());
                let pf = mk_fn(scope, cb_stream_runtime_cb, "pull", 1, pctx.into());
                set_prop(scope, src, "start", sf.into());
                set_prop(scope, src, "pull", pf.into());
                if let Some(rs) = rs_ctor.new_instance(scope, &[src.into()]) {
                    pair.set_index(scope, i, rs.into());
                }
            }
            rv.set(pair.into());
        }
        // 5: values()
        5 => {
            let Some(reader) = call_method(scope, this, "getReader", &[]) else {
                return;
            };
            let it = v8::Object::new(scope);
            let nctx = v8::Array::new(scope, 2);
            let k5 = v8::Integer::new(scope, 5);
            nctx.set_index(scope, 0, k5.into());
            nctx.set_index(scope, 1, reader);
            let next_f = mk_fn(scope, cb_stream_runtime_cb, "next", 0, nctx.into());

            let rctx = v8::Array::new(scope, 2);
            let k6 = v8::Integer::new(scope, 6);
            rctx.set_index(scope, 0, k6.into());
            rctx.set_index(scope, 1, reader);
            let ret_f = mk_fn(scope, cb_stream_runtime_cb, "return", 0, rctx.into());

            let actx = v8::Array::new(scope, 1);
            let k7 = v8::Integer::new(scope, 7);
            actx.set_index(scope, 0, k7.into());
            let self_f = mk_fn(scope, cb_stream_runtime_cb, "", 0, actx.into());

            set_prop(scope, it, "next", next_f.into());
            set_prop(scope, it, "return", ret_f.into());
            if let Some(oc) = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let sym = v8::Symbol::get_async_iterator(scope);
                let desc = v8::Object::new(scope);
                let tv = v8::Boolean::new(scope, true);
                let fl = v8::Boolean::new(scope, false);
                set_prop(scope, desc, "value", self_f.into());
                set_prop(scope, desc, "writable", tv.into());
                set_prop(scope, desc, "configurable", tv.into());
                set_prop(scope, desc, "enumerable", fl.into());
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[it.into(), sym.into(), desc.into()],
                );
            }
            rv.set(it.into());
        }
        _ => {}
    }
}

pub fn install_streams(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 3);
    let wm0 = new_wm(scope, global).unwrap();
    let wm1 = new_wm(scope, global).unwrap();
    let wm2 = new_wm(scope, global).unwrap();
    state.set_index(scope, 0, wm0.into());
    state.set_index(scope, 1, wm1.into());
    state.set_index(scope, 2, wm2.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    if get_prop(scope, global, "ReadableStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_rs_ctor, "ReadableStream", 0, slot_v);
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        def_acc_data(scope, proto, "locked", cb_rs_locked, None, Some(slot_v));
        let mut values_fn = None;
        for (name, len, k) in [
            ("getReader", 0, 0),
            ("cancel", 0, 1),
            ("pipeTo", 1, 2),
            ("pipeThrough", 1, 3),
            ("tee", 0, 4),
            ("values", 0, 5),
        ] {
            let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 3) | k).into();
            let f = mk_fn(scope, cb_rs_method, name, len, d);
            set_prop(scope, proto, name, f.into());
            if k == 5 {
                values_fn = Some(f);
            }
        }
        if let (Some(vf), Some(oc)) = (
            values_fn,
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            let sym = v8::Symbol::get_async_iterator(scope);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, desc, "value", vf.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "configurable", tv.into());
            set_prop(scope, desc, "enumerable", fl.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[proto.into(), sym.into(), desc.into()],
            );
        }
        set_prop(scope, global, "ReadableStream", ctor.into());
    }

    // ReadableStreamDefaultController
    {
        let ctor = mk_ctor(
            scope,
            cb_rs_ctrl_ctor,
            "ReadableStreamDefaultController",
            0,
            undef,
        );
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        def_acc_data(scope, proto, "desiredSize", cb_rs_ctrl_desired, None, None);
        for (name, len, k) in [("close", 0, 0), ("enqueue", 1, 1), ("error", 1, 2)] {
            let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
            let f = mk_fn(scope, cb_rs_ctrl_method, name, len, d);
            set_prop(scope, proto, name, f.into());
        }
        set_prop(
            scope,
            global,
            "ReadableStreamDefaultController",
            ctor.into(),
        );
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // ReadableStreamDefaultReader
    {
        let ctor = mk_ctor(
            scope,
            cb_rs_reader_ctor,
            "ReadableStreamDefaultReader",
            1,
            slot_v,
        );
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        for (name, len, k) in [("read", 0, 0), ("releaseLock", 0, 1), ("cancel", 0, 2)] {
            let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
            let f = mk_fn(scope, cb_rs_reader_method, name, len, d);
            set_prop(scope, proto, name, f.into());
        }
        def_acc_data(
            scope,
            proto,
            "closed",
            cb_rs_reader_closed,
            None,
            Some(slot_v),
        );
        set_prop(scope, global, "ReadableStreamDefaultReader", ctor.into());
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    install_writable_transform(scope, global, slot, slot_v, undef);
}
