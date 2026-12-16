//! WHATWG Streams §4.2.15 `ReadableStream.prototype.pipeTo` & `pipeThrough`.
//!
//! Uses V8 internal `v8::PromiseResolver` and `v8::Promise::then2` throughout
//! so piping never invokes monkey-patched `Promise`, `Promise.prototype.then`,
//! `Object.prototype.then`, or prototype `read`/`write` methods.
//!
//! Split out of `streams_d1k.rs` to stay under the 1,500-line cap.

use v8::{self, FunctionCallbackArguments, Local};

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::crypto_keys_d1p::as_resolver;
use super::dom_wrap_sel_d1h::mk_fn;
use super::streams_d1k::{
    cb_stream_runtime_cb, rs_cancel_impl, rs_create_reader, rs_finalize_close, rs_rec,
};
use super::streams_qs_d1k::{
    handle_tee_runtime_cb, null_proto_obj, p_reject_native, p_to_promise, settle_box_ok,
};
use super::streams_reader_d1k::{
    rs_read_internal_null_proto, rs_reader_release_lock, rs_try_dequeue_sync,
};
use super::streams_ts_d1k::{
    mk_resolver_box, rs_has_error, settle_any_box_err, settle_any_box_ok, ws_has_error,
};
use super::streams_wt_d1k::{enqueue_ws_op, ws_abort_internal, ws_desired_size_raw};

pub(crate) struct PipeOptions<'s> {
    pub(crate) prevent_close: bool,
    pub(crate) prevent_abort: bool,
    pub(crate) prevent_cancel: bool,
    pub(crate) signal: Option<Local<'s, v8::Object>>,
}

/// Read `StreamPipeOptions` dictionary properties in WebIDL alphabetical order
/// (`preventAbort`, `preventCancel`, `preventClose`, `signal`) BEFORE checking
/// stream locks.
pub(crate) fn parse_pipe_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    opt_val: Local<'s, v8::Value>,
    method_name: &str,
) -> Result<PipeOptions<'s>, Local<'s, v8::Value>> {
    if opt_val.is_null_or_undefined() {
        return Ok(PipeOptions {
            prevent_close: false,
            prevent_abort: false,
            prevent_cancel: false,
            signal: None,
        });
    }
    if !opt_val.is_object() && !opt_val.is_function() {
        let msg = v8_str(
            scope,
            &format!(
                "Failed to execute '{method_name}' on 'ReadableStream': parameter 2 is not of type 'StreamPipeOptions'."
            ),
        );
        return Err(v8::Exception::type_error(scope, msg));
    }
    let Ok(opt_obj) = Local::<v8::Object>::try_from(opt_val) else {
        let msg = v8_str(scope, "Invalid StreamPipeOptions");
        return Err(v8::Exception::type_error(scope, msg));
    };

    let mut read_bool = |key: &str| -> Result<bool, Local<'s, v8::Value>> {
        v8::tc_scope!(let tc, scope);
        let k = v8_str(tc, key);
        let v = opt_obj.get(tc, k.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            return Err(ex);
        }
        Ok(v.is_some_and(|x| x.boolean_value(tc)))
    };

    let prevent_abort = read_bool("preventAbort")?;
    let prevent_cancel = read_bool("preventCancel")?;
    let prevent_close = read_bool("preventClose")?;

    let sig_val = {
        v8::tc_scope!(let tc, scope);
        let k = v8_str(tc, "signal");
        let v = opt_obj.get(tc, k.into());
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            return Err(ex);
        }
        v
    };
    let signal = if let Some(sv) = sig_val.filter(|v| !v.is_undefined()) {
        let is_sig = Local::<v8::Object>::try_from(sv).ok().is_some_and(|so| {
            let ak = v8_str(scope, "_aborted");
            super::value_families::is_instance_of_global(scope, global, sv, "AbortSignal")
                && so.has_own_property(scope, ak.into()) == Some(true)
        });
        if !is_sig {
            let msg = v8_str(
                scope,
                &format!(
                    "Failed to execute '{method_name}' on 'ReadableStream': Failed to read the 'signal' property from 'StreamPipeOptions': Failed to convert value to 'AbortSignal'."
                ),
            );
            return Err(v8::Exception::type_error(scope, msg));
        }
        Local::<v8::Object>::try_from(sv).ok()
    } else {
        None
    };

    Ok(PipeOptions {
        prevent_close,
        prevent_abort,
        prevent_cancel,
        signal,
    })
}

