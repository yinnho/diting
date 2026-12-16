//! Phase 9D: `WebSocketStream` bridging `op_ws_*`, `ReadableStream`,
//! `WritableStream`, and `AbortSignal`.
//!
//! Shared security/policy helpers and `WebSocketError` live in `ws_policy_d2.rs`.

use std::collections::HashSet;

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{new_dom_exception, throw_dom_exception, throw_type_error};
use super::crypto_keys_d1p::as_resolver;
use super::fetch_helpers_d1j::read_bytes_from_val;
use super::finalize::obj_helpers;
use super::finalize_window::{define_accessor, make_native_fn, RawCb};
use super::headers_api::is_http_token;
use super::worker_d1m::call_method;
use super::ws_policy_d2::{
    cb_iframe_ws_spv_microtask, cb_ws_err_ctor, cb_ws_err_get, encode_base64_std, get_priv,
    install_ws_error, make_ws_error_internal, mk_rt_fn, set_priv, validate_close_info,
    PRIV_WS_ERR_CODE, PRIV_WS_ERR_REASON,
};
pub(super) use super::ws_policy_d2::{
    check_ws_iframe_csp, encode_ws_open_payload, has_ws_url_fragment, is_ws_mixed_content_blocked,
    validate_ws_target_address_space,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

const PRIV_WSS_STATE: &str = "diting:wss_state";

const WSS_STATE_CONNECTING: i32 = 0;
const WSS_STATE_OPEN: i32 = 1;
const WSS_STATE_CLOSING: i32 = 2;
const WSS_STATE_CLOSED: i32 = 3;

pub(crate) fn ws_stream_d2_external_refs() -> [RawCb; 17] {
    [
        cb_ws_err_ctor,
        cb_ws_err_get,
        cb_wss_ctor,
        cb_wss_get,
        cb_wss_close,
        cb_wss_open_kick,
        cb_wss_open_then,
        cb_wss_pump_step,
        cb_wss_abort_handler,
        cb_wss_rs_start,
        cb_wss_rs_pull,
        cb_wss_rs_cancel,
        cb_wss_ws_start,
        cb_wss_ws_write,
        cb_wss_ws_close,
        cb_wss_ws_abort,
        cb_iframe_ws_spv_microtask,
    ]
}

fn wss_detach_abort(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) {
    if let (Some(sig), Some(afn)) = (
        st.get_index(scope, 13)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 14)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let ev = v8_str(scope, "abort");
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, sig, "removeEventListener", &[ev.into(), afn.into()]);
    }
    let undef = v8::undefined(scope);
    st.set_index(scope, 13, undef.into());
    st.set_index(scope, 14, undef.into());
}

fn wss_abort_reason<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sig: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(r) = get_prop(scope, sig, "reason").filter(|v| !v.is_undefined()) {
        return r;
    }
    new_dom_exception(scope, "The operation was aborted.", "AbortError")
}

fn wss_send_close(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    wire_code: u16,
    reason: &str,
) {
    if let Some(id) = st.get_index(scope, 6).filter(|v| !v.is_undefined()) {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let cv = v8::Integer::new(scope, i32::from(wire_code));
            let rv_s = v8_str(scope, reason);
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, ops, "op_ws_close", &[id, cv.into(), rv_s.into()]);
        }
    }
}

fn wss_write_invalid_state_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
) -> Local<'s, v8::Value> {
    if let Some(existing) = st.get_index(scope, 15).filter(|v| !v.is_undefined()) {
        return existing;
    }
    let err = new_dom_exception(
        scope,
        "WebSocket is already in CLOSING or CLOSED state.",
        "InvalidStateError",
    );
    st.set_index(scope, 15, err);
    err
}

