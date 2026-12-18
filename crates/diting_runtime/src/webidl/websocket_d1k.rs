//! Phase D1k: Native `WebSocket` over `op_ws_*` with CDP event reporting.
//!
//! Replaces: `websocket.js`

use std::collections::HashSet;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::fetch_helpers_d1j::read_bytes_from_val;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

pub(crate) fn websocket_d1k_external_refs() -> [RawCb; 9] {
    [
        cb_ws_ctor,
        cb_ws_acc_get,
        cb_ws_acc_set,
        cb_ws_send,
        cb_ws_close,
        cb_ws_open_kick,
        cb_ws_open_then,
        cb_ws_pump_step,
        cb_ws_buffered_drain,
    ]
}

// Shared slot layout (Array len 2):
// 0: ws_state WeakMap (WebSocket -> Array[url, readyState, bufferedAmount, binaryType, extensions, protocol, onopen, onmessage, onerror, onclose, id, terminal, sendQueue, cdpId, drainGen])
// 1: cdpSeq (i32)

use super::v8_util::read_slot_arr as ws_slot_arr;

fn ws_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    ws: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let wm = ws_slot_arr(scope, global, slot)?
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_get(scope, wm, ws.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn ws_now_secs(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
        / 1000.0
}

fn ws_cdp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    method: &str,
    params: Local<'_, v8::Object>,
) {
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(json) =
        get_prop(scope, global, "JSON").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let payload = v8::Object::new(scope);
    let mv = v8_str(scope, method);
    set_prop(scope, payload, "method", mv.into());
    set_prop(scope, payload, "params", params.into());
    v8::tc_scope!(let tc, scope);
    if let Some(js) = call_method(tc, json, "stringify", &[payload.into()]) {
        let s = format!("\x00__diting_cdp_ev__:{}", js.to_rust_string_lossy(tc));
        let dbg = v8_str(tc, "debug");
        let sv = v8_str(tc, &s);
        let _ = call_method(tc, ops, "op_console_msg", &[dbg.into(), sv.into()]);
    }
}

fn ws_emit(scope: &mut v8::PinScope<'_, '_>, ws: Local<'_, v8::Object>, ev: Local<'_, v8::Value>) {
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, ws, "dispatchEvent", &[ev]);
}

fn ws_fire_close(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ws: Local<'_, v8::Object>,
    code: i32,
    reason: &str,
    was_clean: bool,
) {
    let Some(ce_ctor) =
        get_prop(scope, global, "CloseEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    let cv = v8::Integer::new(scope, code);
    let rv = v8_str(scope, reason);
    let wc = v8::Boolean::new(scope, was_clean);
    set_prop(scope, init, "code", cv.into());
    set_prop(scope, init, "reason", rv.into());
    set_prop(scope, init, "wasClean", wc.into());
    let ty = v8_str(scope, "close");
    if let Some(ev) = ce_ctor.new_instance(scope, &[ty.into(), init.into()]) {
        ws_emit(scope, ws, ev.into());
    }
}

fn ws_fail(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ws: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    err_msg: &str,
) {
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    let s3 = v8::Integer::new(scope, 3);
    let undef = v8::undefined(scope);
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 11, tv.into());
    rec.set_index(scope, 1, s3.into());
    rec.set_index(scope, 10, undef.into());
    rec.set_index(scope, 12, empty.into());

    let ts = ws_now_secs(scope, global);
    let cdp_id = rec
        .get_index(scope, 13)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let p1 = v8::Object::new(scope);
    let tsv = v8::Number::new(scope, ts);
    let em = v8_str(
        scope,
        if err_msg.is_empty() {
            "WebSocket connection failed"
        } else {
            err_msg
        },
    );
    set_prop(scope, p1, "requestId", cdp_id);
    set_prop(scope, p1, "timestamp", tsv.into());
    set_prop(scope, p1, "errorMessage", em.into());
    ws_cdp(scope, global, "Network.webSocketFrameError", p1);

    let p2 = v8::Object::new(scope);
    set_prop(scope, p2, "requestId", cdp_id);
    set_prop(scope, p2, "timestamp", tsv.into());
    ws_cdp(scope, global, "Network.webSocketClosed", p2);

    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "error");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
            ws_emit(scope, ws, ev.into());
        }
    }
    ws_fire_close(scope, global, ws, 1006, "", false);
}

fn ws_finish(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ws: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    code: i32,
    reason: &str,
    was_clean: bool,
) {
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    let s3 = v8::Integer::new(scope, 3);
    let undef = v8::undefined(scope);
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 11, tv.into());
    rec.set_index(scope, 1, s3.into());
    rec.set_index(scope, 10, undef.into());
    rec.set_index(scope, 12, empty.into());

    let cdp_id = rec
        .get_index(scope, 13)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let ts = ws_now_secs(scope, global);
    let p = v8::Object::new(scope);
    let tsv = v8::Number::new(scope, ts);
    set_prop(scope, p, "requestId", cdp_id);
    set_prop(scope, p, "timestamp", tsv.into());
    ws_cdp(scope, global, "Network.webSocketClosed", p);
    ws_fire_close(scope, global, ws, code, reason, was_clean);
}

