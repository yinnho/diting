//! Native `ReadableStream`, `ReadableStreamDefaultController`,
//! `ReadableStreamDefaultReader`, `WritableStream`, `WritableStreamDefaultController`,
//! `TransformStream`.
//!
//! Replaces: `streams.js`

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, FunctionCallbackArguments, Local};

use super::streams_byob::{
    install_byob_interfaces, maybe_setup_auto_allocate, try_fill_byob_from_enqueue,
};
use super::streams_pipe::{
    handle_pipe_runtime_cb, handle_tee_clone_step, parse_pipe_options, rs_pipe_to_start,
};
use super::streams_qs::{
    compute_chunk_size, convert_queuing_strategy_idl, def_data_prop, extract_high_water_mark,
    handle_tee_runtime_cb, install_queuing_strategies_on, null_proto_obj, p_reject_native, p_then2,
    seal_ctor_proto,
};
use super::streams_reader::{
    async_iter_priv_key, cb_rs_ctrl_ctor, cb_rs_ctrl_desired, cb_rs_ctrl_method, cb_rs_from,
    cb_rs_reader_closed, cb_rs_reader_ctor, cb_rs_reader_method, create_rs_async_iter_proto,
    handle_rs_from_runtime_cb, reader_cache_closed, settle_pending_read_ok,
};
use super::streams_ts::{cb_ts_ctor, handle_ts_runtime_cb};
use super::streams_wt::{
    cb_ts_ctrl_member, cb_ws_ctor, cb_ws_ctrl_ctor, cb_ws_ctrl_error, cb_ws_ctrl_signal,
    cb_ws_locked, cb_ws_method, install_writable_transform,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_rs_ctor, cb_rs_locked, cb_rs_method, cb_rs_ctrl_ctor, cb_rs_ctrl_desired,
    cb_rs_ctrl_method, cb_rs_reader_ctor, cb_rs_reader_closed, cb_rs_reader_method,
    cb_ws_ctrl_ctor, cb_ws_ctrl_error, cb_ws_ctrl_signal, cb_ts_ctrl_member, cb_ws_ctor,
    cb_ws_locked, cb_ws_method, cb_ts_ctor, cb_stream_runtime_cb,
);

// Shared Streams WeakMap slot layout (Array len 3):
// 0: rs_state WeakMap (ReadableStream -> Array[0:source, 1:queue, 2:closed, 3:errored, 4:locked, 5:pulling, 6:pendingReads, 7:controller, 8:closedBox, 9:pullAgain, 10:disturbed, 11:isBytes, 12:hwm, 13:sizeFn, 14:queueSizes, 15:queueTotal, 16:started, 17:closeRequested])
// 1: rs_stream WeakMap (Controller | Reader -> ReadableStream)
// 2: ws_state WeakMap (WritableStream -> Array[0:sink, 1:locked, 2:controller, 3:tail, 4:err, 5:abortCtrl, 6:hwm, 7:sizeFn, 8:queueTotal, 9:readyBox, 10:backpressure, 11:closed])

pub(crate) use super::streams_ts::{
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
    super::streams_ts::rs_cancel_impl(scope, global, rec, reason)
}

fn rs_rec_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:rs_rec");
    v8::Private::for_api(scope, Some(k))
}

fn streams_slot_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:streams_slot");
    v8::Private::for_api(scope, Some(k))
}

fn intrinsic_rs_ctor_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:intrinsic_rs_ctor");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn streams_slot_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<i32> {
    let pk = streams_slot_priv_key(scope);
    global.get_private(scope, pk)?.int32_value(scope)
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
    let next_gen = idx_i32(scope, tee_st, 22).unwrap_or(0).wrapping_add(1);
    let gen_v = v8::Integer::new(scope, next_gen);
    tee_st.set_index(scope, 22, gen_v.into());
    if let Some(rc_p) = idx_arr(scope, rec, 8).and_then(|b| b.get_index(scope, 0)) {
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

/// Capture the constructing incumbent window for a `ReadableStream`,
/// `WritableStream`, or `TransformStream` so later callbacks (`pull`, `cancel`,
/// `size`, `write`, `close`, `abort`, `transform`, `flush`) execute with the
/// constructing incumbent settings object (HTML §8.1.7.1 / Streams callback incumbent).
/// Returns an `_IframeWindow` if constructed from an iframe, or `top_global`
/// as an explicit sentinel when constructed from the top-level window.
pub(crate) fn capture_stream_incumbent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global));
    if let Some(inc) = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, top_g) {
        return inc.into();
    }
    if let Some(win) = crate::webidl::iframe::iframe_context::win_for_child_global(scope, global) {
        return win.into();
    }
    top_g.into()
}

