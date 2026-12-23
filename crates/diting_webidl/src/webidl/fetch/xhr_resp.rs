//! Async XHR timeout timer and response/body/error continuation callbacks.
//!
//! Split out of `xhr_d1n.rs` to stay under the 1,500-line cap.

use super::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use super::xhr::{
    clear_timeout_timer, fire_xhr_event, fire_xhr_progress_event, lift_slot, set_ready_state,
};
use super::xhr_gate::{abort_xhr_controller, set_xhr_response_value, XhrResponseData};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_f64, idx_i32, idx_obj, idx_str_lossy, prop_bool, prop_fn, prop_i32,
    prop_obj, prop_str_lossy, set_prop_bool, set_prop_i32, webidl_cb,
};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::Local;

/// Parse a `Content-Length` header value (possibly comma-combined from
/// duplicate headers like `"5, 5"`). Returns `Some(n)` iff every comma-separated
/// part parses to the same `u64`.
pub(crate) fn parse_identical_content_length(raw: &str) -> Option<u64> {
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

pub(crate) fn schedule_xhr_timeout_timer(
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

webidl_cb!(pub(crate) fn cb_xhr_timeout_timer(scope, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(xhr), Some(bag)) = (idx_obj(scope, cfg, 0), idx_obj(scope, cfg, 1)) else {
        return None;
    };
    let xs = lift_slot(scope, global, xhr)?;
    let aborted = prop_bool(scope, bag, "aborted");
    let expected_seq = idx_i32(scope, cfg, 2).unwrap_or(0);
    let cur_seq = prop_i32(scope, bag, "seq").unwrap_or(0);
    let rs = prop_i32(scope, xs, "readyState").unwrap_or(0);
    if aborted || cur_seq != expected_seq || rs == 4 {
        return None;
    }
    let t = v8::Boolean::new(scope, true);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "timedOut", t.into());
    set_prop(scope, bag, "aborted", t.into());
    set_prop(scope, bag, "sent", f.into());
    super::xhr_helpers::xhr_unregister_stop_hook(scope, global, bag);
    super::xhr_helpers::xhr_unregister_active_for_win(scope, xhr, bag);
    abort_xhr_controller(scope, bag);
    super::xhr_helpers::xhr_clear_response_fields(scope, global, xhr, bag);
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
    set_ready_state(scope, global, xhr, 4);
    super::xhr_helpers::xhr_finish_upload_events(scope, global, xhr, bag, "timeout");
    fire_xhr_event(scope, global, xhr, "timeout");
    fire_xhr_event(scope, global, xhr, "loadend");
    if let Some(s) = saved_inc {
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
    }
});

webidl_cb!(pub(crate) fn cb_xhr_hdr_foreach(scope, args) -> Option<()> {
    let rh = as_obj(args.data())?;
    let v = args.get(0);
    let k = args.get(1);
    let _ = rh.set(scope, k, v);
});

