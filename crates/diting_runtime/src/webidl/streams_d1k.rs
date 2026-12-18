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
use super::streams_byob_d1k::{
    install_byob_interfaces, maybe_setup_auto_allocate, streams_byob_external_refs,
    try_fill_byob_from_enqueue,
};
use super::streams_pipe_d1k::{
    handle_pipe_runtime_cb, handle_tee_clone_step, parse_pipe_options, rs_pipe_to_start,
};
use super::streams_qs_d1k::{
    compute_chunk_size, convert_queuing_strategy_idl, def_data_prop, extract_high_water_mark,
    handle_tee_runtime_cb, install_queuing_strategies_on, null_proto_obj, p_reject_native, p_then2,
    seal_ctor_proto,
};
use super::streams_reader_d1k::{
    async_iter_priv_key, cb_rs_ctrl_ctor, cb_rs_ctrl_desired, cb_rs_ctrl_method, cb_rs_from,
    cb_rs_reader_closed, cb_rs_reader_ctor, cb_rs_reader_method, create_rs_async_iter_proto,
    handle_rs_from_runtime_cb, reader_cache_closed, settle_pending_read_ok,
    streams_reader_external_refs,
};
use super::streams_ts_d1k::{cb_ts_ctor, handle_ts_runtime_cb};
use super::streams_wt_d1k::{
    cb_ts_ctrl_member, cb_ws_ctor, cb_ws_ctrl_ctor, cb_ws_ctrl_error, cb_ws_ctrl_signal,
    cb_ws_locked, cb_ws_method, install_writable_transform,
};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

pub(crate) fn streams_d1k_external_refs() -> Vec<RawCb> {
    let mut refs: Vec<RawCb> = vec![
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
        cb_ws_ctrl_signal,
        cb_ts_ctrl_member,
        cb_ws_ctor,
        cb_ws_locked,
        cb_ws_method,
        cb_ts_ctor,
        cb_stream_runtime_cb,
    ];
    refs.extend(streams_byob_external_refs());
    refs.extend(streams_reader_external_refs());
    refs
}

// Shared Streams WeakMap slot layout (Array len 3):
// 0: rs_state WeakMap (ReadableStream -> Array[0:source, 1:queue, 2:closed, 3:errored, 4:locked, 5:pulling, 6:pendingReads, 7:controller, 8:closedBox, 9:pullAgain, 10:disturbed, 11:isBytes, 12:hwm, 13:sizeFn, 14:queueSizes, 15:queueTotal, 16:started, 17:closeRequested])
// 1: rs_stream WeakMap (Controller | Reader -> ReadableStream)
// 2: ws_state WeakMap (WritableStream -> Array[0:sink, 1:locked, 2:controller, 3:tail, 4:err, 5:abortCtrl, 6:hwm, 7:sizeFn, 8:queueTotal, 9:readyBox, 10:backpressure, 11:closed])

pub(crate) use super::streams_ts_d1k::{
    ctrl_close_impl, ctrl_error_impl, init_reader_closed_resolver, rs_desired_size,
    rs_finalize_close,
};

/// WHATWG Streams §4.3.7 `ReadableStreamCancel(stream, reason)`:
/// Step 1 marks `stream.[[disturbed]]` as `true` before checking whether the
/// stream is already closed or errored.
pub(crate) fn rs_cancel_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    reason: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 10, tv.into());
    super::streams_ts_d1k::rs_cancel_impl(scope, global, rec, reason)
}

fn rs_rec_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:rs_rec");
    v8::Private::for_api(scope, Some(k))
}

fn streams_slot_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:streams_slot");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn rs_tee_clone_branch2<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    stream: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let pk = streams_slot_priv_key(scope);
    let slot = global.get_private(scope, pk)?.int32_value(scope)?;
    let rec = rs_rec(scope, global, slot, stream)?;
    rs_tee_inner(scope, global, slot, stream, rec, true)
}

