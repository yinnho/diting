//! Phase D1f: EventSource (SSE) native WebIDL implementation, split out of
//! `abort_sse_d1f.rs`.

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{new_dom_exception, throw_type_error};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, define_method_on, read_patch_slot};

fn call_def(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    prop: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, prop);
    let _ = call_global(scope, global, "__def", &[obj.into(), k.into(), val]);
}

fn mark_event_trusted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    let kt = v8_str(scope, "isTrusted");
    let bt = v8::Boolean::new(scope, true);
    let _ = call_global(
        scope,
        global,
        "_eventState",
        &[ev.into(), kt.into(), bt.into()],
    );
}

fn dispatch_simple_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor_v) = get_prop(tc, global, "Event") {
        if let Ok(ev_ctor) = Local::<v8::Function>::try_from(ev_ctor_v) {
            let t = v8_str(tc, ev_type);
            if let Some(ev) = ev_ctor.new_instance(tc, &[t.into()]) {
                mark_event_trusted(tc, global, ev);
                let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

fn sse_track_live(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    es: Local<'_, v8::Object>,
    add: bool,
) {
    let set_obj = match get_prop(scope, global, "__diting_liveES")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        Some(s) => s,
        None if add => {
            let s = v8::Set::new(scope);
            let k = v8_str(scope, "__diting_liveES");
            let _ =
                global.define_own_property(scope, k.into(), s.into(), PropertyAttribute::DONT_ENUM);
            s
        }
        None => return,
    };
    if add {
        let _ = set_obj.add(scope, es.into());
    } else {
        let _ = set_obj.delete(scope, es.into());
    }
}

fn try_url_href(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
    base: &str,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let out = get_prop(tc, global, "URL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|ctor| {
            let rv = v8_str(tc, raw);
            let bv = v8_str(tc, base);
            ctor.new_instance(tc, &[rv.into(), bv.into()])
        })
        .and_then(|u| get_prop(tc, u, "href"))
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc));
    if tc.has_caught() {
        tc.reset();
        None
    } else {
        out
    }
}

fn try_url_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
) -> String {
    v8::tc_scope!(let tc, scope);
    let out = get_prop(tc, global, "URL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|ctor| {
            let rv = v8_str(tc, raw);
            ctor.new_instance(tc, &[rv.into()])
        })
        .and_then(|u| get_prop(tc, u, "origin"))
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc));
    if tc.has_caught() {
        tc.reset();
        String::new()
    } else {
        out.unwrap_or_default()
    }
}

fn sse_cdp_ts(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
        / 1000.0
}