webidl_cb!(pub(crate) fn cb_xhr_resp_then(scope, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(xhr), Some(bag)) = (idx_obj(scope, cfg, 0), idx_obj(scope, cfg, 1)) else {
        return None;
    };
    let expected_seq = idx_i32(scope, cfg, 3).unwrap_or(0);
    let cur_seq = prop_i32(scope, bag, "seq").unwrap_or(0);
    if prop_bool(scope, bag, "aborted") || cur_seq != expected_seq {
        return None;
    }
    let resp = as_obj(args.get(0))?;
    let xs = lift_slot(scope, global, xhr)?;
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

    let rh = prop_obj(scope, bag, "responseHeaders").unwrap_or_else(|| {
        let o = v8::Object::new(scope);
        set_prop(scope, bag, "responseHeaders", o.into());
        o
    });
    let mut ctype = String::new();
    let mut cl_val: f64 = -1.0;
    let mut has_encoding = false;
    if let Some(hdrs) = prop_obj(scope, resp, "headers") {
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
            .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
        super::xhr_helpers::xhr_finish_upload_events(scope, global, xhr, bag, "load");
        let still_live =
            !prop_bool(scope, bag, "aborted") && prop_i32(scope, bag, "seq") == Some(expected_seq);
        if still_live {
            set_ready_state(scope, global, xhr, 2);
        }
        if let Some(s) = saved_inc {
            crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
        }
    }
    if prop_bool(scope, bag, "aborted") || prop_i32(scope, bag, "seq") != Some(expected_seq) {
        return None;
    }

    // WHATWG XHR §4.6.3: when `resp.body` exposes a live `ReadableStream`,
    // pump chunks incrementally so `readyState = LOADING (3)` and `progress`
    // fire as chunks arrive with growing `responseText`.
    if let Some(body_stream) = prop_obj(scope, resp, "body")
        .filter(|b| prop_fn(scope, *b, "getReader").is_some())
    {
        if let Some(reader) = call_method(scope, body_stream, "getReader", &[]).and_then(as_obj) {
            let scfg = v8::Array::new(scope, 11);
            scfg.set_index(scope, 0, xhr.into());
            scfg.set_index(scope, 1, bag.into());
            let ctv = v8_str(scope, &ctype);
            scfg.set_index(scope, 2, ctv.into());
            let seq_v = v8::Integer::new(scope, expected_seq);
            scfg.set_index(scope, 3, seq_v.into());
            let cl_num = v8::Number::new(scope, cl_val);
            scfg.set_index(scope, 4, cl_num.into());
            scfg.set_index(scope, 5, reader.into());
            let chunks = v8::Array::new(scope, 0);
            scfg.set_index(scope, 6, chunks.into());
            let z0 = v8::Number::new(scope, 0.0);
            scfg.set_index(scope, 7, z0.into());
            let fl = v8::Boolean::new(scope, false);
            scfg.set_index(scope, 8, fl.into());
            let nl: Local<v8::Value> = v8::null(scope).into();
            scfg.set_index(scope, 9, nl);
            let empty_s = v8::String::empty(scope);
            scfg.set_index(scope, 10, empty_s.into());
            rv_opt(&mut rv, xhr_stream_pump_next(scope, reader, scfg));
            return None;
        }
    }

    let ab_p = call_method(scope, resp, "arrayBuffer", &[]).and_then(as_obj)?;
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
        rv_opt(&mut rv, call_method(scope, ab_p, "then", &[on_body.into()]));
    }
});