pub(crate) fn attach_tee_closed_watcher(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Array>,
    tee_st: Local<'_, v8::Array>,
) {
    let next_gen = tee_st
        .get_index(scope, 22)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .wrapping_add(1);
    let gen_v = v8::Integer::new(scope, next_gen);
    tee_st.set_index(scope, 22, gen_v.into());
    if let Some(rc_p) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 0))
    {
        let ok_c = v8::Array::new(scope, 1);
        ok_c.set_index(scope, 0, v8::Integer::new(scope, 0).into());
        let noop = mk_fn(scope, cb_stream_runtime_cb, "", 0, ok_c.into());
        let er_c = v8::Array::new(scope, 4);
        er_c.set_index(scope, 0, v8::Integer::new(scope, 17).into());
        er_c.set_index(scope, 1, tee_st.into());
        er_c.set_index(scope, 2, v8::Boolean::new(scope, true).into());
        er_c.set_index(scope, 3, gen_v.into());
        let on_err = mk_fn(scope, cb_stream_runtime_cb, "", 1, er_c.into());
        if let Some(p) = p_then2(scope, Some(rc_p), noop, on_err) {
            p.mark_as_handled();
        }
    }
}

fn rs_tee_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    this: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    clone_branch2: bool,
) -> Option<Local<'s, v8::Array>> {
    let rs_ctor = st_ctor(scope, global, slot, 3)?;
    let is_byte = rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope));
    let reader = rs_create_reader(scope, global, slot, this, rec, false)?;
    let cbox = super::streams_ts_d1k::mk_resolver_box(scope)?;
    let tee_st = v8::Array::new(scope, 23);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    let undef = v8::undefined(scope);
    let slot_v = v8::Integer::new(scope, slot);
    tee_st.set_index(scope, 0, reader.into());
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
    tee_st.set_index(scope, 14, v8::Boolean::new(scope, clone_branch2).into());
    tee_st.set_index(scope, 15, rec.into());
    tee_st.set_index(scope, 16, v8::Boolean::new(scope, is_byte).into());
    tee_st.set_index(scope, 17, nv.into());
    tee_st.set_index(scope, 18, fv.into());
    tee_st.set_index(scope, 19, this.into());
    tee_st.set_index(scope, 20, fv.into());
    tee_st.set_index(scope, 21, fv.into());
    tee_st.set_index(scope, 22, v8::Integer::new(scope, 0).into());
    let pair = v8::Array::new(scope, 2);
    for i in 0..2 {
        let sctx = v8::Array::new(scope, 3);
        let k8 = v8::Integer::new(scope, 8);
        let bi = v8::Integer::new_from_unsigned(scope, i);
        sctx.set_index(scope, 0, k8.into());
        sctx.set_index(scope, 1, tee_st.into());
        sctx.set_index(scope, 2, bi.into());
        let pctx = v8::Array::new(scope, 3);
        let k15 = v8::Integer::new(scope, 15);
        pctx.set_index(scope, 0, k15.into());
        pctx.set_index(scope, 1, tee_st.into());
        pctx.set_index(scope, 2, bi.into());
        let cctx = v8::Array::new(scope, 3);
        let k19 = v8::Integer::new(scope, 19);
        cctx.set_index(scope, 0, k19.into());
        cctx.set_index(scope, 1, tee_st.into());
        cctx.set_index(scope, 2, bi.into());
        let src = null_proto_obj(scope);
        if is_byte {
            let bstr = v8_str(scope, "bytes");
            def_data_prop(scope, src, "type", bstr.into());
        }
        let sf = mk_fn(scope, cb_stream_runtime_cb, "start", 1, sctx.into());
        let pf = mk_fn(scope, cb_stream_runtime_cb, "pull", 1, pctx.into());
        let cf = mk_fn(scope, cb_stream_runtime_cb, "cancel", 1, cctx.into());
        def_data_prop(scope, src, "start", sf.into());
        def_data_prop(scope, src, "pull", pf.into());
        def_data_prop(scope, src, "cancel", cf.into());
        if let Some(rs) = rs_ctor.new_instance(scope, &[src.into()]) {
            tee_st.set_index(scope, 10 + i, rs.into());
            pair.set_index(scope, i, rs.into());
        }
    }
    // WHATWG Streams §4.2.19: upon rejection of reader.[[closedPromise]],
    // immediately error both tee branches and resolve cancelPromise.
    attach_tee_closed_watcher(scope, rec, tee_st);
    Some(pair)
}

pub(crate) fn rs_rec_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    stream: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let pk = rs_rec_priv_key(scope);
    stream
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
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