fn sse_emit_cdp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    method: &str,
    params: Local<v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let payload = v8::Object::new(tc);
    let m_s = v8_str(tc, method);
    set_prop(tc, payload, "method", m_s.into());
    set_prop(tc, payload, "params", params.into());
    let js_str = get_prop(tc, global, "JSON")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|j| call_method(tc, j, "stringify", &[payload.into()]))
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(tc));
    if let Some(js) = js_str {
        if let Some(ops) =
            get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let dl = v8_str(tc, "debug");
            let msg = format!("\x00__diting_cdp_ev__:{js}");
            let mv = v8_str(tc, &msg);
            let _ = call_method(tc, ops, "op_console_msg", &[dl.into(), mv.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

fn sse_emit_loading_failed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    req_id: &str,
    canceled: bool,
    err_text: &str,
) {
    if req_id.is_empty() {
        return;
    }
    let ts = sse_cdp_ts(scope, global);
    let params = v8::Object::new(scope);
    let ri_v = v8_str(scope, req_id);
    let ts_v = v8::Number::new(scope, ts);
    let ty_v = v8_str(scope, "EventSource");
    let er_v = v8_str(scope, err_text);
    let ca_v = v8::Boolean::new(scope, canceled);
    set_prop(scope, params, "requestId", ri_v.into());
    set_prop(scope, params, "timestamp", ts_v.into());
    set_prop(scope, params, "type", ty_v.into());
    set_prop(scope, params, "errorText", er_v.into());
    set_prop(scope, params, "canceled", ca_v.into());
    sse_emit_cdp(scope, global, "Network.loadingFailed", params);
}

pub(super) unsafe extern "C" fn cb_eventsource_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor EventSource cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw_s) = args.get(0).to_string(scope) else {
        return;
    };
    let raw_url = raw_s.to_rust_string_lossy(scope);
    let loc_href = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| get_prop(scope, o, "href"))
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let Some(resolved) = try_url_href(scope, global, &raw_url, &loc_href) else {
        let ex = new_dom_exception(
            scope,
            &format!("Failed to construct 'EventSource': Cannot parse URL '{raw_url}'."),
            "SyntaxError",
        );
        scope.throw_exception(ex);
        return;
    };
    let with_creds = Local::<v8::Object>::try_from(args.get(1))
        .ok()
        .and_then(|o| get_prop(scope, o, "withCredentials"))
        .is_some_and(|v| v.boolean_value(scope));

    let res_v = v8_str(scope, &resolved);
    let zero_v = v8::Integer::new(scope, 0);
    let wc_v = v8::Boolean::new(scope, with_creds);
    call_def(scope, global, this, "_url", res_v.into());
    call_def(scope, global, this, "_readyState", zero_v.into());
    call_def(scope, global, this, "_withCredentials", wc_v.into());
    let nv = v8::null(scope);
    set_prop(scope, this, "onopen", nv.into());
    set_prop(scope, this, "onmessage", nv.into());
    set_prop(scope, this, "onerror", nv.into());

    // Increment per-realm sequence counter in patch slot
    let seq_slot = args.data().int32_value(scope).unwrap_or(-1);
    let seq_num = if let Some(box_obj) =
        read_patch_slot(scope, global, seq_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let next = get_prop(scope, box_obj, "n")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            + 1;
        let next_v = v8::Integer::new(scope, next);
        set_prop(scope, box_obj, "n", next_v.into());
        next
    } else {
        1
    };
    let req_id = format!("sse-{seq_num}");
    let origin = try_url_origin(scope, global, &resolved);

    let ctx = v8::Object::new(scope);
    set_prop(scope, ctx, "es", this.into());
    let rv_s = v8_str(scope, &resolved);
    let or_s = v8_str(scope, &origin);
    let ri_s = v8_str(scope, &req_id);
    let emp_s = v8_str(scope, "");
    let retry_v = v8::Integer::new(scope, 100);
    let z_v = v8::Integer::new(scope, 0);
    let f_v = v8::Boolean::new(scope, false);
    set_prop(scope, ctx, "url", rv_s.into());
    set_prop(scope, ctx, "origin", or_s.into());
    set_prop(scope, ctx, "baseReqId", ri_s.into());
    set_prop(scope, ctx, "reqId", ri_s.into());
    set_prop(scope, ctx, "attempt", z_v.into());
    set_prop(scope, ctx, "lastEventId", emp_s.into());
    set_prop(scope, ctx, "retryMs", retry_v.into());
    set_prop(scope, ctx, "connId", z_v.into());
    call_def(scope, global, this, "_sseId", z_v.into());
    call_def(scope, global, this, "_sseTimer", z_v.into());
    call_def(scope, global, this, "_sseReqId", emp_s.into());
    call_def(scope, global, this, "_sseActive", f_v.into());

    // Runtime pump: connects via op_sse_open and drains op_sse_next chunks.
    let pump_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let Ok(ctx) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let Some(es) =
                get_prop(scope, ctx, "es").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if get_prop(scope, es, "readyState").and_then(|v| v.int32_value(scope)) == Some(2) {
                return;
            }
            let cid = get_prop(scope, ctx, "connId")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if cid <= 0 {
                return;
            }
            let global = scope.get_current_context().global(scope);
            let Some(ops) =
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let id_v = v8::Number::new(scope, cid as f64);
            let Some(p_v) = call_method(scope, ops, "op_sse_next", &[id_v.into()]) else {
                return;
            };
            let Ok(p) = Local::<v8::Promise>::try_from(p_v) else {
                return;
            };
            if let Some(on_msg) =
                get_prop(scope, ctx, "onMsg").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = p.then(scope, on_msg);
            }
        },
    )
    .data(ctx.into())
    .build(scope)
    .unwrap();
    set_prop(scope, ctx, "pump", pump_fn.into());

    let connect_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let Ok(ctx) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let Some(es) =
                get_prop(scope, ctx, "es").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if get_prop(scope, es, "readyState").and_then(|v| v.int32_value(scope)) == Some(2) {
                return;
            }
            let global = scope.get_current_context().global(scope);
            let z = v8::Integer::new(scope, 0);
            call_def(scope, global, es, "_sseTimer", z.into());
            let Some(ops) =
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let url_v = get_prop(scope, ctx, "url").unwrap_or_else(|| v8_str(scope, "").into());
            {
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
                    let two = v8::Integer::new(scope, 2);
                    call_def(scope, global, es, "_readyState", two.into());
                    let f_v = v8::Boolean::new(scope, false);
                    call_def(scope, global, es, "_sseActive", f_v.into());
                    if let Some(ev_ctor) = get_prop(scope, global, "Event")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let et = v8_str(scope, "error");
                        if let Some(eobj) = ev_ctor.new_instance(scope, &[et.into()]) {
                            let _ = call_method(scope, es, "dispatchEvent", &[eobj.into()]);
                        }
                    }
                    return;
                }
            }
            let lid_v =
                get_prop(scope, ctx, "lastEventId").unwrap_or_else(|| v8_str(scope, "").into());
            let wc =
                get_prop(scope, es, "_withCredentials").is_some_and(|v| v.boolean_value(scope));
            let wc_v = v8::Boolean::new(scope, wc);
            let attempt = get_prop(scope, ctx, "attempt")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                + 1;
            let att_v = v8::Integer::new(scope, attempt);
            set_prop(scope, ctx, "attempt", att_v.into());
            let base_req = get_prop(scope, ctx, "baseReqId")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "sse".to_string());
            let req_id = format!("{base_req}-{attempt}");
            let ri_v = v8_str(scope, &req_id);
            set_prop(scope, ctx, "reqId", ri_v.into());
            call_def(scope, global, es, "_sseReqId", ri_v.into());
            let t_v = v8::Boolean::new(scope, true);
            call_def(scope, global, es, "_sseActive", t_v.into());
            // Emit CDP Network.requestWillBeSent for this EventSource attempt.
            {
                let ts = sse_cdp_ts(scope, global);
                let req_obj = v8::Object::new(scope);
                let m_v = v8_str(scope, "GET");
                let hdrs = v8::Object::new(scope);
                set_prop(scope, req_obj, "url", url_v);
                set_prop(scope, req_obj, "method", m_v.into());
                set_prop(scope, req_obj, "headers", hdrs.into());
                let params = v8::Object::new(scope);
                let ts_v = v8::Number::new(scope, ts);
                let ty_v = v8_str(scope, "EventSource");
                set_prop(scope, params, "requestId", ri_v.into());
                set_prop(scope, params, "request", req_obj.into());
                set_prop(scope, params, "timestamp", ts_v.into());
                set_prop(scope, params, "wallTime", ts_v.into());
                set_prop(scope, params, "type", ty_v.into());
                sse_emit_cdp(scope, global, "Network.requestWillBeSent", params);
            }
            let Some(p_v) = call_method(scope, ops, "op_sse_open", &[url_v, lid_v, wc_v.into()])
            else {
                return;
            };
            let Ok(p) = Local::<v8::Promise>::try_from(p_v) else {
                return;
            };
            if let Some(on_open) =
                get_prop(scope, ctx, "onOpen").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = p.then(scope, on_open);
            }
        },
    )
    .data(ctx.into())
    .build(scope)
    .unwrap();
    set_prop(scope, ctx, "connect", connect_fn.into());

    let schedule_reconnect_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let Ok(ctx) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let Some(es) =
                get_prop(scope, ctx, "es").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if get_prop(scope, es, "readyState").and_then(|v| v.int32_value(scope)) == Some(2) {
                return;
            }
            let global = scope.get_current_context().global(scope);
            let zero = v8::Integer::new(scope, 0);
            call_def(scope, global, es, "_readyState", zero.into());
            dispatch_simple_event(scope, global, es, "error");
            if get_prop(scope, es, "readyState").and_then(|v| v.int32_value(scope)) == Some(2) {
                return;
            }
            let retry_ms = get_prop(scope, ctx, "retryMs")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(100);
            if let (Some(st), Some(cfn)) = (
                get_prop(scope, global, "setTimeout")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                get_prop(scope, ctx, "connect"),
            ) {
                let dv = v8::Integer::new(scope, retry_ms);
                if let Some(tid) = st.call(scope, global.into(), &[cfn, dv.into()]) {
                    call_def(scope, global, es, "_sseTimer", tid);
                }
            }
        },
    )
    .data(ctx.into())
    .build(scope)
    .unwrap();
    set_prop(scope, ctx, "reconnect", schedule_reconnect_fn.into());

    let on_open_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let Ok(ctx) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let Some(es) =
                get_prop(scope, ctx, "es").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let global = scope.get_current_context().global(scope);
            let parsed_obj: Option<Local<'_, v8::Object>> = {
                v8::tc_scope!(let tc, scope);
                let p = args
                    .get(0)
                    .to_string(tc)
                    .and_then(|rs| v8::json::parse(tc, rs))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    p
                }
            };
            let cid = parsed_obj
                .and_then(|o| get_prop(scope, o, "id"))
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if get_prop(scope, es, "readyState").and_then(|v| v.int32_value(scope)) == Some(2) {
                if cid > 0 {
                    if let Some(ops) = get_prop(scope, global, "_OPS")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let iv = v8::Integer::new(scope, cid);
                        let _ = call_method(scope, ops, "op_sse_close", &[iv.into()]);
                    }
                }
                return;
            }
            if cid <= 0 {
                let f_v = v8::Boolean::new(scope, false);
                call_def(scope, global, es, "_sseActive", f_v.into());
                let req_id = get_prop(scope, ctx, "reqId")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                sse_emit_loading_failed(scope, global, &req_id, false, "net::ERR_FAILED");
                let fatal = parsed_obj
                    .and_then(|o| get_prop(scope, o, "fatal"))
                    .is_some_and(|v| v.boolean_value(scope));
                if fatal {
                    let two = v8::Integer::new(scope, 2);
                    call_def(scope, global, es, "_readyState", two.into());
                    sse_track_live(scope, global, es, false);
                    dispatch_simple_event(scope, global, es, "error");
                } else if let Some(rc) = get_prop(scope, ctx, "reconnect")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let u = v8::undefined(scope);
                    let _ = rc.call(scope, u.into(), &[]);
                }
                return;
            }
            let iv = v8::Integer::new(scope, cid);
            set_prop(scope, ctx, "connId", iv.into());
            call_def(scope, global, es, "_sseId", iv.into());
            if let Some(pf) =
                get_prop(scope, ctx, "pump").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let u = v8::undefined(scope);
                let _ = pf.call(scope, u.into(), &[]);
            }
        },
    )
    .data(ctx.into())
    .build(scope)
    .unwrap();
    set_prop(scope, ctx, "onOpen", on_open_fn.into());

    let on_msg_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let Ok(ctx) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let Some(es) =
                get_prop(scope, ctx, "es").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if get_prop(scope, es, "readyState").and_then(|v| v.int32_value(scope)) == Some(2) {
                return;
            }
            let global = scope.get_current_context().global(scope);
            let parsed_obj: Option<Local<'_, v8::Object>> = {
                v8::tc_scope!(let tc, scope);
                let p = args
                    .get(0)
                    .to_string(tc)
                    .and_then(|rs| v8::json::parse(tc, rs))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    p
                }
            };
            let Some(obj) = parsed_obj else {
                return;
            };
            let kind = get_prop(scope, obj, "kind")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            match kind.as_str() {
                "open" => {
                    let one = v8::Integer::new(scope, 1);
                    call_def(scope, global, es, "_readyState", one.into());
                    if let Some(ov) = get_prop(scope, obj, "origin").filter(|v| v.is_string()) {
                        let os = ov.to_rust_string_lossy(scope);
                        if !os.is_empty() {
                            set_prop(scope, ctx, "origin", ov);
                        }
                    }
                    let req_id = get_prop(scope, ctx, "reqId")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if !req_id.is_empty() {
                        let ts = sse_cdp_ts(scope, global);
                        let resp_obj = v8::Object::new(scope);
                        let url_v =
                            get_prop(scope, ctx, "url").unwrap_or_else(|| v8_str(scope, "").into());
                        let st_v = v8::Integer::new(scope, 200);
                        let stt_v = v8_str(scope, "OK");
                        let mt_v = v8_str(scope, "text/event-stream");
                        let hdrs = v8::Object::new(scope);
                        set_prop(scope, resp_obj, "url", url_v);
                        set_prop(scope, resp_obj, "status", st_v.into());
                        set_prop(scope, resp_obj, "statusText", stt_v.into());
                        set_prop(scope, resp_obj, "mimeType", mt_v.into());
                        set_prop(scope, resp_obj, "headers", hdrs.into());
                        let params = v8::Object::new(scope);
                        let ri_v = v8_str(scope, &req_id);
                        let ts_v = v8::Number::new(scope, ts);
                        let ty_v = v8_str(scope, "EventSource");
                        set_prop(scope, params, "requestId", ri_v.into());
                        set_prop(scope, params, "timestamp", ts_v.into());
                        set_prop(scope, params, "type", ty_v.into());
                        set_prop(scope, params, "response", resp_obj.into());
                        sse_emit_cdp(scope, global, "Network.responseReceived", params);
                    }
                    dispatch_simple_event(scope, global, es, "open");
                    if let Some(pf) = get_prop(scope, ctx, "pump")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let u = v8::undefined(scope);
                        let _ = pf.call(scope, u.into(), &[]);
                    }
                }
                "event" => {
                    let event_name = get_prop(scope, obj, "eventName")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_else(|| "message".to_string());
                    let data = get_prop(scope, obj, "data")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let last_id = get_prop(scope, obj, "lastEventId")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let lid_v = v8_str(scope, &last_id);
                    set_prop(scope, ctx, "lastEventId", lid_v.into());
                    if let Some(rm) = get_prop(scope, obj, "retry")
                        .filter(|v| v.is_number())
                        .and_then(|v| v.int32_value(scope))
                    {
                        let rm_v = v8::Integer::new(scope, rm);
                        set_prop(scope, ctx, "retryMs", rm_v.into());
                    }
                    let origin = get_prop(scope, ctx, "origin")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let req_id = get_prop(scope, ctx, "reqId")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    // CDP notification
                    {
                        let ts = sse_cdp_ts(scope, global);
                        let params = v8::Object::new(scope);
                        let ri_v = v8_str(scope, &req_id);
                        let ts_v = v8::Number::new(scope, ts);
                        let en_v = v8_str(scope, &event_name);
                        let ei_v = v8_str(scope, &last_id);
                        let dt_v = v8_str(scope, &data);
                        set_prop(scope, params, "requestId", ri_v.into());
                        set_prop(scope, params, "timestamp", ts_v.into());
                        set_prop(scope, params, "eventName", en_v.into());
                        set_prop(scope, params, "eventId", ei_v.into());
                        set_prop(scope, params, "data", dt_v.into());
                        sse_emit_cdp(scope, global, "Network.eventSourceMessageReceived", params);
                    }
                    // Dispatch MessageEvent
                    {
                        v8::tc_scope!(let tc, scope);
                        if let Some(me_ctor) = get_prop(tc, global, "MessageEvent")
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        {
                            let en_v = v8_str(tc, &event_name);
                            let init = v8::Object::new(tc);
                            let dv = v8_str(tc, &data);
                            let ov = v8_str(tc, &origin);
                            let lv = v8_str(tc, &last_id);
                            set_prop(tc, init, "data", dv.into());
                            set_prop(tc, init, "origin", ov.into());
                            set_prop(tc, init, "lastEventId", lv.into());
                            if let Some(ev) = me_ctor.new_instance(tc, &[en_v.into(), init.into()])
                            {
                                mark_event_trusted(tc, global, ev);
                                let _ = call_method(tc, es, "dispatchEvent", &[ev.into()]);
                            }
                        }
                        if tc.has_caught() {
                            tc.reset();
                        }
                    }
                    if let Some(pf) = get_prop(scope, ctx, "pump")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let u = v8::undefined(scope);
                        let _ = pf.call(scope, u.into(), &[]);
                    }
                }
                "eof" => {
                    if let Some(rm) = get_prop(scope, obj, "retry")
                        .filter(|v| v.is_number())
                        .and_then(|v| v.int32_value(scope))
                    {
                        let rm_v = v8::Integer::new(scope, rm);
                        set_prop(scope, ctx, "retryMs", rm_v.into());
                    }
                    let f_v = v8::Boolean::new(scope, false);
                    call_def(scope, global, es, "_sseActive", f_v.into());
                    let req_id = get_prop(scope, ctx, "reqId")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if !req_id.is_empty() {
                        let ts = sse_cdp_ts(scope, global);
                        let params = v8::Object::new(scope);
                        let ri_v = v8_str(scope, &req_id);
                        let ts_v = v8::Number::new(scope, ts);
                        let z0 = v8::Integer::new(scope, 0);
                        set_prop(scope, params, "requestId", ri_v.into());
                        set_prop(scope, params, "timestamp", ts_v.into());
                        set_prop(scope, params, "encodedDataLength", z0.into());
                        sse_emit_cdp(scope, global, "Network.loadingFinished", params);
                    }
                    let cid = get_prop(scope, ctx, "connId")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    let z = v8::Integer::new(scope, 0);
                    set_prop(scope, ctx, "connId", z.into());
                    call_def(scope, global, es, "_sseId", z.into());
                    if cid > 0 {
                        if let Some(ops) = get_prop(scope, global, "_OPS")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let iv = v8::Integer::new(scope, cid);
                            let _ = call_method(scope, ops, "op_sse_close", &[iv.into()]);
                        }
                    }
                    if let Some(rc) = get_prop(scope, ctx, "reconnect")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let u = v8::undefined(scope);
                        let _ = rc.call(scope, u.into(), &[]);
                    }
                }
                _ => {
                    let f_v = v8::Boolean::new(scope, false);
                    call_def(scope, global, es, "_sseActive", f_v.into());
                    let req_id = get_prop(scope, ctx, "reqId")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    sse_emit_loading_failed(scope, global, &req_id, false, "net::ERR_FAILED");
                    let fatal =
                        get_prop(scope, obj, "fatal").is_some_and(|v| v.boolean_value(scope));
                    let cid = get_prop(scope, ctx, "connId")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    let z = v8::Integer::new(scope, 0);
                    set_prop(scope, ctx, "connId", z.into());
                    call_def(scope, global, es, "_sseId", z.into());
                    if cid > 0 {
                        if let Some(ops) = get_prop(scope, global, "_OPS")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let iv = v8::Integer::new(scope, cid);
                            let _ = call_method(scope, ops, "op_sse_close", &[iv.into()]);
                        }
                    }
                    if fatal {
                        let two = v8::Integer::new(scope, 2);
                        call_def(scope, global, es, "_readyState", two.into());
                        sse_track_live(scope, global, es, false);
                        dispatch_simple_event(scope, global, es, "error");
                    } else if let Some(rc) = get_prop(scope, ctx, "reconnect")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let u = v8::undefined(scope);
                        let _ = rc.call(scope, u.into(), &[]);
                    }
                }
            }
        },
    )
    .data(ctx.into())
    .build(scope)
    .unwrap();
    set_prop(scope, ctx, "onMsg", on_msg_fn.into());

    sse_track_live(scope, global, this, true);
    // Defer initial connect by a microtask so callers can attach listeners before `open` fires.
    if let Some(resolver) = v8::PromiseResolver::new(scope) {
        let u = v8::undefined(scope);
        let _ = resolver.resolve(scope, u.into());
        let p0 = resolver.get_promise(scope);
        let _ = p0.then(scope, connect_fn);
    }

    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
}