// Pipe state `pst` Array layout (length 16):
//  0: slot (i32)
//  1: source (ReadableStream)
//  2: rec (rs_state Array)
//  3: reader (Object)
//  4: dest (WritableStream)
//  5: ws_rec (ws_state Array)
//  6: writer (internal sentinel Object)
//  7: preventClose (bool)
//  8: preventAbort (bool)
//  9: preventCancel (bool)
// 10: signal (AbortSignal or null)
// 11: abortListener (Function or null)
// 12: shuttingDown (bool)
// 13: currentWrite (Promise or null)
// 14: outerResolver (v8::PromiseResolver)
// 15: finalized (bool)

// Action codes for shutdownWithAction:
const ACT_NONE: i32 = 0;
const ACT_CLOSE: i32 = 1;
const ACT_ABORT: i32 = 2;
const ACT_CANCEL: i32 = 3;
const ACT_ABORT_AND_CANCEL: i32 = 4;

fn mk_pipe_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sub: i32,
    pst: Local<'_, v8::Array>,
    extra0: Option<Local<'_, v8::Value>>,
    extra1: Option<Local<'_, v8::Value>>,
    extra2: Option<Local<'_, v8::Value>>,
    arg_len: i32,
) -> Local<'s, v8::Function> {
    let ctx = v8::Array::new(scope, 6);
    ctx.set_index(scope, 0, v8::Integer::new(scope, 22).into());
    ctx.set_index(scope, 1, v8::Integer::new(scope, sub).into());
    ctx.set_index(scope, 2, pst.into());
    if let Some(e0) = extra0 {
        ctx.set_index(scope, 3, e0);
    }
    if let Some(e1) = extra1 {
        ctx.set_index(scope, 4, e1);
    }
    if let Some(e2) = extra2 {
        ctx.set_index(scope, 5, e2);
    }
    mk_fn(scope, cb_stream_runtime_cb, "", arg_len, ctx.into())
}

fn attach_handled_then2(
    scope: &mut v8::PinScope<'_, '_>,
    prom: Local<'_, v8::Promise>,
    on_ok: Local<'_, v8::Function>,
    on_err: Local<'_, v8::Function>,
) {
    if let Some(p2) = prom.then2(scope, on_ok, on_err) {
        p2.mark_as_handled();
    }
}

fn release_pipe_locks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    pst: Local<'_, v8::Array>,
) {
    let slot = pst
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if let (Some(reader), Some(rec)) = (
        pst.get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        pst.get_index(scope, 2)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) {
        rs_reader_release_lock(scope, global, slot, reader, rec);
    }
    if let Some(ws_rec) = pst
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let fv = v8::Boolean::new(scope, false);
        let nv = v8::null(scope);
        ws_rec.set_index(scope, 1, fv.into());
        ws_rec.set_index(scope, 14, nv.into());
        let settled = ws_has_error(scope, ws_rec)
            || ws_rec
                .get_index(scope, 11)
                .is_some_and(|v| v.boolean_value(scope));
        if !settled {
            let msg = v8_str(scope, "Writer was released");
            let err = v8::Exception::type_error(scope, msg);
            if let Some(rbox) = ws_rec
                .get_index(scope, 9)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                settle_any_box_err(scope, rbox, err, true);
            }
            if let Some(cbox) = ws_rec
                .get_index(scope, 13)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                settle_any_box_err(scope, cbox, err, true);
            }
        }
        ws_rec.set_index(scope, 9, nv.into());
        ws_rec.set_index(scope, 13, nv.into());
    }
}

fn pipe_finalize(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    pst: Local<'_, v8::Array>,
    is_error: bool,
    error: Local<'_, v8::Value>,
) {
    if pst
        .get_index(scope, 15)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    pst.set_index(scope, 15, tv.into());

    if let (Some(sig), Some(listener)) = (
        pst.get_index(scope, 10)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        pst.get_index(scope, 11)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let nv = v8::null(scope);
        pst.set_index(scope, 11, nv.into());
        let ev_k = v8_str(scope, "abort");
        v8::tc_scope!(let tc, scope);
        let _ = call_method(
            tc,
            sig,
            "removeEventListener",
            &[ev_k.into(), listener.into()],
        );
        if tc.has_caught() {
            tc.reset();
        }
    }

    release_pipe_locks(scope, global, pst);

    if let Some(res) = pst.get_index(scope, 14).and_then(as_resolver) {
        if res.get_promise(scope).state() == v8::PromiseState::Pending {
            if is_error {
                let _ = res.reject(scope, error);
            } else {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = res.resolve(scope, undef);
            }
        }
    }
}