use super::v8_util::read_slot_arr as st_arr;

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

pub(crate) fn st_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    idx: u32,
) -> Option<Local<'s, v8::Function>> {
    st_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, idx))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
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
    def_data_prop(scope, o, "value", val);
    def_data_prop(scope, o, "done", dv.into());
    o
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
        throw_type_error(
            scope,
            "Failed to execute 'enqueue' on 'ReadableStreamDefaultController': Cannot enqueue a chunk into a closed or errored readable stream",
        );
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
            let Some(ab) = abv.buffer(scope) else {
                throw_type_error(
                    scope,
                    "Failed to execute 'enqueue' on 'ReadableByteStreamController': Cannot transfer a SharedArrayBuffer.",
                );
                return;
            };
            if ab.was_detached() || !ab.is_detachable() {
                throw_type_error(
                    scope,
                    "Failed to execute 'enqueue' on 'ReadableByteStreamController': Cannot transfer a detached or non-transferable ArrayBuffer.",
                );
                return;
            }
            let transferred = {
                v8::tc_scope!(let tc, scope);
                let t = call_method(tc, ab.into(), "transfer", &[])
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok());
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(t)
                }
            };
            match transferred {
                Ok(Some(t_ab)) => {
                    if let Some(u8v) = v8::Uint8Array::new(scope, t_ab, off, blen) {
                        chunk = u8v.into();
                    }
                }
                Ok(None) => {
                    throw_type_error(
                        scope,
                        "Failed to execute 'enqueue' on 'ReadableByteStreamController': ArrayBuffer is not transferable.",
                    );
                    return;
                }
                Err(Some(ex)) => {
                    scope.throw_exception(ex);
                    return;
                }
                Err(None) => {
                    throw_type_error(
                        scope,
                        "Failed to execute 'enqueue' on 'ReadableByteStreamController': ArrayBuffer is not transferable.",
                    );
                    return;
                }
            }
        }
        let global = scope.get_current_context().global(scope);
        if try_fill_byob_from_enqueue(scope, global, rec, chunk) {
            return;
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
                settle_pending_read_ok(scope, w, chunk, false);
                let global = scope.get_current_context().global(scope);
                rs_pull_if_needed(scope, global, rec);
                return;
            }
        }
    }
    if let Some(q) = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let sfn = rec
            .get_index(scope, 13)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let chunk_sz = match compute_chunk_size(scope, sfn, chunk) {
            Ok(sz) => sz,
            Err(ex) => {
                ctrl_error_impl(scope, rec, ex);
                scope.throw_exception(ex);
                return;
            }
        };
        // WHATWG Streams §4.2.5 step 10: after size(chunk), only abort enqueue
        // if stream state is no longer readable (closed/errored), NOT if
        // closeRequested (rec[17]) became true during size().
        if rec
            .get_index(scope, 2)
            .is_some_and(|v| v.boolean_value(scope))
        {
            return;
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
    _global: Local<'_, v8::Object>,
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
        .is_some_and(|p| p.length() > 0)
        || rec
            .get_index(scope, 21)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .is_some_and(|p| p.length() > 0);
    let has_desired = rs_desired_size(scope, rec).is_some_and(|d| d > 0.0);
    if !has_pending && !has_desired {
        return;
    }
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        maybe_setup_auto_allocate(scope, _global, rec);
    }
    let pull_fn = rec
        .get_index(scope, 19)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            rec.get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|s| get_prop(scope, s, "pull"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        });
    let Some(pfn) = pull_fn else {
        return;
    };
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
        let ret = if let (Some(src), Some(ctrl)) = (rec.get_index(tc, 0), rec.get_index(tc, 7)) {
            pfn.call(tc, src, &[ctrl])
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

    if p_then2(scope, pull_ret, f2, f3).is_none() {
        rec.set_index(scope, 5, fv.into());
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
        21 => {
            if let Some(v) = ctx.get_index(scope, 1) {
                rv.set(v);
            }
        }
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
        22 => {
            handle_pipe_runtime_cb(scope, global, ctx, &args);
        }
        23 => {
            if let Some(res) = handle_rs_from_runtime_cb(scope, global, ctx, &args) {
                rv.set(res);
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
            if kind == 16 {
                if let Some(ts) = ctx
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    if ts
                        .get_index(scope, 14)
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        if let Some(res) = handle_tee_clone_step(scope, global, ctx, ts, &args) {
                            rv.set(res);
                        }
                        return;
                    }
                }
            }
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
        24 => {
            // tee cancel forwarder: ctx = [24, cbox, isErr]
            if let Some(cbox) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let is_err = ctx
                    .get_index(scope, 2)
                    .is_some_and(|v| v.boolean_value(scope));
                if is_err {
                    super::streams_ts_d1k::settle_any_box_err(scope, cbox, args.get(0), true);
                } else {
                    super::streams_ts_d1k::settle_any_box_ok(scope, cbox, None);
                }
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
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some((hwm_opt, size_opt)) =
        convert_queuing_strategy_idl(scope, args.get(1), "ReadableStream", 2)
    else {
        return;
    };
    let raw_src = args.get(0);
    if !raw_src.is_undefined() && !raw_src.is_object() && !raw_src.is_function() {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStream': parameter 1 is not of type 'Object'.",
        );
        return;
    }
    let source = if raw_src.is_undefined() {
        null_proto_obj(scope)
    } else {
        match Local::<v8::Object>::try_from(raw_src) {
            Ok(o) => o,
            Err(_) => return,
        }
    };
    let mut auto_alloc_size: Option<u32> = None;
    let mut cancel_fn: Option<Local<v8::Function>> = None;
    let mut pull_fn: Option<Local<v8::Function>> = None;
    let mut start_fn: Option<Local<v8::Function>> = None;
    let mut is_bytes = false;
    if !raw_src.is_undefined() {
        let aak = v8_str(scope, "autoAllocateChunkSize");
        let Some(aav) = source.get(scope, aak.into()) else {
            return;
        };
        let mut raw_auto_alloc = None;
        if !aav.is_undefined() {
            let Some(num) = aav.number_value(scope) else {
                return;
            };
            if !num.is_finite() || num < 0.0 || num > u32::MAX as f64 {
                throw_type_error(
                    scope,
                    "Failed to construct 'ReadableStream': Invalid autoAllocateChunkSize.",
                );
                return;
            }
            raw_auto_alloc = Some(num.trunc() as u32);
        }
        for mname in ["cancel", "pull", "start"] {
            let mk = v8_str(scope, mname);
            let Some(mv) = source.get(scope, mk.into()) else {
                return;
            };
            if !mv.is_undefined() {
                let Ok(f) = Local::<v8::Function>::try_from(mv) else {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to construct 'ReadableStream': Failed to read the '{mname}' property from 'UnderlyingSource': The provided value is not a function."
                        ),
                    );
                    return;
                };
                match mname {
                    "cancel" => cancel_fn = Some(f),
                    "pull" => pull_fn = Some(f),
                    "start" => start_fn = Some(f),
                    _ => {}
                }
            }
        }
        let tk = v8_str(scope, "type");
        let Some(tv) = source.get(scope, tk.into()) else {
            return;
        };
        if !tv.is_undefined() {
            let Some(ts) = tv.to_string(scope) else {
                return;
            };
            if ts.to_rust_string_lossy(scope) != "bytes" {
                throw_type_error(scope, "Failed to construct 'ReadableStream': Invalid type.");
                return;
            }
            is_bytes = true;
        }
        if let Some(sz) = raw_auto_alloc {
            if !is_bytes {
                throw_type_error(
                    scope,
                    "Failed to construct 'ReadableStream': autoAllocateChunkSize cannot be used with a non-byte stream.",
                );
                return;
            }
            if sz == 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'ReadableStream': autoAllocateChunkSize must be greater than 0.",
                );
                return;
            }
            auto_alloc_size = Some(sz);
        }
    }
    if is_bytes && size_opt.is_some() {
        let msg = v8_str(
            scope,
            "A queuing strategy with a size function cannot be used with a byte stream.",
        );
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return;
    }
    let Some(hwm) = extract_high_water_mark(scope, hwm_opt, if is_bytes { 0.0 } else { 1.0 })
    else {
        return;
    };
    let this = args.this();
    let ctrl = v8::Object::new(scope);
    let ctrl_ctor_name = if is_bytes {
        "ReadableByteStreamController"
    } else {
        "ReadableStreamDefaultController"
    };
    if let Some(p) = get_prop(scope, global, ctrl_ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ctrl.set_prototype(scope, p);
    }
    if is_bytes {
        let bt = v8::Boolean::new(scope, true);
        super::htmlelem_core_d2::def_own_hidden(scope, ctrl, "_isByteCtrl", bt.into());
    }
    let rec = v8::Array::new(scope, 24);
    let q = v8::Array::new(scope, 0);
    let qs = v8::Array::new(scope, 0);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let pend = v8::Array::new(scope, 0);
    let pend_byob = v8::Array::new(scope, 0);
    let size_fn: Local<v8::Value> = size_opt.map(Into::into).unwrap_or_else(|| nv.into());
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
    rec.set_index(scope, 18, fv.into());
    rec.set_index(
        scope,
        19,
        pull_fn.map(Into::into).unwrap_or_else(|| nv.into()),
    );
    rec.set_index(
        scope,
        20,
        cancel_fn.map(Into::into).unwrap_or_else(|| nv.into()),
    );
    rec.set_index(scope, 21, pend_byob.into());
    rec.set_index(
        scope,
        22,
        auto_alloc_size
            .map(|n| v8::Integer::new_from_unsigned(scope, n).into())
            .unwrap_or_else(|| nv.into()),
    );
    rec.set_index(scope, 23, nv.into());
    let pk = rs_rec_priv_key(scope);
    let _ = this.set_private(scope, pk, rec.into());

    if let (Some(wm_rs), Some(wm_aux)) =
        (st_wm(scope, global, slot, 0), st_wm(scope, global, slot, 1))
    {
        wm_set(scope, wm_rs, this.into(), rec.into());
        wm_set(scope, wm_aux, ctrl.into(), this.into());
    }

    let start_ret = if let Some(sf) = start_fn {
        let Some(sr) = sf.call(scope, source.into(), &[ctrl.into()]) else {
            return;
        };
        Some(sr)
    } else {
        None
    };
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
    let _ = p_then2(scope, start_ret, f_ok, f_err);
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
    let Some(r) = rs_rec(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let locked = r
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope));
    rv.set(v8::Boolean::new(scope, locked).into());
}