fn cancel_reader_quiet(scope: &mut v8::PinScope<'_, '_>, reader: Local<'_, v8::Object>) {
    v8::tc_scope!(let tc, scope);
    if let Some(cp) = call_method(tc, reader, "cancel", &[]).and_then(as_obj) {
        if let Some(noop) = v8::Function::builder(
            |_: &mut v8::PinScope<'_, '_>,
             _: v8::FunctionCallbackArguments<'_>,
             _: v8::ReturnValue<'_>| {},
        )
        .build(tc)
        {
            let _ = call_method(tc, cp, "catch", &[noop.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

fn xhr_stream_pump_next<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    reader: Local<'_, v8::Object>,
    scfg: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let read_p = call_method(scope, reader, "read", &[]).and_then(as_obj)?;
    let on_step = make_native_fn(scope, cb_xhr_stream_step, "", 1, Some(scfg.into()))?;
    call_method(scope, read_p, "then", &[on_step.into()])
}

fn concat_chunk_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    chunks: Local<'_, v8::Array>,
    total_len: usize,
) -> Option<(Local<'s, v8::ArrayBuffer>, Local<'s, v8::Uint8Array>)> {
    let ab = v8::ArrayBuffer::new(scope, total_len);
    if total_len > 0 {
        let store = ab.get_backing_store();
        let mut off = 0usize;
        for i in 0..chunks.length() {
            let Some(v) = chunks.get_index(scope, i) else {
                continue;
            };
            let Ok(view) = Local::<v8::ArrayBufferView>::try_from(v) else {
                continue;
            };
            let n = view.byte_length().min(total_len.saturating_sub(off));
            if n == 0 {
                continue;
            }
            let mut tmp = vec![0u8; n];
            view.copy_contents(&mut tmp);
            for (j, &b) in tmp.iter().enumerate() {
                store[off + j].set(b);
            }
            off += n;
        }
    }
    let u8a = v8::Uint8Array::new(scope, ab, 0, total_len)?;
    Some((ab, u8a))
}

fn xhr_stream_decode_chunk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    scfg: Local<'_, v8::Array>,
    bag: Local<'_, v8::Object>,
    ctype: &str,
    chunk_v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::String>> {
    let decoder = match scfg.get_index(scope, 9).and_then(as_obj) {
        Some(td) => td,
        None => {
            let td_ctor = prop_fn(scope, global, "TextDecoder")?;
            let override_cs = get_prop(scope, bag, "overrideCharset")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            let label = override_cs.unwrap_or_else(|| {
                let cs = super::xhr_gate::extract_charset(ctype);
                if cs.is_empty() {
                    "utf-8".to_string()
                } else {
                    cs
                }
            });
            let lv = v8::String::new(scope, &label)?;
            let td = {
                v8::tc_scope!(let tc, scope);
                let res = td_ctor.new_instance(tc, &[lv.into()]);
                if tc.has_caught() {
                    tc.reset();
                }
                res
            }
            .or_else(|| {
                let u8s = v8_str(scope, "utf-8");
                td_ctor.new_instance(scope, &[u8s.into()])
            })?;
            scfg.set_index(scope, 9, td.into());
            td
        }
    };
    let opts = v8::Object::new(scope);
    let stream_k = v8_str(scope, "stream");
    let tv = v8::Boolean::new(scope, true);
    opts.set(scope, stream_k.into(), tv.into());
    let piece = call_method(scope, decoder, "decode", &[chunk_v, opts.into()])
        .and_then(|v| Local::<v8::String>::try_from(v).ok())?;
    let prev = scfg
        .get_index(scope, 10)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .unwrap_or_else(|| v8::String::empty(scope));
    // V8 `String::concat` creates an O(1) ConsString rope node (no O(N^2) copy).
    let combined = v8::String::concat(scope, prev, piece)?;
    scfg.set_index(scope, 10, combined.into());
    Some(combined)
}

webidl_cb!(pub(crate) fn cb_xhr_stream_step(scope, args, mut rv) -> Option<()> {
    let scfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(xhr), Some(bag), Some(reader), Some(chunks)) = (
        idx_obj(scope, scfg, 0),
        idx_obj(scope, scfg, 1),
        idx_obj(scope, scfg, 5),
        scfg.get_index(scope, 6).and_then(as_arr),
    ) else {
        return None;
    };
    let expected_seq = idx_i32(scope, scfg, 3).unwrap_or(0);
    if prop_bool(scope, bag, "aborted") || prop_i32(scope, bag, "seq") != Some(expected_seq) {
        cancel_reader_quiet(scope, reader);
        return None;
    }
    let res = as_obj(args.get(0))?;
    let done = prop_bool(scope, res, "done");
    let ctype = idx_str_lossy(scope, scfg, 2).unwrap_or_default();
    let cl_hdr = idx_f64(scope, scfg, 4).unwrap_or(-1.0);
    let mut loaded_bytes = idx_f64(scope, scfg, 7).unwrap_or(0.0);
    let mut emitted_any = scfg
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope));
    let xs = lift_slot(scope, global, xhr)?;
    let status_cur = prop_i32(scope, xs, "status").unwrap_or(0);

    if !done {
        if let Some(chunk_v) = get_prop(scope, res, "value") {
            if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(chunk_v) {
                let n = view.byte_length();
                if n > 0 {
                    let idx = chunks.length();
                    chunks.set_index(scope, idx, chunk_v);
                    loaded_bytes += n as f64;
                    let lv = v8::Number::new(scope, loaded_bytes);
                    scfg.set_index(scope, 7, lv.into());
                    let tv = v8::Boolean::new(scope, true);
                    scfg.set_index(scope, 8, tv.into());
                    emitted_any = true;

                    let rtype_cur = prop_str_lossy(scope, xs, "responseType").unwrap_or_default();
                    if rtype_cur.is_empty() || rtype_cur == "text" {
                        if let Some(text) =
                            xhr_stream_decode_chunk(scope, global, scfg, bag, &ctype, chunk_v)
                        {
                            set_prop(scope, xs, "responseText", text.into());
                            set_prop(scope, xs, "response", text.into());
                        }
                    }
                    let (total_bytes, length_computable) =
                        if cl_hdr > 0.0 && status_cur != 204 && loaded_bytes <= cl_hdr {
                            (cl_hdr, true)
                        } else {
                            (0.0, false)
                        };
                    let saved_inc = get_prop(scope, bag, "incumbentWin")
                        .filter(|v| v.is_object() && !v.is_null())
                        .map(|inc| {
                            crate::webidl::iframe::iframe_nav::swap_incumbent_window(
                                scope, global, inc,
                            )
                        });
                    set_ready_state(scope, global, xhr, 3);
                    if !prop_bool(scope, bag, "aborted")
                        && prop_i32(scope, bag, "seq") == Some(expected_seq)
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
                    if let Some(s) = saved_inc {
                        crate::webidl::iframe::iframe_nav::restore_incumbent_window(
                            scope, global, s,
                        );
                    }
                }
            }
        }
        if prop_bool(scope, bag, "aborted") || prop_i32(scope, bag, "seq") != Some(expected_seq) {
            cancel_reader_quiet(scope, reader);
            return None;
        }
        let _ = emitted_any;
        rv_opt(&mut rv, xhr_stream_pump_next(scope, reader, scfg));
        return None;
    }

    // Stream completed: finalize response object, readyState=4, load, loadend.
    let (ab, u8a) = concat_chunk_bytes(scope, chunks, loaded_bytes as usize)?;
    let rtype_cur = prop_str_lossy(scope, xs, "responseType").unwrap_or_default();
    let text = super::xhr_helpers::decode_xhr_response_text(
        scope,
        global,
        u8a.into(),
        &ctype,
        Some(bag),
        &rtype_cur,
    );
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
    let (total_bytes, length_computable) =
        if cl_hdr > 0.0 && status_cur != 204 && loaded_bytes <= cl_hdr {
            (cl_hdr, true)
        } else {
            (0.0, false)
        };
    set_prop(scope, xs, "responseText", text.into());
    if rtype_cur.is_empty() || rtype_cur == "text" {
        set_prop(scope, xs, "response", text.into());
    } else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, xs, "response", nv);
    }
    if !emitted_any {
        if loaded_bytes > 0.0 {
            set_ready_state(scope, global, xhr, 3);
        }
        if !prop_bool(scope, bag, "aborted") && prop_i32(scope, bag, "seq") == Some(expected_seq) {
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
    }
    if prop_bool(scope, bag, "aborted") || prop_i32(scope, bag, "seq") != Some(expected_seq) {
        if let Some(s) = saved_inc {
            crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
        }
        return None;
    }
    super::xhr_helpers::xhr_unregister_stop_hook(scope, global, bag);
    super::xhr_helpers::xhr_unregister_active_for_win(scope, xhr, bag);
    set_prop_bool(scope, bag, "sent", false);
    set_xhr_response_value(
        scope,
        global,
        xhr,
        xs,
        Some(bag),
        XhrResponseData {
            text,
            buf: ab.into(),
            blob_part: ab.into(),
            content_type: &ctype,
        },
    );
    set_ready_state(scope, global, xhr, 4);
    clear_timeout_timer(scope, global, bag);
    if !prop_bool(scope, bag, "aborted") && prop_i32(scope, bag, "seq") == Some(expected_seq) {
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
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
    }
});