fn pipe_do_shutdown_action<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pst: Local<'_, v8::Array>,
    action: i32,
    is_error: bool,
    orig_err: Local<'s, v8::Value>,
) {
    if action == ACT_NONE {
        pipe_finalize(scope, global, pst, is_error, orig_err);
        return;
    }
    let Some(rec) = pst
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        pipe_finalize(scope, global, pst, is_error, orig_err);
        return;
    };
    let Some(ws_rec) = pst
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        pipe_finalize(scope, global, pst, is_error, orig_err);
        return;
    };

    if action == ACT_ABORT_AND_CANCEL {
        let prevent_abort = pst
            .get_index(scope, 8)
            .is_some_and(|v| v.boolean_value(scope));
        let prevent_cancel = pst
            .get_index(scope, 9)
            .is_some_and(|v| v.boolean_value(scope));
        let mut proms: Vec<(i32, Local<v8::Promise>)> = Vec::new();
        // WHATWG Streams §4.2.15 abortAlgorithm: only abort dest if writable,
        // and only cancel source if readable (so already-errored streams do not
        // overwrite the AbortSignal reason).
        if !prevent_abort
            && super::streams_ts_d1k::ws_state(scope, ws_rec) == super::streams_ts_d1k::WS_WRITABLE
        {
            if let Some(ap) = ws_abort_internal(scope, global, ws_rec, orig_err)
                .and_then(|v| p_to_promise(scope, Some(v)))
            {
                ap.mark_as_handled();
                proms.push((0, ap));
            }
        }
        let rs_readable = !rs_has_error(scope, rec)
            && !rec
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope));
        if !prevent_cancel && rs_readable {
            if let Some(cp) = rs_cancel_impl(scope, global, rec, orig_err)
                .and_then(|v| p_to_promise(scope, Some(v)))
            {
                cp.mark_as_handled();
                proms.push((1, cp));
            }
        }
        if proms.is_empty() {
            pipe_finalize(scope, global, pst, true, orig_err);
            return;
        }
        // Wait for all abort/cancel promises to settle; prefer abort() rejection
        // over cancel() rejection (WHATWG Streams §4.2.9 Promise.all([abort, cancel])).
        let join_st = v8::Array::new(scope, 6);
        let fv = v8::Boolean::new(scope, false);
        join_st.set_index(scope, 0, v8::Integer::new(scope, proms.len() as i32).into());
        join_st.set_index(scope, 1, fv.into());
        join_st.set_index(scope, 2, orig_err);
        join_st.set_index(scope, 3, fv.into());
        join_st.set_index(scope, 4, orig_err);
        join_st.set_index(scope, 5, orig_err);
        for (tag, p) in proms {
            let tag_v: Local<v8::Value> = v8::Integer::new(scope, tag).into();
            let ok_cb = mk_pipe_cb(
                scope,
                8,
                pst,
                Some(join_st.into()),
                Some(v8::Boolean::new(scope, false).into()),
                Some(tag_v),
                1,
            );
            let er_cb = mk_pipe_cb(
                scope,
                8,
                pst,
                Some(join_st.into()),
                Some(v8::Boolean::new(scope, true).into()),
                Some(tag_v),
                1,
            );
            attach_handled_then2(scope, p, ok_cb, er_cb);
        }
        return;
    }

    let action_p = match action {
        ACT_CLOSE => {
            // WHATWG Streams §4.3.7 WritableStreamDefaultWriterCloseWithErrorPropagation:
            // closed/closing resolves undefined (waiting for in-flight close if closing);
            // errored/erroring rejects with storedError.
            let st = super::streams_ts_d1k::ws_state(scope, ws_rec);
            if st == super::streams_ts_d1k::WS_CLOSED {
                p_to_promise(scope, None)
            } else if st == super::streams_ts_d1k::WS_ERRORED
                || st == super::streams_ts_d1k::WS_ERRORING
            {
                let err = ws_rec
                    .get_index(scope, 4)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                p_reject_native(scope, err)
            } else if ws_rec
                .get_index(scope, 15)
                .is_some_and(|v| v.boolean_value(scope))
            {
                if let Some(tail) = ws_rec
                    .get_index(scope, 3)
                    .filter(|v| !v.is_null_or_undefined())
                {
                    p_to_promise(scope, Some(tail))
                } else {
                    p_to_promise(scope, None)
                }
            } else {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                enqueue_ws_op(scope, global, ws_rec, true, undef)
                    .and_then(|v| p_to_promise(scope, Some(v)))
            }
        }
        ACT_ABORT => ws_abort_internal(scope, global, ws_rec, orig_err)
            .and_then(|v| p_to_promise(scope, Some(v))),
        ACT_CANCEL => {
            rs_cancel_impl(scope, global, rec, orig_err).and_then(|v| p_to_promise(scope, Some(v)))
        }
        _ => None,
    };
    let Some(ap) = action_p else {
        pipe_finalize(scope, global, pst, is_error, orig_err);
        return;
    };
    ap.mark_as_handled();
    let ok_cb = mk_pipe_cb(
        scope,
        7,
        pst,
        Some(v8::Boolean::new(scope, is_error).into()),
        Some(orig_err),
        Some(v8::Boolean::new(scope, true).into()),
        0,
    );
    let er_cb = mk_pipe_cb(
        scope,
        7,
        pst,
        Some(v8::Boolean::new(scope, true).into()),
        None,
        Some(v8::Boolean::new(scope, false).into()),
        1,
    );
    attach_handled_then2(scope, ap, ok_cb, er_cb);
}