unsafe extern "C" fn cb_ws_buffered_drain(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(rec) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let expected_gen = ctx
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let cur_gen = rec
        .get_index(scope, 14)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if cur_gen != expected_gen {
        return;
    }
    let delta = ctx
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let cur = rec
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let next = (cur - delta).max(0.0);
    let nv = v8::Number::new(scope, next);
    rec.set_index(scope, 2, nv.into());
}

fn ws_reset_buffered_amount(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Array>) {
    let gen = rec
        .get_index(scope, 14)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .wrapping_add(1);
    let gv = v8::Integer::new(scope, gen);
    let z = v8::Integer::new(scope, 0);
    rec.set_index(scope, 14, gv.into());
    rec.set_index(scope, 2, z.into());
}

fn ws_schedule_pump(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ws: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    id: Local<'_, v8::Value>,
) {
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if !rec
        .get_index(scope, 10)
        .is_some_and(|cur| cur.strict_equals(id))
    {
        return;
    }
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let next_p = {
        v8::tc_scope!(let tc, scope);
        call_method(tc, ops, "op_ws_next_message", &[id])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(next_p) = next_p else {
        return;
    };
    let ctx = v8::Array::new(scope, 4);
    let fv = v8::Boolean::new(scope, false);
    ctx.set_index(scope, 0, ws.into());
    ctx.set_index(scope, 1, rec.into());
    ctx.set_index(scope, 2, id);
    ctx.set_index(scope, 3, fv.into());
    let ok_cb = mk_fn(scope, cb_ws_pump_step, "", 1, ctx.into());

    let err_ctx = v8::Array::new(scope, 4);
    let tv = v8::Boolean::new(scope, true);
    err_ctx.set_index(scope, 0, ws.into());
    err_ctx.set_index(scope, 1, rec.into());
    err_ctx.set_index(scope, 2, id);
    err_ctx.set_index(scope, 3, tv.into());
    let err_cb = mk_fn(scope, cb_ws_pump_step, "", 1, err_ctx.into());

    let _ = call_method(scope, next_p, "then", &[ok_cb.into(), err_cb.into()]);
}

unsafe extern "C" fn cb_ws_pump_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if ctx
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let (Some(ws), Some(rec), Some(id)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        ctx.get_index(scope, 2),
    ) else {
        return;
    };
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
        || !rec
            .get_index(scope, 10)
            .is_some_and(|cur| cur.strict_equals(id))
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
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if kind.is_empty() {
        return;
    }
    let cdp_id = rec
        .get_index(scope, 13)
        .unwrap_or_else(|| v8_str(scope, "").into());

    match kind.as_str() {
        "open" => {
            let s1 = v8::Integer::new(scope, 1);
            rec.set_index(scope, 1, s1.into());
            if let Some(pv) = get_prop(scope, ev, "protocol").filter(|v| v.is_string()) {
                rec.set_index(scope, 5, pv);
            }
            if let Some(xv) = get_prop(scope, ev, "extensions").filter(|v| v.is_string()) {
                rec.set_index(scope, 4, xv);
            }
            let ts = ws_now_secs(scope, global);
            let p = v8::Object::new(scope);
            let tsv = v8::Number::new(scope, ts);
            let resp = v8::Object::new(scope);
            let st101 = v8::Integer::new(scope, 101);
            let st_txt = v8_str(scope, "Switching Protocols");
            let hdrs = v8::Object::new(scope);
            let upg = v8_str(scope, "websocket");
            let con = v8_str(scope, "Upgrade");
            set_prop(scope, hdrs, "upgrade", upg.into());
            set_prop(scope, hdrs, "connection", con.into());
            set_prop(scope, resp, "status", st101.into());
            set_prop(scope, resp, "statusText", st_txt.into());
            set_prop(scope, resp, "headers", hdrs.into());
            set_prop(scope, p, "requestId", cdp_id);
            set_prop(scope, p, "timestamp", tsv.into());
            set_prop(scope, p, "response", resp.into());
            ws_cdp(
                scope,
                global,
                "Network.webSocketHandshakeResponseReceived",
                p,
            );

            if let Some(q) = rec
                .get_index(scope, 12)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let empty = v8::Array::new(scope, 0);
                rec.set_index(scope, 12, empty.into());
                if let Some(ops) = get_prop(scope, global, "_OPS")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    for i in 0..q.length() {
                        if let Some(item) = q
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            let (Some(ik), Some(ip)) =
                                (item.get_index(scope, 0), item.get_index(scope, 1))
                            else {
                                continue;
                            };
                            let ok = {
                                v8::tc_scope!(let tc, scope);
                                call_method(tc, ops, "op_ws_send", &[id, ik, ip]).is_some()
                            };
                            if !ok {
                                break;
                            }
                            let is_bin = ik.to_rust_string_lossy(scope) == "binary";
                            let fp = v8::Object::new(scope);
                            let now = ws_now_secs(scope, global);
                            let fts = v8::Number::new(scope, now);
                            let fr = v8::Object::new(scope);
                            let op = v8::Integer::new(scope, if is_bin { 2 } else { 1 });
                            let tv = v8::Boolean::new(scope, true);
                            let ps = ip.to_rust_string_lossy(scope);
                            let psv = v8_str(scope, &ps);
                            set_prop(scope, fr, "opcode", op.into());
                            set_prop(scope, fr, "mask", tv.into());
                            set_prop(scope, fr, "payloadData", psv.into());
                            set_prop(scope, fp, "requestId", cdp_id);
                            set_prop(scope, fp, "timestamp", fts.into());
                            set_prop(scope, fp, "response", fr.into());
                            ws_cdp(scope, global, "Network.webSocketFrameSent", fp);
                        }
                    }
                }
            }
            let z = v8::Integer::new(scope, 0);
            rec.set_index(scope, 2, z.into());
            if let Some(ev_ctor) = get_prop(scope, global, "Event")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let ty = v8_str(scope, "open");
                if let Some(o_ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
                    ws_emit(scope, ws, o_ev.into());
                }
            }
            ws_schedule_pump(scope, global, ws, rec, id);
        }
        "message" => {
            ws_reset_buffered_amount(scope, rec);
            let is_bin = get_prop(scope, ev, "binary").is_some_and(|v| v.boolean_value(scope));
            let raw_data =
                get_prop(scope, ev, "data").unwrap_or_else(|| v8::undefined(scope).into());
            let payload_s = if raw_data.is_null_or_undefined() {
                String::new()
            } else {
                raw_data.to_rust_string_lossy(scope)
            };
            let fp = v8::Object::new(scope);
            let now = ws_now_secs(scope, global);
            let fts = v8::Number::new(scope, now);
            let fr = v8::Object::new(scope);
            let op = v8::Integer::new(scope, if is_bin { 2 } else { 1 });
            let fl = v8::Boolean::new(scope, false);
            let psv = v8_str(scope, &payload_s);
            set_prop(scope, fr, "opcode", op.into());
            set_prop(scope, fr, "mask", fl.into());
            set_prop(scope, fr, "payloadData", psv.into());
            set_prop(scope, fp, "requestId", cdp_id);
            set_prop(scope, fp, "timestamp", fts.into());
            set_prop(scope, fp, "response", fr.into());
            ws_cdp(scope, global, "Network.webSocketFrameReceived", fp);

            let data = if is_bin {
                let bytes = call_global(scope, global, "_base64ToUint8Array", &[raw_data])
                    .unwrap_or(raw_data);
                let bt = rec
                    .get_index(scope, 3)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "blob".to_string());
                if bt == "arraybuffer" {
                    call_global(scope, global, "_arrayBufferFromBytes", &[bytes]).unwrap_or(bytes)
                } else if let Some(bctor) = get_prop(scope, global, "Blob")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let arr = v8::Array::new(scope, 1);
                    arr.set_index(scope, 0, bytes);
                    bctor
                        .new_instance(scope, &[arr.into()])
                        .map(Into::into)
                        .unwrap_or(bytes)
                } else {
                    bytes
                }
            } else {
                raw_data
            };
            if let Some(me_ctor) = get_prop(scope, global, "MessageEvent")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let init = v8::Object::new(scope);
                set_prop(scope, init, "data", data);
                if let (Some(url_v), Some(url_ctor)) = (
                    rec.get_index(scope, 0),
                    get_prop(scope, global, "URL")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ) {
                    v8::tc_scope!(let tc, scope);
                    if let Some(u_obj) = url_ctor.new_instance(tc, &[url_v]) {
                        if let Some(orig) = get_prop(tc, u_obj, "origin") {
                            set_prop(tc, init, "origin", orig);
                        }
                    }
                }
                let ty = v8_str(scope, "message");
                if let Some(me) = me_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                    ws_emit(scope, ws, me.into());
                }
            }
            ws_schedule_pump(scope, global, ws, rec, id);
        }
        "error" => {
            let s3 = v8::Integer::new(scope, 3);
            rec.set_index(scope, 1, s3.into());
            let msg = get_prop(scope, ev, "message")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "WebSocket error".to_string());
            let fp = v8::Object::new(scope);
            let now = ws_now_secs(scope, global);
            let fts = v8::Number::new(scope, now);
            let mv = v8_str(scope, &msg);
            set_prop(scope, fp, "requestId", cdp_id);
            set_prop(scope, fp, "timestamp", fts.into());
            set_prop(scope, fp, "errorMessage", mv.into());
            ws_cdp(scope, global, "Network.webSocketFrameError", fp);
            if let Some(ev_ctor) = get_prop(scope, global, "Event")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let ty = v8_str(scope, "error");
                if let Some(ee) = ev_ctor.new_instance(scope, &[ty.into()]) {
                    ws_emit(scope, ws, ee.into());
                }
            }
            ws_schedule_pump(scope, global, ws, rec, id);
        }
        "close" => {
            ws_reset_buffered_amount(scope, rec);
            let code = get_prop(scope, ev, "code")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(1006);
            let reason = get_prop(scope, ev, "reason")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let was_clean = get_prop(scope, ev, "wasClean")
                .filter(|v| v.is_boolean())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(code != 1006);
            ws_finish(scope, global, ws, rec, code, &reason, was_clean);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ws_open_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(ws), Some(rec)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) else {
        return;
    };
    let is_err = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    if is_err {
        if !rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
        {
            let e = args.get(0);
            let msg = Local::<v8::Object>::try_from(e)
                .ok()
                .and_then(|o| get_prop(scope, o, "message"))
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| e.to_rust_string_lossy(scope));
            ws_fail(scope, global, ws, rec, &msg);
        }
        return;
    }
    let raw_s = args.get(0).to_rust_string_lossy(scope);
    let rs = v8_str(scope, &raw_s);
    let res = {
        v8::tc_scope!(let tc, scope);
        v8::json::parse(tc, rs).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(res) = res else {
        if !rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
        {
            ws_fail(scope, global, ws, rec, "malformed open response");
        }
        return;
    };
    if let Some(err) = get_prop(scope, res, "error").filter(|v| v.boolean_value(scope)) {
        if !rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
        {
            let es = err.to_rust_string_lossy(scope);
            ws_fail(scope, global, ws, rec, &es);
        }
        return;
    }
    let id = get_prop(scope, res, "id").unwrap_or_else(|| v8::undefined(scope).into());
    let cur_rs = rec
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(3);
    if rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
        || cur_rs >= 2
    {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let c1000 = v8::Integer::new(scope, 1000);
            let emp = v8_str(scope, "");
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, ops, "op_ws_close", &[id, c1000.into(), emp.into()]);
        }
        if !rec
            .get_index(scope, 11)
            .is_some_and(|v| v.boolean_value(scope))
        {
            ws_fail(
                scope,
                global,
                ws,
                rec,
                "WebSocket is closed before the connection is established.",
            );
        }
        return;
    }
    rec.set_index(scope, 10, id);
    ws_schedule_pump(scope, global, ws, rec, id);
}