pub(super) unsafe extern "C" fn cb_es_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let two = v8::Integer::new(scope, 2);
    call_def(scope, global, this, "_readyState", two.into());
    sse_track_live(scope, global, this, false);
    let was_active = get_prop(scope, this, "_sseActive").is_some_and(|v| v.boolean_value(scope));
    if was_active {
        let f_v = v8::Boolean::new(scope, false);
        call_def(scope, global, this, "_sseActive", f_v.into());
        let req_id = get_prop(scope, this, "_sseReqId")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        sse_emit_loading_failed(scope, global, &req_id, true, "net::ERR_ABORTED");
    }
    if let Some(cid) = get_prop(scope, this, "_sseId").and_then(|v| v.int32_value(scope)) {
        if cid > 0 {
            let z = v8::Integer::new(scope, 0);
            call_def(scope, global, this, "_sseId", z.into());
            if let Some(ops) =
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let iv = v8::Integer::new(scope, cid);
                let _ = call_method(scope, ops, "op_sse_close", &[iv.into()]);
            }
        }
    }
    if let Some(tid) = get_prop(scope, this, "_sseTimer").filter(|v| v.boolean_value(scope)) {
        let z = v8::Integer::new(scope, 0);
        call_def(scope, global, this, "_sseTimer", z.into());
        let _ = call_global(scope, global, "clearTimeout", &[tid]);
    }
}