fn pipe_shutdown_with_action<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pst: Local<'_, v8::Array>,
    action: i32,
    is_error: bool,
    orig_err: Local<'s, v8::Value>,
) {
    if pst
        .get_index(scope, 12)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    pst.set_index(scope, 12, tv.into());

    // WHATWG Streams §4.2.15 `shutdownWithAction`: wait for any in-flight write
    // when dest is still writable before running the shutdown action.
    let ws_writable = pst
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|ws_rec| {
            !ws_has_error(scope, ws_rec)
                && !ws_rec
                    .get_index(scope, 11)
                    .is_some_and(|v| v.boolean_value(scope))
                && !ws_rec
                    .get_index(scope, 15)
                    .is_some_and(|v| v.boolean_value(scope))
        });
    if ws_writable {
        if let Some(cur_w) = pst
            .get_index(scope, 13)
            .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        {
            let rest_cb = mk_pipe_cb(
                scope,
                6,
                pst,
                Some(v8::Integer::new(scope, action).into()),
                Some(v8::Boolean::new(scope, is_error).into()),
                Some(orig_err),
                0,
            );
            attach_handled_then2(scope, cur_w, rest_cb, rest_cb);
            return;
        }
    }
    pipe_do_shutdown_action(scope, global, pst, action, is_error, orig_err);
}