unsafe extern "C" fn cb_ws_open_kick(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(ws), Some(rec), Some(pjson)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        ctx.get_index(scope, 2),
    ) else {
        return;
    };
    let cur_rs = rec
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(3);
    if cur_rs >= 2 {
        ws_fail(
            scope,
            global,
            ws,
            rec,
            "WebSocket is closed before the connection is established.",
        );
        return;
    }
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let url = rec
        .get_index(scope, 0)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let url_s = url.to_rust_string_lossy(scope);
    let iwin = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let skip_ws_doc_csp =
        super::v8_util::get_priv_bool(scope, ws, super::v8_util::PRIV_WS_WORKER_FLAG);
    let mut pjson_v = pjson;
    if !skip_ws_doc_csp {
        match super::ws_stream_d2::check_ws_iframe_csp(scope, global, iwin, &url_s) {
            Some(false) => {
                ws_fail(
                    scope,
                    global,
                    ws,
                    rec,
                    "Refused to connect because it violates Content Security Policy",
                );
                return;
            }
            Some(true) => {
                let mut ps = pjson.to_rust_string_lossy(scope);
                if !ps.contains("skipDocCsp") {
                    if ps.starts_with('[') {
                        ps = format!("{{\"protocols\":{ps},\"skipDocCsp\":true}}");
                    } else if ps.ends_with('}') {
                        ps.pop();
                        ps.push_str(",\"skipDocCsp\":true}");
                    }
                    pjson_v = v8_str(scope, &ps).into();
                }
            }
            None => {
                let kv = v8_str(scope, "connect");
                let ev = v8_str(scope, "");
                let allowed = call_method(
                    scope,
                    ops,
                    "op_csp_allows_url",
                    &[kv.into(), url, ev.into()],
                )
                .is_none_or(|v| v.boolean_value(scope));
                super::csp_report_d2::flush_csp_violations(scope, global);
                if !allowed {
                    ws_fail(
                        scope,
                        global,
                        ws,
                        rec,
                        "Refused to connect because it violates Content Security Policy",
                    );
                    return;
                }
            }
        }
    }
    if super::ws_stream_d2::is_ws_mixed_content_blocked(scope, global, iwin, &url_s) {
        ws_fail(
            scope,
            global,
            ws,
            rec,
            "Mixed Content: An insecure WebSocket connection may not be initiated from a page loaded over HTTPS.",
        );
        return;
    }
    let Some(op_p) = call_method(scope, ops, "op_ws_open", &[url, pjson_v])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ok_ctx = v8::Array::new(scope, 3);
    let fv = v8::Boolean::new(scope, false);
    ok_ctx.set_index(scope, 0, ws.into());
    ok_ctx.set_index(scope, 1, rec.into());
    ok_ctx.set_index(scope, 2, fv.into());
    let ok_cb = mk_fn(scope, cb_ws_open_then, "", 1, ok_ctx.into());

    let err_ctx = v8::Array::new(scope, 3);
    let tv = v8::Boolean::new(scope, true);
    err_ctx.set_index(scope, 0, ws.into());
    err_ctx.set_index(scope, 1, rec.into());
    err_ctx.set_index(scope, 2, tv.into());
    let err_cb = mk_fn(scope, cb_ws_open_then, "", 1, err_ctx.into());

    let _ = call_method(scope, op_p, "then", &[ok_cb.into(), err_cb.into()]);
}