webidl_cb!(pub(crate) fn cb_xhr_body_then(scope, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(xhr), Some(bag)) = (idx_obj(scope, cfg, 0), idx_obj(scope, cfg, 1)) else {
        return None;
    };
    let ctype = idx_str_lossy(scope, cfg, 2).unwrap_or_default();
    let body_buf = args.get(0);
    let u8_val: Local<v8::Value> = prop_fn(scope, global, "Uint8Array")
        .and_then(|ctor| ctor.new_instance(scope, &[body_buf]))
        .map(Into::into)
        .unwrap_or(body_buf);
    let expected_seq = idx_i32(scope, cfg, 3).unwrap_or(0);
    let cur_seq = prop_i32(scope, bag, "seq").unwrap_or(0);
    if prop_bool(scope, bag, "aborted") || cur_seq != expected_seq {
        return None;
    }
    let xs = lift_slot(scope, global, xhr)?;
    let rtype_cur = prop_str_lossy(scope, xs, "responseType").unwrap_or_default();
    let text = super::xhr_helpers::decode_xhr_response_text(
        scope,
        global,
        u8_val,
        &ctype,
        Some(bag),
        &rtype_cur,
    );
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
    let loaded_bytes = as_obj(u8_val)
        .and_then(|o| get_prop(scope, o, "byteLength"))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let cl_hdr = idx_f64(scope, cfg, 4).unwrap_or(-1.0);
    let status_cur = prop_i32(scope, xs, "status").unwrap_or(0);
    let (total_bytes, length_computable) =
        if cl_hdr > 0.0 && status_cur != 204 && loaded_bytes <= cl_hdr {
            (cl_hdr, true)
        } else {
            (0.0, false)
        };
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
    if !prop_bool(scope, bag, "aborted") && prop_i32(scope, bag, "seq") == Some(expected_seq) {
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
    if prop_bool(scope, bag, "aborted") || prop_i32(scope, bag, "seq") != Some(expected_seq) {
        if let Some(s) = saved_inc {
            crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
        }
        return None;
    }
    super::xhr_helpers::xhr_unregister_stop_hook(scope, global, bag);
    super::xhr_helpers::xhr_unregister_active_for_win(scope, xhr, bag);
    set_prop_bool(scope, bag, "sent", false);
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
    if !prop_bool(scope, bag, "aborted") && prop_i32(scope, bag, "seq") == Some(expected_seq) {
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
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
    }
});

