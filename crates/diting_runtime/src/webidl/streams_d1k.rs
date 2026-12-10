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
use super::streams_ts_d1k::{cb_ts_ctor, handle_ts_runtime_cb};
use super::streams_wt_d1k::{
    cb_rs_ctrl_ctor, cb_rs_ctrl_desired, cb_rs_ctrl_method, cb_rs_reader_closed, cb_rs_reader_ctor,
    cb_rs_reader_method, cb_ws_ctor, cb_ws_ctrl_ctor, cb_ws_ctrl_error, cb_ws_locked, cb_ws_method,
    handle_tee_runtime_cb, install_writable_transform,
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
// 0: rs_state WeakMap (ReadableStream -> Array[0:source, 1:queue, 2:closed, 3:errored, 4:locked, 5:pulling, 6:pendingReads, 7:controller, 8:closedBox, 9:pullAgain, 10:disturbed, 11:isBytes, 12:hwm, 13:sizeFn, 14:queueSizes, 15:queueTotal, 16:started, 17:closeRequested])
// 1: rs_stream WeakMap (Controller | Reader -> ReadableStream)
// 2: ws_state WeakMap (WritableStream -> Array[0:sink, 1:locked, 2:controller, 3:tail, 4:err, 5:abortCtrl, 6:hwm, 7:sizeFn, 8:queueTotal, 9:readyBox, 10:backpressure, 11:closed])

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

fn rs_rec_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:rs_rec");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn is_rs_disturbed(
    scope: &mut v8::PinScope<'_, '_>,
    stream: Local<'_, v8::Object>,
) -> bool {
    let pk = rs_rec_priv_key(scope);
    stream
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|rec| rec.get_index(scope, 10))
        .is_some_and(|v| v.boolean_value(scope))
}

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

pub(crate) fn ctrl_enqueue_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Array>,
    chunk: Local<'s, v8::Value>,
) {
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
        || rec
            .get_index(scope, 17)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let mut chunk = chunk;
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        if let Ok(abv) = Local::<v8::ArrayBufferView>::try_from(chunk) {
            let off = abv.byte_offset();
            let blen = abv.byte_length();
            if let Some(ab) = abv.buffer(scope) {
                if let Some(transferred) = call_method(scope, ab.into(), "transfer", &[])
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
                {
                    if let Some(u8v) = v8::Uint8Array::new(scope, transferred, off, blen) {
                        chunk = u8v.into();
                    }
                }
            }
        }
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
                    let global = scope.get_current_context().global(scope);
                    rs_pull_if_needed(scope, global, rec);
                    return;
                }
            }
        }
    }
    if let Some(q) = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let mut chunk_sz = 1.0_f64;
        if let Some(sfn) = rec
            .get_index(scope, 13)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            v8::tc_scope!(let tc, scope);
            let sv = sfn.call(tc, undef, &[chunk]);
            if tc.has_caught() {
                if let Some(ex) = tc.exception() {
                    tc.reset();
                    ctrl_error_impl(tc, rec, ex);
                }
                return;
            }
            if let Some(n) = sv.and_then(|v| v.number_value(tc)) {
                chunk_sz = n;
            }
        }
        let len = q.length();
        q.set_index(scope, len, chunk);
        if let Some(qs) = rec
            .get_index(scope, 14)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let sz_v = v8::Number::new(scope, chunk_sz);
            qs.set_index(scope, len, sz_v.into());
        }
        let cur_tot = rec
            .get_index(scope, 15)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let new_tot = v8::Number::new(scope, cur_tot + chunk_sz);
        rec.set_index(scope, 15, new_tot.into());
    }
    let global = scope.get_current_context().global(scope);
    rs_pull_if_needed(scope, global, rec);
}