use super::headers_api::is_http_token as is_valid_subprotocol_token;

unsafe extern "C" fn cb_ws_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'WebSocket': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'WebSocket': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let url_arg = args.get(0);
    let Some(url_str_v) = url_arg.to_string(scope) else {
        return;
    };
    let url_s = url_str_v.to_rust_string_lossy(scope);
    let Some(url_ctor) =
        get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let iwin = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let base_s = super::iframe_nav_d1n::window_base_url(scope, global, iwin);
    let base: Local<v8::Value> = if base_s.contains("://") {
        v8_str(scope, &base_s).into()
    } else {
        get_prop(scope, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(scope, l, "href"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::undefined(scope).into())
    };
    let parsed_opt = {
        v8::tc_scope!(let tc, scope);
        if base.is_undefined() {
            url_ctor.new_instance(tc, &[url_str_v.into()])
        } else {
            url_ctor.new_instance(tc, &[url_str_v.into(), base])
        }
    };
    let Some(mut parsed) = parsed_opt else {
        let msg = format!("Failed to construct 'WebSocket': The URL '{url_s}' is invalid.");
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
        let new_scheme = if scheme == "http" { "ws" } else { "wss" };
        let replaced = if let Some(rest) = href.get(scheme.len() + 1..) {
            format!("{new_scheme}:{rest}")
        } else {
            href
        };
        let rv_s = v8_str(scope, &replaced);
        if let Some(p2) = url_ctor.new_instance(scope, &[rv_s.into()]) {
            parsed = p2;
        }
        scheme = new_scheme.to_string();
    }
    if scheme != "ws" && scheme != "wss" {
        let msg = format!(
            "Failed to construct 'WebSocket': The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '{scheme}' is not allowed."
        );
        throw_dom_exception(scope, &msg, "SyntaxError");
        return;
    }
    if super::ws_stream_d2::has_ws_url_fragment(scope, &url_s, parsed) {
        let hash = get_prop(scope, parsed, "hash")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let frag = hash.strip_prefix('#').unwrap_or(&hash);
        let msg = format!(
            "Failed to construct 'WebSocket': The URL contains a fragment identifier ('{frag}'). Fragment identifiers are not allowed in WebSocket URLs."
        );
        throw_dom_exception(scope, &msg, "SyntaxError");
        return;
    }

    let mut list: Vec<String> = Vec::new();
    let mut target_addr_space: Option<String> = None;
    let protos_arg = args.get(1);
    if !protos_arg.is_undefined() {
        let mut used_iter = false;
        if protos_arg.is_object() && !protos_arg.is_null() {
            if let Ok(obj) = Local::<v8::Object>::try_from(protos_arg) {
                let sym_iter = v8::Symbol::get_iterator(scope);
                let Some(iter_fn_v) = obj.get(scope, sym_iter.into()) else {
                    return;
                };
                if !iter_fn_v.is_null_or_undefined() {
                    let Ok(iter_fn) = Local::<v8::Function>::try_from(iter_fn_v) else {
                        throw_type_error(
                            scope,
                            "Failed to construct 'WebSocket': The provided value cannot be converted to a sequence.",
                        );
                        return;
                    };
                    let Some(items) = super::v8_util::collect_string_sequence_from_iter(
                        scope,
                        iter_fn,
                        obj,
                        "Failed to construct 'WebSocket'",
                    ) else {
                        return;
                    };
                    list.extend(items);
                    used_iter = true;
                } else {
                    // WebSocketInit option bag: { protocols?: ..., targetAddressSpace?: ... }
                    let Ok(tas) = super::ws_stream_d2::validate_ws_target_address_space(
                        scope,
                        obj,
                        "WebSocket",
                    ) else {
                        return;
                    };
                    target_addr_space = tas;
                    if let Some(p_val) = get_prop(scope, obj, "protocols") {
                        if !p_val.is_undefined() {
                            let mut bag_iter = false;
                            if p_val.is_object() && !p_val.is_null() {
                                if let Ok(p_obj) = Local::<v8::Object>::try_from(p_val) {
                                    let Some(p_iter_v) = p_obj.get(scope, sym_iter.into()) else {
                                        return;
                                    };
                                    if !p_iter_v.is_null_or_undefined() {
                                        let Ok(p_iter_fn) =
                                            Local::<v8::Function>::try_from(p_iter_v)
                                        else {
                                            throw_type_error(
                                                scope,
                                                "Failed to construct 'WebSocket': The provided value cannot be converted to a sequence.",
                                            );
                                            return;
                                        };
                                        let Some(items) =
                                            super::v8_util::collect_string_sequence_from_iter(
                                                scope,
                                                p_iter_fn,
                                                p_obj,
                                                "Failed to construct 'WebSocket'",
                                            )
                                        else {
                                            return;
                                        };
                                        list.extend(items);
                                        bag_iter = true;
                                    }
                                }
                            }
                            if !bag_iter {
                                let Some(ps) = p_val.to_string(scope) else {
                                    return;
                                };
                                list.push(ps.to_rust_string_lossy(scope));
                            }
                        }
                    }
                    used_iter = true;
                }
            }
        }
        if !used_iter {
            let Some(ps) = protos_arg.to_string(scope) else {
                return;
            };
            list.push(ps.to_rust_string_lossy(scope));
        }
        let mut seen = HashSet::new();
        for p in &list {
            if !is_valid_subprotocol_token(p) {
                let msg =
                    format!("Failed to construct 'WebSocket': The subprotocol '{p}' is invalid.");
                throw_dom_exception(scope, &msg, "SyntaxError");
                return;
            }
            if !seen.insert(p.to_ascii_lowercase()) {
                let msg = format!(
                    "Failed to construct 'WebSocket': The subprotocol '{p}' is duplicated."
                );
                throw_dom_exception(scope, &msg, "SyntaxError");
                return;
            }
        }
    }

    let href = get_prop(scope, parsed, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let seq = ws_slot_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 1))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    if let Some(a) = ws_slot_arr(scope, global, slot) {
        let sv = v8::Integer::new(scope, seq);
        a.set_index(scope, 1, sv.into());
    }
    let cdp_id_s = format!("ws-{seq}");

    let rec = v8::Array::new(scope, 15);
    let url_v = v8_str(scope, &href);
    let z = v8::Integer::new(scope, 0);
    let bt = v8_str(scope, "blob");
    let emp = v8_str(scope, "");
    let proto0 = v8_str(scope, "");
    let nv = v8::null(scope);
    let undef = v8::undefined(scope);
    let fv = v8::Boolean::new(scope, false);
    let sq = v8::Array::new(scope, 0);
    let cdp_id = v8_str(scope, &cdp_id_s);

    rec.set_index(scope, 0, url_v.into());
    rec.set_index(scope, 1, z.into());
    rec.set_index(scope, 2, z.into());
    rec.set_index(scope, 3, bt.into());
    rec.set_index(scope, 4, emp.into());
    rec.set_index(scope, 5, proto0.into());
    rec.set_index(scope, 6, nv.into());
    rec.set_index(scope, 7, nv.into());
    rec.set_index(scope, 8, nv.into());
    rec.set_index(scope, 9, nv.into());
    rec.set_index(scope, 10, undef.into());
    rec.set_index(scope, 11, fv.into());
    rec.set_index(scope, 12, sq.into());
    rec.set_index(scope, 13, cdp_id.into());
    rec.set_index(scope, 14, z.into());

    let this = args.this();
    if let Some(wm) = ws_slot_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, this.into(), rec.into());
    }
    if let Some(iwin) = iwin {
        let list = match get_prop(scope, iwin, "_ownedWebSockets")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            Some(a) => a,
            None => {
                let a = v8::Array::new(scope, 0);
                set_prop(scope, iwin, "_ownedWebSockets", a.into());
                a
            }
        };
        let len = list.length();
        list.set_index(scope, len, this.into());
    }

    let ts = ws_now_secs(scope, global);
    let tsv = v8::Number::new(scope, ts);
    let p1 = v8::Object::new(scope);
    set_prop(scope, p1, "requestId", cdp_id.into());
    set_prop(scope, p1, "url", url_v.into());
    ws_cdp(scope, global, "Network.webSocketCreated", p1);

    let p2 = v8::Object::new(scope);
    let req = v8::Object::new(scope);
    let hdrs = v8::Object::new(scope);
    let u1 = v8_str(scope, "websocket");
    let u2 = v8_str(scope, "Upgrade");
    set_prop(scope, hdrs, "Upgrade", u1.into());
    set_prop(scope, hdrs, "Connection", u2.into());
    set_prop(scope, req, "headers", hdrs.into());
    set_prop(scope, p2, "requestId", cdp_id.into());
    set_prop(scope, p2, "timestamp", tsv.into());
    set_prop(scope, p2, "wallTime", tsv.into());
    set_prop(scope, p2, "request", req.into());
    ws_cdp(
        scope,
        global,
        "Network.webSocketWillSendHandshakeRequest",
        p2,
    );

    let pjson_s = super::ws_stream_d2::encode_ws_open_payload(
        &list,
        target_addr_space.as_deref(),
        false,
        false,
    );
    let pjson: Local<v8::Value> = v8_str(scope, &pjson_s).into();

    if let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(pr) = call_method(scope, pctor, "resolve", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let kctx = v8::Array::new(scope, 4);
            kctx.set_index(scope, 0, this.into());
            kctx.set_index(scope, 1, rec.into());
            kctx.set_index(scope, 2, pjson);
            let iw_v: Local<v8::Value> = iwin
                .map(Into::into)
                .unwrap_or_else(|| v8::undefined(scope).into());
            kctx.set_index(scope, 3, iw_v);
            let kfn = mk_fn(scope, cb_ws_open_kick, "", 0, kctx.into());
            let _ = call_method(scope, pr, "then", &[kfn.into()]);
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_ws_acc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, idx) = (packed >> 4, (packed & 15) as u32);
    let global = scope.get_current_context().global(scope);
    let Some(rec) = ws_rec(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(v) = rec.get_index(scope, idx) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_ws_acc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, idx) = (packed >> 4, (packed & 15) as u32);
    let global = scope.get_current_context().global(scope);
    let Some(rec) = ws_rec(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if idx == 3 {
        let Some(sv) = args.get(0).to_string(scope) else {
            return;
        };
        let s = sv.to_rust_string_lossy(scope);
        if s == "blob" || s == "arraybuffer" {
            rec.set_index(scope, 3, sv.into());
        }
        return;
    }
    if (6..=9).contains(&idx) {
        let val: Local<'_, v8::Value> = if args.get(0).is_function() {
            args.get(0)
        } else {
            v8::null(scope).into()
        };
        rec.set_index(scope, idx, val);
        let ev_name = match idx {
            6 => "open",
            7 => "message",
            8 => "error",
            _ => "close",
        };
        crate::native::event_target::sync_on_handler_listener(scope, args.this(), ev_name, val);
        return;
    }
    rec.set_index(scope, idx, args.get(0));
}