webidl_cb!(pub(crate) fn cb_xhr_resp_catch(scope, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(xhr), Some(bag)) = (idx_obj(scope, cfg, 0), idx_obj(scope, cfg, 1)) else {
        return None;
    };
    let expected_seq = idx_i32(scope, cfg, 2).unwrap_or(0);
    let cur_seq = prop_i32(scope, bag, "seq").unwrap_or(0);
    if cur_seq != expected_seq {
        return None;
    }
    clear_timeout_timer(scope, global, bag);
    super::xhr_helpers::xhr_unregister_stop_hook(scope, global, bag);
    super::xhr_helpers::xhr_unregister_active_for_win(scope, xhr, bag);
    if prop_bool(scope, bag, "aborted") || prop_bool(scope, bag, "stopPending") {
        return None;
    }
    let is_timeout = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .is_some_and(|s| s.contains("XHR_TIMEOUT"));
    if is_timeout {
        set_prop_bool(scope, bag, "timedOut", true);
        set_prop_bool(scope, bag, "aborted", true);
    }
    set_prop_bool(scope, bag, "sent", false);
    super::xhr_helpers::xhr_clear_response_fields(scope, global, xhr, bag);
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
    set_ready_state(scope, global, xhr, 4);
    let ev_kind = if is_timeout { "timeout" } else { "error" };
    super::xhr_helpers::xhr_finish_upload_events(scope, global, xhr, bag, ev_kind);
    fire_xhr_event(scope, global, xhr, ev_kind);
    fire_xhr_event(scope, global, xhr, "loadend");
    if let Some(s) = saved_inc {
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, s);
    }
});

