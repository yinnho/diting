//! Phase D1n-3a: Native XHR signer-wait gate, local `data:`/`blob:` resolution, and
//! synchronous XHR transport (`xhr.js` part 2).

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::xhr_d1n::{
    date_now, fire_xhr_event, fire_xhr_progress_event, header_ci, lift_slot, perf_now, read_wm,
    set_ready_state, throw_dom_exception, xhr_bag,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(crate) fn xhr_gate_external_refs() -> [RawCb; 4] {
    [
        cb_signer_gate_hold,
        cb_signer_gate_settle,
        cb_xhr_local_apply,
        cb_xhr_promise_exec,
    ]
}

pub(super) fn has_xs_header(scope: &mut v8::PinScope<'_, '_>, hdrs: Local<'_, v8::Object>) -> bool {
    let Some(keys) = hdrs.get_property_names(scope, Default::default()) else {
        return false;
    };
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            if k.to_rust_string_lossy(scope).eq_ignore_ascii_case("x-s") {
                return true;
            }
        }
    }
    false
}

fn strip_origin(url: &str) -> String {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if let Some(r) = url.strip_prefix("http://") {
        r
    } else if let Some(r) = url.strip_prefix("//") {
        r
    } else {
        return url.to_string();
    };
    match rest.find('/') {
        Some(idx) => rest[idx..].to_string(),
        None => String::new(),
    }
}

fn is_binary_or_form_body(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    body: Local<'_, v8::Value>,
) -> bool {
    if body.is_null_or_undefined() || body.is_array_buffer() || body.is_array_buffer_view() {
        return true;
    }
    let Ok(obj) = Local::<v8::Object>::try_from(body) else {
        return false;
    };
    for name in ["FormData", "Blob"] {
        if let Some(ctor) =
            get_prop(scope, global, name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if obj.instance_of(scope, ctor).unwrap_or(false) {
                return true;
            }
        }
    }
    false
}

unsafe extern "C" fn cb_signer_gate_settle(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(wm), Some(xhr), Some(gate), Some(resolve_fn)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 3)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let url = cfg
        .get_index(scope, 4)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let body = cfg
        .get_index(scope, 5)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let snap_url = cfg
        .get_index(scope, 6)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(snap_headers) = cfg
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let page_has_xs = cfg
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope));
    let t0 = cfg
        .get_index(scope, 9)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);

    let Some(bag) = xhr_bag(scope, wm, xhr) else {
        return;
    };
    let aborted = get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope));
    let cur_url = get_prop(scope, bag, "url")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cur_headers = get_prop(scope, bag, "headers");
    if aborted
        || cur_url != snap_url
        || !cur_headers.is_some_and(|h| h.strict_equals(snap_headers.into()))
    {
        let dropped = get_prop(scope, gate, "dropped")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let dv = v8::Number::new(scope, dropped + 1.0);
        set_prop(scope, gate, "dropped", dv.into());
        return;
    }

    // ready()
    let signer_fn = {
        v8::tc_scope!(let tc, scope);
        call_method(tc, gate, "signer", &[])
            .filter(|v| v.is_function())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    };
    let ready_fn = if let Some(sfn) = signer_fn {
        let now = date_now(scope, global);
        let seen_at = get_prop(scope, gate, "seenAt")
            .and_then(|v| v.number_value(scope))
            .filter(|&n| n != 0.0 && !n.is_nan());
        let seen = match seen_at {
            Some(s) => s,
            None => {
                let nv = v8::Number::new(scope, now);
                set_prop(scope, gate, "seenAt", nv.into());
                now
            }
        };
        let settle_ms = get_prop(scope, gate, "settleMs")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let signed = get_prop(scope, gate, "signed").is_some_and(|v| v.boolean_value(scope));
        if now - seen < settle_ms || (!signed && now - seen < settle_ms * 1.5) {
            None
        } else {
            Some(sfn)
        }
    } else {
        None
    };

    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let Some(sfn) = ready_fn else {
        let wait_ms = get_prop(scope, gate, "waitMs")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if date_now(scope, global) - t0 < wait_ms {
            let poll_ms = get_prop(scope, gate, "pollMs")
                .and_then(|v| v.number_value(scope))
                .filter(|&n| n > 0.0)
                .unwrap_or(50.0);
            if let Some(cb) = make_native_fn(scope, cb_signer_gate_settle, "", 0, Some(cfg.into()))
            {
                let pv = v8::Number::new(scope, poll_ms);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), pv.into()]);
            }
            return;
        }
        let sf = get_prop(scope, gate, "softfail")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let sfv = v8::Number::new(scope, sf + 1.0);
        set_prop(scope, gate, "softfail", sfv.into());
        if let Some(resp_ctor) = get_prop(scope, global, "Response")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let body_s = v8_str(
                scope,
                "{\"code\":-1,\"success\":false,\"msg\":\"signer-not-ready\"}",
            );
            let init = v8::Object::new(scope);
            let s200 = v8::Integer::new(scope, 200);
            set_prop(scope, init, "status", s200.into());
            let hdrs = v8::Object::new(scope);
            let ct = v8_str(scope, "application/json");
            set_prop(scope, hdrs, "content-type", ct.into());
            set_prop(scope, init, "headers", hdrs.into());
            if let Some(resp) = resp_ctor.new_instance(scope, &[body_s.into(), init.into()]) {
                let _ = resolve_fn.call(scope, undef, &[resp.into()]);
            }
        }
        return;
    };

    if !page_has_xs {
        let sg = {
            v8::tc_scope!(let tc, scope);
            let path = strip_origin(&snap_url);
            let pv = v8_str(tc, &path);
            let data: Local<v8::Value> = if is_binary_or_form_body(tc, global, body) {
                v8::undefined(tc).into()
            } else if let Ok(bs) = Local::<v8::String>::try_from(body) {
                let parsed = {
                    v8::tc_scope!(let tc2, tc);
                    v8::json::parse(tc2, bs)
                };
                parsed.unwrap_or_else(|| v8::undefined(tc).into())
            } else {
                v8::undefined(tc).into()
            };
            sfn.call(tc, undef, &[pv.into(), data])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        if let Some(sg_obj) =
            sg.filter(|o| get_prop(scope, *o, "X-s").is_some_and(|v| v.boolean_value(scope)))
        {
            let new_hdrs = v8::Object::new(scope);
            if let Some(keys) = snap_headers.get_own_property_names(scope, Default::default()) {
                for i in 0..keys.length() {
                    if let Some(k) = keys.get_index(scope, i) {
                        let ks = k.to_rust_string_lossy(scope);
                        let lk = ks.to_ascii_lowercase();
                        if lk == "x-s" || lk == "x-t" || lk == "x-s-common" {
                            continue;
                        }
                        if let Some(v) = snap_headers.get(scope, k) {
                            let _ = new_hdrs.set(scope, k, v);
                        }
                    }
                }
            }
            let xs = get_prop(scope, sg_obj, "X-s")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let xt = get_prop(scope, sg_obj, "X-t")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let xsv = v8_str(scope, &xs);
            let xtv = v8_str(scope, &xt);
            set_prop(scope, new_hdrs, "X-s", xsv.into());
            set_prop(scope, new_hdrs, "X-t", xtv.into());
            let cm = get_prop(scope, sg_obj, "X-s-common")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, sg_obj, "x-s-common"));
            if let Some(cmv) = cm.filter(|v| !v.is_null_or_undefined()) {
                let cms = cmv.to_rust_string_lossy(scope);
                if !cms.is_empty() {
                    let s = v8_str(scope, &cms);
                    set_prop(scope, new_hdrs, "X-s-common", s.into());
                }
            }
            set_prop(scope, bag, "headers", new_hdrs.into());
            let rs = get_prop(scope, gate, "resigned")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rsv = v8::Number::new(scope, rs + 1.0);
            set_prop(scope, gate, "resigned", rsv.into());
        } else {
            let us = get_prop(scope, gate, "unsigned")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let usv = v8::Number::new(scope, us + 1.0);
            set_prop(scope, gate, "unsigned", usv.into());
        }
    } else {
        let pt = get_prop(scope, gate, "passthrough")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let ptv = v8::Number::new(scope, pt + 1.0);
        set_prop(scope, gate, "passthrough", ptv.into());
    }

    let hint = v8_str(scope, "xmlhttprequest");
    set_prop(scope, global, "_initiatorHint", hint.into());
    let opts = v8::Object::new(scope);
    if let Some(m) = get_prop(scope, bag, "method") {
        set_prop(scope, opts, "method", m);
    }
    if let Some(h) = get_prop(scope, bag, "headers") {
        set_prop(scope, opts, "headers", h);
    }
    let body_opt: Local<v8::Value> = if body.boolean_value(scope) {
        body
    } else {
        undef
    };
    set_prop(scope, opts, "body", body_opt);
    let cors = v8_str(scope, "cors");
    set_prop(scope, opts, "mode", cors.into());
    let creds = if get_prop(scope, xhr, "withCredentials").is_some_and(|v| v.boolean_value(scope)) {
        "include"
    } else {
        "same-origin"
    };
    let cv = v8_str(scope, creds);
    set_prop(scope, opts, "credentials", cv.into());
    let delegated = call_global(scope, global, "__ditingFetchShim", &[url, opts.into()]);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, global, "_initiatorHint", null_v);
    if let Some(d) = delegated {
        let _ = resolve_fn.call(scope, undef, &[d]);
    }
}

