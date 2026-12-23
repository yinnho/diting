//! Fetch response settlement, local `data:` / `blob:` task steps, AbortSignal
//! propagation onto constructed `Response` objects, and deferred macrotask
//! settlement.
//!
//! Split out of `fetch_d1l.rs` to stay under the 1,500-line cap.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_str, idx_bool, idx_f64, idx_fn, idx_i32, idx_obj, idx_str_lossy, priv_call,
    priv_get_f64, priv_set, prop_bool, prop_fn, prop_i32, prop_map, prop_obj, prop_str,
    set_prop_bool, set_prop_i32, set_prop_str, webidl_cb,
};
use v8::{self, Local};

use super::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use super::fetch_helpers::{encode_base64, filter_fetch_response_headers, read_bytes_from_val};
use super::fetch_impl::continue_network_fetch;
use super::fetch_stream::{make_streaming_fetch_body, verify_fetch_sri};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::mk_fn;

fn abort_reason_if_aborted<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sig_val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let so = sig_val.and_then(as_obj)?;
    if !prop_bool(scope, so, "aborted") {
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

#[allow(clippy::too_many_arguments)] // ResourceTiming recording helper passing V8 scope, global, URL, and owner fields
fn record_fetch_rt_with_owner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t0: Local<'_, v8::Value>,
    uv: Local<'_, v8::Value>,
    init_v: Local<'_, v8::Value>,
    parsed_v: Local<'_, v8::Value>,
    inc_win: Option<Local<'_, v8::Object>>,
    init_url: Option<Local<'_, v8::Value>>,
) {
    if inc_win.is_none() && init_url.is_none() {
        let _ = call_global(
            scope,
            global,
            "__recordFetchTiming",
            &[t0, uv, init_v, parsed_v],
        );
        return;
    }
    let opts = v8::Object::new(scope);
    if let Some(iu) = init_url {
        set_prop(scope, opts, "initiatorUrl", iu);
    }
    if let Some(iw) = inc_win {
        let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, iw);
        crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
    }
    let _ = call_global(
        scope,
        global,
        "__recordFetchTiming",
        &[t0, uv, init_v, parsed_v, opts.into()],
    );
}

webidl_cb!(pub(crate) fn cb_fetch_promise_exec(scope, args) {
    if let Some(b) = as_arr(args.data()) {
        b.set_index(scope, 0, args.get(0));
        b.set_index(scope, 1, args.get(1));
    }
});

