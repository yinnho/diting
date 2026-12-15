//! Async XHR timeout timer and response/body/error continuation callbacks.
//!
//! Split out of `xhr_d1n.rs` to stay under the 1,500-line cap.

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::make_native_fn;
use super::xhr_d1n::{
    clear_timeout_timer, fire_xhr_event, fire_xhr_progress_event, lift_slot, set_ready_state,
};
use super::xhr_gate_d1n::{abort_xhr_controller, set_xhr_response_value, XhrResponseData};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

/// Parse a `Content-Length` header value (possibly comma-combined from
/// duplicate headers like `"5, 5"`). Returns `Some(n)` iff every comma-separated
/// part parses to the same `u64`.
pub(super) fn parse_identical_content_length(raw: &str) -> Option<u64> {
    let mut expected: Option<u64> = None;
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = trimmed.parse::<u64>().ok()?;
        match expected {
            None => expected = Some(n),
            Some(prev) if prev == n => {}
            Some(_) => return None,
        }
    }
    expected
}

pub(super) fn schedule_xhr_timeout_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    seq: i32,
    delay_ms: f64,
) {
    let tcfg = v8::Array::new(scope, 3);
    tcfg.set_index(scope, 0, xhr.into());
    tcfg.set_index(scope, 1, bag.into());
    let seq_v = v8::Integer::new(scope, seq);
    tcfg.set_index(scope, 2, seq_v.into());
    if let Some(cb) = make_native_fn(scope, cb_xhr_timeout_timer, "", 0, Some(tcfg.into())) {
        let tv = v8::Number::new(scope, delay_ms.max(0.0));
        if let Some(tid) = call_global(scope, global, "setTimeout", &[cb.into(), tv.into()]) {
            set_prop(scope, bag, "timeoutTimer", tid);
        }
    }
}

pub(super) unsafe extern "C" fn cb_xhr_timeout_timer(info: *const FunctionCallbackInfo) {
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
    let Some(xs) = lift_slot(scope, global, xhr) else {
        return;
    };
    let aborted = get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope));
    let expected_seq = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let cur_seq = get_prop(scope, bag, "seq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let rs = get_prop(scope, xs, "readyState")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if aborted || cur_seq != expected_seq || rs == 4 {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "timedOut", t.into());
    set_prop(scope, bag, "aborted", t.into());
    set_prop(scope, bag, "sent", f.into());
    super::xhr_helpers_d1n::xhr_unregister_stop_hook(scope, global, bag);
    abort_xhr_controller(scope, bag);
    super::xhr_helpers_d1n::xhr_clear_response_fields(scope, global, xhr, bag);
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
    set_ready_state(scope, global, xhr, 4);
    super::xhr_helpers_d1n::xhr_finish_upload_events(scope, global, xhr, bag, "timeout");
    fire_xhr_event(scope, global, xhr, "timeout");
    fire_xhr_event(scope, global, xhr, "loadend");
    if let Some(s) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}

pub(super) unsafe extern "C" fn cb_xhr_hdr_foreach(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(rh) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let v = args.get(0);
    let k = args.get(1);
    let _ = rh.set(scope, k, v);
}

pub(super) unsafe extern "C" fn cb_xhr_resp_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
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
    let expected_seq = cfg
        .get_index(scope, 3)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let cur_seq = get_prop(scope, bag, "seq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
        || cur_seq != expected_seq
    {
        return;
    }
    let Ok(resp) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(xs) = lift_slot(scope, global, xhr) else {
        return;
    };
    let fallback_url = cfg
        .get_index(scope, 2)
        .unwrap_or_else(|| v8_str(scope, "").into());
    if let Some(st) = get_prop(scope, resp, "status") {
        set_prop(scope, xs, "status", st);
    }
    let st_text = get_prop(scope, resp, "statusText")
        .filter(|v| v.is_string())
        .unwrap_or_else(|| v8_str(scope, "").into());
    set_prop(scope, xs, "statusText", st_text);
    let rurl = get_prop(scope, resp, "url")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or(fallback_url);
    set_prop(scope, xs, "responseURL", rurl);

    let rh = get_prop(scope, bag, "responseHeaders")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            set_prop(scope, bag, "responseHeaders", o.into());
            o
        });
    let mut ctype = String::new();
    let mut cl_val: f64 = -1.0;
    let mut has_encoding = false;
    if let Some(hdrs) =
        get_prop(scope, resp, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(fe) = make_native_fn(scope, cb_xhr_hdr_foreach, "", 2, Some(rh.into())) {
            let _ = call_method(scope, hdrs, "forEach", &[fe.into()]);
        }
        let ck = v8_str(scope, "content-type");
        if let Some(ctv) =
            call_method(scope, hdrs, "get", &[ck.into()]).filter(|v| !v.is_null_or_undefined())
        {
            ctype = ctv.to_rust_string_lossy(scope);
        }
        let ce_k = v8_str(scope, "content-encoding");
        if let Some(cev) =
            call_method(scope, hdrs, "get", &[ce_k.into()]).filter(|v| !v.is_null_or_undefined())
        {
            let ces = cev.to_rust_string_lossy(scope);
            let cet = ces.trim();
            if !cet.is_empty() && !cet.eq_ignore_ascii_case("identity") {
                has_encoding = true;
            }
        }
        let cl_k = v8_str(scope, "content-length");
        if !has_encoding {
            if let Some(clv) = call_method(scope, hdrs, "get", &[cl_k.into()])
                .filter(|v| !v.is_null_or_undefined())
            {
                if let Some(n) = parse_identical_content_length(&clv.to_rust_string_lossy(scope)) {
                    cl_val = n as f64;
                }
            }
        }
    }
    {
        let saved_inc = get_prop(scope, bag, "incumbentWin")
            .filter(|v| v.is_object() && !v.is_null())
            .map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
        super::xhr_helpers_d1n::xhr_finish_upload_events(scope, global, xhr, bag, "load");
        let still_live = !get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
            && get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope)) == Some(expected_seq);
        if still_live {
            set_ready_state(scope, global, xhr, 2);
        }
        if let Some(s) = saved_inc {
            super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
        }
    }
    if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope)) != Some(expected_seq)
    {
        return;
    }

    let Some(ab_p) = call_method(scope, resp, "arrayBuffer", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let bcfg = v8::Array::new(scope, 5);
    bcfg.set_index(scope, 0, xhr.into());
    bcfg.set_index(scope, 1, bag.into());
    let ctv = v8_str(scope, &ctype);
    bcfg.set_index(scope, 2, ctv.into());
    let seq_v = v8::Integer::new(scope, expected_seq);
    bcfg.set_index(scope, 3, seq_v.into());
    let cl_num = v8::Number::new(scope, cl_val);
    bcfg.set_index(scope, 4, cl_num.into());
    if let Some(on_body) = make_native_fn(scope, cb_xhr_body_then, "", 1, Some(bcfg.into())) {
        if let Some(chained) = call_method(scope, ab_p, "then", &[on_body.into()]) {
            rv.set(chained);
        }
    }
}