fn pipe_pump_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    pst: Local<'_, v8::Array>,
) {
    if pst
        .get_index(scope, 12)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some(rec) = pst
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(ws_rec) = pst
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };

    loop {
        if pst
            .get_index(scope, 12)
            .is_some_and(|v| v.boolean_value(scope))
        {
            return;
        }
        // Wait for backpressure when dest desiredSize <= 0.
        if let Some(ds) = ws_desired_size_raw(scope, ws_rec) {
            if ds <= 0.0 {
                let ready_p = ws_rec
                    .get_index(scope, 9)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|b| b.get_index(scope, 0))
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
                    .or_else(|| {
                        let rbox = mk_resolver_box(scope)?;
                        ws_rec.set_index(scope, 9, rbox.into());
                        rbox.get_index(scope, 0)
                            .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
                    });
                if let Some(rp) = ready_p {
                    let resume_cb = mk_pipe_cb(scope, 0, pst, None, None, None, 0);
                    let noop_cb = mk_pipe_cb(scope, 9, pst, None, None, None, 1);
                    attach_handled_then2(scope, rp, resume_cb, noop_cb);
                    return;
                }
            }
        }

        if let Some((val, should_close)) = rs_try_dequeue_sync(scope, global, rec) {
            if let Some(wp) = enqueue_ws_op(scope, global, ws_rec, false, val)
                .and_then(|v| p_to_promise(scope, Some(v)))
            {
                wp.mark_as_handled();
                pst.set_index(scope, 13, wp.into());
                let clear_cb = mk_pipe_cb(scope, 2, pst, Some(wp.into()), None, None, 0);
                attach_handled_then2(scope, wp, clear_cb, clear_cb);
            }
            if should_close {
                rs_finalize_close(scope, rec);
                return;
            }
            continue;
        }
        if rec
            .get_index(scope, 2)
            .is_some_and(|v| v.boolean_value(scope))
        {
            if rs_has_error(scope, rec) {
                let err = rec
                    .get_index(scope, 3)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let prevent_abort = pst
                    .get_index(scope, 8)
                    .is_some_and(|v| v.boolean_value(scope));
                let act = if prevent_abort { ACT_NONE } else { ACT_ABORT };
                pipe_shutdown_with_action(scope, global, pst, act, true, err);
            } else {
                let prevent_close = pst
                    .get_index(scope, 7)
                    .is_some_and(|v| v.boolean_value(scope));
                let act = if prevent_close { ACT_NONE } else { ACT_CLOSE };
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                pipe_shutdown_with_action(scope, global, pst, act, false, undef);
            }
            return;
        }

        let Some(read_p) = rs_read_internal_null_proto(scope, global, rec) else {
            return;
        };
        let tv = v8::Boolean::new(scope, true);
        pst.set_index(scope, 16, tv.into());
        let ok_cb = mk_pipe_cb(scope, 1, pst, None, None, None, 1);
        let er_cb = mk_pipe_cb(scope, 9, pst, None, None, None, 1);
        attach_handled_then2(scope, read_p, ok_cb, er_cb);
        return;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rs_pipe_to_start<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    source: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    dest: Local<'_, v8::Object>,
    ws_rec: Local<'_, v8::Array>,
    opts: PipeOptions<'s>,
) -> Option<Local<'s, v8::Promise>> {
    // Re-check locks AFTER options getters ran!
    if rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
        || ws_rec
            .get_index(scope, 1)
            .is_some_and(|v| v.boolean_value(scope))
    {
        let msg = v8_str(
            scope,
            "Failed to execute 'pipeTo' on 'ReadableStream': Cannot pipe a locked stream.",
        );
        let err = v8::Exception::type_error(scope, msg);
        return p_reject_native(scope, err);
    }

    let reader = rs_create_reader(scope, global, slot, source, rec, false)?;
    // Acquire internal writer lock without calling JS `dest.getWriter()` or `global.Promise`.
    let writer = null_proto_obj(scope);
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    ws_rec.set_index(scope, 1, tv.into());
    ws_rec.set_index(scope, 14, writer.into());
    let ws_cbox = mk_resolver_box(scope)?;
    if ws_has_error(scope, ws_rec) {
        let err = ws_rec
            .get_index(scope, 4)
            .unwrap_or_else(|| v8::undefined(scope).into());
        settle_any_box_err(scope, ws_cbox, err, true);
    } else if ws_rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        settle_any_box_ok(scope, ws_cbox, None);
    }
    ws_rec.set_index(scope, 13, ws_cbox.into());

    // Mark source disturbed.
    rec.set_index(scope, 10, tv.into());

    let outer_res = v8::PromiseResolver::new(scope)?;
    let out_p = outer_res.get_promise(scope);

    let pst = v8::Array::new(scope, 18);
    pst.set_index(scope, 0, v8::Integer::new(scope, slot).into());
    pst.set_index(scope, 1, source.into());
    pst.set_index(scope, 2, rec.into());
    pst.set_index(scope, 3, reader.into());
    pst.set_index(scope, 4, dest.into());
    pst.set_index(scope, 5, ws_rec.into());
    pst.set_index(scope, 6, writer.into());
    pst.set_index(scope, 7, v8::Boolean::new(scope, opts.prevent_close).into());
    pst.set_index(scope, 8, v8::Boolean::new(scope, opts.prevent_abort).into());
    pst.set_index(
        scope,
        9,
        v8::Boolean::new(scope, opts.prevent_cancel).into(),
    );
    pst.set_index(
        scope,
        10,
        opts.signal.map(Into::into).unwrap_or_else(|| nv.into()),
    );
    pst.set_index(scope, 11, nv.into());
    pst.set_index(scope, 12, fv.into());
    // WHATWG Streams §4.2.9 step 11: `currentWrite` starts as a promise resolved
    // with undefined so pre-aborted shutdown waits for destination `start()`.
    let init_cw: Local<v8::Value> = p_to_promise(scope, None)
        .map(Into::into)
        .unwrap_or_else(|| nv.into());
    pst.set_index(scope, 13, init_cw);
    pst.set_index(scope, 14, outer_res.into());
    pst.set_index(scope, 15, fv.into());
    pst.set_index(scope, 16, fv.into());
    pst.set_index(scope, 17, fv.into());

    // Step 13: AbortSignal handling.
    if let Some(sig) = opts.signal {
        if get_prop(scope, sig, "aborted").is_some_and(|v| v.boolean_value(scope)) {
            let reason = get_prop(scope, sig, "reason").unwrap_or_else(|| {
                let msg = v8_str(scope, "The operation was aborted.");
                v8::Exception::error(scope, msg)
            });
            pipe_shutdown_with_action(scope, global, pst, ACT_ABORT_AND_CANCEL, true, reason);
            return Some(out_p);
        }
        let abort_cb = mk_pipe_cb(scope, 5, pst, None, None, None, 0);
        pst.set_index(scope, 11, abort_cb.into());
        let ev_k = v8_str(scope, "abort");
        let _ = call_method(
            scope,
            sig,
            "addEventListener",
            &[ev_k.into(), abort_cb.into()],
        );
    }

    // Immediate error/close checks before starting the pump loop.
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if rs_has_error(scope, rec) {
        let err = rec.get_index(scope, 3).unwrap_or(undef);
        let act = if opts.prevent_abort {
            ACT_NONE
        } else {
            ACT_ABORT
        };
        pipe_shutdown_with_action(scope, global, pst, act, true, err);
        return Some(out_p);
    }
    if ws_has_error(scope, ws_rec) {
        let err = ws_rec.get_index(scope, 4).unwrap_or(undef);
        let act = if opts.prevent_cancel {
            ACT_NONE
        } else {
            ACT_CANCEL
        };
        pipe_shutdown_with_action(scope, global, pst, act, true, err);
        return Some(out_p);
    }
    if rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let act = if opts.prevent_close {
            ACT_NONE
        } else {
            ACT_CLOSE
        };
        pipe_shutdown_with_action(scope, global, pst, act, false, undef);
        return Some(out_p);
    }
    if ws_rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
        || ws_rec
            .get_index(scope, 15)
            .is_some_and(|v| v.boolean_value(scope))
    {
        let msg = v8_str(scope, "Cannot pipe to a closing or closed WritableStream");
        let err = v8::Exception::type_error(scope, msg);
        let act = if opts.prevent_cancel {
            ACT_NONE
        } else {
            ACT_CANCEL
        };
        pipe_shutdown_with_action(scope, global, pst, act, true, err);
        return Some(out_p);
    }

    // Watch reader.closed and writer.closed via native Promise::then2.
    if let Some(rc_p) = rec
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|b| b.get_index(scope, 0))
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    {
        let on_rs_close = mk_pipe_cb(
            scope,
            3,
            pst,
            Some(v8::Boolean::new(scope, false).into()),
            None,
            None,
            0,
        );
        let on_rs_err = mk_pipe_cb(
            scope,
            3,
            pst,
            Some(v8::Boolean::new(scope, true).into()),
            None,
            None,
            1,
        );
        attach_handled_then2(scope, rc_p, on_rs_close, on_rs_err);
    }
    if let Some(wc_p) = ws_cbox
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    {
        let on_ws_close = mk_pipe_cb(
            scope,
            4,
            pst,
            Some(v8::Boolean::new(scope, false).into()),
            None,
            None,
            0,
        );
        let on_ws_err = mk_pipe_cb(
            scope,
            4,
            pst,
            Some(v8::Boolean::new(scope, true).into()),
            None,
            None,
            1,
        );
        attach_handled_then2(scope, wc_p, on_ws_close, on_ws_err);
    }

    // Kick off pump asynchronously via native Promise microtask (non-observable).
    if let Some(kick) = p_to_promise(scope, None) {
        let start_cb = mk_pipe_cb(scope, 0, pst, None, None, None, 0);
        let noop_cb = mk_pipe_cb(scope, 9, pst, None, None, None, 1);
        attach_handled_then2(scope, kick, start_cb, noop_cb);
    }

    Some(out_p)
}