pub fn install_eventsource(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if get_prop(scope, global, "EventSource").is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let seq_box = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, seq_box, "n", z.into());
    let seq_slot = alloc_patch_slot(scope, global, seq_box.into());
    let seq_smi = v8::Integer::new(scope, seq_slot);

    let Some(ctor) = make_ctor(
        scope,
        cb_eventsource_ctor,
        "EventSource",
        2,
        Some(seq_smi.into()),
    ) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    define_method_on(scope, proto, "close", cb_es_close, 0, None);
    for (name, val) in [("CONNECTING", 0i32), ("OPEN", 1), ("CLOSED", 2)] {
        let k = v8_str(scope, name);
        let v = v8::Integer::new(scope, val);
        let _ = ctor.define_own_property(scope, k.into(), v.into(), PropertyAttribute::NONE);
    }
    set_prop(scope, global, "EventSource", ctor.into());

    let ro_names: Vec<Local<'_, v8::Value>> = ["url", "readyState", "withCredentials"]
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
    let ro_arr = v8::Array::new_with_elements(scope, &ro_names);
    let _ = call_global(scope, global, "__accRo", &[ctor.into(), ro_arr.into()]);

    let rw_names: Vec<Local<'_, v8::Value>> = ["onopen", "onmessage", "onerror"]
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
    let rw_arr = v8::Array::new_with_elements(scope, &rw_names);
    let _ = call_global(scope, global, "__acc", &[ctor.into(), rw_arr.into()]);
}