fn wss_finish(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    code: u16,
    reason: &str,
    was_clean: bool,
) {
    if st
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let s3 = v8::Integer::new(scope, WSS_STATE_CLOSED);
    let tv = v8::Boolean::new(scope, true);
    let undef = v8::undefined(scope);
    st.set_index(scope, 1, s3.into());
    st.set_index(scope, 8, tv.into());
    st.set_index(scope, 6, undef.into());
    wss_detach_abort(scope, st);

    let opened_settled = st
        .get_index(scope, 7)
        .is_some_and(|v| v.boolean_value(scope));
    let rs_ctrl = st
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let ws_ctrl = st
        .get_index(scope, 10)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let cw_res = st.get_index(scope, 11).and_then(as_resolver);
    let closed_res = st.get_index(scope, 3).and_then(as_resolver);
    let mut had_pending_writes = false;
    let werr = wss_write_invalid_state_err(scope, st);
    if let Some(pw) = st
        .get_index(scope, 18)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if pw.length() > 0 {
            had_pending_writes = true;
            let fresh = v8::Array::new(scope, 0);
            st.set_index(scope, 18, fresh.into());
            for i in 0..pw.length() {
                if let Some(res) = pw.get_index(scope, i).and_then(as_resolver) {
                    if res.get_promise(scope).state() == v8::PromiseState::Pending {
                        let _ = res.reject(scope, werr);
                    }
                }
            }
        }
    }

    if !had_pending_writes {
        if let Some(wc) = ws_ctrl {
            if super::streams_wt_d1k::ws_ctrl_has_queued_writes(scope, global, wc) {
                had_pending_writes = true;
            }
        }
    }

    if was_clean && opened_settled {
        if let Some(rc) = rs_ctrl {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, rc, "close", &[]);
        }
        if let Some(wc) = ws_ctrl {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, wc, "error", &[werr]);
        }
        if had_pending_writes {
            let err = make_ws_error_internal(
                scope,
                global,
                "WebSocket closed with unwritten data.",
                Some(code),
                reason,
            );
            if let Some(res) = cw_res {
                let _ = res.reject(scope, err);
            }
            if let Some(res) = closed_res {
                let _ = res.reject(scope, err);
            }
        } else {
            if let Some(res) = cw_res {
                let u = v8::undefined(scope);
                let _ = res.resolve(scope, u.into());
            }
            if let Some(res) = closed_res {
                let info_obj = v8::Object::new(scope);
                let cv = v8::Integer::new(scope, i32::from(code));
                let rv_s = v8_str(scope, reason);
                set_prop(scope, info_obj, "closeCode", cv.into());
                set_prop(scope, info_obj, "reason", rv_s.into());
                let _ = res.resolve(scope, info_obj.into());
            }
        }
        return;
    }

    let err = make_ws_error_internal(
        scope,
        global,
        if !opened_settled {
            "WebSocket connection failed."
        } else {
            "WebSocket closed abnormally."
        },
        Some(code),
        reason,
    );
    if !opened_settled {
        st.set_index(scope, 7, tv.into());
        if let Some(ores) = st.get_index(scope, 2).and_then(as_resolver) {
            let _ = ores.reject(scope, err);
        }
    }
    if let Some(rc) = rs_ctrl {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, rc, "error", &[err]);
    }
    if let Some(wc) = ws_ctrl {
        let wc_err = if had_pending_writes { werr } else { err };
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, wc, "error", &[wc_err]);
    }
    if let Some(res) = cw_res {
        let _ = res.reject(scope, err);
    }
    if let Some(res) = closed_res {
        let _ = res.reject(scope, err);
    }
}

fn wss_should_pump(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) -> bool {
    let cur_state = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(WSS_STATE_CLOSED);
    if cur_state == WSS_STATE_CONNECTING || cur_state == WSS_STATE_CLOSING {
        return true;
    }
    let has_pending_writes = st
        .get_index(scope, 18)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|pw| pw.length() > 0);
    if has_pending_writes {
        return true;
    }
    st.get_index(scope, 9)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|rc| get_prop(scope, rc, "desiredSize"))
        .and_then(|v| v.number_value(scope))
        .is_none_or(|ds| ds > 0.0)
}

