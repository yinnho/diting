//! Fetch response settlement, local `data:` / `blob:` task steps, AbortSignal
//! propagation onto constructed `Response` objects, and deferred macrotask
//! settlement.
//!
//! Split out of `fetch_d1l.rs` to stay under the 1,500-line cap.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::fetch_d1l::continue_network_fetch;
use super::fetch_helpers_d1j::{encode_base64, filter_fetch_response_headers, read_bytes_from_val};
use super::fetch_stream_d1l::{make_streaming_fetch_body, verify_fetch_sri};

fn abort_reason_if_aborted<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sig_val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let so = sig_val.and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if !get_prop(scope, so, "aborted").is_some_and(|v| v.boolean_value(scope)) {
        return None;
    }
    Some(get_prop(scope, so, "reason").unwrap_or_else(|| v8::undefined(scope).into()))
}

fn attach_response_abort_signal(
    scope: &mut v8::PinScope<'_, '_>,
    resp_val: Local<'_, v8::Value>,
    sig_val: Option<Local<'_, v8::Value>>,
) {
    if let (Ok(ro), Some(sv)) = (Local::<v8::Object>::try_from(resp_val), sig_val) {
        if sv.is_object() {
            install_hidden_val(scope, ro, "__diting_abortSignal", sv);
        }
    }
}

pub(super) unsafe extern "C" fn cb_fetch_promise_exec(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(b) = Local::<v8::Array>::try_from(args.data()) {
        b.set_index(scope, 0, args.get(0));
        b.set_index(scope, 1, args.get(1));
    }
}