/// Dispatcher for `kind == 22` callbacks inside `cb_stream_runtime_cb`.
pub(crate) fn handle_pipe_runtime_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments<'s>,
) {
    let sub = ctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(pst) = ctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    match sub {
        // 0: pump step
        0 => pipe_pump_step(scope, global, pst),
        // 1: read resolved({ value, done })
        1 => {
            let fv = v8::Boolean::new(scope, false);
            pst.set_index(scope, 16, fv.into());
            if pst
                .get_index(scope, 12)
                .is_some_and(|v| v.boolean_value(scope))
            {
                return;
            }
            let done = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| get_prop(scope, o, "done"))
                .is_some_and(|v| v.boolean_value(scope));
            if done {
                let prevent_close = pst
                    .get_index(scope, 7)
                    .is_some_and(|v| v.boolean_value(scope));
                let act = if prevent_close { ACT_NONE } else { ACT_CLOSE };
                pipe_shutdown_with_action(scope, global, pst, act, false, undef);
                return;
            }
            let val = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| get_prop(scope, o, "value"))
                .unwrap_or(undef);
            let Some(ws_rec) = pst
                .get_index(scope, 5)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if let Some(wp) = enqueue_ws_op(scope, global, ws_rec, false, val)
                .and_then(|v| p_to_promise(scope, Some(v)))
            {
                wp.mark_as_handled();
                pst.set_index(scope, 13, wp.into());
                let clear_cb = mk_pipe_cb(scope, 2, pst, Some(wp.into()), None, None, 0);
                attach_handled_then2(scope, wp, clear_cb, clear_cb);
            }
            if pst
                .get_index(scope, 17)
                .is_some_and(|v| v.boolean_value(scope))
            {
                pst.set_index(scope, 17, fv.into());
                let prevent_close = pst
                    .get_index(scope, 7)
                    .is_some_and(|v| v.boolean_value(scope));
                let act = if prevent_close { ACT_NONE } else { ACT_CLOSE };
                pipe_shutdown_with_action(scope, global, pst, act, false, undef);
                return;
            }
            // Continue pumping (or wait for backpressure inside pipe_pump_step).
            pipe_pump_step(scope, global, pst);
        }
        // 2: currentWrite settled -> clear pst[13] if still matching
        2 => {
            if let Some(wp) = ctx.get_index(scope, 3) {
                if pst
                    .get_index(scope, 13)
                    .is_some_and(|c| c.strict_equals(wp))
                {
                    let nv = v8::null(scope);
                    pst.set_index(scope, 13, nv.into());
                }
            }
        }
        // 3: source closed (extra0=false) or errored (extra0=true)
        3 => {
            let is_err = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            if is_err {
                let prevent_abort = pst
                    .get_index(scope, 8)
                    .is_some_and(|v| v.boolean_value(scope));
                let act = if prevent_abort { ACT_NONE } else { ACT_ABORT };
                pipe_shutdown_with_action(scope, global, pst, act, true, args.get(0));
            } else {
                if pst
                    .get_index(scope, 16)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    let tv = v8::Boolean::new(scope, true);
                    pst.set_index(scope, 17, tv.into());
                    return;
                }
                let prevent_close = pst
                    .get_index(scope, 7)
                    .is_some_and(|v| v.boolean_value(scope));
                let act = if prevent_close { ACT_NONE } else { ACT_CLOSE };
                pipe_shutdown_with_action(scope, global, pst, act, false, undef);
            }
        }
        // 4: dest closed (extra0=false) or errored (extra0=true)
        4 => {
            let is_err = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            let prevent_cancel = pst
                .get_index(scope, 9)
                .is_some_and(|v| v.boolean_value(scope));
            let act = if prevent_cancel { ACT_NONE } else { ACT_CANCEL };
            let err = if is_err {
                args.get(0)
            } else {
                let msg = v8_str(scope, "Cannot pipe to a closing or closed WritableStream");
                v8::Exception::type_error(scope, msg)
            };
            pipe_shutdown_with_action(scope, global, pst, act, true, err);
        }
        // 5: AbortSignal fired
        5 => {
            if pst
                .get_index(scope, 17)
                .is_some_and(|v| v.boolean_value(scope))
            {
                return;
            }
            let reason = pst
                .get_index(scope, 10)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|sig| get_prop(scope, sig, "reason"))
                .unwrap_or_else(|| {
                    let msg = v8_str(scope, "The operation was aborted.");
                    v8::Exception::error(scope, msg)
                });
            pipe_shutdown_with_action(scope, global, pst, ACT_ABORT_AND_CANCEL, true, reason);
        }
        // 6: currentWrite finished during shutdownWithAction -> run action
        6 => {
            let action = ctx
                .get_index(scope, 3)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(ACT_NONE);
            let is_err = ctx
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            let orig_err = ctx.get_index(scope, 5).unwrap_or(undef);
            pipe_do_shutdown_action(scope, global, pst, action, is_err, orig_err);
        }
        // 7: single shutdown action settled -> finalize
        7 => {
            let is_err = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            let use_orig = ctx
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope));
            let err = if use_orig {
                ctx.get_index(scope, 4).unwrap_or(undef)
            } else {
                args.get(0)
            };
            pipe_finalize(scope, global, pst, is_err, err);
        }
        // 8: abort+cancel join step
        8 => {
            let Some(join_st) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let this_failed = ctx
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            let tag = ctx
                .get_index(scope, 5)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if this_failed {
                let (flag_idx, err_idx) = if tag == 0 { (1, 2) } else { (3, 4) };
                join_st.set_index(scope, flag_idx, v8::Boolean::new(scope, true).into());
                join_st.set_index(scope, err_idx, args.get(0));
            }
            let rem = join_st
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(1)
                - 1;
            join_st.set_index(scope, 0, v8::Integer::new(scope, rem).into());
            if rem <= 0 {
                let err = if join_st
                    .get_index(scope, 1)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    join_st.get_index(scope, 2).unwrap_or(undef)
                } else if join_st
                    .get_index(scope, 3)
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    join_st.get_index(scope, 4).unwrap_or(undef)
                } else {
                    join_st.get_index(scope, 5).unwrap_or(undef)
                };
                pipe_finalize(scope, global, pst, true, err);
            }
        }
        // 9: handled error noop (watchers handle shutdown)
        _ => {}
    }
}