pub(crate) fn rs_pull_if_needed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
        || rec
            .get_index(scope, 17)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if !rec
        .get_index(scope, 16)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let has_pending = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|p| p.length() > 0);
    let has_desired = rs_desired_size(scope, rec).is_some_and(|d| d > 0.0);
    if !has_pending && !has_desired {
        return;
    }
    let has_pull = rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|s| get_prop(scope, s, "pull"))
        .is_some_and(|v| v.is_function());
    if !has_pull {
        return;
    }
    if rec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let tv = v8::Boolean::new(scope, true);
        rec.set_index(scope, 9, tv.into());
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 5, tv.into());
    rec.set_index(scope, 9, fv.into());

    let (pull_ret, caught) = {
        v8::tc_scope!(let tc, scope);
        let ret = if let (Some(src), Some(ctrl)) = (
            rec.get_index(tc, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            rec.get_index(tc, 7),
        ) {
            call_method(tc, src, "pull", &[ctrl])
        } else {
            None
        };
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            (None, ex)
        } else {
            (ret, None)
        }
    };
    if let Some(e) = caught {
        rec.set_index(scope, 5, fv.into());
        rec.set_index(scope, 9, fv.into());
        ctrl_error_impl(scope, rec, e);
        return;
    }
    let Some(pr) =
        p_resolve(scope, global, pull_ret).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rec.set_index(scope, 5, fv.into());
        return;
    };
    let c2 = v8::Array::new(scope, 2);
    let k2 = v8::Integer::new(scope, 2);
    c2.set_index(scope, 0, k2.into());
    c2.set_index(scope, 1, rec.into());
    let f2 = mk_fn(scope, cb_stream_runtime_cb, "", 0, c2.into());

    let c3 = v8::Array::new(scope, 2);
    let k3 = v8::Integer::new(scope, 3);
    c3.set_index(scope, 0, k3.into());
    c3.set_index(scope, 1, rec.into());
    let f3 = mk_fn(scope, cb_stream_runtime_cb, "", 1, c3.into());

    let _ = call_method(scope, pr, "then", &[f2.into(), f3.into()]);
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
            let pull_again = rec
                .get_index(scope, 9)
                .is_some_and(|v| v.boolean_value(scope));
            rec.set_index(scope, 5, fv.into());
            rec.set_index(scope, 9, fv.into());
            if pull_again {
                rs_pull_if_needed(scope, global, rec);
            }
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
            rec.set_index(scope, 9, fv.into());
            ctrl_error_impl(scope, rec, args.get(0));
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
            let (Some(reader), Some(writer), Some(pbox)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 3)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) else {
                return;
            };
            let err_ctx = v8::Array::new(scope, 4);
            let k11 = v8::Integer::new(scope, 11);
            err_ctx.set_index(scope, 0, k11.into());
            err_ctx.set_index(scope, 1, reader.into());
            err_ctx.set_index(scope, 2, writer.into());
            err_ctx.set_index(scope, 3, pbox.into());
            let err_fn = mk_fn(scope, cb_stream_runtime_cb, "", 1, err_ctx.into());

            let done = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|r| get_prop(scope, r, "done"))
                .is_some_and(|v| v.boolean_value(scope));
            if done {
                let cp = call_method(scope, writer, "close", &[]);
                if let Some(cp_p) =
                    p_resolve(scope, global, cp).and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nc = v8::Array::new(scope, 1);
                    let k0 = v8::Integer::new(scope, 0);
                    nc.set_index(scope, 0, k0.into());
                    let noop = mk_fn(scope, cb_stream_runtime_cb, "", 0, nc.into());
                    let fin_ctx = v8::Array::new(scope, 4);
                    let k12 = v8::Integer::new(scope, 12);
                    fin_ctx.set_index(scope, 0, k12.into());
                    fin_ctx.set_index(scope, 1, reader.into());
                    fin_ctx.set_index(scope, 2, writer.into());
                    fin_ctx.set_index(scope, 3, pbox.into());
                    let fin_fn = mk_fn(scope, cb_stream_runtime_cb, "", 0, fin_ctx.into());
                    if let Some(cp_w) =
                        call_method(scope, cp_p, "then", &[noop.into(), err_fn.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, cp_w, "then", &[fin_fn.into(), err_fn.into()]);
                    }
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
                let next_ctx = v8::Array::new(scope, 5);
                let k10 = v8::Integer::new(scope, 10);
                let fv = v8::Boolean::new(scope, false);
                next_ctx.set_index(scope, 0, k10.into());
                next_ctx.set_index(scope, 1, reader.into());
                next_ctx.set_index(scope, 2, writer.into());
                next_ctx.set_index(scope, 3, fv.into());
                next_ctx.set_index(scope, 4, pbox.into());
                let next_fn = mk_fn(scope, cb_stream_runtime_cb, "", 0, next_ctx.into());
                let _ = call_method(scope, wp_p, "then", &[next_fn.into(), err_fn.into()]);
            }
        }
        10 => {
            let (Some(reader), Some(writer), Some(pbox)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) else {
                return;
            };
            let err_ctx = v8::Array::new(scope, 4);
            let k11 = v8::Integer::new(scope, 11);
            err_ctx.set_index(scope, 0, k11.into());
            err_ctx.set_index(scope, 1, reader.into());
            err_ctx.set_index(scope, 2, writer.into());
            err_ctx.set_index(scope, 3, pbox.into());
            let err_fn = mk_fn(scope, cb_stream_runtime_cb, "", 1, err_ctx.into());

            let after_ready = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            if !after_ready {
                let desired = get_prop(scope, writer, "desiredSize")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(1.0);
                if desired <= 0.0 {
                    if let Some(ready_p) = get_prop(scope, writer, "ready")
                        .and_then(|v| p_resolve(scope, global, Some(v)))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let retry_ctx = v8::Array::new(scope, 5);
                        let k10 = v8::Integer::new(scope, 10);
                        let tv = v8::Boolean::new(scope, true);
                        retry_ctx.set_index(scope, 0, k10.into());
                        retry_ctx.set_index(scope, 1, reader.into());
                        retry_ctx.set_index(scope, 2, writer.into());
                        retry_ctx.set_index(scope, 3, tv.into());
                        retry_ctx.set_index(scope, 4, pbox.into());
                        let retry_fn = mk_fn(scope, cb_stream_runtime_cb, "", 0, retry_ctx.into());
                        let _ =
                            call_method(scope, ready_p, "then", &[retry_fn.into(), err_fn.into()]);
                        return;
                    }
                }
            }
            let Some(rp) = call_method(scope, reader, "read", &[]) else {
                return;
            };
            if let Some(rp_p) = p_resolve(scope, global, Some(rp))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let step_ctx = v8::Array::new(scope, 4);
                let k9 = v8::Integer::new(scope, 9);
                step_ctx.set_index(scope, 0, k9.into());
                step_ctx.set_index(scope, 1, reader.into());
                step_ctx.set_index(scope, 2, writer.into());
                step_ctx.set_index(scope, 3, pbox.into());
                let step_fn = mk_fn(scope, cb_stream_runtime_cb, "", 1, step_ctx.into());
                let _ = call_method(scope, rp_p, "then", &[step_fn.into(), err_fn.into()]);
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
                let _ = call_method(tc, writer, "releaseLock", &[]);
            }
            if let Some(reader) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, reader, "releaseLock", &[]);
            }
            if let Some(rej) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 2))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = rej.call(scope, undef, &[err]);
            }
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
            if let Some(res) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|b| b.get_index(scope, 1))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = res.call(scope, undef, &[undef]);
            }
        }
        13 => {
            if let Some(res) =
                super::streams_wt_d1k::handle_ws_runtime_cb(scope, global, ctx, &args)
            {
                rv.set(res);
            }
        }
        14 => {
            if let Some(res) = handle_ts_runtime_cb(scope, global, ctx, &args) {
                rv.set(res);
            }
        }
        15 | 16 | 17 | 19 => {
            if let Some(res) = handle_tee_runtime_cb(scope, global, ctx, kind, &args) {
                rv.set(res);
            }
        }
        18 => {
            // reader.closed / writer.ready executor: ctx = [18, box]
            if let Some(cbox) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                cbox.set_index(scope, 1, args.get(0));
                cbox.set_index(scope, 2, args.get(1));
            }
        }
        20 => {
            // ReadableStream start settled: ctx = [20, rec]
            if let Some(rec) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let tv = v8::Boolean::new(scope, true);
                rec.set_index(scope, 16, tv.into());
                rs_pull_if_needed(scope, global, rec);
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

    let is_bytes = get_prop(scope, source, "type")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "bytes");
    if is_bytes {
        let bt = v8::Boolean::new(scope, true);
        super::htmlelem_core_d2::def_own_hidden(scope, ctrl, "_isByteCtrl", bt.into());
    }
    let rec = v8::Array::new(scope, 18);
    let q = v8::Array::new(scope, 0);
    let qs = v8::Array::new(scope, 0);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let pend = v8::Array::new(scope, 0);
    let strat = Local::<v8::Object>::try_from(args.get(1)).ok();
    let hwm = strat
        .and_then(|s| get_prop(scope, s, "highWaterMark"))
        .filter(|v| !v.is_undefined())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(if is_bytes { 0.0 } else { 1.0 });
    let size_fn: Local<v8::Value> = strat
        .and_then(|s| get_prop(scope, s, "size"))
        .filter(|v| v.is_function())
        .unwrap_or_else(|| nv.into());
    rec.set_index(scope, 0, source.into());
    rec.set_index(scope, 1, q.into());
    rec.set_index(scope, 2, fv.into());
    rec.set_index(scope, 3, nv.into());
    rec.set_index(scope, 4, fv.into());
    rec.set_index(scope, 5, fv.into());
    rec.set_index(scope, 6, pend.into());
    rec.set_index(scope, 7, ctrl.into());
    rec.set_index(scope, 8, nv.into());
    rec.set_index(scope, 9, fv.into());
    rec.set_index(scope, 10, fv.into());
    let bv = v8::Boolean::new(scope, is_bytes);
    rec.set_index(scope, 11, bv.into());
    let hwm_v = v8::Number::new(scope, hwm);
    let zero_v = v8::Number::new(scope, 0.0);
    rec.set_index(scope, 12, hwm_v.into());
    rec.set_index(scope, 13, size_fn);
    rec.set_index(scope, 14, qs.into());
    rec.set_index(scope, 15, zero_v.into());
    rec.set_index(scope, 16, fv.into());
    rec.set_index(scope, 17, fv.into());
    let pk = rs_rec_priv_key(scope);
    let _ = this.set_private(scope, pk, rec.into());

    if let (Some(wm_rs), Some(wm_aux)) =
        (st_wm(scope, global, slot, 0), st_wm(scope, global, slot, 1))
    {
        wm_set(scope, wm_rs, this.into(), rec.into());
        wm_set(scope, wm_aux, ctrl.into(), this.into());
    }

    let mut start_ret = None;
    let mut start_threw = false;
    if get_prop(scope, source, "start").is_some_and(|v| v.is_function()) {
        let (sr, caught) = {
            v8::tc_scope!(let tc, scope);
            let r = call_method(tc, source, "start", &[ctrl.into()]);
            if tc.has_caught() {
                let ex = tc.exception();
                tc.reset();
                (None, ex)
            } else {
                (r, None)
            }
        };
        if let Some(e) = caught {
            start_threw = true;
            ctrl_error_impl(scope, rec, e);
        } else {
            start_ret = sr;
        }
    }
    if !start_threw {
        if let Some(sp) =
            p_resolve(scope, global, start_ret).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let c20 = v8::Array::new(scope, 2);
            let k20 = v8::Integer::new(scope, 20);
            c20.set_index(scope, 0, k20.into());
            c20.set_index(scope, 1, rec.into());
            let f_ok = mk_fn(scope, cb_stream_runtime_cb, "", 0, c20.into());

            let c3 = v8::Array::new(scope, 2);
            let k3 = v8::Integer::new(scope, 3);
            c3.set_index(scope, 0, k3.into());
            c3.set_index(scope, 1, rec.into());
            let f_err = mk_fn(scope, cb_stream_runtime_cb, "", 1, c3.into());
            let _ = call_method(scope, sp, "then", &[f_ok.into(), f_err.into()]);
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
            let is_byob = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| get_prop(scope, o, "mode"))
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "byob");
            let tv = v8::Boolean::new(scope, true);
            rec.set_index(scope, 4, tv.into());
            init_reader_closed_resolver(scope, global, rec);
            let reader = v8::Object::new(scope);
            if is_byob {
                super::htmlelem_core_d2::def_own_hidden(scope, reader, "_isByob", tv.into());
            }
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
            let (Some(pctor), Some(start_p)) = (
                get_prop(scope, global, "Promise")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                p_resolve(scope, global, None).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            let pbox = v8::Array::new(scope, 3);
            let ec = v8::Array::new(scope, 2);
            let k18 = v8::Integer::new(scope, 18);
            ec.set_index(scope, 0, k18.into());
            ec.set_index(scope, 1, pbox.into());
            let exec = mk_fn(scope, cb_stream_runtime_cb, "", 2, ec.into());
            let Some(out_p) = pctor.new_instance(scope, &[exec.into()]) else {
                return;
            };
            pbox.set_index(scope, 0, out_p.into());

            let go_ctx = v8::Array::new(scope, 5);
            let k10 = v8::Integer::new(scope, 10);
            let fv = v8::Boolean::new(scope, false);
            go_ctx.set_index(scope, 0, k10.into());
            go_ctx.set_index(scope, 1, reader);
            go_ctx.set_index(scope, 2, writer);
            go_ctx.set_index(scope, 3, fv.into());
            go_ctx.set_index(scope, 4, pbox.into());
            let go_fn = mk_fn(scope, cb_stream_runtime_cb, "", 0, go_ctx.into());

            let err_ctx = v8::Array::new(scope, 4);
            let k11 = v8::Integer::new(scope, 11);
            err_ctx.set_index(scope, 0, k11.into());
            err_ctx.set_index(scope, 1, reader);
            err_ctx.set_index(scope, 2, writer);
            err_ctx.set_index(scope, 3, pbox.into());
            let err_fn = mk_fn(scope, cb_stream_runtime_cb, "", 1, err_ctx.into());

            let _ = call_method(scope, start_p, "then", &[go_fn.into(), err_fn.into()]);
            rv.set(out_p.into());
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
            let (Some(rs_ctor), Some(p_ctor)) = (
                get_prop(scope, global, "ReadableStream")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                get_prop(scope, global, "Promise")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) else {
                return;
            };
            let Some(reader) = call_method(scope, this, "getReader", &[]) else {
                return;
            };
            let cbox = v8::Array::new(scope, 3);
            let ec = v8::Array::new(scope, 2);
            let k18 = v8::Integer::new(scope, 18);
            ec.set_index(scope, 0, k18.into());
            ec.set_index(scope, 1, cbox.into());
            let exec = mk_fn(scope, cb_stream_runtime_cb, "", 2, ec.into());
            if let Some(cp) = p_ctor.new_instance(scope, &[exec.into()]) {
                cbox.set_index(scope, 0, cp.into());
            }
            let tee_st = v8::Array::new(scope, 14);
            let nv = v8::null(scope);
            let fv = v8::Boolean::new(scope, false);
            let undef = v8::undefined(scope);
            let slot_v = v8::Integer::new(scope, slot);
            tee_st.set_index(scope, 0, reader);
            tee_st.set_index(scope, 1, nv.into());
            tee_st.set_index(scope, 2, nv.into());
            tee_st.set_index(scope, 3, fv.into());
            tee_st.set_index(scope, 4, fv.into());
            tee_st.set_index(scope, 5, fv.into());
            tee_st.set_index(scope, 6, fv.into());
            tee_st.set_index(scope, 7, undef.into());
            tee_st.set_index(scope, 8, undef.into());
            tee_st.set_index(scope, 9, cbox.into());
            tee_st.set_index(scope, 10, nv.into());
            tee_st.set_index(scope, 11, nv.into());
            tee_st.set_index(scope, 12, fv.into());
            tee_st.set_index(scope, 13, slot_v.into());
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
                let cctx = v8::Array::new(scope, 3);
                let k19 = v8::Integer::new(scope, 19);
                cctx.set_index(scope, 0, k19.into());
                cctx.set_index(scope, 1, tee_st.into());
                cctx.set_index(scope, 2, bi.into());
                let src = v8::Object::new(scope);
                let sf = mk_fn(scope, cb_stream_runtime_cb, "start", 1, sctx.into());
                let pf = mk_fn(scope, cb_stream_runtime_cb, "pull", 1, pctx.into());
                let cf = mk_fn(scope, cb_stream_runtime_cb, "cancel", 1, cctx.into());
                set_prop(scope, src, "start", sf.into());
                set_prop(scope, src, "pull", pf.into());
                set_prop(scope, src, "cancel", cf.into());
                if let Some(rs) = rs_ctor.new_instance(scope, &[src.into()]) {
                    tee_st.set_index(scope, 10 + i, rs.into());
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
        def_acc_data(
            scope,
            proto,
            "desiredSize",
            cb_rs_ctrl_desired,
            None,
            Some(slot_v),
        );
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