unsafe extern "C" fn cb_ws_send(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "WebSocket", "send") {
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(rec) = ws_rec(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let rs = rec
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(3);
    if rs == 0 {
        throw_dom_exception(
            scope,
            "Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.",
            "InvalidStateError",
        );
        return;
    }
    if rs >= 2 {
        throw_dom_exception(
            scope,
            "Failed to execute 'send' on 'WebSocket': WebSocket is already in CLOSING or CLOSED state.",
            "InvalidStateError",
        );
        return;
    }
    let data = args.get(0);
    let is_blob = get_prop(scope, global, "Blob")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| is_instance_of_ctor(scope, data, c));
    let (kind, payload, byte_len): (&str, Local<v8::Value>, usize) = if is_blob {
        let bo = Local::<v8::Object>::try_from(data).unwrap();
        let bytes = get_prop(scope, bo, "_bytes").unwrap_or_else(|| v8::undefined(scope).into());
        let bl = read_bytes_from_val(scope, bytes).len();
        let b64 = call_global(scope, global, "_bytesToBase64", &[bytes])
            .unwrap_or_else(|| v8_str(scope, "").into());
        ("binary", b64, bl)
    } else if data.is_array_buffer() || data.is_array_buffer_view() {
        let raw = read_bytes_from_val(scope, data);
        let bl = raw.len();
        let u8a = super::fetch_helpers_d1j::vec_to_u8_array(scope, &raw);
        let b64 = call_global(scope, global, "_bytesToBase64", &[u8a.into()])
            .unwrap_or_else(|| v8_str(scope, "").into());
        ("binary", b64, bl)
    } else {
        let Some(sv) = data.to_string(scope) else {
            return;
        };
        let s = sv.to_rust_string_lossy(scope);
        let bl = s.len();
        let norm = v8_str(scope, &s);
        ("text", norm.into(), bl)
    };

    if byte_len > 0 {
        let cur = rec
            .get_index(scope, 2)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let nb = v8::Number::new(scope, cur + byte_len as f64);
        rec.set_index(scope, 2, nb.into());
        let cur_gen = rec
            .get_index(scope, 14)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if let Some(st_fn) = get_prop(scope, global, "setTimeout")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let dctx = v8::Array::new(scope, 3);
            let bv = v8::Number::new(scope, byte_len as f64);
            let gv = v8::Integer::new(scope, cur_gen);
            dctx.set_index(scope, 0, rec.into());
            dctx.set_index(scope, 1, bv.into());
            dctx.set_index(scope, 2, gv.into());
            let dfn = mk_fn(scope, cb_ws_buffered_drain, "", 0, dctx.into());
            let zero = v8::Integer::new(scope, 0);
            let _ = st_fn.call(scope, global.into(), &[dfn.into(), zero.into()]);
        }
    }

    let id = rec
        .get_index(scope, 10)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let kv = v8_str(scope, kind);
        let _ = call_method(scope, ops, "op_ws_send", &[id, kv.into(), payload]);
    }
    let cdp_id = rec
        .get_index(scope, 13)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let fp = v8::Object::new(scope);
    let now = ws_now_secs(scope, global);
    let fts = v8::Number::new(scope, now);
    let fr = v8::Object::new(scope);
    let op = v8::Integer::new(scope, if kind == "binary" { 2 } else { 1 });
    let tv = v8::Boolean::new(scope, true);
    let ps = payload.to_rust_string_lossy(scope);
    let psv = v8_str(scope, &ps);
    set_prop(scope, fr, "opcode", op.into());
    set_prop(scope, fr, "mask", tv.into());
    set_prop(scope, fr, "payloadData", psv.into());
    set_prop(scope, fp, "requestId", cdp_id);
    set_prop(scope, fp, "timestamp", fts.into());
    set_prop(scope, fp, "response", fr.into());
    ws_cdp(scope, global, "Network.webSocketFrameSent", fp);
}