webidl_cb!(pub(crate) fn cb_fetch_step(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    match kind {
        // 0: local data: URL scheduled task
        0 => {
            // [0: 0, 1: url, 2: t0, 3: rtInit, 4: res, 5: rej, 6: integ, 7: isHead, 8: signal]
            let (Some(uv), Some(t0), Some(init_v), Some(res_f), Some(rej_f)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                idx_fn(scope, ctx, 4),
                idx_fn(scope, ctx, 5),
            ) else {
                return None;
            };
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let sig = ctx.get_index(scope, 8).filter(|v| v.is_object());
            if let Some(reason) = abort_reason_if_aborted(scope, sig) {
                let _ = rej_f.call(scope, undef, &[reason]);
                return None;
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
                    return None;
                }
                _ => return None,
            };
            let bytes = get_prop(scope, r_obj, "bytes").unwrap_or(undef);
            let integ = idx_str_lossy(scope, ctx, 6).unwrap_or_default();
            if !integ.trim().is_empty() {
                let raw_vec = read_bytes_from_val(scope, bytes);
                let b64 = v8_str(scope, &encode_base64(&raw_vec));
                if !verify_fetch_sri(scope, global, b64.into(), true, &integ) {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let call_win = idx_obj(scope, ctx, 10);
                    let err = super::fetch_impl::realm_type_error(
                        scope,
                        global,
                        call_win,
                        "Failed to fetch: Subresource Integrity check failed",
                    );
                    let _ = rej_f.call(scope, undef, &[err]);
                    return None;
                }
            }
            let mime = get_prop(scope, r_obj, "mime").unwrap_or_else(|| v8_str(scope, "").into());
            let blen = as_obj(bytes)
                .and_then(|b| get_prop(scope, b, "length"))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let st_o = v8::Object::new(scope);
            set_prop_i32(scope, st_o, "status", 200);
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
            set_prop_i32(scope, opts, "status", 200);
            set_prop(scope, opts, "statusText", ok_s.into());
            set_prop(scope, opts, "headers", hdrs.into());
            set_prop(scope, opts, "type", basic.into());
            set_prop(scope, opts, "url", uv);
            set_prop(scope, opts, "redirected", fl.into());
            let is_head = idx_bool(scope, ctx, 7);
            let resp_payload: Local<v8::Value> = if is_head {
                v8::null(scope).into()
            } else {
                bytes
            };
            if let Some(resp) = priv_call(
                scope,
                global,
                b"diting#g:mkResponse",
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
                idx_fn(scope, ctx, 5),
                idx_fn(scope, ctx, 6),
            ) else {
                return None;
            };
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let sig = ctx.get_index(scope, 8).filter(|v| v.is_object());
            if let Some(reason) = abort_reason_if_aborted(scope, sig) {
                let _ = rej_f.call(scope, undef, &[reason]);
                return None;
            }
            let blob = idx_obj(scope, ctx, 4);
            let raw_b = blob
                .and_then(|b| get_prop(scope, b, "_bytes"))
                .filter(|v| v.is_uint8_array());
            let (Some(blob), Some(raw_b)) = (blob, raw_b) else {
                if let Some(ops) = prop_obj(scope, global, "_OPS") {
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
                let iu = ctx.get_index(scope, 9).filter(|v| v.is_string());
                record_fetch_rt_with_owner(scope, global, t0, uv, init_v, nv, None, iu);
                let call_win = idx_obj(scope, ctx, 10);
                let err = super::fetch_impl::realm_type_error(
                    scope,
                    global,
                    call_win,
                    "Failed to fetch",
                );
                let _ = rej_f.call(scope, undef, &[err]);
                return None;
            };
            let copied = prop_fn(scope, global, "Uint8Array")
                .and_then(|c| c.new_instance(scope, &[raw_b]))
                .map(Into::into)
                .unwrap_or(raw_b);
            let integ = idx_str_lossy(scope, ctx, 7).unwrap_or_default();
            if !integ.trim().is_empty() {
                let raw_vec = read_bytes_from_val(scope, copied);
                let b64 = v8_str(scope, &encode_base64(&raw_vec));
                if !verify_fetch_sri(scope, global, b64.into(), true, &integ) {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let call_win = idx_obj(scope, ctx, 10);
                    let err = super::fetch_impl::realm_type_error(
                        scope,
                        global,
                        call_win,
                        "Failed to fetch: Subresource Integrity check failed",
                    );
                    let _ = rej_f.call(scope, undef, &[err]);
                    return None;
                }
            }
            let blen = as_obj(copied)
                .and_then(|b| get_prop(scope, b, "length"))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let st_o = v8::Object::new(scope);
            set_prop_i32(scope, st_o, "status", 200);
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
            let raw_ct = prop_str(scope, blob, "type").unwrap_or_default();
            let valid_ct = if raw_ct.contains('/') {
                raw_ct.as_str()
            } else {
                ""
            };
            set_prop_str(scope, hdrs, "content-type", valid_ct);
            let cl_s = blen
                .uint32_value(scope)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "0".to_string());
            set_prop_str(scope, hdrs, "content-length", &cl_s);
            let opts = v8::Object::new(scope);
            let ok_s = v8_str(scope, "OK");
            let basic = v8_str(scope, "basic");
            let fl = v8::Boolean::new(scope, false);
            set_prop_i32(scope, opts, "status", 200);
            set_prop(scope, opts, "statusText", ok_s.into());
            set_prop(scope, opts, "headers", hdrs.into());
            set_prop(scope, opts, "type", basic.into());
            set_prop(scope, opts, "url", uv);
            set_prop(scope, opts, "redirected", fl.into());
            if let Some(resp) = priv_call(
                scope,
                global,
                b"diting#g:mkResponse",
                &[copied, opts.into()],
            ) {
                attach_response_abort_signal(scope, resp, sig);
                let _ = res_f.call(scope, undef, &[resp]);
            }
        }
        // 2: opCall resolved(raw), 3: opCall rejected(e)
        2 | 3 => {
            if let Some(ka) = idx_f64(scope, ctx, 4).filter(|&n| n > 0.0) {
                let cur = priv_get_f64(scope, global, b"diting#g:keepaliveBytes").unwrap_or(0.0);
                let next_v = v8::Number::new(scope, (cur - ka).max(0.0));
                priv_set(scope, global, b"diting#g:keepaliveBytes", next_v.into());
            }
            if let (Some(fk), Some(cb)) = (ctx.get_index(scope, 1), idx_fn(scope, ctx, 2)) {
                let st = v8_str(scope, if kind == 2 { "opok" } else { "operr" });
                let _ = call_global(scope, global, "_fetchStage", &[st.into(), fk]);
                if let Some(m) = prop_map(scope, global, "__inflightFetches") {
                    let _ = m.delete(scope, fk);
                    crate::webidl::core::async_shims::ack_fetch_settlement(scope, global, fk, m.size() == 0);
                }
                let val = if kind == 2 {
                    args.get(0)
                } else {
                    let raw_err = args
                        .get(0)
                        .to_string(scope)
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let msg = if raw_err.contains("XHR_TIMEOUT") {
                        v8_str(scope, "XHR_TIMEOUT")
                    } else {
                        v8_str(scope, "Failed to fetch")
                    };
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
                return None;
            };
            let sig = ctx.get_index(scope, 8).filter(|v| v.is_object());
            if let Some(reason) = abort_reason_if_aborted(scope, sig) {
                scope.throw_exception(reason);
                return None;
            }
            let creds_include = ctx
                .get_index(scope, 6)
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "include");
            let sr = v8_str(scope, "resume");
            let _ = call_global(scope, global, "_fetchStage", &[sr.into(), fk]);
            let parsed = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0))?;
            if let Some(iu) = ctx.get_index(scope, 11).filter(|v| v.is_string()) {
                set_prop(scope, parsed, "initiatorUrl", iu);
            }
            let inc_win = ctx.get_index(scope, 12).and_then(as_obj);
            let is_blocked =
                prop_bool(scope, parsed, "blocked") || prop_bool(scope, parsed, "corsBlocked");
            let has_stream_id = get_prop(scope, parsed, "streamId").is_some_and(|v| v.is_number());
            if is_blocked || !has_stream_id {
                record_fetch_rt_with_owner(
                    scope,
                    global,
                    t0,
                    uv,
                    init_v,
                    parsed.into(),
                    inc_win,
                    None,
                );
            }
            if is_blocked {
                throw_type_error(scope, "Failed to fetch");
                return None;
            }
            let raw_status = prop_i32(scope, parsed, "status").unwrap_or(0);
            let fmode = mod_v.to_rust_string_lossy(scope);
            let explicit_type = prop_str(scope, parsed, "responseType").unwrap_or_default();
            let cors_tainted = prop_bool(scope, parsed, "corsTainted");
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
            let integ = idx_str_lossy(scope, ctx, 7).unwrap_or_default();
            if !integ.trim().is_empty() {
                if is_null_filtered {
                    throw_type_error(scope, "Failed to fetch: Subresource Integrity check failed");
                    return None;
                }
                let (payload_v, is_b64) = if let Some(b64) = get_prop(scope, parsed, "bodyBase64")
                    .filter(|v| v.is_string() && v.boolean_value(scope))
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
                    return None;
                }
            }
            let status = if is_null_filtered { 0 } else { raw_status };
            let is_head = idx_bool(scope, ctx, 10);
            let resp_body = if is_head
                || matches!(status, 101 | 204 | 205 | 304)
                || is_null_filtered
            {
                if let Some(sid) = get_prop(scope, parsed, "streamId").filter(|v| v.is_number()) {
                    record_fetch_rt_with_owner(
                        scope,
                        global,
                        t0,
                        uv,
                        init_v,
                        parsed.into(),
                        inc_win,
                        None,
                    );
                    // For opaque/null-filtered streaming fetches (e.g. `no-cors` with
                    // AbortSignal), hook signal abort onto `__DITING_STREAM_ABORT` so
                    // aborting after receiving headers still closes the wire connection.
                    if let (Some(sig_obj), Some(ops_v)) =
                        (sig.and_then(as_obj), ctx.get_index(scope, 9))
                    {
                        let ab_ctx = v8::Array::new(scope, 3);
                        ab_ctx.set_index(scope, 0, v8::Integer::new(scope, 9).into());
                        ab_ctx.set_index(scope, 1, ops_v);
                        ab_ctx.set_index(scope, 2, sid);
                        let on_ab = mk_fn(scope, cb_fetch_step, "", 0, ab_ctx.into());
                        if prop_bool(scope, sig_obj, "aborted") {
                            let _ = on_ab.call(scope, v8::undefined(scope).into(), &[]);
                        } else {
                            let ev_k = v8_str(scope, "abort");
                            let opts = v8::Object::new(scope);
                            set_prop_bool(scope, opts, "once", true);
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
                if let Some(iw) = inc_win {
                    set_prop(scope, rt_meta, "incWin", iw.into());
                }
                make_streaming_fetch_body(scope, global, ops_v, sid, sig, Some(rt_meta.into()))
            } else if let Some(dec_err) =
                get_prop(scope, parsed, "bodyDecodeError").filter(|v| v.is_string())
            {
                let rs_ctor = prop_fn(scope, global, "ReadableStream");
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
                let raw_hdrs =
                    prop_obj(scope, parsed, "headers").unwrap_or_else(|| v8::Object::new(scope));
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
            let is_redir = !is_null_filtered && prop_bool(scope, parsed, "redirected");
            let redir = v8::Boolean::new(scope, is_redir);
            let status_text_v = super::fetch_helpers::resolve_fetch_status_text(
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
            if let Some(resp) = priv_call(
                scope,
                global,
                b"diting#g:mkResponse",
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
                let iu = ctx.get_index(scope, 5).filter(|v| v.is_string());
                let inc_win = ctx.get_index(scope, 6).and_then(as_obj);
                record_fetch_rt_with_owner(scope, global, t0, uv, init_v, nv, inc_win, iu);
            }
            scope.throw_exception(args.get(0));
        }
        // 6: __diting_reqTake(input) resolved(takenBody) -> continue_network_fetch
        6 => {
            let slot = idx_i32(scope, ctx, 1).unwrap_or(-1);
            let (Some(input), Some(init), Some(uv), Some(mv), Some(rt_init_v)) = (
                ctx.get_index(scope, 2),
                idx_obj(scope, ctx, 3),
                ctx.get_index(scope, 4),
                ctx.get_index(scope, 5),
                ctx.get_index(scope, 8),
            ) else {
                return None;
            };
            let url = uv.to_rust_string_lossy(scope);
            let method = mv.to_rust_string_lossy(scope);
            let signal = ctx.get_index(scope, 6).filter(|v| !v.is_undefined());
            let rt_t0 = idx_f64(scope, ctx, 7).unwrap_or(0.0);
            let rt_init = rt_init_v.to_rust_string_lossy(scope);
            let tb = args.get(0);
            let body_ovr = if tb.is_null() { None } else { Some(tb) };
            rv_opt(&mut rv, continue_network_fetch(
                scope, global, slot, input, init, &url, &method, signal, rt_t0, &rt_init, body_ovr,
            ));
        }
        // 7: deferred fetch settlement queued behind pending macrotasks (HTML §8.1.7.3)
        7 => {
            if let (Some(cb), Some(val)) = (idx_fn(scope, ctx, 1), ctx.get_index(scope, 2)) {
                let inc = ctx.get_index(scope, 3);
                call_with_incumbent(scope, global, cb, val, inc);
            }
        }
        // 8: abort listener cancelling an in-flight ReadableStream upload body
        8 => {
            if let (Some(stream), Some(sig)) = (idx_obj(scope, ctx, 1), idx_obj(scope, ctx, 2)) {
                let reason =
                    get_prop(scope, sig, "reason").unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(rec) = crate::webidl::streams::streams_core::rs_rec_priv(scope, stream) {
                    let _ = crate::webidl::streams::streams_core::rs_cancel_impl(scope, global, rec, reason);
                } else {
                    let _ = call_method(scope, stream, "cancel", &[reason]);
                }
            }
        }
        // 9: abort listener closing an opaque/null-filtered live fetch stream
        9 => {
            if let (Some(ops), Some(sid_v)) = (idx_obj(scope, ctx, 1), ctx.get_index(scope, 2)) {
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
            if let Some(ctrl) = as_obj(args.get(0)) {
                let msg = ctx
                    .get_index(scope, 1)
                    .filter(|v| v.is_string())
                    .and_then(as_str)
                    .unwrap_or_else(|| v8_str(scope, "Content-Encoding decode error"));
                let err = v8::Exception::type_error(scope, msg);
                let _ = call_method(scope, ctrl, "error", &[err]);
            }
        }
        _ => {}
    }
});

fn call_with_incumbent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    val: Local<'_, v8::Value>,
    inc: Option<Local<'_, v8::Value>>,
) {
    let saved = inc
        .filter(|v| v.is_object() && !v.is_null())
        .map(|v| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, v));
    let _ = cb.call(scope, v8::undefined(scope).into(), &[val]);
    if let Some(s) = saved {
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
    }
}

fn settle_fetch_outer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    val: Local<'_, v8::Value>,
    inc: Option<Local<'_, v8::Value>>,
) {
    if crate::webidl::perf::timer_wheel::mt_queue_pending(scope, global)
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