fn wss_schedule_pump(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    id: Local<'_, v8::Value>,
) {
    if st
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if st
        .get_index(scope, 19)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if !st
        .get_index(scope, 6)
        .is_some_and(|cur| cur.strict_equals(id))
    {
        return;
    }
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tv_active = v8::Boolean::new(scope, true);
    st.set_index(scope, 19, tv_active.into());
    let next_p = {
        v8::tc_scope!(let tc, scope);
        call_method(tc, ops, "op_ws_next_message", &[id])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(next_p) = next_p else {
        let fv_active = v8::Boolean::new(scope, false);
        st.set_index(scope, 19, fv_active.into());
        return;
    };
    let ok_ctx = v8::Array::new(scope, 3);
    ok_ctx.set_index(scope, 0, st.into());
    ok_ctx.set_index(scope, 1, id);
    let fv = v8::Boolean::new(scope, false);
    ok_ctx.set_index(scope, 2, fv.into());
    let err_ctx = v8::Array::new(scope, 3);
    err_ctx.set_index(scope, 0, st.into());
    err_ctx.set_index(scope, 1, id);
    let tv = v8::Boolean::new(scope, true);
    err_ctx.set_index(scope, 2, tv.into());
    if let (Some(ok_cb), Some(err_cb)) = (
        mk_rt_fn(scope, cb_wss_pump_step, ok_ctx.into(), 1),
        mk_rt_fn(scope, cb_wss_pump_step, err_ctx.into(), 1),
    ) {
        let _ = call_method(scope, next_p, "then", &[ok_cb.into(), err_cb.into()]);
    }
}

fn wss_initiate_stream_close<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    reason_arg: Option<Local<'_, v8::Value>>,
) -> Local<'s, v8::Value> {
    if let Some(existing_p) = st.get_index(scope, 12).filter(|v| !v.is_undefined()) {
        return existing_p;
    }
    let Some(res) = v8::PromiseResolver::new(scope) else {
        return v8::undefined(scope).into();
    };
    let prom = res.get_promise(scope);
    let cur_state = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(WSS_STATE_CLOSED);
    if cur_state == WSS_STATE_CLOSED {
        let u = v8::undefined(scope);
        let _ = res.resolve(scope, u.into());
        return prom.into();
    }
    st.set_index(scope, 11, res.into());
    st.set_index(scope, 12, prom.into());
    if cur_state == WSS_STATE_OPEN {
        let mut wire_code: u16 = 0;
        let mut reason_s = String::new();
        if let Some(r_val) = reason_arg {
            if let Ok(r_obj) = Local::<v8::Object>::try_from(r_val) {
                if let Some(cv) = get_priv(scope, r_obj, PRIV_WS_ERR_CODE) {
                    if !cv.is_null_or_undefined() {
                        wire_code = cv.int32_value(scope).unwrap_or(0) as u16;
                    }
                    if let Some(rv_s) = get_priv(scope, r_obj, PRIV_WS_ERR_REASON) {
                        reason_s = rv_s.to_rust_string_lossy(scope);
                    }
                    if wire_code == 0 && !reason_s.is_empty() {
                        wire_code = 1000;
                    }
                }
            }
        }
        let s2 = v8::Integer::new(scope, WSS_STATE_CLOSING);
        st.set_index(scope, 1, s2.into());
        wss_send_close(scope, global, st, wire_code, &reason_s);
        if let Some(id) = st.get_index(scope, 6).filter(|v| !v.is_undefined()) {
            wss_schedule_pump(scope, global, st, id);
        }
    }
    prom.into()
}

unsafe extern "C" fn cb_wss_rs_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        st.set_index(scope, 9, args.get(0));
    }
}

unsafe extern "C" fn cb_wss_rs_pull(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(id) = st.get_index(scope, 6).filter(|v| !v.is_undefined()) {
            wss_schedule_pump(scope, global, st, id);
        }
    }
}

unsafe extern "C" fn cb_wss_rs_cancel(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        let p = wss_initiate_stream_close(scope, global, st, Some(args.get(0)));
        rv.set(p);
    }
}

unsafe extern "C" fn cb_wss_ws_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        st.set_index(scope, 10, args.get(0));
    }
}

fn reject_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let _ = res.reject(scope, err);
        return res.get_promise(scope).into();
    }
    v8::undefined(scope).into()
}

unsafe extern "C" fn cb_wss_ws_write(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let cur_state = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(WSS_STATE_CLOSED);
    if cur_state != WSS_STATE_OPEN {
        let err = wss_write_invalid_state_err(scope, st);
        rv.set(reject_promise(scope, err));
        return;
    }
    let chunk = args.get(0);
    let (kind, payload_s): (&str, String) = if chunk.is_shared_array_buffer() {
        let msg = v8_str(
            scope,
            "Failed to execute 'write' on 'WebSocketStream': SharedArrayBuffer is not allowed.",
        );
        let err = v8::Exception::type_error(scope, msg);
        rv.set(reject_promise(scope, err));
        return;
    } else if chunk.is_array_buffer() {
        let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(chunk) else {
            return;
        };
        let is_resizable =
            get_prop(scope, ab.into(), "resizable").is_some_and(|v| v.boolean_value(scope));
        if is_resizable || ab.was_detached() {
            let msg = v8_str(
                scope,
                "Failed to execute 'write' on 'WebSocketStream': Resizable or detached ArrayBuffer is not allowed.",
            );
            let err = v8::Exception::type_error(scope, msg);
            rv.set(reject_promise(scope, err));
            return;
        }
        let raw = read_bytes_from_val(scope, chunk);
        ("binary", encode_base64_std(&raw))
    } else if chunk.is_array_buffer_view() {
        let Ok(view_obj) = Local::<v8::Object>::try_from(chunk) else {
            return;
        };
        if let Some(buf_v) = get_prop(scope, view_obj, "buffer") {
            let is_shared = buf_v.is_shared_array_buffer();
            let is_resiz = Local::<v8::Object>::try_from(buf_v)
                .ok()
                .and_then(|bo| get_prop(scope, bo, "resizable"))
                .is_some_and(|v| v.boolean_value(scope));
            let is_det = Local::<v8::ArrayBuffer>::try_from(buf_v)
                .ok()
                .is_some_and(|ab| ab.was_detached());
            if is_shared || is_resiz || is_det {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'write' on 'WebSocketStream': Views over shared, resizable, or detached buffers are not allowed.",
                );
                let err = v8::Exception::type_error(scope, msg);
                rv.set(reject_promise(scope, err));
                return;
            }
        }
        let raw = read_bytes_from_val(scope, chunk);
        ("binary", encode_base64_std(&raw))
    } else {
        let converted = {
            v8::tc_scope!(let tc, scope);
            match chunk.to_string(tc) {
                Some(sv) => Ok(sv.to_rust_string_lossy(tc)),
                None => Err(tc.exception().unwrap_or_else(|| {
                    let msg = v8_str(tc, "Cannot convert chunk to string");
                    v8::Exception::type_error(tc, msg)
                })),
            }
        };
        match converted {
            Ok(s) => ("text", s),
            Err(exc) => {
                rv.set(reject_promise(scope, exc));
                return;
            }
        }
    };
    if let (Some(id), Some(ops)) = (
        st.get_index(scope, 6).filter(|v| !v.is_undefined()),
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        let kv = v8_str(scope, kind);
        let pv = v8_str(scope, &payload_s);
        let _ = call_method(scope, ops, "op_ws_send", &[id, kv.into(), pv.into()]);
        if let Some(res) = v8::PromiseResolver::new(scope) {
            let prom = res.get_promise(scope);
            if let Some(pw) = st
                .get_index(scope, 18)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let idx = pw.length();
                pw.set_index(scope, idx, res.into());
            }
            wss_schedule_pump(scope, global, st, id);
            rv.set(prom.into());
        }
    }
}