unsafe extern "C" fn cb_xhr_promise_exec(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    cfg.set_index(scope, 3, args.get(0));
    if let Some(settle_fn) = make_native_fn(scope, cb_signer_gate_settle, "", 0, Some(cfg.into())) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = settle_fn.call(scope, undef, &[]);
    }
}

pub(super) fn signer_gate_hold<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    url: Local<'_, v8::Value>,
    body: Local<'_, v8::Value>,
    gate: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let bag = xhr_bag(scope, wm, xhr)?;
    let snap_url = get_prop(scope, bag, "url").unwrap_or_else(|| v8_str(scope, "").into());
    let snap_headers = get_prop(scope, bag, "headers")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| v8::Object::new(scope));
    let page_has_xs = has_xs_header(scope, snap_headers);
    let t0 = date_now(scope, global);
    let cfg = v8::Array::new(scope, 10);
    cfg.set_index(scope, 0, wm.into());
    cfg.set_index(scope, 1, xhr.into());
    cfg.set_index(scope, 2, gate.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    cfg.set_index(scope, 3, undef);
    cfg.set_index(scope, 4, url);
    cfg.set_index(scope, 5, body);
    cfg.set_index(scope, 6, snap_url);
    cfg.set_index(scope, 7, snap_headers.into());
    let bx = v8::Boolean::new(scope, page_has_xs);
    cfg.set_index(scope, 8, bx.into());
    let t0v = v8::Number::new(scope, t0);
    cfg.set_index(scope, 9, t0v.into());
    let exec = make_native_fn(scope, cb_xhr_promise_exec, "", 2, Some(cfg.into()))?;
    let p_ctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    p_ctor.new_instance(scope, &[exec.into()]).map(Into::into)
}

pub(super) unsafe extern "C" fn cb_signer_gate_hold(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_wm(scope, global, args.data()) else {
        return;
    };
    let (Ok(xhr), Ok(gate)) = (
        Local::<v8::Object>::try_from(args.get(0)),
        Local::<v8::Object>::try_from(args.get(3)),
    ) else {
        return;
    };
    if let Some(p) = signer_gate_hold(scope, global, wm, xhr, args.get(1), args.get(2), gate) {
        rv.set(p);
    }
}