pub(crate) type SavedStreamIncumbent<'s> = (
    Local<'s, v8::Object>,
    (Local<'s, v8::Value>, Local<'s, v8::Value>),
);

pub(crate) fn swap_stream_incumbent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    stored: Option<Local<'_, v8::Value>>,
) -> Option<SavedStreamIncumbent<'s>> {
    let v = stored.filter(|v| !v.is_null_or_undefined())?;
    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global));
    let next: Local<v8::Value> = if v.strict_equals(top_g.into()) {
        v8::undefined(scope).into()
    } else {
        v
    };
    let saved = crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, top_g, next);
    Some((top_g, saved))
}

pub(crate) fn restore_stream_incumbent(
    scope: &mut v8::PinScope<'_, '_>,
    saved: Option<SavedStreamIncumbent<'_>>,
) {
    if let Some((top_g, prev)) = saved {
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, top_g, prev);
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
    let realm_g = idx_obj(scope, rec, 24).unwrap_or_else(|| Local::new(scope, global));
    let rs_ctor_pk = intrinsic_rs_ctor_priv_key(scope);
    let rs_ctor = realm_g
        .get_private(scope, rs_ctor_pk)
        .and_then(as_fn)
        .or_else(|| st_ctor(scope, global, slot, 3))?;
    let is_byte = idx_bool(scope, rec, 11);
    let reader = rs_create_reader(scope, global, slot, this, rec, false)?;
    let cbox = super::streams_ts::mk_resolver_box(scope)?;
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
    stream.get_private(scope, pk).and_then(as_arr)
}

pub(crate) fn is_rs_disturbed(
    scope: &mut v8::PinScope<'_, '_>,
    stream: Local<'_, v8::Object>,
) -> bool {
    let pk = rs_rec_priv_key(scope);
    stream
        .get_private(scope, pk)
        .and_then(as_arr)
        .and_then(|rec| rec.get_index(scope, 10))
        .is_some_and(|v| v.boolean_value(scope))
}

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_f64, idx_fn, idx_i32, idx_obj, idx_u32, priv_get,
    priv_get_obj, priv_set, prop_obj, read_slot_arr as st_arr, webidl_cb,
};

pub(crate) const PRIV_RS_AUX: &[u8] = b"diting#rs_aux";
pub(crate) const PRIV_WS_REC: &[u8] = b"diting#ws_rec";
pub(crate) const PRIV_TS_PAIR: &[u8] = b"diting#ts_pair";

pub(crate) fn ws_stream_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    stream: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    priv_get(scope, stream, PRIV_WS_REC).and_then(as_arr)
}

pub(crate) fn ts_pair_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    stream: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let pair = priv_get(scope, stream, PRIV_TS_PAIR).and_then(as_arr)?;
    Some((idx_obj(scope, pair, 0)?, idx_obj(scope, pair, 1)?))
}

pub(crate) fn st_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    idx: u32,
) -> Option<Local<'s, v8::Function>> {
    st_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, idx))
        .and_then(as_fn)
}

pub(crate) fn rs_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    _slot: i32,
    stream: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    rs_rec_priv(scope, stream)
}