unsafe extern "C" fn cb_wss_ws_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        let p = wss_initiate_stream_close(scope, global, st, None);
        rv.set(p);
    }
}

unsafe extern "C" fn cb_wss_ws_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        let p = wss_initiate_stream_close(scope, global, st, Some(args.get(0)));
        rv.set(p);
    }
}

unsafe extern "C" fn cb_wss_pump_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(st), Some(id)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        ctx.get_index(scope, 1),
    ) else {
        return;
    };
    let fv_active = v8::Boolean::new(scope, false);
    st.set_index(scope, 19, fv_active.into());
    let is_err = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    if is_err {
        wss_finish(scope, global, st, 1006, "", false);
        return;
    }
    if st
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let raw_s = args.get(0).to_rust_string_lossy(scope);
    let rs = v8_str(scope, &raw_s);
    let ev = {
        v8::tc_scope!(let tc, scope);
        v8::json::parse(tc, rs).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(ev) = ev else {
        return;
    };
    let kind = get_prop(scope, ev, "kind")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match kind.as_str() {
        "open" => {
            let cur_state = st
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(WSS_STATE_CLOSED);
            if cur_state != WSS_STATE_CONNECTING {
                wss_send_close(scope, global, st, 0, "");
                return;
            }
            let s1 = v8::Integer::new(scope, WSS_STATE_OPEN);
            let tv = v8::Boolean::new(scope, true);
            st.set_index(scope, 1, s1.into());
            st.set_index(scope, 7, tv.into());
            wss_detach_abort(scope, st);

            let protocol = get_prop(scope, ev, "protocol")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "").into());
            let extensions = get_prop(scope, ev, "extensions")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "").into());

            let rs_src = v8::Object::new(scope);
            if let Some(f) = mk_rt_fn(scope, cb_wss_rs_start, st.into(), 1) {
                set_prop(scope, rs_src, "start", f.into());
            }
            if let Some(f) = mk_rt_fn(scope, cb_wss_rs_pull, st.into(), 1) {
                set_prop(scope, rs_src, "pull", f.into());
            }
            if let Some(f) = mk_rt_fn(scope, cb_wss_rs_cancel, st.into(), 1) {
                set_prop(scope, rs_src, "cancel", f.into());
            }
            let readable = get_prop(scope, global, "ReadableStream")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[rs_src.into()]))
                .map(Into::into)
                .unwrap_or_else(|| v8::undefined(scope).into());

            let ws_sink = v8::Object::new(scope);
            if let Some(f) = mk_rt_fn(scope, cb_wss_ws_start, st.into(), 1) {
                set_prop(scope, ws_sink, "start", f.into());
            }
            if let Some(f) = mk_rt_fn(scope, cb_wss_ws_write, st.into(), 2) {
                set_prop(scope, ws_sink, "write", f.into());
            }
            if let Some(f) = mk_rt_fn(scope, cb_wss_ws_close, st.into(), 0) {
                set_prop(scope, ws_sink, "close", f.into());
            }
            if let Some(f) = mk_rt_fn(scope, cb_wss_ws_abort, st.into(), 1) {
                set_prop(scope, ws_sink, "abort", f.into());
            }
            let writable = get_prop(scope, global, "WritableStream")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[ws_sink.into()]))
                .map(Into::into)
                .unwrap_or_else(|| v8::undefined(scope).into());

            if let Some(ores) = st.get_index(scope, 2).and_then(as_resolver) {
                let open_info = v8::Object::new(scope);
                set_prop(scope, open_info, "readable", readable);
                set_prop(scope, open_info, "writable", writable);
                set_prop(scope, open_info, "protocol", protocol);
                set_prop(scope, open_info, "extensions", extensions);
                let _ = ores.resolve(scope, open_info.into());
            }
            wss_schedule_pump(scope, global, st, id);
        }
        "message" => {
            let is_bin = get_prop(scope, ev, "binary").is_some_and(|v| v.boolean_value(scope));
            let raw_data = get_prop(scope, ev, "data").unwrap_or_else(|| v8_str(scope, "").into());
            let val: Local<v8::Value> = if is_bin {
                let b64 = raw_data.to_rust_string_lossy(scope);
                let bytes = super::fetch_helpers_d1j::decode_base64_clean(&b64);
                super::fetch_helpers_d1j::vec_to_u8_array(scope, &bytes).into()
            } else {
                raw_data
            };
            if let Some(rc) = st
                .get_index(scope, 9)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, rc, "enqueue", &[val]);
            }
            if wss_should_pump(scope, st) {
                wss_schedule_pump(scope, global, st, id);
            }
        }
        "write_done" => {
            if let Some(pw) = st
                .get_index(scope, 18)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if pw.length() > 0 {
                    if let Some(res) =
                        call_method(scope, pw.into(), "shift", &[]).and_then(as_resolver)
                    {
                        if res.get_promise(scope).state() == v8::PromiseState::Pending {
                            let u = v8::undefined(scope);
                            let _ = res.resolve(scope, u.into());
                        }
                    }
                }
            }
            if wss_should_pump(scope, st) {
                wss_schedule_pump(scope, global, st, id);
            }
        }
        "error" => {
            wss_schedule_pump(scope, global, st, id);
        }
        "close" => {
            let code = get_prop(scope, ev, "code")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(1006) as u16;
            let reason = get_prop(scope, ev, "reason")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let was_clean = get_prop(scope, ev, "wasClean")
                .filter(|v| v.is_boolean())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(code != 1006);
            wss_finish(scope, global, st, code, &reason, was_clean);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_wss_open_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(st) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_err = ctx
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    if is_err {
        wss_finish(scope, global, st, 1006, "", false);
        return;
    }
    let raw_s = args.get(0).to_rust_string_lossy(scope);
    let rs = v8_str(scope, &raw_s);
    let res = {
        v8::tc_scope!(let tc, scope);
        v8::json::parse(tc, rs).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(res) = res else {
        wss_finish(scope, global, st, 1006, "", false);
        return;
    };
    if get_prop(scope, res, "error").is_some_and(|v| v.boolean_value(scope)) {
        wss_finish(scope, global, st, 1006, "", false);
        return;
    }
    let id = get_prop(scope, res, "id").unwrap_or_else(|| v8::undefined(scope).into());
    let cur_state = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(WSS_STATE_CLOSED);
    if st
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope))
        || cur_state >= WSS_STATE_CLOSING
    {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let c0 = v8::Integer::new(scope, 0);
            let emp = v8_str(scope, "");
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, ops, "op_ws_close", &[id, c0.into(), emp.into()]);
        }
        wss_finish(scope, global, st, 1006, "", false);
        return;
    }
    st.set_index(scope, 6, id);
    wss_schedule_pump(scope, global, st, id);
}