pub(crate) fn rs_create_reader<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    this: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    is_byob: bool,
) -> Option<Local<'s, v8::Object>> {
    if is_byob
        && !rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_error(
            scope,
            "Failed to execute 'getReader' on 'ReadableStream': Cannot use a BYOB reader with a non-byte stream",
        );
        return None;
    }
    if rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_error(
            scope,
            "Failed to execute 'getReader' on 'ReadableStream': ReadableStreamDefaultReader constructor can only accept readable streams that are not yet locked to a reader",
        );
        return None;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    init_reader_closed_resolver(scope, global, rec);
    let reader = v8::Object::new(scope);
    if is_byob {
        super::htmlelem_core_d2::def_own_hidden(scope, reader, "_isByob", tv.into());
    }
    let ctor_name = if is_byob {
        "ReadableStreamBYOBReader"
    } else {
        "ReadableStreamDefaultReader"
    };
    if let Some(p) = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        reader.set_prototype(scope, p);
    }
    reader_cache_closed(scope, reader, rec);
    if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
        wm_set(scope, wm_aux, reader.into(), this.into());
    }
    Some(reader)
}

unsafe extern "C" fn cb_rs_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 3, packed & 7);
    if kind == 2
        && !super::finalize_ladders::check_min_args_promise(
            scope,
            &mut rv,
            args.length(),
            1,
            "ReadableStream",
            "pipeTo",
        )
    {
        return;
    }
    if kind == 3
        && !super::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "ReadableStream",
            "pipeThrough",
        )
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = rs_rec(scope, global, slot, this) else {
        let msg = "Illegal invocation";
        if matches!(kind, 1 | 2) {
            let ms = v8_str(scope, msg);
            let err = v8::Exception::type_error(scope, ms);
            if let Some(p) = p_reject_native(scope, err) {
                rv.set(p.into());
            }
        } else {
            throw_type_error(scope, msg);
        }
        return;
    };
    match kind {
        // 0: getReader(options)
        0 => {
            let opt_v = args.get(0);
            let mut is_byob = false;
            if !opt_v.is_null_or_undefined() {
                if !opt_v.is_object() && !opt_v.is_function() {
                    throw_type_error(
                        scope,
                        "Failed to execute 'getReader' on 'ReadableStream': parameter 1 is not of type 'ReadableStreamGetReaderOptions'.",
                    );
                    return;
                }
                if let Ok(opt_obj) = Local::<v8::Object>::try_from(opt_v) {
                    let mk = v8_str(scope, "mode");
                    let Some(mv) = opt_obj.get(scope, mk.into()) else {
                        return;
                    };
                    if !mv.is_undefined() {
                        let Some(ms) = mv.to_string(scope) else {
                            return;
                        };
                        let mode = ms.to_rust_string_lossy(scope);
                        if mode == "byob" {
                            is_byob = true;
                        } else {
                            throw_type_error(
                                scope,
                                "Failed to execute 'getReader' on 'ReadableStream': Failed to read the 'mode' property from 'ReadableStreamGetReaderOptions': The provided value is not a valid enum value of type ReadableStreamReaderMode.",
                            );
                            return;
                        }
                    }
                }
            }
            if let Some(reader) = rs_create_reader(scope, global, slot, this, rec, is_byob) {
                rv.set(reader.into());
            }
        }
        // 1: cancel()
        1 => {
            if rec
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope))
            {
                let msg = v8_str(scope, "Cannot cancel a locked ReadableStream");
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject_native(scope, err) {
                    rv.set(p.into());
                }
                return;
            }
            if let Some(p) = rs_cancel_impl(scope, global, rec, args.get(0)) {
                rv.set(p);
            }
        }
        // 2: pipeTo(dest, options)
        2 => {
            let dest_v = args.get(0);
            let ws_rec_opt = Local::<v8::Object>::try_from(dest_v).ok().and_then(|d| {
                st_wm(scope, global, slot, 2)
                    .and_then(|wm| wm_get(scope, wm, d.into()))
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .map(|wr| (d, wr))
            });
            let Some((dest, ws_rec)) = ws_rec_opt else {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'pipeTo' on 'ReadableStream': parameter 1 is not of type 'WritableStream'.",
                );
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject_native(scope, err) {
                    rv.set(p.into());
                }
                return;
            };
            // Parse & validate options (including AbortSignal & getters) BEFORE lock checks.
            let opts = match parse_pipe_options(scope, global, args.get(1), "pipeTo") {
                Ok(o) => o,
                Err(e) => {
                    if let Some(p) = p_reject_native(scope, e) {
                        rv.set(p.into());
                    }
                    return;
                }
            };
            if let Some(out_p) =
                rs_pipe_to_start(scope, global, slot, this, rec, dest, ws_rec, opts)
            {
                rv.set(out_p.into());
            }
        }
        // 3: pipeThrough(transform, options)
        3 => {
            let tf_arg = args.get(0);
            if tf_arg.is_null_or_undefined() || (!tf_arg.is_object() && !tf_arg.is_function()) {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': parameter 1 is not of type 'ReadableWritablePair'.",
                );
                return;
            }
            let Ok(tf) = Local::<v8::Object>::try_from(tf_arg) else {
                return;
            };
            let rk = v8_str(scope, "readable");
            let Some(out) = tf.get(scope, rk.into()) else {
                return;
            };
            let is_rs = Local::<v8::Object>::try_from(out)
                .ok()
                .and_then(|o| rs_rec(scope, global, slot, o))
                .is_some();
            if !is_rs {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': Failed to read the 'readable' property from 'ReadableWritablePair': Failed to convert value to 'ReadableStream'.",
                );
                return;
            }
            let wk = v8_str(scope, "writable");
            let Some(writable) = tf.get(scope, wk.into()) else {
                return;
            };
            let ws_rec_opt = Local::<v8::Object>::try_from(writable).ok().and_then(|w| {
                st_wm(scope, global, slot, 2)
                    .and_then(|wm| wm_get(scope, wm, w.into()))
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .map(|wr| (w, wr))
            });
            let Some((dest, ws_rec)) = ws_rec_opt else {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': Failed to read the 'writable' property from 'ReadableWritablePair': Failed to convert value to 'WritableStream'.",
                );
                return;
            };
            // Parse options (including AbortSignal & getters) BEFORE lock checks.
            let opts = match parse_pipe_options(scope, global, args.get(1), "pipeThrough") {
                Ok(o) => o,
                Err(e) => {
                    scope.throw_exception(e);
                    return;
                }
            };
            if rec
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope))
                || ws_rec
                    .get_index(scope, 1)
                    .is_some_and(|v| v.boolean_value(scope))
            {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': Cannot pipe a locked stream.",
                );
                return;
            }
            if let Some(p) = rs_pipe_to_start(scope, global, slot, this, rec, dest, ws_rec, opts) {
                p.mark_as_handled();
            }
            rv.set(out);
        }
        // 4: tee()
        4 => {
            if let Some(pair) = rs_tee_inner(scope, global, slot, this, rec, false) {
                rv.set(pair.into());
            }
        }
        // 5: values(options) -> inherits %AsyncIteratorPrototype%
        5 => {
            let opt_v = args.get(0);
            if !opt_v.is_null_or_undefined() && !opt_v.is_object() && !opt_v.is_function() {
                throw_type_error(
                    scope,
                    "Failed to execute 'values' on 'ReadableStream': parameter 1 is not of type 'ReadableStreamIteratorOptions'.",
                );
                return;
            }
            let prevent_cancel = if let Ok(o) = Local::<v8::Object>::try_from(opt_v) {
                let pk = v8_str(scope, "preventCancel");
                let Some(pv) = o.get(scope, pk.into()) else {
                    return;
                };
                pv.boolean_value(scope)
            } else {
                false
            };
            let Some(reader) = rs_create_reader(scope, global, slot, this, rec, false) else {
                return;
            };
            let it = v8::Object::new(scope);
            if let Some(iter_proto) =
                st_arr(scope, global, slot).and_then(|a| a.get_index(scope, 6))
            {
                let _ = it.set_prototype(scope, iter_proto);
            }
            let st = v8::Array::new(scope, 5);
            st.set_index(scope, 0, v8::Integer::new(scope, slot).into());
            st.set_index(scope, 1, reader.into());
            st.set_index(scope, 2, v8::Boolean::new(scope, prevent_cancel).into());
            st.set_index(scope, 3, v8::null(scope).into());
            st.set_index(scope, 4, v8::Boolean::new(scope, false).into());
            let priv_k = async_iter_priv_key(scope);
            let _ = it.set_private(scope, priv_k, st.into());
            rv.set(it.into());
        }
        _ => {}
    }
}