pub(super) fn apply_local_xhr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    url: &str,
    rt_t0: f64,
) {
    let Some(xs) = lift_slot(scope, global, xhr) else {
        return;
    };
    let is_async = get_prop(scope, bag, "async").is_some_and(|v| v.boolean_value(scope));
    let method = get_prop(scope, bag, "method")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "GET".to_string());
    let is_blob_url = url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("blob:"));
    let mut bytes_opt: Option<Local<v8::Object>> = None;
    let mut ctype = String::new();
    {
        v8::tc_scope!(let tc, scope);
        if is_blob_url {
            if method.eq_ignore_ascii_case("GET") {
                if let Some(sb) = get_prop(tc, bag, "_blobSnap")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(bv) = get_prop(tc, sb, "_bytes") {
                        if bv.is_uint8_array() {
                            if let Ok(bo) = Local::<v8::Object>::try_from(bv) {
                                bytes_opt = Some(bo);
                                ctype = get_prop(tc, sb, "type")
                                    .filter(|v| v.boolean_value(tc))
                                    .map(|v| v.to_rust_string_lossy(tc))
                                    .unwrap_or_default();
                            }
                        }
                    }
                }
                if bytes_opt.is_none() {
                    let (caller_origin, caller_part) =
                        super::worker_d1m::context_partition_key(tc, global);
                    if let Some(entry) = crate::worker_bridge::blob_registry_get_for_context(
                        tc,
                        url,
                        &caller_origin,
                        &caller_part,
                    ) {
                        let ab = v8::ArrayBuffer::new(tc, entry.bytes.len());
                        if !entry.bytes.is_empty() {
                            let store = ab.get_backing_store();
                            for (i, &byte) in entry.bytes.iter().enumerate() {
                                store[i].set(byte);
                            }
                        }
                        if let Some(u8a) = v8::Uint8Array::new(tc, ab, 0, entry.bytes.len()) {
                            bytes_opt = Some(u8a.into());
                            ctype = entry.mime;
                        }
                    } else if !crate::worker_bridge::has_realm_bridge(tc) {
                        let lookup_url = url.split('#').next().unwrap_or(url);
                        if let Some(b) = get_prop(tc, global, "__blobObjs")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|m| get_prop(tc, m, lookup_url))
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if let Some(bv) = get_prop(tc, b, "_bytes") {
                                if bv.is_uint8_array() {
                                    if let Ok(bo) = Local::<v8::Object>::try_from(bv) {
                                        bytes_opt = Some(bo);
                                        ctype = get_prop(tc, b, "type")
                                            .filter(|v| v.boolean_value(tc))
                                            .map(|v| v.to_rust_string_lossy(tc))
                                            .unwrap_or_default();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let uv = v8_str(tc, url);
            if let Some(d) = call_global(tc, global, "_dataUrlBytes", &[uv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(bo) =
                    get_prop(tc, d, "bytes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    bytes_opt = Some(bo);
                    ctype = get_prop(tc, d, "mime")
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(tc))
                        .unwrap_or_default();
                }
            }
        }
    }
    let t0v = v8::Number::new(scope, rt_t0);
    let url_v = v8_str(scope, url);
    let init_v = v8_str(scope, "xmlhttprequest");
    let Some(bytes) = bytes_opt else {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(
            scope,
            global,
            "__recordFetchTiming",
            &[t0v.into(), url_v.into(), init_v.into(), null_v],
        );
        let f = v8::Boolean::new(scope, false);
        set_prop(scope, bag, "sent", f.into());
        super::xhr_helpers_d1n::xhr_clear_response_fields(scope, global, xhr, bag);
        if is_async {
            set_ready_state(scope, global, xhr, 4);
            fire_xhr_event(scope, global, xhr, "error");
            fire_xhr_event(scope, global, xhr, "loadend");
        } else {
            let s4 = v8::Integer::new(scope, 4);
            set_prop(scope, xs, "readyState", s4.into());
            throw_dom_exception(
                scope,
                global,
                &format!("Failed to execute 'send' on 'XMLHttpRequest': Failed to load '{url}'."),
                "NetworkError",
            );
        }
        return;
    };

    set_prop(scope, xs, "responseURL", url_v.into());
    let total_len = get_prop(scope, bytes, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let range_hdr = if is_blob_url {
        get_prop(scope, bag, "headers")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|h| header_ci(scope, h, "range"))
    } else {
        None
    };
    let (status_num, status_txt, eff_bytes, content_range_opt): (
        i32,
        &str,
        Local<v8::Object>,
        Option<String>,
    ) = if let Some(ref rv_s) = range_hdr {
        match super::xhr_helpers_d1n::parse_blob_range_header(rv_s, total_len) {
            Ok((start, end_incl)) => {
                let s_v = v8::Integer::new_from_unsigned(scope, start as u32);
                let e_v = v8::Integer::new_from_unsigned(scope, (end_incl + 1) as u32);
                let sliced = call_method(scope, bytes, "slice", &[s_v.into(), e_v.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or(bytes);
                (
                    206,
                    "Partial Content",
                    sliced,
                    Some(format!("bytes {start}-{end_incl}/{total_len}")),
                )
            }
            Err(()) => {
                let f = v8::Boolean::new(scope, false);
                set_prop(scope, bag, "sent", f.into());
                super::xhr_helpers_d1n::xhr_clear_response_fields(scope, global, xhr, bag);
                if is_async {
                    set_ready_state(scope, global, xhr, 4);
                    fire_xhr_event(scope, global, xhr, "error");
                    fire_xhr_event(scope, global, xhr, "loadend");
                } else {
                    let s4 = v8::Integer::new(scope, 4);
                    set_prop(scope, xs, "readyState", s4.into());
                    throw_dom_exception(
                        scope,
                        global,
                        &format!(
                            "Failed to execute 'send' on 'XMLHttpRequest': Failed to load '{url}'."
                        ),
                        "NetworkError",
                    );
                }
                return;
            }
        }
    } else if !is_blob_url && method.eq_ignore_ascii_case("HEAD") {
        let empty_u8 = super::fetch_helpers_d1j::vec_to_u8_array(scope, &[]);
        (200, "", empty_u8.into(), None)
    } else {
        (200, if is_blob_url { "OK" } else { "" }, bytes, None)
    };
    let st_v = v8::Integer::new(scope, status_num);
    set_prop(scope, xs, "status", st_v.into());
    let st_text = v8_str(scope, status_txt);
    set_prop(scope, xs, "statusText", st_text.into());
    let rh = v8::Object::new(scope);
    if is_blob_url || !ctype.is_empty() {
        let ctv = v8_str(scope, &ctype);
        set_prop(scope, rh, "content-type", ctv.into());
    }
    let blen = get_prop(scope, eff_bytes, "length")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if is_blob_url {
        let cl_s = v8_str(scope, &(blen as usize).to_string());
        set_prop(scope, rh, "content-length", cl_s.into());
    }
    if let Some(cr) = content_range_opt {
        let cr_v = v8_str(scope, &cr);
        set_prop(scope, rh, "content-range", cr_v.into());
    }
    set_prop(scope, bag, "responseHeaders", rh.into());

    let resp_rec = v8::Object::new(scope);
    set_prop(scope, resp_rec, "status", st_v.into());
    let extra = v8::Object::new(scope);
    let lv = v8::Number::new(scope, blen);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, extra, "encodedBodySize", lv.into());
    set_prop(scope, extra, "decodedBodySize", lv.into());
    set_prop(scope, extra, "transferSize", z.into());
    if let Some(iurl) = get_prop(scope, bag, "_initiatorUrl").filter(|v| v.is_string()) {
        set_prop(scope, extra, "initiatorUrl", iurl);
    }
    let _ = call_global(
        scope,
        global,
        "__recordFetchTiming",
        &[
            t0v.into(),
            url_v.into(),
            init_v.into(),
            resp_rec.into(),
            extra.into(),
        ],
    );

    let text = super::xhr_helpers_d1n::decode_xhr_bytes_with_bom_and_charset(
        scope,
        global,
        eff_bytes.into(),
        &ctype,
        Some(bag),
    );
    set_prop(scope, xs, "responseText", text.into());
    let buf = call_method(scope, eff_bytes, "slice", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|u| get_prop(scope, u, "buffer"))
        .unwrap_or_else(|| eff_bytes.into());
    set_xhr_response_value(
        scope,
        global,
        xhr,
        xs,
        Some(bag),
        XhrResponseData {
            text,
            buf,
            blob_part: eff_bytes.into(),
            content_type: &ctype,
        },
    );
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "sent", f.into());
    if is_async {
        set_ready_state(scope, global, xhr, 4);
        fire_xhr_progress_event(scope, global, xhr, "progress", blen, blen, true);
        fire_xhr_progress_event(scope, global, xhr, "load", blen, blen, true);
        fire_xhr_progress_event(scope, global, xhr, "loadend", blen, blen, true);
    } else {
        set_ready_state(scope, global, xhr, 4);
        fire_xhr_progress_event(scope, global, xhr, "load", blen, blen, true);
        fire_xhr_progress_event(scope, global, xhr, "loadend", blen, blen, true);
    }
}

pub(super) unsafe extern "C" fn cb_xhr_local_apply(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(xhr), Some(bag)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let url = cfg
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let t0 = cfg
        .get_index(scope, 3)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let expected_seq = cfg
        .get_index(scope, 4)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let cur_seq = get_prop(scope, bag, "seq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if cur_seq != expected_seq
        || get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    apply_local_xhr(scope, global, xhr, bag, &url, t0);
}

pub(super) fn send_sync_xhr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    xs: Local<'_, v8::Object>,
    url: &str,
    body: Local<'_, v8::Value>,
) {
    let timeout = get_prop(scope, xhr, "timeout")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if timeout > 0.0
        && get_prop(scope, global, "document").is_some_and(|v| !v.is_null_or_undefined())
    {
        throw_dom_exception(
            scope,
            global,
            "Failed to execute 'send' on 'XMLHttpRequest': Synchronous requests should not set a timeout.",
            "InvalidAccessError",
        );
        return;
    }
    let method_str = get_prop(scope, bag, "method")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "GET".to_string());
    let ignore_body =
        method_str.eq_ignore_ascii_case("GET") || method_str.eq_ignore_ascii_case("HEAD");
    let mut sync_loaded = 0.0_f64;
    let mut sync_total = 0.0_f64;
    let mut sync_computable = false;
    let failed = {
        v8::tc_scope!(let tc, scope);
        let hdrs = v8::Object::new(tc);
        let mut body_str = String::new();
        let mut body_default_ct: Option<String> = None;
        let mut is_utf8_body = false;
        if !ignore_body && !body.is_null_or_undefined() {
            if let Some((doc_s, doc_ct)) =
                super::xhr_helpers_d1n::serialize_xhr_document(tc, global, body)
            {
                body_str = doc_s;
                body_default_ct = Some(doc_ct.to_string());
                is_utf8_body = true;
            } else if body.is_string() {
                body_str = body.to_rust_string_lossy(tc);
                body_default_ct = Some("text/plain;charset=UTF-8".to_string());
                is_utf8_body = true;
            } else if body.is_array_buffer() {
                if let Some(u8a) = get_prop(tc, global, "Uint8Array")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|ctor| ctor.new_instance(tc, &[body]))
                {
                    if let Some(b64) = call_global(tc, global, "_bytesToBase64", &[u8a.into()]) {
                        body_str = b64.to_rust_string_lossy(tc);
                        let one = v8_str(tc, "1");
                        set_prop(tc, hdrs, "__diting_body_b64", one.into());
                    }
                }
            } else if body.is_array_buffer_view() {
                if let Ok(bo) = Local::<v8::Object>::try_from(body) {
                    if let (Some(buf), Some(off), Some(blen), Some(u8c)) = (
                        get_prop(tc, bo, "buffer"),
                        get_prop(tc, bo, "byteOffset"),
                        get_prop(tc, bo, "byteLength"),
                        get_prop(tc, global, "Uint8Array")
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                    ) {
                        if let Some(u8a) = u8c.new_instance(tc, &[buf, off, blen]) {
                            if let Some(b64) =
                                call_global(tc, global, "_bytesToBase64", &[u8a.into()])
                            {
                                body_str = b64.to_rust_string_lossy(tc);
                                let one = v8_str(tc, "1");
                                set_prop(tc, hdrs, "__diting_body_b64", one.into());
                            }
                        }
                    }
                }
            } else if super::value_families::is_instance_of_global(tc, global, body, "Blob") {
                if let Ok(bo) = Local::<v8::Object>::try_from(body) {
                    if let Some(bv) = get_prop(tc, bo, "_bytes") {
                        if let Some(b64) = call_global(tc, global, "_bytesToBase64", &[bv]) {
                            body_str = b64.to_rust_string_lossy(tc);
                            let one = v8_str(tc, "1");
                            set_prop(tc, hdrs, "__diting_body_b64", one.into());
                        }
                    }
                    if let Some(bt) = get_prop(tc, bo, "type")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))
                        .filter(|s| !s.is_empty())
                    {
                        body_default_ct = Some(bt);
                    }
                }
            } else if super::value_families::is_instance_of_global(tc, global, body, "FormData") {
                let base_boundary = format!(
                    "----ditingFormBoundary{:x}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(1)
                );
                let (raw, boundary) = super::fetch_helpers_d1j::serialize_formdata_multipart(
                    tc,
                    body,
                    &base_boundary,
                );
                let u8a = super::fetch_helpers_d1j::vec_to_u8_array(tc, &raw);
                if let Some(b64) = call_global(tc, global, "_bytesToBase64", &[u8a.into()]) {
                    body_str = b64.to_rust_string_lossy(tc);
                    let one = v8_str(tc, "1");
                    set_prop(tc, hdrs, "__diting_body_b64", one.into());
                }
                body_default_ct = Some(format!("multipart/form-data; boundary={boundary}"));
            } else if super::value_families::is_instance_of_global(
                tc,
                global,
                body,
                "URLSearchParams",
            ) {
                if let Ok(uo) = Local::<v8::Object>::try_from(body) {
                    if let Some(s) = call_method(tc, uo, "toString", &[]) {
                        body_str = s.to_rust_string_lossy(tc);
                    }
                }
                body_default_ct =
                    Some("application/x-www-form-urlencoded;charset=UTF-8".to_string());
                is_utf8_body = true;
            } else {
                body_str = body.to_rust_string_lossy(tc);
                body_default_ct = Some("text/plain;charset=UTF-8".to_string());
                is_utf8_body = true;
            }
        }
        let mut has_ct = false;
        if let Some(req_hdrs) =
            get_prop(tc, bag, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(keys) = req_hdrs.get_own_property_names(tc, Default::default()) {
                for i in 0..keys.length() {
                    if let Some(k) = keys.get_index(tc, i) {
                        let ks = k.to_rust_string_lossy(tc);
                        if ks.len() >= 9 && ks[..9].eq_ignore_ascii_case("__diting_") {
                            continue;
                        }
                        let is_ct = ks.eq_ignore_ascii_case("content-type");
                        if is_ct {
                            has_ct = true;
                        }
                        if let Some(v) = req_hdrs.get(tc, k) {
                            let vs = v.to_rust_string_lossy(tc);
                            let out_vs = if is_ct && is_utf8_body {
                                super::xhr_resp_d1n::rewrite_xhr_content_type_utf8(&vs)
                            } else {
                                vs
                            };
                            let sv = v8_str(tc, &out_vs);
                            let _ = hdrs.set(tc, k, sv.into());
                        }
                    }
                }
            }
        }
        if !has_ct {
            if let Some(def_ct) = body_default_ct.as_deref() {
                let ct = v8_str(tc, def_ct);
                set_prop(tc, hdrs, "Content-Type", ct.into());
            }
        }
        let bag_inc = get_prop(tc, bag, "incumbentWin")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| super::iframe_nav_d1n::active_incumbent_window(tc, global));
        let page_origin = super::iframe_nav_d1n::window_origin(tc, global, bag_inc, "");
        let rt_t0 = perf_now(tc, global);
        let ops = get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let hdrs_json = v8::json::stringify(tc, hdrs.into()).unwrap_or_else(|| v8_str(tc, "{}"));
        let method = get_prop(tc, bag, "method").unwrap_or_else(|| v8_str(tc, "GET").into());
        let creds = if get_prop(tc, xhr, "withCredentials").is_some_and(|v| v.boolean_value(tc)) {
            "include"
        } else {
            "same-origin"
        };
        let uv = v8_str(tc, url);
        let bv = v8_str(tc, &body_str);
        let pov = v8_str(tc, &page_origin);
        let cors = v8_str(tc, "cors");
        let cv = v8_str(tc, creds);
        let parsed = ops
            .and_then(|o| {
                call_method(
                    tc,
                    o,
                    "op_fetch_url_sync",
                    &[
                        uv.into(),
                        method,
                        hdrs_json.into(),
                        bv.into(),
                        pov.into(),
                        cors.into(),
                        cv.into(),
                    ],
                )
            })
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
            .and_then(|s| v8::json::parse(tc, s))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(p) = parsed.filter(|_| !tc.has_caught()) {
            let t0v = v8::Number::new(tc, rt_t0);
            let init_v = v8_str(tc, "xmlhttprequest");
            let sync_extra = v8::Object::new(tc);
            if let Some(iurl) = get_prop(tc, bag, "_initiatorUrl").filter(|v| v.is_string()) {
                set_prop(tc, sync_extra, "initiatorUrl", iurl);
            }
            let _ = call_global(
                tc,
                global,
                "__recordFetchTiming",
                &[
                    t0v.into(),
                    uv.into(),
                    init_v.into(),
                    p.into(),
                    sync_extra.into(),
                ],
            );
            let rurl = get_prop(tc, p, "final_url")
                .filter(|v| v.boolean_value(tc))
                .or_else(|| get_prop(tc, p, "url").filter(|v| v.boolean_value(tc)))
                .unwrap_or_else(|| uv.into());
            set_prop(tc, xs, "responseURL", rurl);
            let blocked = get_prop(tc, p, "blocked").is_some_and(|v| v.boolean_value(tc))
                || get_prop(tc, p, "corsBlocked").is_some_and(|v| v.boolean_value(tc));
            if blocked {
                true
            } else {
                let status_num_hdr = get_prop(tc, p, "status")
                    .and_then(|v| v.int32_value(tc))
                    .unwrap_or(0);
                if let Some(st) = get_prop(tc, p, "status") {
                    set_prop(tc, xs, "status", st);
                }
                let emp = v8_str(tc, "");
                let st_txt = super::fetch_helpers_d1j::resolve_fetch_status_text(
                    tc,
                    p,
                    false,
                    status_num_hdr,
                );
                set_prop(tc, xs, "statusText", st_txt);
                let raw_rh = get_prop(tc, p, "headers")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or_else(|| v8::Object::new(tc));
                let cors_tainted =
                    get_prop(tc, p, "corsTainted").is_some_and(|v| v.boolean_value(tc));
                let rh = super::fetch_helpers_d1j::filter_fetch_response_headers(
                    tc,
                    raw_rh,
                    cors_tainted,
                    creds == "include",
                );
                set_prop(tc, bag, "responseHeaders", rh.into());
                // Decode body using the raw Content-Type even if unexposed, matching XHR spec.
                let ct = header_ci(tc, raw_rh, "content-type").unwrap_or_default();
                let b64 = get_prop(tc, p, "bodyBase64")
                    .filter(|v| v.boolean_value(tc))
                    .unwrap_or_else(|| emp.into());
                let bytes = call_global(tc, global, "_base64ToUint8Array", &[b64])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                if let Some(bo) = bytes.filter(|_| !tc.has_caught()) {
                    let text = super::xhr_helpers_d1n::decode_xhr_bytes_with_bom_and_charset(
                        tc,
                        global,
                        bo.into(),
                        &ct,
                        Some(bag),
                    );
                    set_prop(tc, xs, "responseText", text.into());
                    let buf = call_method(tc, bo, "slice", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|u| get_prop(tc, u, "buffer"))
                        .unwrap_or_else(|| bo.into());
                    set_xhr_response_value(
                        tc,
                        global,
                        xhr,
                        xs,
                        Some(bag),
                        XhrResponseData {
                            text,
                            buf,
                            blob_part: bo.into(),
                            content_type: &ct,
                        },
                    );
                    sync_loaded = get_prop(tc, bo, "byteLength")
                        .and_then(|v| v.number_value(tc))
                        .unwrap_or(0.0);
                    let status_num = get_prop(tc, p, "status")
                        .and_then(|v| v.int32_value(tc))
                        .unwrap_or(0);
                    let has_enc = header_ci(tc, raw_rh, "content-encoding").is_some_and(|v| {
                        let t = v.trim();
                        !t.is_empty() && !t.eq_ignore_ascii_case("identity")
                    });
                    if status_num != 204 && !has_enc {
                        if let Some(cl) = header_ci(tc, raw_rh, "content-length")
                            .and_then(|s| super::xhr_resp_d1n::parse_identical_content_length(&s))
                        {
                            sync_computable = true;
                            sync_total = cl as f64;
                        }
                    }
                    tc.has_caught()
                } else {
                    true
                }
            }
        } else {
            true
        }
    };
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "sent", f.into());
    if failed {
        super::xhr_helpers_d1n::xhr_clear_response_fields(scope, global, xhr, bag);
        let s4 = v8::Integer::new(scope, 4);
        set_prop(scope, xs, "readyState", s4.into());
        throw_dom_exception(
            scope,
            global,
            &format!("Failed to execute 'send' on 'XMLHttpRequest': Failed to load '{url}'."),
            "NetworkError",
        );
    } else {
        set_ready_state(scope, global, xhr, 4);
        fire_xhr_progress_event(
            scope,
            global,
            xhr,
            "load",
            sync_loaded,
            sync_total,
            sync_computable,
        );
        fire_xhr_progress_event(
            scope,
            global,
            xhr,
            "loadend",
            sync_loaded,
            sync_total,
            sync_computable,
        );
    }
}