unsafe extern "C" fn cb_wss_open_kick(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let cur_state = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(WSS_STATE_CLOSED);
    if cur_state != WSS_STATE_CONNECTING
        || st
            .get_index(scope, 8)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let url_v = st
        .get_index(scope, 0)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let url_s = url_v.to_rust_string_lossy(scope);
    let iwin = st
        .get_index(scope, 16)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        wss_finish(scope, global, st, 1006, "", false);
        return;
    };
    let mut payload_s = st
        .get_index(scope, 17)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "[]".to_string());
    match check_ws_iframe_csp(scope, global, iwin, &url_s) {
        Some(false) => {
            wss_finish(scope, global, st, 1006, "", false);
            return;
        }
        Some(true) => {
            if !payload_s.contains("skipDocCsp") {
                if payload_s.starts_with('[') {
                    payload_s = format!("{{\"protocols\":{payload_s},\"skipDocCsp\":true}}");
                } else if payload_s.ends_with('}') {
                    payload_s.pop();
                    payload_s.push_str(",\"skipDocCsp\":true}");
                }
            }
        }
        None => {
            let kv = v8_str(scope, "connect");
            let ev = v8_str(scope, "");
            let allowed = call_method(
                scope,
                ops,
                "op_csp_allows_url",
                &[kv.into(), url_v, ev.into()],
            )
            .is_none_or(|v| v.boolean_value(scope));
            super::csp_report_d2::flush_csp_violations(scope, global);
            if !allowed {
                wss_finish(scope, global, st, 1006, "", false);
                return;
            }
        }
    }
    if is_ws_mixed_content_blocked(scope, global, iwin, &url_s) {
        wss_finish(scope, global, st, 1006, "", false);
        return;
    }
    let pv = v8_str(scope, &payload_s);
    let Some(op_p) = call_method(scope, ops, "op_ws_open", &[url_v, pv.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        wss_finish(scope, global, st, 1006, "", false);
        return;
    };
    let ok_ctx = v8::Array::new(scope, 2);
    ok_ctx.set_index(scope, 0, st.into());
    let fv = v8::Boolean::new(scope, false);
    ok_ctx.set_index(scope, 1, fv.into());
    let err_ctx = v8::Array::new(scope, 2);
    err_ctx.set_index(scope, 0, st.into());
    let tv = v8::Boolean::new(scope, true);
    err_ctx.set_index(scope, 1, tv.into());
    if let (Some(ok_cb), Some(err_cb)) = (
        mk_rt_fn(scope, cb_wss_open_then, ok_ctx.into(), 1),
        mk_rt_fn(scope, cb_wss_open_then, err_ctx.into(), 1),
    ) {
        let _ = call_method(scope, op_p, "then", &[ok_cb.into(), err_cb.into()]);
    }
}