pub(crate) fn rs_from_aux<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    _slot: i32,
    aux: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Array>)> {
    let stream = priv_get_obj(scope, aux, PRIV_RS_AUX)?;
    let rec = rs_rec_priv(scope, stream)?;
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
    let name = as_obj(args.new_target())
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
    if idx_bool(scope, rec, 2) || idx_bool(scope, rec, 17) {
        throw_type_error(
            scope,
            "Failed to execute 'enqueue' on 'ReadableStreamDefaultController': Cannot enqueue a chunk into a closed or errored readable stream",
        );
        return;
    }
    let mut chunk = chunk;
    if idx_bool(scope, rec, 11) {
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
    if let Some(pending) = idx_arr(scope, rec, 6) {
        if pending.length() > 0 {
            if let Some(w) =
                crate::webidl::core::v8_util::arr_shift_own(scope, pending).and_then(as_arr)
            {
                settle_pending_read_ok(scope, w, chunk, false);
                let global = scope.get_current_context().global(scope);
                rs_pull_if_needed(scope, global, rec);
                return;
            }
        }
    }
    if let Some(q) = idx_arr(scope, rec, 1) {
        let chunk_sz = if idx_bool(scope, rec, 11) {
            Local::<v8::ArrayBufferView>::try_from(chunk)
                .map(|v| v.byte_length() as f64)
                .unwrap_or(0.0)
        } else {
            let sfn = idx_fn(scope, rec, 13);
            let cur_g = scope.get_current_context().global(scope);
            let inc_v = rec.get_index(scope, 25);
            let saved_inc = swap_stream_incumbent(scope, cur_g, inc_v);
            let sz_res = compute_chunk_size(scope, sfn, chunk);
            restore_stream_incumbent(scope, saved_inc);
            match sz_res {
                Ok(sz) => sz,
                Err(ex) => {
                    ctrl_error_impl(scope, rec, ex);
                    scope.throw_exception(ex);
                    return;
                }
            }
        };
        // WHATWG Streams §4.2.5 step 10: after size(chunk), only abort enqueue
        // if stream state is no longer readable (closed/errored), NOT if
        // closeRequested (rec[17]) became true during size().
        if idx_bool(scope, rec, 2) {
            return;
        }
        let len = q.length();
        q.set_index(scope, len, chunk);
        if let Some(qs) = idx_arr(scope, rec, 14) {
            let sz_v = v8::Number::new(scope, chunk_sz);
            qs.set_index(scope, len, sz_v.into());
        }
        let cur_tot = idx_f64(scope, rec, 15).unwrap_or(0.0);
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
    if idx_bool(scope, rec, 2) || idx_bool(scope, rec, 17) {
        return;
    }
    if !idx_bool(scope, rec, 16) {
        return;
    }
    let has_pending = idx_arr(scope, rec, 6).is_some_and(|p| p.length() > 0)
        || idx_arr(scope, rec, 21).is_some_and(|p| p.length() > 0);
    let has_desired = rs_desired_size(scope, rec).is_some_and(|d| d > 0.0);
    if !has_pending && !has_desired {
        return;
    }
    if idx_bool(scope, rec, 11) {
        maybe_setup_auto_allocate(scope, _global, rec);
    }
    let pull_fn = idx_fn(scope, rec, 19).or_else(|| {
        idx_obj(scope, rec, 0)
            .and_then(|s| get_prop(scope, s, "pull"))
            .and_then(as_fn)
    });
    let Some(pfn) = pull_fn else {
        return;
    };
    if idx_bool(scope, rec, 5) {
        let tv = v8::Boolean::new(scope, true);
        rec.set_index(scope, 9, tv.into());
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 5, tv.into());
    rec.set_index(scope, 9, fv.into());

    let inc_v = rec.get_index(scope, 25);
    let saved_inc = swap_stream_incumbent(scope, _global, inc_v);
    let (pull_ret, caught, terminating) = {
        v8::tc_scope!(let tc, scope);
        let ret = if let (Some(src), Some(ctrl)) = (rec.get_index(tc, 0), rec.get_index(tc, 7)) {
            pfn.call(tc, src, &[ctrl])
        } else {
            None
        };
        if tc.is_execution_terminating() || !tc.can_continue() {
            (None, None, true)
        } else if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            (None, ex, false)
        } else {
            (ret, None, false)
        }
    };
    restore_stream_incumbent(scope, saved_inc);
    if terminating {
        return;
    }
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
webidl_cb!(pub(crate) fn cb_stream_runtime_cb(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
    match kind {
        0 => {}
        1 => {
            let rec = idx_arr(scope, ctx, 1)?;
            if let (Some(src), Some(ctrl)) = (idx_obj(scope, rec, 0), rec.get_index(scope, 7)) {
                let inc_v = rec.get_index(scope, 25);
                let saved_inc = swap_stream_incumbent(scope, global, inc_v);
                let res = call_method(scope, src, "pull", &[ctrl]);
                restore_stream_incumbent(scope, saved_inc);
                rv_opt(&mut rv, res);
            }
        }
        2 => {
            let rec = idx_arr(scope, ctx, 1)?;
            let fv = v8::Boolean::new(scope, false);
            let pull_again = idx_bool(scope, rec, 9);
            rec.set_index(scope, 5, fv.into());
            rec.set_index(scope, 9, fv.into());
            if pull_again {
                rs_pull_if_needed(scope, global, rec);
            }
        }
        3 => {
            let rec = idx_arr(scope, ctx, 1)?;
            let fv = v8::Boolean::new(scope, false);
            rec.set_index(scope, 5, fv.into());
            rec.set_index(scope, 9, fv.into());
            ctrl_error_impl(scope, rec, args.get(0));
        }
        4 => {
            let rec = idx_arr(scope, ctx, 1)?;
            if let Some(pending) = idx_arr(scope, rec, 6) {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, args.get(0));
                pair.set_index(scope, 1, args.get(1));
                let len = pending.length();
                pending.set_index(scope, len, pair.into());
            }
        }
        21 => {
            rv_opt(&mut rv, ctx.get_index(scope, 1));
        }
        8 => {
            // tee branch start(c): ctx = [8, teeState, branchIdx]
            let tee_st = idx_arr(scope, ctx, 1)?;
            let bidx = idx_u32(scope, ctx, 2).unwrap_or(0);
            tee_st.set_index(scope, 1 + bidx, args.get(0));
        }
        22 => {
            handle_pipe_runtime_cb(scope, global, ctx, &args);
        }
        23 => {
            rv_opt(&mut rv, handle_rs_from_runtime_cb(scope, global, ctx, &args));
        }
        13 => {
            rv_opt(&mut rv, super::streams_wt::handle_ws_runtime_cb(scope, global, ctx, &args));
        }
        14 => {
            rv_opt(&mut rv, handle_ts_runtime_cb(scope, global, ctx, &args));
        }
        15 | 16 | 17 | 19 => {
            if kind == 16 {
                if let Some(ts) = idx_arr(scope, ctx, 1) {
                    if idx_bool(scope, ts, 14) {
                        rv_opt(&mut rv, handle_tee_clone_step(scope, global, ctx, ts, &args));
                        return None;
                    }
                }
            }
            rv_opt(&mut rv, handle_tee_runtime_cb(scope, global, ctx, kind, &args));
        }
        18 => {
            // reader.closed / writer.ready executor: ctx = [18, box]
            if let Some(cbox) = idx_arr(scope, ctx, 1) {
                cbox.set_index(scope, 1, args.get(0));
                cbox.set_index(scope, 2, args.get(1));
            }
        }
        20 => {
            // ReadableStream start settled: ctx = [20, rec]
            if let Some(rec) = idx_arr(scope, ctx, 1) {
                let tv = v8::Boolean::new(scope, true);
                rec.set_index(scope, 16, tv.into());
                rs_pull_if_needed(scope, global, rec);
            }
        }
        24 => {
            // tee cancel forwarder: ctx = [24, cbox, isErr]
            if let Some(cbox) = idx_arr(scope, ctx, 1) {
                let is_err = idx_bool(scope, ctx, 2);
                if is_err {
                    super::streams_ts::settle_any_box_err(scope, cbox, args.get(0), true);
                } else {
                    super::streams_ts::settle_any_box_ok(scope, cbox, None);
                }
            }
        }
        _ => {}
    }
});

// =========================================================================
// ReadableStream
// =========================================================================

webidl_cb!(fn cb_rs_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let (hwm_opt, size_opt) = convert_queuing_strategy_idl(scope, args.get(1), "ReadableStream", 2)?;
    let raw_src = args.get(0);
    if !raw_src.is_undefined() && !raw_src.is_object() && !raw_src.is_function() {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStream': parameter 1 is not of type 'Object'.",
        );
        return None;
    }
    let source = if raw_src.is_undefined() {
        null_proto_obj(scope)
    } else {
        match Local::<v8::Object>::try_from(raw_src) {
            Ok(o) => o,
            Err(_) => return None,
        }
    };
    let mut auto_alloc_size: Option<u32> = None;
    let mut cancel_fn: Option<Local<v8::Function>> = None;
    let mut pull_fn: Option<Local<v8::Function>> = None;
    let mut start_fn: Option<Local<v8::Function>> = None;
    let mut is_bytes = false;
    if !raw_src.is_undefined() {
        let aak = v8_str(scope, "autoAllocateChunkSize");
        let aav = source.get(scope, aak.into())?;
        let mut raw_auto_alloc = None;
        if !aav.is_undefined() {
            let num = aav.number_value(scope)?;
            if !num.is_finite() || num < 0.0 || num > u32::MAX as f64 {
                throw_type_error(
                    scope,
                    "Failed to construct 'ReadableStream': Invalid autoAllocateChunkSize.",
                );
                return None;
            }
            raw_auto_alloc = Some(num.trunc() as u32);
        }
        for mname in ["cancel", "pull", "start"] {
            let mk = v8_str(scope, mname);
            let mv = source.get(scope, mk.into())?;
            if !mv.is_undefined() {
                let Some(f) = as_fn(mv) else {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to construct 'ReadableStream': Failed to read the '{mname}' property from 'UnderlyingSource': The provided value is not a function."
                        ),
                    );
                    return None;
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
        let tv = source.get(scope, tk.into())?;
        if !tv.is_undefined() {
            let ts = tv.to_string(scope)?;
            if ts.to_rust_string_lossy(scope) != "bytes" {
                throw_type_error(scope, "Failed to construct 'ReadableStream': Invalid type.");
                return None;
            }
            is_bytes = true;
        }
        if let Some(sz) = raw_auto_alloc {
            if !is_bytes {
                throw_type_error(
                    scope,
                    "Failed to construct 'ReadableStream': autoAllocateChunkSize cannot be used with a non-byte stream.",
                );
                return None;
            }
            if sz == 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'ReadableStream': autoAllocateChunkSize must be greater than 0.",
                );
                return None;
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
        return None;
    }
    let hwm = extract_high_water_mark(scope, hwm_opt, if is_bytes { 0.0 } else { 1.0 })?;
    let this = args.this();
    let ctrl = v8::Object::new(scope);
    let ctrl_ctor_name = if is_bytes {
        "ReadableByteStreamController"
    } else {
        "ReadableStreamDefaultController"
    };
    if let Some(p) =
        prop_obj(scope, global, ctrl_ctor_name).and_then(|c| get_prop(scope, c, "prototype"))
    {
        ctrl.set_prototype(scope, p);
    }
    if is_bytes {
        let bt = v8::Boolean::new(scope, true);
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, ctrl, "_isByteCtrl", bt.into());
    }
    let rec = v8::Array::new(scope, 26);
    let q = v8::Array::new(scope, 0);
    let qs = v8::Array::new(scope, 0);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let pend = v8::Array::new(scope, 0);
    let pend_byob = v8::Array::new(scope, 0);
    let size_fn: Local<v8::Value> = size_opt.map(Into::into).unwrap_or_else(|| nv.into());
    let inc_win = capture_stream_incumbent(scope, global);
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
    rec.set_index(scope, 24, global.into());
    rec.set_index(scope, 25, inc_win);
    let pk = rs_rec_priv_key(scope);
    let _ = this.set_private(scope, pk, rec.into());
    priv_set(scope, ctrl, PRIV_RS_AUX, this.into());

    let start_ret = if let Some(sf) = start_fn {
        let sr = sf.call(scope, source.into(), &[ctrl.into()])?;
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
});