/// WHATWG Streams §4.2.19 `ReadableStreamDefaultTee` pull reaction when
/// `cloneForBranch2` is `true` (used by `Response.clone()` / `Request.clone()`):
/// eagerly `structuredClone`s the chunk for branch 2 BEFORE enqueueing branch 1
/// so mutations to branch 1's view never leak into branch 2.
pub(crate) fn handle_tee_clone_step<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    ts: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments,
) -> Option<Local<'s, v8::Value>> {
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
            ts.set_index(scope, 12, v8::Boolean::new(scope, true).into());
            if let Some(cbox) = ts
                .get_index(scope, 9)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                settle_box_ok(scope, cbox, None);
            }
        }
        return None;
    }

    let val = res_o
        .and_then(|o| get_prop(scope, o, "value"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let mut val2 = val;
    if !canceled2 {
        let sck = v8_str(scope, "structuredClone");
        if let Some(sc_fn) = global
            .get(scope, sck.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let cloned_res = {
                v8::tc_scope!(let tc, scope);
                let out = sc_fn.call(tc, global.into(), &[val]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(out)
                }
            };
            match cloned_res {
                Ok(Some(c)) => val2 = c,
                Ok(None) => {}
                Err(ex_opt) => {
                    let ex = ex_opt.unwrap_or_else(|| v8::undefined(scope).into());
                    if !canceled1 {
                        if let Some(c) = c1 {
                            let _ = call_method(scope, c, "error", &[ex]);
                        }
                    }
                    if let Some(c) = c2 {
                        let _ = call_method(scope, c, "error", &[ex]);
                    }
                    if let Some(reader) = ts
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, reader, "cancel", &[ex]);
                    }
                    if !ts
                        .get_index(scope, 12)
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        ts.set_index(scope, 12, v8::Boolean::new(scope, true).into());
                        if let Some(cbox) = ts
                            .get_index(scope, 9)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            settle_box_ok(scope, cbox, None);
                        }
                    }
                    return None;
                }
            }
        }
    }
    if !canceled1 {
        if let Some(c) = c1 {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, c, "enqueue", &[val]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    if !canceled2 {
        if let Some(c) = c2 {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, c, "enqueue", &[val2]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    if ts
        .get_index(scope, 18)
        .is_some_and(|v| v.boolean_value(scope))
    {
        ts.set_index(scope, 18, v8::Boolean::new(scope, false).into());
        let derr = ts
            .get_index(scope, 17)
            .unwrap_or_else(|| v8::undefined(scope).into());
        if !canceled1 {
            if let Some(c) = c1 {
                let _ = call_method(scope, c, "error", &[derr]);
            }
        }
        if !canceled2 {
            if let Some(c) = c2 {
                let _ = call_method(scope, c, "error", &[derr]);
            }
        }
        return None;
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
                    .and_then(|b| rs_rec(scope, global, slot, b))
                    .is_some_and(|r| {
                        r.get_index(scope, 6)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            .is_some_and(|q| q.length() > 0)
                    })
        });
        if still_demanded {
            let _ = handle_tee_runtime_cb(scope, global, ctx, 15, args);
        }
    }
    None
}