unsafe extern "C" fn cb_ws_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = ws_rec(scope, global, slot, this) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let rs = rec
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(3);
    if rs >= 2 {
        return;
    }
    let code_arg = args.get(0);
    let code_omitted = args.length() == 0 || code_arg.is_undefined();
    let code = if code_omitted {
        0i32
    } else {
        let Some(c) = code_arg.number_value(scope) else {
            return;
        };
        if !c.is_finite() || c.trunc() != c || (c != 1000.0 && !(3000.0..=4999.0).contains(&c)) {
            let msg = format!(
                "Failed to execute 'close' on 'WebSocket': The code must be either 1000, or between 3000 and 4999. {c} is neither."
            );
            throw_dom_exception(scope, &msg, "InvalidAccessError");
            return;
        }
        c as i32
    };
    let r_arg = args.get(1);
    let reason = if args.length() < 2 || r_arg.is_undefined() {
        String::new()
    } else {
        let Some(rs_v) = r_arg.to_string(scope) else {
            return;
        };
        rs_v.to_rust_string_lossy(scope)
    };
    if reason.len() > 123 {
        throw_dom_exception(
            scope,
            "Failed to execute 'close' on 'WebSocket': The message must not be greater than 123 bytes.",
            "SyntaxError",
        );
        return;
    }
    let wire_code = if code_omitted && !reason.is_empty() {
        1000i32
    } else {
        code
    };
    let s2 = v8::Integer::new(scope, 2);
    rec.set_index(scope, 1, s2.into());
    if let Some(id) = rec.get_index(scope, 10).filter(|v| !v.is_undefined()) {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let cv = v8::Integer::new(scope, wire_code);
            let rv_s = v8_str(scope, &reason);
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, ops, "op_ws_close", &[id, cv.into(), rv_s.into()]);
        }
    }
}