fn is_http_ws_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' ')
}

fn is_http_token_char(c: char) -> bool {
    let u = c as u32;
    if u > 0x7E {
        return false;
    }
    matches!(
        u as u8,
        b'!' | b'#'..=b'\'' | b'*' | b'+' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'^'..=b'z' | b'|' | b'~'
    )
}

fn is_http_quoted_string_token_char(c: char) -> bool {
    let u = c as u32;
    u == 0x09 || (0x20..=0x7E).contains(&u) || (0x80..=0xFF).contains(&u)
}

pub(crate) struct ParsedMime {
    pub(crate) typ: String,
    pub(crate) subtype: String,
    pub(crate) params: Vec<(String, String)>,
}

/// WHATWG MIME Sniffing §4.4: Parse a MIME type string.
pub(crate) fn parse_mime_type(input: &str) -> Option<ParsedMime> {
    let trimmed = input.trim_matches(is_http_ws_char);
    let chars: Vec<char> = trimmed.chars().collect();
    let len = chars.len();
    let mut i = 0usize;

    let type_start = i;
    while i < len && chars[i] != '/' {
        i += 1;
    }
    if i == type_start || i >= len {
        return None;
    }
    let typ: String = chars[type_start..i].iter().collect();
    if !typ.chars().all(is_http_token_char) {
        return None;
    }
    i += 1; // skip '/'

    let sub_start = i;
    while i < len && chars[i] != ';' {
        i += 1;
    }
    let mut sub_end = i;
    while sub_end > sub_start && is_http_ws_char(chars[sub_end - 1]) {
        sub_end -= 1;
    }
    if sub_end == sub_start {
        return None;
    }
    let subtype: String = chars[sub_start..sub_end].iter().collect();
    if !subtype.chars().all(is_http_token_char) {
        return None;
    }

    let mut params: Vec<(String, String)> = Vec::new();
    while i < len {
        // chars[i] == ';'
        i += 1;
        while i < len && is_http_ws_char(chars[i]) {
            i += 1;
        }
        let pname_start = i;
        while i < len && chars[i] != ';' && chars[i] != '=' {
            i += 1;
        }
        let pname: String = chars[pname_start..i]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        if i < len {
            if chars[i] == ';' {
                continue;
            }
            i += 1; // skip '='
        }
        if i >= len {
            break;
        }
        let pval = if chars[i] == '"' {
            i += 1; // skip opening '"'
            let mut v = String::new();
            while i < len {
                let c = chars[i];
                if c == '"' {
                    i += 1;
                    break;
                }
                if c == '\\' {
                    i += 1;
                    if i >= len {
                        v.push('\\');
                        break;
                    }
                    v.push(chars[i]);
                    i += 1;
                } else {
                    v.push(c);
                    i += 1;
                }
            }
            while i < len && chars[i] != ';' {
                i += 1;
            }
            v
        } else {
            let pv_start = i;
            while i < len && chars[i] != ';' {
                i += 1;
            }
            let mut pv_end = i;
            while pv_end > pv_start && is_http_ws_char(chars[pv_end - 1]) {
                pv_end -= 1;
            }
            if pv_end == pv_start {
                continue;
            }
            chars[pv_start..pv_end].iter().collect()
        };

        if !pname.is_empty()
            && pname.chars().all(is_http_token_char)
            && pval.chars().all(is_http_quoted_string_token_char)
            && !params.iter().any(|(k, _)| k == &pname)
        {
            params.push((pname, pval));
        }
    }

    Some(ParsedMime {
        typ: typ.to_ascii_lowercase(),
        subtype: subtype.to_ascii_lowercase(),
        params,
    })
}