webidl_cb!(fn cb_rs_locked(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(r) = rs_rec(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let locked = idx_bool(scope, r, 4);
    rv.set_bool(locked);
});

pub(crate) fn rs_create_reader<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    _slot: i32,
    this: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    is_byob: bool,
) -> Option<Local<'s, v8::Object>> {
    if is_byob && !idx_bool(scope, rec, 11) {
        throw_type_error(
            scope,
            "Failed to execute 'getReader' on 'ReadableStream': Cannot use a BYOB reader with a non-byte stream",
        );
        return None;
    }
    if idx_bool(scope, rec, 4) {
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
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, reader, "_isByob", tv.into());
    }
    let ctor_name = if is_byob {
        "ReadableStreamBYOBReader"
    } else {
        "ReadableStreamDefaultReader"
    };
    let realm_g = idx_obj(scope, rec, 24).unwrap_or_else(|| Local::new(scope, global));
    if let Some(p) =
        prop_obj(scope, realm_g, ctor_name).and_then(|c| get_prop(scope, c, "prototype"))
    {
        reader.set_prototype(scope, p);
    }
    reader_cache_closed(scope, reader, rec);
    priv_set(scope, reader, PRIV_RS_AUX, this.into());
    Some(reader)
}

webidl_cb!(fn cb_rs_method(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 3, packed & 7);
    if kind == 2
        && !crate::webidl::finalize::finalize_ladders::check_min_args_promise(
            scope,
            &mut rv,
            args.length(),
            1,
            "ReadableStream",
            "pipeTo",
        )
    {
        return None;
    }
    if kind == 3
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "ReadableStream",
            "pipeThrough",
        )
    {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = rs_rec(scope, global, slot, this) else {
        let msg = "Illegal invocation";
        if matches!(kind, 1 | 2) {
            let ms = v8_str(scope, msg);
            let err = v8::Exception::type_error(scope, ms);
            rv_opt(&mut rv, p_reject_native(scope, err));
        } else {
            throw_type_error(scope, msg);
        }
        return None;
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
                    return None;
                }
                if let Some(opt_obj) = as_obj(opt_v) {
                    let mk = v8_str(scope, "mode");
                    let mv = opt_obj.get(scope, mk.into())?;
                    if !mv.is_undefined() {
                        let ms = mv.to_string(scope)?;
                        let mode = ms.to_rust_string_lossy(scope);
                        if mode == "byob" {
                            is_byob = true;
                        } else {
                            throw_type_error(
                                scope,
                                "Failed to execute 'getReader' on 'ReadableStream': Failed to read the 'mode' property from 'ReadableStreamGetReaderOptions': The provided value is not a valid enum value of type ReadableStreamReaderMode.",
                            );
                            return None;
                        }
                    }
                }
            }
            rv_opt(&mut rv, rs_create_reader(scope, global, slot, this, rec, is_byob));
        }
        // 1: cancel()
        1 => {
            if idx_bool(scope, rec, 4) {
                let msg = v8_str(scope, "Cannot cancel a locked ReadableStream");
                let err = v8::Exception::type_error(scope, msg);
                rv_opt(&mut rv, p_reject_native(scope, err));
                return None;
            }
            rv_opt(&mut rv, rs_cancel_impl(scope, global, rec, args.get(0)));
        }
        // 2: pipeTo(dest, options)
        2 => {
            let dest_v = args.get(0);
            let ws_rec_opt =
                as_obj(dest_v).and_then(|d| ws_stream_rec(scope, d).map(|wr| (d, wr)));
            let Some((dest, ws_rec)) = ws_rec_opt else {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'pipeTo' on 'ReadableStream': parameter 1 is not of type 'WritableStream'.",
                );
                let err = v8::Exception::type_error(scope, msg);
                rv_opt(&mut rv, p_reject_native(scope, err));
                return None;
            };
            // Parse & validate options (including AbortSignal & getters) BEFORE lock checks.
            let opts = match parse_pipe_options(scope, global, args.get(1), "pipeTo") {
                Ok(o) => o,
                Err(e) => {
                    rv_opt(&mut rv, p_reject_native(scope, e));
                    return None;
                }
            };
            rv_opt(&mut rv, rs_pipe_to_start(scope, global, slot, this, rec, dest, ws_rec, opts));
        }
        // 3: pipeThrough(transform, options)
        3 => {
            let tf_arg = args.get(0);
            if tf_arg.is_null_or_undefined() || (!tf_arg.is_object() && !tf_arg.is_function()) {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': parameter 1 is not of type 'ReadableWritablePair'.",
                );
                return None;
            }
            let tf = as_obj(tf_arg)?;
            let rk = v8_str(scope, "readable");
            let out = tf.get(scope, rk.into())?;
            let is_rs = as_obj(out)
                .and_then(|o| rs_rec(scope, global, slot, o))
                .is_some();
            if !is_rs {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': Failed to read the 'readable' property from 'ReadableWritablePair': Failed to convert value to 'ReadableStream'.",
                );
                return None;
            }
            let wk = v8_str(scope, "writable");
            let writable = tf.get(scope, wk.into())?;
            let ws_rec_opt =
                as_obj(writable).and_then(|w| ws_stream_rec(scope, w).map(|wr| (w, wr)));
            let Some((dest, ws_rec)) = ws_rec_opt else {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': Failed to read the 'writable' property from 'ReadableWritablePair': Failed to convert value to 'WritableStream'.",
                );
                return None;
            };
            // Parse options (including AbortSignal & getters) BEFORE lock checks.
            let opts = match parse_pipe_options(scope, global, args.get(1), "pipeThrough") {
                Ok(o) => o,
                Err(e) => {
                    scope.throw_exception(e);
                    return None;
                }
            };
            if idx_bool(scope, rec, 4) || idx_bool(scope, ws_rec, 1) {
                throw_type_error(
                    scope,
                    "Failed to execute 'pipeThrough' on 'ReadableStream': Cannot pipe a locked stream.",
                );
                return None;
            }
            if let Some(p) = rs_pipe_to_start(scope, global, slot, this, rec, dest, ws_rec, opts) {
                p.mark_as_handled();
            }
            rv.set(out);
        }
        // 4: tee()
        4 => {
            rv_opt(&mut rv, rs_tee_inner(scope, global, slot, this, rec, false));
        }
        // 5: values(options) -> inherits %AsyncIteratorPrototype%
        5 => {
            let opt_v = args.get(0);
            if !opt_v.is_null_or_undefined() && !opt_v.is_object() && !opt_v.is_function() {
                throw_type_error(
                    scope,
                    "Failed to execute 'values' on 'ReadableStream': parameter 1 is not of type 'ReadableStreamIteratorOptions'.",
                );
                return None;
            }
            let prevent_cancel = if let Some(o) = as_obj(opt_v) {
                let pk = v8_str(scope, "preventCancel");
                let pv = o.get(scope, pk.into())?;
                pv.boolean_value(scope)
            } else {
                false
            };
            let reader = rs_create_reader(scope, global, slot, this, rec, false)?;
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
});