pub fn install_streams(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 7);
    let wm0 = new_wm(scope, global).unwrap();
    let wm1 = new_wm(scope, global).unwrap();
    let wm2 = new_wm(scope, global).unwrap();
    let wm5 = new_wm(scope, global).unwrap();
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let async_iter_proto = create_rs_async_iter_proto(scope);
    state.set_index(scope, 0, wm0.into());
    state.set_index(scope, 1, wm1.into());
    state.set_index(scope, 2, wm2.into());
    state.set_index(scope, 3, undef);
    state.set_index(scope, 4, undef);
    state.set_index(scope, 5, wm5.into());
    state.set_index(scope, 6, async_iter_proto.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let slot_pk = streams_slot_priv_key(scope);
    let _ = global.set_private(scope, slot_pk, slot_v);

    if get_prop(scope, global, "ReadableStream").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_rs_ctor, "ReadableStream", 0, slot_v);
        let from_fn = mk_fn(scope, cb_rs_from, "from", 1, slot_v);
        set_prop(scope, ctor.into(), "from", from_fn.into());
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
            if k == 2 || k == 3 {
                super::finalize_ladders::mark_self_arity(
                    scope,
                    f,
                    "ReadableStream",
                    name,
                    1,
                    k == 2,
                );
            }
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
        state.set_index(scope, 3, ctor.into());
        seal_ctor_proto(scope, global, ctor.into());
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
        seal_ctor_proto(scope, global, ctor.into());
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
        seal_ctor_proto(scope, global, ctor.into());
        set_prop(scope, global, "ReadableStreamDefaultReader", ctor.into());
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    install_byob_interfaces(scope, global, slot, slot_v, undef, cb_rs_reader_method);
    install_writable_transform(scope, global, slot, slot_v, undef);
    install_queuing_strategies_on(scope, global, global);
}