unsafe extern "C" fn cb_wss_abort_handler(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let cur_state = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(WSS_STATE_CLOSED);
    if cur_state != WSS_STATE_CONNECTING
        || st
            .get_index(scope, 7)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let reason = st
        .get_index(scope, 13)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|sig| wss_abort_reason(scope, sig))
        .unwrap_or_else(|| new_dom_exception(scope, "The operation was aborted.", "AbortError"));
    let s3 = v8::Integer::new(scope, WSS_STATE_CLOSED);
    let tv = v8::Boolean::new(scope, true);
    st.set_index(scope, 1, s3.into());
    st.set_index(scope, 7, tv.into());
    st.set_index(scope, 8, tv.into());
    wss_send_close(scope, global, st, 0, "");
    let undef = v8::undefined(scope);
    st.set_index(scope, 6, undef.into());
    wss_detach_abort(scope, st);
    if let Some(ores) = st.get_index(scope, 2).and_then(as_resolver) {
        let _ = ores.reject(scope, reason);
    }
    if let Some(cres) = st.get_index(scope, 3).and_then(as_resolver) {
        let _ = cres.reject(scope, reason);
    }
}

unsafe extern "C" fn cb_wss_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'WebSocketStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'WebSocketStream': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(url_sv) = args.get(0).to_string(scope) else {
        return;
    };
    let raw_url = url_sv.to_rust_string_lossy(scope);
    let Some(url_ctor) =
        get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let iwin = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let base_s = super::iframe_nav_d1n::window_base_url(scope, global, iwin);
    let parsed_opt = {
        v8::tc_scope!(let tc, scope);
        if base_s.contains("://") {
            let bv = v8_str(tc, &base_s);
            url_ctor.new_instance(tc, &[url_sv.into(), bv.into()])
        } else {
            url_ctor.new_instance(tc, &[url_sv.into()])
        }
    };
    let Some(mut parsed) = parsed_opt else {
        let msg = format!("Failed to construct 'WebSocketStream': The URL '{raw_url}' is invalid.");
        throw_dom_exception(scope, &msg, "SyntaxError");
        return;
    };
    let mut scheme = get_prop(scope, parsed, "protocol")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
        .trim_end_matches(':')
        .to_ascii_lowercase();
    if scheme == "http" || scheme == "https" {
        let href = get_prop(scope, parsed, "href")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let ns = if scheme == "http" { "ws" } else { "wss" };
        let replaced = if let Some(rest) = href.get(scheme.len() + 1..) {
            format!("{ns}:{rest}")
        } else {
            href
        };
        let rv_s = v8_str(scope, &replaced);
        if let Some(p2) = url_ctor.new_instance(scope, &[rv_s.into()]) {
            parsed = p2;
        }
        scheme = ns.to_string();
    }
    if scheme != "ws" && scheme != "wss" {
        let msg = format!(
            "Failed to construct 'WebSocketStream': The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '{scheme}' is not allowed."
        );
        throw_dom_exception(scope, &msg, "SyntaxError");
        return;
    }
    if has_ws_url_fragment(scope, &raw_url, parsed) {
        throw_dom_exception(
            scope,
            "Failed to construct 'WebSocketStream': Fragment identifiers are not allowed in WebSocket URLs.",
            "SyntaxError",
        );
        return;
    }

    let mut protocols: Vec<String> = Vec::new();
    let mut sig_opt: Option<Local<v8::Object>> = None;
    let mut target_addr_space: Option<String> = None;

    let opts_v = args.get(1);
    if !opts_v.is_undefined() && !opts_v.is_null() {
        let Ok(opts_obj) = Local::<v8::Object>::try_from(opts_v) else {
            throw_type_error(
                scope,
                "Failed to construct 'WebSocketStream': The provided value is not of type 'WebSocketStreamOptions'.",
            );
            return;
        };
        if let Some(p_val) = get_prop(scope, opts_obj, "protocols") {
            if !p_val.is_undefined() {
                if !p_val.is_object() || p_val.is_null() {
                    throw_type_error(
                        scope,
                        "Failed to construct 'WebSocketStream': Failed to read the 'protocols' property from 'WebSocketStreamOptions': The provided value cannot be converted to a sequence.",
                    );
                    return;
                }
                let Ok(p_obj) = Local::<v8::Object>::try_from(p_val) else {
                    return;
                };
                let sym_iter = v8::Symbol::get_iterator(scope);
                let Some(iter_v) = p_obj.get(scope, sym_iter.into()) else {
                    return;
                };
                let Ok(iter_fn) = Local::<v8::Function>::try_from(iter_v) else {
                    throw_type_error(
                        scope,
                        "Failed to construct 'WebSocketStream': Failed to read the 'protocols' property from 'WebSocketStreamOptions': The provided value cannot be converted to a sequence.",
                    );
                    return;
                };
                let Some(items) = super::v8_util::collect_string_sequence_from_iter(
                    scope,
                    iter_fn,
                    p_obj,
                    "Failed to construct 'WebSocketStream'",
                ) else {
                    return;
                };
                let mut seen = HashSet::new();
                for p in &items {
                    if !is_http_token(p) {
                        let msg = format!(
                            "Failed to construct 'WebSocketStream': The subprotocol '{p}' is invalid."
                        );
                        throw_dom_exception(scope, &msg, "SyntaxError");
                        return;
                    }
                    if !seen.insert(p.to_ascii_lowercase()) {
                        let msg = format!(
                            "Failed to construct 'WebSocketStream': The subprotocol '{p}' is duplicated."
                        );
                        throw_dom_exception(scope, &msg, "SyntaxError");
                        return;
                    }
                }
                protocols = items;
            }
        }
        if let Some(s_val) = get_prop(scope, opts_obj, "signal") {
            if !s_val.is_undefined() {
                let ak = v8_str(scope, "_aborted");
                let valid = Local::<v8::Object>::try_from(s_val)
                    .ok()
                    .filter(|so| so.has_own_property(scope, ak.into()) == Some(true));
                let Some(so) = valid else {
                    throw_type_error(
                        scope,
                        "Failed to construct 'WebSocketStream': Failed to read the 'signal' property from 'WebSocketStreamOptions': Failed to convert value to 'AbortSignal'.",
                    );
                    return;
                };
                sig_opt = Some(so);
            }
        }
        let Ok(tas) = validate_ws_target_address_space(scope, opts_obj, "WebSocketStream") else {
            return;
        };
        target_addr_space = tas;
    }

    let href = get_prop(scope, parsed, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (Some(opened_res), Some(closed_res)) = (
        v8::PromiseResolver::new(scope),
        v8::PromiseResolver::new(scope),
    ) else {
        return;
    };
    let opened_p = opened_res.get_promise(scope);
    let closed_p = closed_res.get_promise(scope);

    let st = v8::Array::new(scope, 20);
    let url_v = v8_str(scope, &href);
    let s0 = v8::Integer::new(scope, WSS_STATE_CONNECTING);
    let undef = v8::undefined(scope);
    let fv = v8::Boolean::new(scope, false);
    let payload_s = encode_ws_open_payload(&protocols, target_addr_space.as_deref(), false, true);
    let payload_v = v8_str(scope, &payload_s);
    let pw = v8::Array::new(scope, 0);

    st.set_index(scope, 0, url_v.into());
    st.set_index(scope, 1, s0.into());
    st.set_index(scope, 2, opened_res.into());
    st.set_index(scope, 3, closed_res.into());
    st.set_index(scope, 4, opened_p.into());
    st.set_index(scope, 5, closed_p.into());
    st.set_index(scope, 6, undef.into());
    st.set_index(scope, 7, fv.into());
    st.set_index(scope, 8, fv.into());
    st.set_index(scope, 9, undef.into());
    st.set_index(scope, 10, undef.into());
    st.set_index(scope, 11, undef.into());
    st.set_index(scope, 12, undef.into());
    st.set_index(scope, 13, undef.into());
    st.set_index(scope, 14, undef.into());
    st.set_index(scope, 15, undef.into());
    st.set_index(scope, 16, iwin.map(Into::into).unwrap_or(undef.into()));
    st.set_index(scope, 17, payload_v.into());
    st.set_index(scope, 18, pw.into());
    st.set_index(scope, 19, fv.into());

    let this = args.this();
    set_priv(scope, this, PRIV_WSS_STATE, st.into());

    if let Some(sig) = sig_opt {
        let already = get_prop(scope, sig, "aborted").is_some_and(|v| v.boolean_value(scope));
        if already {
            let reason = wss_abort_reason(scope, sig);
            let s3 = v8::Integer::new(scope, WSS_STATE_CLOSED);
            let tv = v8::Boolean::new(scope, true);
            st.set_index(scope, 1, s3.into());
            st.set_index(scope, 7, tv.into());
            st.set_index(scope, 8, tv.into());
            let _ = opened_res.reject(scope, reason);
            let _ = closed_res.reject(scope, reason);
            rv.set(this.into());
            return;
        }
        if let Some(afn) = mk_rt_fn(scope, cb_wss_abort_handler, st.into(), 0) {
            st.set_index(scope, 13, sig.into());
            st.set_index(scope, 14, afn.into());
            let ev = v8_str(scope, "abort");
            let _ = call_method(scope, sig, "addEventListener", &[ev.into(), afn.into()]);
        }
    }

    if let Some(kfn) = mk_rt_fn(scope, cb_wss_open_kick, st.into(), 0) {
        let _ = call_global(scope, global, "queueMicrotask", &[kfn.into()]);
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_wss_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let which = args.data().int32_value(scope).unwrap_or(0);
    let Some(st) = get_priv(scope, args.this(), PRIV_WSS_STATE)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let idx = match which {
        0 => 0,
        1 => 4,
        _ => 5,
    };
    if let Some(v) = st.get_index(scope, idx) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_wss_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = get_priv(scope, args.this(), PRIV_WSS_STATE)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let arg0 = if args.length() >= 1 {
        args.get(0)
    } else {
        v8::undefined(scope).into()
    };
    let Ok((code_opt, reason)) = validate_close_info(
        scope,
        arg0,
        "Failed to execute 'close' on 'WebSocketStream'",
        false,
    ) else {
        return;
    };
    let cur_state = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(WSS_STATE_CLOSED);
    if cur_state >= WSS_STATE_CLOSING
        || st
            .get_index(scope, 8)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let wire_code = code_opt.unwrap_or(0);
    if cur_state == WSS_STATE_CONNECTING {
        wss_send_close(scope, global, st, wire_code, &reason);
        wss_finish(scope, global, st, 1006, "", false);
        return;
    }
    let s2 = v8::Integer::new(scope, WSS_STATE_CLOSING);
    st.set_index(scope, 1, s2.into());
    wss_send_close(scope, global, st, wire_code, &reason);
    if let Some(id) = st.get_index(scope, 6).filter(|v| !v.is_undefined()) {
        wss_schedule_pump(scope, global, st, id);
    }
}

pub(super) fn install_ws_stream(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_ws_error(scope, global);
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    let wss_tmpl = v8::FunctionTemplate::builder_raw(cb_wss_ctor)
        .length(1)
        .build(scope);
    let wss_name = v8_str(scope, "WebSocketStream");
    wss_tmpl.set_class_name(wss_name);
    wss_tmpl.read_only_prototype();
    if let Some(wss_ctor) = wss_tmpl.get_function(scope) {
        wss_ctor.set_name(wss_name);
        if let Some(wss_proto) = get_prop(scope, wss_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for (name, idx) in [("url", 0i32), ("opened", 1i32), ("closed", 2i32)] {
                let d: Local<v8::Value> = v8::Integer::new(scope, idx).into();
                let gname = format!("get {name}");
                if let Some(g) = make_native_fn(scope, cb_wss_get, &gname, 0, Some(d)) {
                    let k = v8_str(scope, name);
                    define_accessor(scope, &h, wss_proto, k.into(), Some(g), None, true, true);
                }
            }
            if let Some(close_fn) = make_native_fn(scope, cb_wss_close, "close", 0, None) {
                set_prop(scope, wss_proto, "close", close_fn.into());
            }
            let _ = wss_proto.define_own_property(
                scope,
                tag_sym.into(),
                wss_name.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            let _ = global.define_own_property(
                scope,
                wss_name.into(),
                wss_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }
}