pub fn install_streams(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_streams_on(scope, global, global);
}

pub(crate) fn install_streams_on(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    target_global: Local<'_, v8::Object>,
) {
    let state = v8::Array::new(scope, 7);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let async_iter_proto = create_rs_async_iter_proto(scope);
    state.set_index(scope, 0, undef);
    state.set_index(scope, 1, undef);
    state.set_index(scope, 2, undef);
    state.set_index(scope, 3, undef);
    state.set_index(scope, 4, undef);
    state.set_index(scope, 5, undef);
    state.set_index(scope, 6, async_iter_proto.into());
    let slot = alloc_patch_slot(scope, target_global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let slot_pk = streams_slot_priv_key(scope);
    let _ = target_global.set_private(scope, slot_pk, slot_v);

    let rsk = v8_str(scope, "ReadableStream");
    if !target_global
        .has_own_property(scope, rsk.into())
        .unwrap_or(false)
    {
        let ctor = mk_ctor(scope, cb_rs_ctor, "ReadableStream", 0, slot_v);
        let from_fn = mk_fn(scope, cb_rs_from, "from", 1, slot_v);
        set_prop(scope, ctor.into(), "from", from_fn.into());
        let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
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
        if let (Some(vf), Some(oc)) = (values_fn, prop_obj(scope, target_global, "Object")) {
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
        let rs_ctor_pk = intrinsic_rs_ctor_priv_key(scope);
        let _ = target_global.set_private(scope, rs_ctor_pk, ctor.into());
        seal_ctor_proto(scope, target_global, ctor.into());
        set_prop(scope, target_global, "ReadableStream", ctor.into());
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
        let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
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
        seal_ctor_proto(scope, target_global, ctor.into());
        set_prop(
            scope,
            target_global,
            "ReadableStreamDefaultController",
            ctor.into(),
        );
        let _ = call_global(scope, host_global, "_markNativeProto", &[proto.into()]);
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
        let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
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
        seal_ctor_proto(scope, target_global, ctor.into());
        set_prop(
            scope,
            target_global,
            "ReadableStreamDefaultReader",
            ctor.into(),
        );
        let _ = call_global(scope, host_global, "_markNativeProto", &[proto.into()]);
    }

    install_byob_interfaces(
        scope,
        host_global,
        target_global,
        slot,
        slot_v,
        undef,
        cb_rs_reader_method,
    );
    install_writable_transform(scope, host_global, target_global, slot, slot_v, undef);
    install_queuing_strategies_on(scope, host_global, target_global);
}