/// WHATWG MIME Sniffing §4.5: Serialize a parsed MIME type.
pub(crate) fn serialize_mime_type(m: &ParsedMime) -> String {
    let mut out = format!("{}/{}", m.typ, m.subtype);
    for (k, v) in &m.params {
        out.push(';');
        out.push_str(k);
        out.push('=');
        if v.is_empty() || !v.chars().all(is_http_token_char) {
            out.push('"');
            for c in v.chars() {
                if c == '"' || c == '\\' {
                    out.push('\\');
                }
                out.push(c);
            }
            out.push('"');
        } else {
            out.push_str(v);
        }
    }
    out
}

/// WHATWG XHR §4.7.7: When sending a UTF-8 body (`USVString` / `URLSearchParams` /
/// `Document`) and an author-set `Content-Type` header is a valid MIME type with
/// a `charset` parameter whose value is not ASCII case-insensitively `"UTF-8"`,
/// rewrite that parameter to `"UTF-8"` and re-serialize.
pub(crate) fn rewrite_xhr_content_type_utf8(raw: &str) -> String {
    let Some(mut parsed) = parse_mime_type(raw) else {
        return raw.to_string();
    };
    let Some((_, cs_val)) = parsed.params.iter_mut().find(|(k, _)| k == "charset") else {
        return raw.to_string();
    };
    if cs_val.eq_ignore_ascii_case("utf-8") {
        return raw.to_string();
    }
    *cs_val = "UTF-8".to_string();
    serialize_mime_type(&parsed)
}

/// WHATWG XHR §4.5.3: Parse `overrideMimeType(raw)` via MIME Sniffing §4.4.
/// Returns `(serialized_mime, raw_charset_param_if_present)`.
/// Invalid MIME types map to `("application/octet-stream", "")`.
pub(crate) fn parse_override_mime_spec(raw: &str) -> (String, String) {
    let Some(parsed) = parse_mime_type(raw) else {
        return ("application/octet-stream".to_string(), String::new());
    };
    let cs = parsed
        .params
        .iter()
        .find(|(k, _)| k == "charset")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    (serialize_mime_type(&parsed), cs)
}

/// WHATWG XHR §4.7.4: Effective Blob MIME type (falling back to `"text/xml"`
/// when neither `overrideMimeType` nor a valid `Content-Type` header is present).
pub(crate) fn resolve_xhr_blob_mime(override_mime: Option<&str>, content_type: &str) -> String {
    if let Some(om) = override_mime.map(str::trim).filter(|s| !s.is_empty()) {
        return om.to_string();
    }
    if let Some(parsed) = parse_mime_type(content_type) {
        return serialize_mime_type(&parsed);
    }
    "text/xml".to_string()
}