pub(super) unsafe extern "C" fn cb_xhr_body_then(info: *const FunctionCallbackInfo) {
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
    let ctype = cfg
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let body_buf = args.get(0);
    let u8_val: Local<v8::Value> = get_prop(scope, global, "Uint8Array")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|ctor| ctor.new_instance(scope, &[body_buf]))
        .map(Into::into)
        .unwrap_or(body_buf);
    let text = super::xhr_helpers_d1n::decode_xhr_bytes_with_bom_and_charset(
        scope,
        global,
        u8_val,
        &ctype,
        Some(bag),
    );
    let expected_seq = cfg
        .get_index(scope, 3)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let cur_seq = get_prop(scope, bag, "seq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
        || cur_seq != expected_seq
    {
        return;
    }
    let Some(xs) = lift_slot(scope, global, xhr) else {
        return;
    };
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
    let loaded_bytes = Local::<v8::Object>::try_from(u8_val)
        .ok()
        .and_then(|o| get_prop(scope, o, "byteLength"))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let cl_hdr = cfg
        .get_index(scope, 4)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let status_cur = get_prop(scope, xs, "status")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let (total_bytes, length_computable) =
        if cl_hdr >= 0.0 && status_cur != 204 && loaded_bytes <= cl_hdr {
            (cl_hdr, true)
        } else {
            (0.0, false)
        };
    let rtype_cur = get_prop(scope, xs, "responseType")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    set_prop(scope, xs, "responseText", text.into());
    if rtype_cur.is_empty() || rtype_cur == "text" {
        set_prop(scope, xs, "response", text.into());
    } else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, xs, "response", nv);
    }
    if loaded_bytes > 0.0 {
        set_ready_state(scope, global, xhr, 3);
    }
    if !get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
        && get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope)) == Some(expected_seq)
    {
        fire_xhr_progress_event(
            scope,
            global,
            xhr,
            "progress",
            loaded_bytes,
            total_bytes,
            length_computable,
        );
    }
    if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope)) != Some(expected_seq)
    {
        if let Some(s) = saved_inc {
            super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
        }
        return;
    }
    super::xhr_helpers_d1n::xhr_unregister_stop_hook(scope, global, bag);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "sent", f.into());
    set_xhr_response_value(
        scope,
        global,
        xhr,
        xs,
        Some(bag),
        XhrResponseData {
            text,
            buf: body_buf,
            blob_part: body_buf,
            content_type: &ctype,
        },
    );
    set_ready_state(scope, global, xhr, 4);
    clear_timeout_timer(scope, global, bag);
    if !get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
        && get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope)) == Some(expected_seq)
    {
        fire_xhr_progress_event(
            scope,
            global,
            xhr,
            "load",
            loaded_bytes,
            total_bytes,
            length_computable,
        );
        fire_xhr_progress_event(
            scope,
            global,
            xhr,
            "loadend",
            loaded_bytes,
            total_bytes,
            length_computable,
        );
    }
    if let Some(s) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}

pub(super) unsafe extern "C" fn cb_xhr_resp_catch(info: *const FunctionCallbackInfo) {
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
    let expected_seq = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let cur_seq = get_prop(scope, bag, "seq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if cur_seq != expected_seq {
        return;
    }
    clear_timeout_timer(scope, global, bag);
    super::xhr_helpers_d1n::xhr_unregister_stop_hook(scope, global, bag);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "sent", f.into());
    if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, bag, "stopPending").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    super::xhr_helpers_d1n::xhr_clear_response_fields(scope, global, xhr, bag);
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
    set_ready_state(scope, global, xhr, 4);
    super::xhr_helpers_d1n::xhr_finish_upload_events(scope, global, xhr, bag, "error");
    fire_xhr_event(scope, global, xhr, "error");
    fire_xhr_event(scope, global, xhr, "loadend");
    if let Some(s) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}