pub(super) unsafe extern "C" fn cb_fetch_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    match kind {
        // 0: local data: URL scheduled task
        0 => {
            // [0: 0, 1: url, 2: t0, 3: rtInit, 4: res, 5: rej, 6: integ, 7: isHead, 8: signal]
            let (Some(uv), Some(t0), Some(init_v), Some(res_f), Some(rej_f)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) else {
                return;
            };
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let sig = ctx.get_index(scope, 8).filter(|v| v.is_object());
            if let Some(reason) = abort_reason_if_aborted(scope, sig) {
                let _ = rej_f.call(scope, undef, &[reason]);
                return;
            }
            let parsed = {
                v8::tc_scope!(let tc, scope);
                let r = call_global(tc, global, "_dataUrlBytes", &[uv]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(r)
                }
            };
            let r_obj = match parsed {
                Ok(Some(v)) if v.is_object() => Local::<v8::Object>::try_from(v).unwrap(),
                Err(ex) => {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let e = ex.unwrap_or(undef);
                    let _ = rej_f.call(scope, undef, &[e]);
                    return;
                }
                _ => return,
            };
            let bytes = get_prop(scope, r_obj, "bytes").unwrap_or(undef);
            let integ = ctx
                .get_index(scope, 6)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !integ.trim().is_empty() {
                let raw_vec = read_bytes_from_val(scope, bytes);
                let b64 = v8_str(scope, &encode_base64(&raw_vec));
                if !verify_fetch_sri(scope, global, b64.into(), true, &integ) {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let msg = v8_str(scope, "Failed to fetch: Subresource Integrity check failed");
                    let err = v8::Exception::type_error(scope, msg);
                    let _ = rej_f.call(scope, undef, &[err]);
                    return;
                }
            }
            let mime = get_prop(scope, r_obj, "mime").unwrap_or_else(|| v8_str(scope, "").into());
            let blen = Local::<v8::Object>::try_from(bytes)
                .ok()
                .and_then(|b| get_prop(scope, b, "length"))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let st_o = v8::Object::new(scope);
            let s200 = v8::Integer::new(scope, 200);
            set_prop(scope, st_o, "status", s200.into());
            let sz_o = v8::Object::new(scope);
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, sz_o, "encodedBodySize", blen);
            set_prop(scope, sz_o, "decodedBodySize", blen);
            set_prop(scope, sz_o, "transferSize", z.into());
            if let Some(iu) = ctx.get_index(scope, 9).filter(|v| v.is_string()) {
                set_prop(scope, sz_o, "initiatorUrl", iu);
            }
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, uv, init_v, st_o.into(), sz_o.into()],
            );
            let opts = v8::Object::new(scope);
            let hdrs = v8::Object::new(scope);
            set_prop(scope, hdrs, "content-type", mime);
            let ok_s = v8_str(scope, "OK");
            let basic = v8_str(scope, "basic");
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, opts, "status", s200.into());
            set_prop(scope, opts, "statusText", ok_s.into());
            set_prop(scope, opts, "headers", hdrs.into());
            set_prop(scope, opts, "type", basic.into());
            set_prop(scope, opts, "url", uv);
            set_prop(scope, opts, "redirected", fl.into());
            let is_head = ctx
                .get_index(scope, 7)
                .is_some_and(|v| v.boolean_value(scope));
            let resp_payload: Local<v8::Value> = if is_head {
                v8::null(scope).into()
            } else {
                bytes
            };
            if let Some(resp) = call_global(
                scope,
                global,
                "__diting_mkResponse",
                &[resp_payload, opts.into()],
            ) {
                attach_response_abort_signal(scope, resp, sig);
                let _ = res_f.call(scope, undef, &[resp]);
            }
        }
        // 1: local blob: URL scheduled task
        1 => {
            // [0: 1, 1: url, 2: t0, 3: rtInit, 4: blob, 5: res, 6: rej, 7: integ, 8: signal]
            let (Some(uv), Some(t0), Some(init_v), Some(res_f), Some(rej_f)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ctx.get_index(scope, 6)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) else {
                return;
            };
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let sig = ctx.get_index(scope, 8).filter(|v| v.is_object());
            if let Some(reason) = abort_reason_if_aborted(scope, sig) {
                let _ = rej_f.call(scope, undef, &[reason]);
                return;
            }
            let blob = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let raw_b = blob
                .and_then(|b| get_prop(scope, b, "_bytes"))
                .filter(|v| v.is_uint8_array());
            let (Some(blob), Some(raw_b)) = (blob, raw_b) else {
                if let Some(ops) = get_prop(scope, global, "_OPS")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let gm = v8_str(scope, "GET");
                    let rs = v8_str(scope, "net::ERR_FILE_NOT_FOUND");
                    let _ = call_method(
                        scope,
                        ops,
                        "op_fetch_record_failure",
                        &[uv, gm.into(), rs.into()],
                    );
                }
                let nv: Local<v8::Value> = v8::null(scope).into();
                if let Some(iu) = ctx.get_index(scope, 5).filter(|v| v.is_string()) {
                    let opt = v8::Object::new(scope);
                    set_prop(scope, opt, "initiatorUrl", iu);
                    let _ = call_global(
                        scope,
                        global,
                        "__recordFetchTiming",
                        &[t0, uv, init_v, nv, opt.into()],
                    );
                } else {
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                }
                let msg = v8_str(scope, "Failed to fetch");
                let err = v8::Exception::type_error(scope, msg);
                let _ = rej_f.call(scope, undef, &[err]);
                return;
            };
            let copied = get_prop(scope, global, "Uint8Array")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[raw_b]))
                .map(Into::into)
                .unwrap_or(raw_b);
            let integ = ctx
                .get_index(scope, 7)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !integ.trim().is_empty() {
                let raw_vec = read_bytes_from_val(scope, copied);
                let b64 = v8_str(scope, &encode_base64(&raw_vec));
                if !verify_fetch_sri(scope, global, b64.into(), true, &integ) {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let msg = v8_str(scope, "Failed to fetch: Subresource Integrity check failed");
                    let err = v8::Exception::type_error(scope, msg);
                    let _ = rej_f.call(scope, undef, &[err]);
                    return;
                }
            }
            let blen = Local::<v8::Object>::try_from(copied)
                .ok()
                .and_then(|b| get_prop(scope, b, "length"))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let st_o = v8::Object::new(scope);
            let s200 = v8::Integer::new(scope, 200);
            set_prop(scope, st_o, "status", s200.into());
            let sz_o = v8::Object::new(scope);
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, sz_o, "encodedBodySize", blen);
            set_prop(scope, sz_o, "decodedBodySize", blen);
            set_prop(scope, sz_o, "transferSize", z.into());
            if let Some(iu) = ctx.get_index(scope, 9).filter(|v| v.is_string()) {
                set_prop(scope, sz_o, "initiatorUrl", iu);
            }
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, uv, init_v, st_o.into(), sz_o.into()],
            );
            let hdrs = v8::Object::new(scope);
            let raw_ct = get_prop(scope, blob, "type")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let valid_ct = if raw_ct.contains('/') {
                raw_ct.as_str()
            } else {
                ""
            };
            let ct_v = v8_str(scope, valid_ct);
            set_prop(scope, hdrs, "content-type", ct_v.into());
            let cl_s = blen
                .uint32_value(scope)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "0".to_string());
            let cl_v = v8_str(scope, &cl_s);
            set_prop(scope, hdrs, "content-length", cl_v.into());
            let opts = v8::Object::new(scope);
            let ok_s = v8_str(scope, "OK");
            let basic = v8_str(scope, "basic");
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, opts, "status", s200.into());
            set_prop(scope, opts, "statusText", ok_s.into());
            set_prop(scope, opts, "headers", hdrs.into());
            set_prop(scope, opts, "type", basic.into());
            set_prop(scope, opts, "url", uv);
            set_prop(scope, opts, "redirected", fl.into());
            if let Some(resp) =
                call_global(scope, global, "__diting_mkResponse", &[copied, opts.into()])
            {
                attach_response_abort_signal(scope, resp, sig);
                let _ = res_f.call(scope, undef, &[resp]);
            }
        }
        // 2: opCall resolved(raw), 3: opCall rejected(e)
        2 | 3 => {
            if let Some(ka) = ctx
                .get_index(scope, 4)
                .and_then(|v| v.number_value(scope))
                .filter(|&n| n > 0.0)
            {
                let cur = get_prop(scope, global, "__diting_keepaliveBytes")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let next_v = v8::Number::new(scope, (cur - ka).max(0.0));
                install_hidden_val(scope, global, "__diting_keepaliveBytes", next_v.into());
                set_prop(scope, global, "__diting_keepaliveBytes", next_v.into());
            }
            if let (Some(fk), Some(cb)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let st = v8_str(scope, if kind == 2 { "opok" } else { "operr" });
                let _ = call_global(scope, global, "_fetchStage", &[st.into(), fk]);
                if let Some(m) = get_prop(scope, global, "__inflightFetches")
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                {
                    let _ = m.delete(scope, fk);
                    super::async_shims_d1d::ack_fetch_settlement(scope, global, fk, m.size() == 0);
                }
                let val = if kind == 2 {
                    args.get(0)
                } else {
                    let msg = v8_str(scope, "Failed to fetch");
                    v8::Exception::type_error(scope, msg)
                };
                let inc = ctx.get_index(scope, 3);
                settle_fetch_outer(scope, global, cb, val, inc);
            }
        }
        // 4: outer resolved(raw) -> build Response
        4 => {
            let (Some(fk), Some(t0), Some(uv), Some(init_v), Some(mod_v)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4),
                ctx.get_index(scope, 5),
            ) else {
                return;
            };
            let sig = ctx.get_index(scope, 8).filter(|v| v.is_object());
            if let Some(reason) = abort_reason_if_aborted(scope, sig) {
                scope.throw_exception(reason);
                return;
            }
            let creds_include = ctx
                .get_index(scope, 6)
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "include");
            let sr = v8_str(scope, "resume");
            let _ = call_global(scope, global, "_fetchStage", &[sr.into(), fk]);
            let Some(raw_s) = args.get(0).to_string(scope) else {
                return;
            };
            let Some(parsed) =
                v8::json::parse(scope, raw_s).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let Some(iu) = ctx.get_index(scope, 11).filter(|v| v.is_string()) {
                set_prop(scope, parsed, "initiatorUrl", iu);
            }
            let is_blocked = get_prop(scope, parsed, "blocked")
                .is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, parsed, "corsBlocked").is_some_and(|v| v.boolean_value(scope));
            let has_stream_id = get_prop(scope, parsed, "streamId").is_some_and(|v| v.is_number());
            if is_blocked || !has_stream_id {
                let _ = call_global(
                    scope,
                    global,
                    "__recordFetchTiming",
                    &[t0, uv, init_v, parsed.into()],
                );
            }
            if is_blocked {
                throw_type_error(scope, "Failed to fetch");
                return;
            }
            let raw_status = get_prop(scope, parsed, "status")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let fmode = mod_v.to_rust_string_lossy(scope);
            let explicit_type = get_prop(scope, parsed, "responseType")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let cors_tainted =
                get_prop(scope, parsed, "corsTainted").is_some_and(|v| v.boolean_value(scope));
            let resp_type = if explicit_type == "opaqueredirect" {
                "opaqueredirect"
            } else if (cors_tainted && fmode == "no-cors") || raw_status == 0 {
                "opaque"
            } else if cors_tainted && fmode == "cors" {
                "cors"
            } else {
                "basic"
            };
            let is_null_filtered = matches!(resp_type, "opaque" | "opaqueredirect");
            let integ = ctx
                .get_index(scope, 7)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !integ.trim().is_empty() {
                if is_null_filtered {
                    throw_type_error(scope, "Failed to fetch: Subresource Integrity check failed");
                    return;
                }
                let (payload_v, is_b64) = if let Some(b64) =
                    get_prop(scope, parsed, "bodyBase64").filter(|v| v.is_string())
                {
                    (b64, true)
                } else {
                    (
                        get_prop(scope, parsed, "body").unwrap_or_else(|| v8_str(scope, "").into()),
                        false,
                    )
                };
                if !verify_fetch_sri(scope, global, payload_v, is_b64, &integ) {
                    throw_type_error(scope, "Failed to fetch: Subresource Integrity check failed");
                    return;
                }
            }
            let status = if is_null_filtered { 0 } else { raw_status };
            let is_head = ctx
                .get_index(scope, 10)
                .is_some_and(|v| v.boolean_value(scope));
            let resp_body = if is_head
                || matches!(status, 101 | 204 | 205 | 304)
                || is_null_filtered
            {
                if let Some(sid) = get_prop(scope, parsed, "streamId").filter(|v| v.is_number()) {
                    let _ = call_global(
                        scope,
                        global,
                        "__recordFetchTiming",
                        &[t0, uv, init_v, parsed.into()],
                    );
                    // For opaque/null-filtered streaming fetches (e.g. `no-cors` with
                    // AbortSignal), hook signal abort onto `__DITING_STREAM_ABORT` so
                    // aborting after receiving headers still closes the wire connection.
                    if let (Some(sig_obj), Some(ops_v)) = (
                        sig.and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                        ctx.get_index(scope, 9),
                    ) {
                        let ab_ctx = v8::Array::new(scope, 3);
                        ab_ctx.set_index(scope, 0, v8::Integer::new(scope, 9).into());
                        ab_ctx.set_index(scope, 1, ops_v);
                        ab_ctx.set_index(scope, 2, sid);
                        let on_ab = mk_fn(scope, cb_fetch_step, "", 0, ab_ctx.into());
                        if get_prop(scope, sig_obj, "aborted")
                            .is_some_and(|v| v.boolean_value(scope))
                        {
                            let _ = on_ab.call(scope, v8::undefined(scope).into(), &[]);
                        } else {
                            let ev_k = v8_str(scope, "abort");
                            let opts = v8::Object::new(scope);
                            let tv = v8::Boolean::new(scope, true);
                            set_prop(scope, opts, "once", tv.into());
                            let _ = call_method(
                                scope,
                                sig_obj,
                                "addEventListener",
                                &[ev_k.into(), on_ab.into(), opts.into()],
                            );
                        }
                    }
                }
                v8::null(scope).into()
            } else if let Some(sid) = get_prop(scope, parsed, "streamId").filter(|v| v.is_number())
            {
                let ops_v = ctx.get_index(scope, 9);
                let rt_meta = v8::Object::new(scope);
                set_prop(scope, rt_meta, "t0", t0);
                set_prop(scope, rt_meta, "url", uv);
                set_prop(scope, rt_meta, "init", init_v);
                set_prop(scope, rt_meta, "parsed", parsed.into());
                make_streaming_fetch_body(scope, global, ops_v, sid, sig, Some(rt_meta.into()))
            } else if let Some(dec_err) =
                get_prop(scope, parsed, "bodyDecodeError").filter(|v| v.is_string())
            {
                let rs_ctor = get_prop(scope, global, "ReadableStream")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                if let Some(rc) = rs_ctor {
                    let d_ctx = v8::Array::new(scope, 2);
                    d_ctx.set_index(scope, 0, v8::Integer::new(scope, 10).into());
                    d_ctx.set_index(scope, 1, dec_err);
                    let pull_fn = mk_fn(scope, cb_fetch_step, "pull", 1, d_ctx.into());
                    let src = v8::Object::new(scope);
                    set_prop(scope, src, "pull", pull_fn.into());
                    rc.new_instance(scope, &[src.into()])
                        .map(Into::into)
                        .unwrap_or_else(|| v8::null(scope).into())
                } else {
                    v8::null(scope).into()
                }
            } else if let Some(b64) =
                get_prop(scope, parsed, "bodyBase64").filter(|v| v.boolean_value(scope))
            {
                call_global(scope, global, "_base64ToUint8Array", &[b64])
                    .unwrap_or_else(|| v8_str(scope, "").into())
            } else {
                get_prop(scope, parsed, "body")
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| v8_str(scope, "").into())
            };
            let sresp = v8_str(scope, "resp");
            let _ = call_global(scope, global, "_fetchStage", &[sresp.into(), fk]);

            let opts = v8::Object::new(scope);
            let st_v: Local<v8::Value> = v8::Integer::new(scope, status).into();
            let empty_s = v8_str(scope, "");
            let hdrs: Local<v8::Value> = if is_null_filtered {
                v8::Object::new(scope).into()
            } else {
                let raw_hdrs = get_prop(scope, parsed, "headers")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or_else(|| v8::Object::new(scope));
                filter_fetch_response_headers(scope, raw_hdrs, resp_type == "cors", creds_include)
                    .into()
            };
            let rtv = v8_str(scope, resp_type);
            let (final_url, raw_url_opt): (Local<v8::Value>, Option<String>) =
                if resp_type == "opaque" {
                    (empty_s.into(), None)
                } else {
                    let raw_u = if resp_type == "opaqueredirect" {
                        get_prop(scope, parsed, "url")
                            .filter(|v| v.boolean_value(scope))
                            .unwrap_or(uv)
                            .to_rust_string_lossy(scope)
                    } else {
                        get_prop(scope, parsed, "final_url")
                            .filter(|v| v.boolean_value(scope))
                            .or_else(|| {
                                get_prop(scope, parsed, "url").filter(|v| v.boolean_value(scope))
                            })
                            .unwrap_or(uv)
                            .to_rust_string_lossy(scope)
                    };
                    let no_frag = raw_u.split('#').next().unwrap_or(&raw_u);
                    (v8_str(scope, no_frag).into(), Some(raw_u))
                };
            let is_redir = !is_null_filtered
                && get_prop(scope, parsed, "redirected").is_some_and(|v| v.boolean_value(scope));
            let redir = v8::Boolean::new(scope, is_redir);
            let status_text_v = super::fetch_helpers_d1j::resolve_fetch_status_text(
                scope,
                parsed,
                is_null_filtered,
                status,
            );
            set_prop(scope, opts, "status", st_v);
            set_prop(scope, opts, "statusText", status_text_v);
            set_prop(scope, opts, "headers", hdrs);
            set_prop(scope, opts, "type", rtv.into());
            set_prop(scope, opts, "url", final_url);
            set_prop(scope, opts, "redirected", redir.into());
            if let Some(resp) = call_global(
                scope,
                global,
                "__diting_mkResponse",
                &[resp_body, opts.into()],
            ) {
                attach_response_abort_signal(scope, resp, sig);
                if let (Some(raw_u), Ok(ro)) = (raw_url_opt, Local::<v8::Object>::try_from(resp)) {
                    let ruv = v8_str(scope, &raw_u);
                    install_hidden_val(scope, ro, "__diting_raw_url", ruv.into());
                }
                rv.set(resp);
            }
        }
        // 5: outer rejected(e) -> log & rethrow
        5 => {
            if let (Some(fk), Some(t0), Some(uv), Some(init_v)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4),
            ) {
                let sf = v8_str(scope, "fthrow");
                let _ = call_global(scope, global, "_fetchStage", &[sf.into(), fk]);
                let nv: Local<v8::Value> = v8::null(scope).into();
                if let Some(iu) = ctx.get_index(scope, 5).filter(|v| v.is_string()) {
                    let opt = v8::Object::new(scope);
                    set_prop(scope, opt, "initiatorUrl", iu);
                    let _ = call_global(
                        scope,
                        global,
                        "__recordFetchTiming",
                        &[t0, uv, init_v, nv, opt.into()],
                    );
                } else {
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                }
            }
            scope.throw_exception(args.get(0));
        }
        // 6: __diting_reqTake(input) resolved(takenBody) -> continue_network_fetch
        6 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(input), Some(init), Some(uv), Some(mv), Some(rt_init_v)) = (
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 4),
                ctx.get_index(scope, 5),
                ctx.get_index(scope, 8),
            ) else {
                return;
            };
            let url = uv.to_rust_string_lossy(scope);
            let method = mv.to_rust_string_lossy(scope);
            let signal = ctx.get_index(scope, 6).filter(|v| !v.is_undefined());
            let rt_t0 = ctx
                .get_index(scope, 7)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rt_init = rt_init_v.to_rust_string_lossy(scope);
            let tb = args.get(0);
            let body_ovr = if tb.is_null() { None } else { Some(tb) };
            if let Some(p) = continue_network_fetch(
                scope, global, slot, input, init, &url, &method, signal, rt_t0, &rt_init, body_ovr,
            ) {
                rv.set(p);
            }
        }
        // 7: deferred fetch settlement queued behind pending macrotasks (HTML §8.1.7.3)
        7 => {
            if let (Some(cb), Some(val)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ctx.get_index(scope, 2),
            ) {
                let inc = ctx.get_index(scope, 3);
                call_with_incumbent(scope, global, cb, val, inc);
            }
        }
        // 8: abort listener cancelling an in-flight ReadableStream upload body
        8 => {
            if let (Some(stream), Some(sig)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                let reason =
                    get_prop(scope, sig, "reason").unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(rec) = super::streams_d1k::rs_rec_priv(scope, stream) {
                    let _ = super::streams_d1k::rs_cancel_impl(scope, global, rec, reason);
                } else {
                    let _ = call_method(scope, stream, "cancel", &[reason]);
                }
            }
        }
        // 9: abort listener closing an opaque/null-filtered live fetch stream
        9 => {
            if let (Some(ops), Some(sid_v)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2),
            ) {
                let sid_str = sid_v.to_rust_string_lossy(scope);
                let sid_s = v8_str(scope, &sid_str);
                let act = v8_str(scope, "__DITING_STREAM_ABORT");
                let empty_obj = v8_str(scope, "{}");
                let empty = v8_str(scope, "");
                if let Some(p) = call_method(
                    scope,
                    ops,
                    "op_fetch_url",
                    &[
                        sid_s.into(),
                        act.into(),
                        empty_obj.into(),
                        empty.into(),
                        empty.into(),
                        empty.into(),
                        empty.into(),
                        empty.into(),
                    ],
                ) {
                    if let Ok(pr) = Local::<v8::Promise>::try_from(p) {
                        pr.mark_as_handled();
                    }
                }
            }
        }
        // 10: lazy pull() callback for responses with invalid Content-Encoding
        10 => {
            if let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(0)) {
                let msg = ctx
                    .get_index(scope, 1)
                    .filter(|v| v.is_string())
                    .and_then(|v| Local::<v8::String>::try_from(v).ok())
                    .unwrap_or_else(|| v8_str(scope, "Content-Encoding decode error"));
                let err = v8::Exception::type_error(scope, msg);
                let _ = call_method(scope, ctrl, "error", &[err]);
            }
        }
        _ => {}
    }
}

fn call_with_incumbent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    val: Local<'_, v8::Value>,
    inc: Option<Local<'_, v8::Value>>,
) {
    let saved = inc
        .filter(|v| v.is_object() && !v.is_null())
        .map(|v| super::iframe_nav_d1n::swap_incumbent_window(scope, global, v));
    let _ = cb.call(scope, v8::undefined(scope).into(), &[val]);
    if let Some(s) = saved {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}

fn settle_fetch_outer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    val: Local<'_, v8::Value>,
    inc: Option<Local<'_, v8::Value>>,
) {
    if super::timer_wheel_d1n::mt_queue_pending(scope, global)
        && get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function())
    {
        let d_ctx = v8::Array::new(scope, 4);
        d_ctx.set_index(scope, 0, v8::Integer::new(scope, 7).into());
        d_ctx.set_index(scope, 1, cb.into());
        d_ctx.set_index(scope, 2, val);
        if let Some(inc_v) = inc {
            d_ctx.set_index(scope, 3, inc_v);
        }
        let task = mk_fn(scope, cb_fetch_step, "", 0, d_ctx.into());
        let _ = call_global(scope, global, "_runAsMacrotask", &[task.into()]);
        return;
    }
    call_with_incumbent(scope, global, cb, val, inc);
}