pub(super) fn close_iframe_owned_websockets(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) {
    let Some(list) =
        get_prop(scope, win, "_ownedWebSockets").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, win, "_ownedWebSockets", empty.into());
    for i in 0..list.length() {
        if let Some(ws) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, ws, "close", &[]);
        }
    }
}

pub fn install_websocket(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if get_prop(scope, global, "WebSocket").is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let state = v8::Array::new(scope, 2);
    let wm = new_wm(scope, global).unwrap();
    let z = v8::Integer::new(scope, 0);
    state.set_index(scope, 0, wm.into());
    state.set_index(scope, 1, z.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let ctor = mk_ctor(scope, cb_ws_ctor, "WebSocket", 1, slot_v);
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let pk = v8_str(scope, "prototype");
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        proto.into(),
        v8::PropertyAttribute::READ_ONLY
            | v8::PropertyAttribute::DONT_ENUM
            | v8::PropertyAttribute::DONT_DELETE,
    );
    let ck = v8_str(scope, "constructor");
    let _ = proto.define_own_property(
        scope,
        ck.into(),
        ctor.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );

    for (name, idx, has_set) in [
        ("url", 0, false),
        ("readyState", 1, false),
        ("bufferedAmount", 2, false),
        ("onopen", 6, true),
        ("onerror", 8, true),
        ("onclose", 9, true),
        ("extensions", 4, false),
        ("protocol", 5, false),
        ("onmessage", 7, true),
        ("binaryType", 3, true),
    ] {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 4) | idx).into();
        let setter = if has_set {
            Some(cb_ws_acc_set as _)
        } else {
            None
        };
        def_acc_data(scope, proto, name, cb_ws_acc_get, setter, Some(d));
    }
    for (name, val) in [
        ("CONNECTING", 0),
        ("OPEN", 1),
        ("CLOSING", 2),
        ("CLOSED", 3),
    ] {
        let v = v8::Integer::new(scope, val);
        let nk = v8_str(scope, name);
        let _ = ctor.define_own_property(
            scope,
            nk.into(),
            v.into(),
            v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_DELETE,
        );
    }
    let f_close = mk_fn(scope, cb_ws_close, "close", 0, slot_v);
    let f_send = mk_fn(scope, cb_ws_send, "send", 1, slot_v);
    set_prop(scope, proto, "close", f_close.into());
    set_prop(scope, proto, "send", f_send.into());
    super::finalize_ladders::mark_self_arity(scope, f_send, "WebSocket", "send", 1, false);
    if let Some(et_ctor) =
        get_prop(scope, global, "EventTarget").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = ctor.set_prototype(scope, et_ctor.into());
    }
    let wk = v8_str(scope, "WebSocket");
    let _ = global.define_own_property(
        scope,
        wk.into(),
        ctor.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
}