/// Bind an `AbortController` so `xhr.abort()` cancels live HTTP streams, and
/// for worker-owned async XHRs also tag the request with `__diting_worker_wid`.
pub(super) fn attach_xhr_worker_opts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    opts: Local<'_, v8::Object>,
) {
    let is_worker_xhr =
        super::v8_util::get_priv_bool(scope, xhr, super::v8_util::PRIV_XHR_IS_WORKER);
    if is_worker_xhr {
        let wid_opt = super::v8_util::get_priv_val(scope, xhr, super::v8_util::PRIV_XHR_WORKER_WID)
            .filter(|v| v.is_string());
        if let Some(wid) = wid_opt {
            let cloned_hdrs = v8::Object::new(scope);
            if let Some(orig_h) =
                get_prop(scope, opts, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(keys) = orig_h.get_own_property_names(scope, Default::default()) {
                    for i in 0..keys.length() {
                        if let Some(k) = keys.get_index(scope, i) {
                            if let Some(v) = orig_h.get(scope, k) {
                                let _ = cloned_hdrs.set(scope, k, v);
                            }
                        }
                    }
                }
            }
            set_prop(scope, cloned_hdrs, "__diting_worker_wid", wid);
            set_prop(scope, opts, "headers", cloned_hdrs.into());
            super::v8_util::set_priv_val(scope, opts, super::v8_util::PRIV_FETCH_WORKER_WID, wid);
        }
        super::v8_util::set_priv_bool(scope, opts, super::v8_util::PRIV_FETCH_SKIP_DOC_CSP, true);
    }
    if let Some(ac_ctor) = get_prop(scope, global, "AbortController")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(ac) = ac_ctor.new_instance(scope, &[]) {
            set_prop(scope, bag, "abortCtrl", ac.into());
            if let Some(sig) = get_prop(scope, ac, "signal") {
                set_prop(scope, opts, "signal", sig);
            }
        }
    }
}