/// Split a header value on `,` outside double-quoted strings per Fetch
/// `get, decode, and split`.
fn split_header_value_quote_aware(val: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in val.chars() {
        if in_quotes {
            if escaped {
                cur.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            items.push(cur.trim_matches(is_http_ws_char).to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    items.push(cur.trim_matches(is_http_ws_char).to_string());
    items
}

/// WHATWG Fetch §2.2.2 forbidden request-header check for `XMLHttpRequest.setRequestHeader`.
pub(crate) fn is_forbidden_xhr_request_header(name: &str, value: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if low.starts_with("proxy-") || low.starts_with("sec-") {
        return true;
    }
    if matches!(
        low.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) {
        return true;
    }
    if matches!(
        low.as_str(),
        "x-http-method" | "x-http-method-override" | "x-method-override"
    ) {
        for tok in split_header_value_quote_aware(value) {
            if tok.eq_ignore_ascii_case("CONNECT")
                || tok.eq_ignore_ascii_case("TRACE")
                || tok.eq_ignore_ascii_case("TRACK")
            {
                return true;
            }
        }
    }
    false
}

/// Patch WebIDL constructor/prototype shapes for XHR, FormData, Fetch `Request`,
/// and `WebSocket` (run before `apply_ctor_ladders` so subclass reparenting picks
/// up wrapped `XMLHttpRequestEventTarget`).
pub(crate) fn patch_xhr_and_formdata_idl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();

    // 1. XMLHttpRequest & XMLHttpRequestUpload -> XMLHttpRequestEventTarget constructor chain.
    if let Some(et_ctor) = prop_obj(scope, global, "XMLHttpRequestEventTarget") {
        for sub in ["XMLHttpRequest", "XMLHttpRequestUpload"] {
            if let Some(sub_ctor) = prop_obj(scope, global, sub) {
                v8::tc_scope!(let tc, scope);
                let _ = sub_ctor.set_prototype(tc, et_ctor.into());
            }
        }
    }

    // 2. WebSocket -> EventTarget constructor chain.
    if let (Some(ws_ctor), Some(ev_ctor)) = (
        prop_obj(scope, global, "WebSocket"),
        prop_obj(scope, global, "EventTarget"),
    ) {
        v8::tc_scope!(let tc, scope);
        let _ = ws_ctor.set_prototype(tc, ev_ctor.into());
    }

    // 3. Request -> Function.prototype constructor chain + Request.length === 1.
    if let Some(req_ctor) = prop_obj(scope, global, "Request") {
        if let Some(fn_proto) =
            prop_obj(scope, global, "Function").and_then(|f| get_prop(scope, f, "prototype"))
        {
            v8::tc_scope!(let tc, scope);
            let _ = req_ctor.set_prototype(tc, fn_proto);
        }
    }

    // 4. FormData: length=0, non-writable prototype, [Symbol.iterator] === entries, append/set length=2.
    if let Some(fd_ctor) = prop_obj(scope, global, "FormData") {
        let len_k = v8_str(scope, "length");
        let len_d = v8::Object::new(scope);
        set_prop_i32(scope, len_d, "value", 0);
        set_prop(scope, len_d, "writable", fv);
        set_prop(scope, len_d, "enumerable", fv);
        set_prop(scope, len_d, "configurable", tv);
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(
                tc,
                oc,
                "defineProperty",
                &[fd_ctor.into(), len_k.into(), len_d.into()],
            );
        }
        if let Some(fd_proto) = prop_obj(scope, fd_ctor, "prototype") {
            let pk = v8_str(scope, "prototype");
            let pd = v8::Object::new(scope);
            set_prop(scope, pd, "value", fd_proto.into());
            set_prop(scope, pd, "writable", fv);
            set_prop(scope, pd, "enumerable", fv);
            set_prop(scope, pd, "configurable", fv);
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(
                    tc,
                    oc,
                    "defineProperty",
                    &[fd_ctor.into(), pk.into(), pd.into()],
                );
            }
            if let Some(entries_fn) =
                get_prop(scope, fd_proto, "entries").filter(|v| v.is_function())
            {
                let sym = v8::Symbol::get_iterator(scope);
                let id = v8::Object::new(scope);
                set_prop(scope, id, "value", entries_fn);
                set_prop(scope, id, "writable", tv);
                set_prop(scope, id, "enumerable", fv);
                set_prop(scope, id, "configurable", tv);
                v8::tc_scope!(let tc, scope);
                let _ = call_method(
                    tc,
                    oc,
                    "defineProperty",
                    &[fd_proto.into(), sym.into(), id.into()],
                );
            }
            for mname in ["append", "set"] {
                if let Some(mf) = prop_obj(scope, fd_proto, mname) {
                    let md = v8::Object::new(scope);
                    set_prop_i32(scope, md, "value", 2);
                    set_prop(scope, md, "writable", fv);
                    set_prop(scope, md, "enumerable", fv);
                    set_prop(scope, md, "configurable", tv);
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(
                        tc,
                        oc,
                        "defineProperty",
                        &[mf.into(), len_k.into(), md.into()],
                    );
                }
            }
        }
    }
}