pub(super) fn abort_xhr_controller(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>) {
    if let Some(ac) =
        get_prop(scope, bag, "abortCtrl").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, bag, "abortCtrl", null_v);
        let _ = call_method(scope, ac, "abort", &[]);
    }
}

/// Prepare an async XHR body for `xhr.upload` progress events.
/// Returns `(effective_body_val, optional_default_content_type, total_bytes, is_utf8_body)`.
pub(super) fn prepare_xhr_upload_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    body: Local<'s, v8::Value>,
) -> (Local<'s, v8::Value>, Option<String>, Option<usize>, bool) {
    if body.is_null_or_undefined() {
        return (v8::undefined(scope).into(), None, None, false);
    }
    if let Some((doc_s, doc_ct)) =
        super::xhr_helpers_d1n::serialize_xhr_document(scope, global, body)
    {
        let len = doc_s.len();
        return (
            v8_str(scope, &doc_s).into(),
            Some(doc_ct.to_string()),
            Some(len),
            true,
        );
    }
    if body.is_string() {
        let s = body.to_rust_string_lossy(scope);
        let len = s.len();
        return (
            v8_str(scope, &s).into(),
            Some("text/plain;charset=UTF-8".to_string()),
            Some(len),
            true,
        );
    }
    if body.is_array_buffer() || body.is_array_buffer_view() {
        let len = super::fetch_helpers_d1j::read_bytes_from_val(scope, body).len();
        return (body, None, Some(len), false);
    }
    let is_fd = get_prop(scope, global, "FormData")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| {
            c.is_function() && super::event_hooks_d1j::is_instance_of_ctor(scope, body, c)
        });
    if is_fd {
        let base_boundary = format!(
            "----ditingFormBoundary{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(1)
        );
        let (raw, boundary) =
            super::fetch_helpers_d1j::serialize_formdata_multipart(scope, body, &base_boundary);
        let total = raw.len();
        let u8a = super::fetch_helpers_d1j::vec_to_u8_array(scope, &raw);
        let ct = format!("multipart/form-data; boundary={boundary}");
        return (u8a.into(), Some(ct), Some(total), false);
    }
    let is_blob = get_prop(scope, global, "Blob")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| {
            c.is_function() && super::event_hooks_d1j::is_instance_of_ctor(scope, body, c)
        });
    if is_blob {
        let bo_opt = Local::<v8::Object>::try_from(body).ok();
        let len = bo_opt
            .and_then(|bo| get_prop(scope, bo, "size"))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0) as usize;
        let btype = bo_opt
            .and_then(|bo| get_prop(scope, bo, "type"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty());
        return (body, btype, Some(len), false);
    }
    let is_usp = get_prop(scope, global, "URLSearchParams")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| {
            c.is_function() && super::event_hooks_d1j::is_instance_of_ctor(scope, body, c)
        });
    if is_usp {
        let len = Local::<v8::Object>::try_from(body)
            .ok()
            .and_then(|uo| call_method(scope, uo, "toString", &[]))
            .map(|v| v.to_rust_string_lossy(scope).len())
            .unwrap_or(0);
        return (
            body,
            Some("application/x-www-form-urlencoded;charset=UTF-8".to_string()),
            Some(len),
            true,
        );
    }
    let len = body.to_rust_string_lossy(scope).len();
    (
        body,
        Some("text/plain;charset=UTF-8".to_string()),
        Some(len),
        true,
    )
}

/// Dispatch `xhr.upload` `loadstart`, `progress`, `load`, `loadend` events.
/// Returns `false` if the request was aborted during any upload listener.
pub(super) fn dispatch_xhr_upload_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    total: usize,
) -> bool {
    let Some(upload) = super::xhr_d1n::lift_slot(scope, global, xhr)
        .and_then(|xs| get_prop(scope, xs, "upload"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, bag, "uploadActive", tv.into());
    let total_f = total as f64;
    let total_v = v8::Number::new(scope, total_f);
    set_prop(scope, bag, "uploadTotal", total_v.into());
    let computable = total > 0;
    super::xhr_d1n::fire_xhr_progress_event(
        scope,
        global,
        upload,
        "loadstart",
        0.0,
        total_f,
        computable,
    );
    !get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn clone_headers_with_ct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hdrs: Local<'_, v8::Object>,
    default_ct: Option<&str>,
    rewrite_utf8: bool,
) -> Local<'s, v8::Object> {
    let out = v8::Object::new(scope);
    let mut has_ct = false;
    if let Some(keys) = hdrs.get_own_property_names(scope, Default::default()) {
        for i in 0..keys.length() {
            if let Some(k) = keys.get_index(scope, i) {
                let is_ct = k
                    .to_rust_string_lossy(scope)
                    .eq_ignore_ascii_case("content-type");
                if is_ct {
                    has_ct = true;
                }
                if let Some(v) = hdrs.get(scope, k) {
                    if is_ct && rewrite_utf8 {
                        let rw = super::xhr_resp_d1n::rewrite_xhr_content_type_utf8(
                            &v.to_rust_string_lossy(scope),
                        );
                        let sv = v8_str(scope, &rw);
                        let _ = out.set(scope, k, sv.into());
                    } else {
                        let _ = out.set(scope, k, v);
                    }
                }
            }
        }
    }
    if !has_ct {
        if let Some(ct) = default_ct {
            let ctv = v8_str(scope, ct);
            set_prop(scope, out, "Content-Type", ctv.into());
        }
    }
    out
}

pub(super) fn xhr_set_with_credentials(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let rs = get_prop(scope, xhr, "readyState")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let sent = get_prop(scope, bag, "sent").is_some_and(|v| v.boolean_value(scope));
    if (rs != 0 && rs != 1) || sent {
        super::xhr_d1n::throw_dom_exception(
            scope,
            global,
            "Failed to set the 'withCredentials' property on 'XMLHttpRequest': The value may only be set if the object's state is UNSENT or OPENED.",
            "InvalidStateError",
        );
        return;
    }
    if let Some(xs) = super::xhr_d1n::lift_slot(scope, global, xhr) {
        let bv = v8::Boolean::new(scope, val.boolean_value(scope));
        set_prop(scope, xs, "withCredentials", bv.into());
    }
}

pub(super) fn format_all_response_headers(
    scope: &mut v8::PinScope<'_, '_>,
    bag: Local<'_, v8::Object>,
) -> String {
    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Some(rh) =
        get_prop(scope, bag, "responseHeaders").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(keys) = rh.get_own_property_names(scope, Default::default()) {
            for i in 0..keys.length() {
                if let Some(k) = keys.get_index(scope, i) {
                    let ks = k.to_rust_string_lossy(scope).to_ascii_lowercase();
                    let vs = rh
                        .get(scope, k)
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    pairs.push((ks, vs));
                }
            }
        }
    }
    pairs.sort_by_key(|a| a.0.to_ascii_uppercase());
    let mut s = String::new();
    for (k, v) in pairs {
        s.push_str(&k);
        s.push_str(": ");
        s.push_str(&v);
        s.push_str("\r\n");
    }
    s
}

pub(super) struct XhrResponseData<'s, 'a> {
    pub(super) text: Local<'s, v8::String>,
    pub(super) buf: Local<'s, v8::Value>,
    pub(super) blob_part: Local<'s, v8::Value>,
    pub(super) content_type: &'a str,
}

pub(super) fn set_xhr_response_value(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    xs: Local<'_, v8::Object>,
    bag: Option<Local<'_, v8::Object>>,
    data: XhrResponseData<'_, '_>,
) {
    let rtype = get_prop(scope, xhr, "responseType")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let eff_ct = super::xhr_helpers_d1n::effective_xhr_mime(scope, bag, data.content_type);
    if rtype.is_empty() || rtype == "document" {
        let resp_url = get_prop(scope, xs, "responseURL")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let xml_doc = super::xhr_helpers_d1n::parse_xhr_document(
            scope, global, data.text, &eff_ct, &rtype, &resp_url,
        );
        set_prop(scope, xs, "responseXML", xml_doc);
        if rtype == "document" {
            set_prop(scope, xs, "response", xml_doc);
            return;
        }
    } else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, xs, "responseXML", nv);
    }
    match rtype.as_str() {
        "json" => {
            let val =
                super::xhr_helpers_d1n::parse_xhr_json_utf8(scope, global, data.buf, data.text);
            set_prop(scope, xs, "response", val);
        }
        "arraybuffer" => {
            set_prop(scope, xs, "response", data.buf);
        }
        "blob" => {
            if let Some(b) =
                make_xhr_response_blob(scope, global, bag, data.blob_part, data.content_type)
            {
                set_prop(scope, xs, "response", b);
            } else {
                set_prop(scope, xs, "response", data.text.into());
            }
        }
        _ => {
            set_prop(scope, xs, "response", data.text.into());
        }
    }
}

fn make_xhr_response_blob<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bag: Option<Local<'_, v8::Object>>,
    blob_part: Local<'_, v8::Value>,
    content_type: &str,
) -> Option<Local<'s, v8::Value>> {
    let ctor =
        get_prop(scope, global, "Blob").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let arr = v8::Array::new(scope, 1);
    arr.set_index(scope, 0, blob_part);
    let override_mime = bag
        .and_then(|b| get_prop(scope, b, "overrideMime"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.trim().is_empty());
    let eff_ct = super::xhr_resp_d1n::resolve_xhr_blob_mime(override_mime.as_deref(), content_type);
    let opts = v8::Object::new(scope);
    let tv = v8_str(scope, &eff_ct);
    set_prop(scope, opts, "type", tv.into());
    ctor.new_instance(scope, &[arr.into(), opts.into()])
        .map(Into::into)
}

pub(super) fn extract_charset(ct: &str) -> String {
    let lower = ct.to_ascii_lowercase();
    let Some(pos) = lower.find("charset") else {
        return String::new();
    };
    let rest = &ct[pos + 7..];
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('=') else {
        return String::new();
    };
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('"').unwrap_or(rest);
    let end = rest.find(['"', ';']).unwrap_or(rest.len());
    rest[..end].trim().to_string()
}
