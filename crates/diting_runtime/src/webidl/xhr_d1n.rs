//! Phase D1n-3a: Native `XMLHttpRequestEventTarget`, `XMLHttpRequest`, and
//! `__ditingSignerGateHold` (`xhr.js`).
//!
//! All internal XHR fields (`method`, `url`, `async`, `headers`, `responseHeaders`,
//! `timeoutTimer`, `timedOut`, `aborted`, `overrideMime`) live in a WeakMap slot so
//! instances expose zero internal own keys, while public lifted attributes ride
//! `__diting_liftSlot(this)` and prototype accessors.

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{build_sub_iface, seal_iface};
use super::xhr_gate_d1n::{
    abort_xhr_controller, apply_local_xhr, attach_xhr_worker_opts, cb_signer_gate_hold,
    cb_xhr_local_apply, has_xs_header, send_sync_xhr, signer_gate_hold,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

const XHR_CONSTS: [(&str, i32); 5] = [
    ("UNSENT", 0),
    ("OPENED", 1),
    ("HEADERS_RECEIVED", 2),
    ("LOADING", 3),
    ("DONE", 4),
];

pub(crate) fn xhr_external_refs() -> [RawCb; 8] {
    [
        cb_xhret_ctor,
        cb_xhr_ctor,
        cb_xhr_method,
        cb_xhr_timeout_timer,
        cb_xhr_resp_then,
        cb_xhr_body_then,
        cb_xhr_resp_catch,
        cb_xhr_hdr_foreach,
    ]
}

pub(super) fn read_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let v = read_patch_slot(scope, slot_val)?;
    Local::<v8::Object>::try_from(v).ok()
}

fn read_op_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    data: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Object>, i32)> {
    let pair = read_patch_slot(scope, data).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let wm_slot = pair.get_index(scope, 0)?;
    let op = pair.get_index(scope, 1)?.int32_value(scope)?;
    let wm = read_wm(scope, global, wm_slot)?;
    Some((wm, op))
}

fn mk_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: Local<'_, v8::Value>,
    op: i32,
) -> Local<'s, v8::Value> {
    let a = v8::Array::new(scope, 2);
    a.set_index(scope, 0, slot);
    let ov = v8::Integer::new(scope, op);
    a.set_index(scope, 1, ov.into());
    alloc_patch_slot(scope, global, a.into())
}

pub(super) fn lift_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_global(scope, global, "__diting_liftSlot", &[obj.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn xhr_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    wm_get(scope, wm, xhr.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn throw_dom_exception(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(err) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            scope.throw_exception(err.into());
            return;
        }
    }
    let s = v8_str(scope, msg);
    let e = v8::Exception::error(scope, s);
    scope.throw_exception(e);
}

pub(super) fn date_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn perf_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn fire_xhr_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    ev_type: &str,
) {
    let ctor_name = if ev_type == "readystatechange" {
        "Event"
    } else {
        "ProgressEvent"
    };
    if let Some(ctor) =
        get_prop(scope, global, ctor_name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8_str(scope, ev_type);
        if let Some(ev) = ctor.new_instance(scope, &[tv.into()]) {
            let _ = call_method(scope, xhr, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(super) fn fire_xhr_progress_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    ev_type: &str,
    loaded: f64,
    total: f64,
    length_computable: bool,
) {
    if let Some(ctor) = get_prop(scope, global, "ProgressEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8_str(scope, ev_type);
        let init = v8::Object::new(scope);
        let lv = v8::Number::new(scope, loaded);
        let totv = v8::Number::new(scope, total);
        let lcv = v8::Boolean::new(scope, length_computable);
        set_prop(scope, init, "loaded", lv.into());
        set_prop(scope, init, "total", totv.into());
        set_prop(scope, init, "lengthComputable", lcv.into());
        if let Some(ev) = ctor.new_instance(scope, &[tv.into(), init.into()]) {
            let _ = call_method(scope, xhr, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(super) fn set_ready_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    state: i32,
) {
    if let Some(xs) = lift_slot(scope, global, xhr) {
        let sv = v8::Integer::new(scope, state);
        set_prop(scope, xs, "readyState", sv.into());
    }
    fire_xhr_event(scope, global, xhr, "readystatechange");
}

fn clear_timeout_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    if let Some(tid) = get_prop(scope, bag, "timeoutTimer").filter(|v| v.boolean_value(scope)) {
        let _ = call_global(scope, global, "clearTimeout", &[tid]);
        let null_v: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, bag, "timeoutTimer", null_v);
    }
}

fn extract_charset(ct: &str) -> String {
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

pub(super) fn header_ci(
    scope: &mut v8::PinScope<'_, '_>,
    hdrs: Local<'_, v8::Object>,
    want_lower: &str,
) -> Option<String> {
    let keys = hdrs.get_own_property_names(scope, Default::default())?;
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        if ks.to_ascii_lowercase() == want_lower {
            if let Some(v) = hdrs.get(scope, k) {
                if !v.is_null_or_undefined() {
                    return Some(v.to_rust_string_lossy(scope));
                }
            }
        }
    }
    None
}

pub(super) fn decode_body_with_charset<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bytes: Local<'_, v8::Value>,
    content_type: &str,
) -> Local<'s, v8::String> {
    let label = extract_charset(content_type);
    let is_utf8 = label.is_empty()
        || label.eq_ignore_ascii_case("utf-8")
        || label.eq_ignore_ascii_case("utf8");
    let td_ctor = get_prop(scope, global, "TextDecoder")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let Some(ctor) = td_ctor {
        if !is_utf8 {
            let decoded = {
                v8::tc_scope!(let tc, scope);
                let lv = v8_str(tc, &label);
                ctor.new_instance(tc, &[lv.into()])
                    .and_then(|td| call_method(tc, td, "decode", &[bytes]))
                    .and_then(|v| Local::<v8::String>::try_from(v).ok())
            };
            if let Some(s) = decoded {
                return s;
            }
        }
        if let Some(s) = ctor
            .new_instance(scope, &[])
            .and_then(|td| call_method(scope, td, "decode", &[bytes]))
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
        {
            return s;
        }
    }
    v8_str(scope, "")
}

pub(super) fn set_xhr_response_value(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    xs: Local<'_, v8::Object>,
    text: Local<'_, v8::String>,
    buf: Local<'_, v8::Value>,
    blob_part: Local<'_, v8::Value>,
) {
    let rtype = get_prop(scope, xhr, "responseType")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match rtype.as_str() {
        "json" => {
            let parsed = {
                v8::tc_scope!(let tc, scope);
                v8::json::parse(tc, text)
            };
            let val: Local<v8::Value> = parsed.unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, xs, "response", val);
        }
        "arraybuffer" => {
            set_prop(scope, xs, "response", buf);
        }
        "blob" => {
            let blob = get_prop(scope, global, "Blob")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|ctor| {
                    let arr = v8::Array::new(scope, 1);
                    arr.set_index(scope, 0, blob_part);
                    ctor.new_instance(scope, &[arr.into()])
                });
            if let Some(b) = blob {
                set_prop(scope, xs, "response", b.into());
            } else {
                set_prop(scope, xs, "response", text.into());
            }
        }
        _ => {
            set_prop(scope, xs, "response", text.into());
        }
    }
}

pub(super) fn xhr_query_in_doc_charset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> String {
    let enc = call_global(scope, global, "_docEncoding", &[])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "UTF-8".to_string());
    if enc == "UTF-8" {
        return url.to_string();
    }
    let Some(qpos) = url.find('?') else {
        return url.to_string();
    };
    let prefix = &url[..qpos];
    if prefix.contains('#') {
        return url.to_string();
    }
    let after_q = &url[qpos + 1..];
    let (query, hash) = match after_q.find('#') {
        Some(h) => (&after_q[..h], &after_q[h..]),
        None => (after_q, ""),
    };
    if query.is_ascii() {
        return url.to_string();
    }
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return url.to_string();
    };
    let mut out = String::with_capacity(url.len() + 16);
    out.push_str(prefix);
    out.push('?');
    let mut chars = query.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch.is_ascii() {
            out.push(ch);
            continue;
        }
        let mut end = start + ch.len_utf8();
        while let Some(&(idx, c2)) = chars.peek() {
            if c2.is_ascii() {
                break;
            }
            end = idx + c2.len_utf8();
            chars.next();
        }
        let run = &query[start..end];
        let encoded = {
            v8::tc_scope!(let tc, scope);
            let rv = v8_str(tc, run);
            let ev = v8_str(tc, &enc);
            let tv = v8::Boolean::new(tc, true);
            call_method(
                tc,
                ops,
                "op_url_encode_query",
                &[rv.into(), ev.into(), tv.into()],
            )
            .filter(|_| !tc.has_caught())
            .map(|v| v.to_rust_string_lossy(tc))
        };
        let Some(enc_run) = encoded else {
            return url.to_string();
        };
        out.push_str(&enc_run);
    }
    out.push_str(hash);
    out
}

unsafe extern "C" fn cb_xhr_timeout_timer(info: *const FunctionCallbackInfo) {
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
    set_prop(scope, bag, "timedOut", t.into());
    set_prop(scope, bag, "aborted", t.into());
    let z = v8::Integer::new(scope, 0);
    let emp = v8_str(scope, "");
    let eh = v8::Object::new(scope);
    set_prop(scope, xs, "status", z.into());
    set_prop(scope, xs, "statusText", emp.into());
    set_prop(scope, bag, "responseHeaders", eh.into());
    set_prop(scope, xs, "responseText", emp.into());
    set_prop(scope, xs, "response", emp.into());
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
    set_ready_state(scope, global, xhr, 4);
    fire_xhr_event(scope, global, xhr, "timeout");
    fire_xhr_event(scope, global, xhr, "loadend");
    if let Some(s) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}

unsafe extern "C" fn cb_xhr_hdr_foreach(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_xhr_resp_then(info: *const FunctionCallbackInfo) {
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
        .filter(|v| v.boolean_value(scope))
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
    }
    {
        let saved_inc = get_prop(scope, bag, "incumbentWin")
            .filter(|v| v.is_object() && !v.is_null())
            .map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
        set_ready_state(scope, global, xhr, 2);
        if let Some(s) = saved_inc {
            super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
        }
    }

    let Some(ab_p) = call_method(scope, resp, "arrayBuffer", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let bcfg = v8::Array::new(scope, 4);
    bcfg.set_index(scope, 0, xhr.into());
    bcfg.set_index(scope, 1, bag.into());
    let ctv = v8_str(scope, &ctype);
    bcfg.set_index(scope, 2, ctv.into());
    let seq_v = v8::Integer::new(scope, expected_seq);
    bcfg.set_index(scope, 3, seq_v.into());
    if let Some(on_body) = make_native_fn(scope, cb_xhr_body_then, "", 1, Some(bcfg.into())) {
        if let Some(chained) = call_method(scope, ab_p, "then", &[on_body.into()]) {
            rv.set(chained);
        }
    }
}

unsafe extern "C" fn cb_xhr_body_then(info: *const FunctionCallbackInfo) {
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
    let text = decode_body_with_charset(scope, global, u8_val, &ctype);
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
    set_prop(scope, xs, "responseText", text.into());
    set_ready_state(scope, global, xhr, 3);
    fire_xhr_event(scope, global, xhr, "progress");
    set_xhr_response_value(scope, global, xhr, xs, text, body_buf, body_buf);
    set_ready_state(scope, global, xhr, 4);
    clear_timeout_timer(scope, global, bag);
    fire_xhr_event(scope, global, xhr, "load");
    fire_xhr_event(scope, global, xhr, "loadend");
    if let Some(s) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}

unsafe extern "C" fn cb_xhr_resp_catch(info: *const FunctionCallbackInfo) {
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
    if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    if let Some(xs) = lift_slot(scope, global, xhr) {
        let z = v8::Integer::new(scope, 0);
        set_prop(scope, xs, "status", z.into());
    }
    let saved_inc = get_prop(scope, bag, "incumbentWin")
        .filter(|v| v.is_object() && !v.is_null())
        .map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
    set_ready_state(scope, global, xhr, 4);
    fire_xhr_event(scope, global, xhr, "error");
    fire_xhr_event(scope, global, xhr, "loadend");
    if let Some(s) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}

unsafe extern "C" fn cb_xhret_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let _ = scope;
}

unsafe extern "C" fn cb_xhr_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_wm(scope, global, args.data()) else {
        return;
    };
    let this = args.this();
    let Some(xs) = lift_slot(scope, global, this) else {
        return;
    };
    let z = v8::Integer::new(scope, 0);
    let emp = v8_str(scope, "");
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let f = v8::Boolean::new(scope, false);
    let t = v8::Boolean::new(scope, true);

    set_prop(scope, xs, "readyState", z.into());
    set_prop(scope, xs, "status", z.into());
    set_prop(scope, xs, "statusText", emp.into());
    set_prop(scope, xs, "responseText", emp.into());
    set_prop(scope, xs, "responseXML", null_v);
    set_prop(scope, xs, "responseURL", emp.into());
    set_prop(scope, xs, "response", emp.into());

    set_prop(scope, xs, "responseType", emp.into());
    set_prop(scope, xs, "timeout", z.into());
    set_prop(scope, this, "withCredentials", f.into());

    if let (Some(u_proto), Some(oc)) = (
        get_prop(scope, global, "XMLHttpRequestUpload")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if let Some(u) = call_method(scope, oc, "create", &[u_proto]) {
            set_prop(scope, xs, "upload", u);
        }
    }

    let bag = v8::Object::new(scope);
    let gm = v8_str(scope, "GET");
    set_prop(scope, bag, "method", gm.into());
    set_prop(scope, bag, "url", emp.into());
    set_prop(scope, bag, "async", t.into());
    let h1 = v8::Object::new(scope);
    let h2 = v8::Object::new(scope);
    set_prop(scope, bag, "headers", h1.into());
    set_prop(scope, bag, "responseHeaders", h2.into());
    set_prop(scope, bag, "timeoutTimer", null_v);
    set_prop(scope, bag, "timedOut", f.into());
    set_prop(scope, bag, "aborted", f.into());
    set_prop(scope, bag, "seq", z.into());
    let inc_v: Local<v8::Value> = super::iframe_nav_d1n::active_incumbent_window(scope, global)
        .map(Into::into)
        .unwrap_or(null_v);
    set_prop(scope, bag, "incumbentWin", inc_v);
    wm_set(scope, wm, this.into(), bag.into());

    for on_k in [
        "onreadystatechange",
        "onload",
        "onerror",
        "onabort",
        "onprogress",
        "ontimeout",
        "onloadstart",
        "onloadend",
    ] {
        set_prop(scope, this, on_k, null_v);
    }
}

unsafe extern "C" fn cb_xhr_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((wm, op)) = read_op_wm(scope, global, args.data()) else {
        return;
    };
    let this = args.this();
    let Some(bag) = xhr_bag(scope, wm, this) else {
        return;
    };
    match op {
        0 => {
            // open(method, url, async_)
            if args.length() < 2 {
                super::convert::throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'open' on 'XMLHttpRequest': 2 arguments required, but only {} present.",
                        args.length()
                    ),
                );
                return;
            }
            let Some(m_js) = args.get(0).to_string(scope) else {
                return;
            };
            let m_raw = m_js.to_rust_string_lossy(scope);
            if !super::headers_api::is_http_token(&m_raw) {
                throw_dom_exception(
                    scope,
                    global,
                    &format!("Failed to execute 'open' on 'XMLHttpRequest': '{m_raw}' is not a valid HTTP method."),
                    "SyntaxError",
                );
                return;
            }
            let up = m_raw.to_ascii_uppercase();
            if matches!(up.as_str(), "CONNECT" | "TRACE" | "TRACK") {
                throw_dom_exception(
                    scope,
                    global,
                    &format!("Failed to execute 'open' on 'XMLHttpRequest': '{m_raw}' HTTP method is insecure."),
                    "SecurityError",
                );
                return;
            }
            let norm = if matches!(
                up.as_str(),
                "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT"
            ) {
                up
            } else {
                m_raw
            };
            let Some(u_js) = args.get(1).to_string(scope) else {
                return;
            };
            let url_s = u_js.to_rust_string_lossy(scope);
            let is_async = if args.get(2).is_undefined() {
                true
            } else {
                args.get(2).boolean_value(scope)
            };
            let is_worker_xhr = get_prop(scope, this, "__diting_worker_wid")
                .is_some_and(|v| v.is_string() && v.boolean_value(scope));
            if !is_async
                && !is_worker_xhr
                && get_prop(scope, global, "document").is_some_and(|v| !v.is_null_or_undefined())
            {
                let rtype = lift_slot(scope, global, this)
                    .and_then(|xs| get_prop(scope, xs, "responseType"))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if !rtype.is_empty() {
                    throw_dom_exception(
                        scope,
                        global,
                        "Failed to execute 'open' on 'XMLHttpRequest': Synchronous requests from a document must not set a response type.",
                        "InvalidAccessError",
                    );
                    return;
                }
                let timeout = lift_slot(scope, global, this)
                    .and_then(|xs| get_prop(scope, xs, "timeout"))
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                if timeout != 0.0 {
                    throw_dom_exception(
                        scope,
                        global,
                        "Failed to execute 'open' on 'XMLHttpRequest': Synchronous requests must not set a timeout.",
                        "InvalidAccessError",
                    );
                    return;
                }
            }
            let prev_rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let next_seq = get_prop(scope, bag, "seq")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                .wrapping_add(1);
            let sv = v8::Integer::new(scope, next_seq);
            set_prop(scope, bag, "seq", sv.into());
            clear_timeout_timer(scope, global, bag);
            let mv = v8_str(scope, &norm);
            set_prop(scope, bag, "method", mv.into());
            let enc_url = xhr_query_in_doc_charset(scope, global, &url_s);
            let uv = v8_str(scope, &enc_url);
            set_prop(scope, bag, "url", uv.into());
            let av = v8::Boolean::new(scope, is_async);
            set_prop(scope, bag, "async", av.into());
            let h1 = v8::Object::new(scope);
            let h2 = v8::Object::new(scope);
            let f = v8::Boolean::new(scope, false);
            set_prop(scope, bag, "headers", h1.into());
            set_prop(scope, bag, "responseHeaders", h2.into());
            set_prop(scope, bag, "aborted", f.into());
            set_prop(scope, bag, "sent", f.into());
            if let Some(inc) = super::iframe_nav_d1n::active_incumbent_window(scope, global) {
                set_prop(scope, bag, "incumbentWin", inc.into());
            }
            if let Some(xs) = lift_slot(scope, global, this) {
                let z = v8::Integer::new(scope, 0);
                let emp = v8_str(scope, "");
                let null_v: Local<v8::Value> = v8::null(scope).into();
                set_prop(scope, xs, "status", z.into());
                set_prop(scope, xs, "statusText", emp.into());
                set_prop(scope, xs, "responseText", emp.into());
                set_prop(scope, xs, "responseURL", emp.into());
                set_prop(scope, xs, "responseXML", null_v);
                set_prop(scope, xs, "response", emp.into());
            }
            if prev_rs != 1 {
                set_ready_state(scope, global, this, 1);
            }
        }
        1 => {
            // setRequestHeader(name, value)
            if args.length() < 2 {
                super::convert::throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': 2 arguments required, but only {} present.",
                        args.length()
                    ),
                );
                return;
            }
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let sent = get_prop(scope, bag, "sent").is_some_and(|v| v.boolean_value(scope));
            if rs != 1 || sent {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': The object's state must be OPENED.",
                    "InvalidStateError",
                );
                return;
            }
            let Some(k_js) = args.get(0).to_string(scope) else {
                return;
            };
            let Some(v_js) = args.get(1).to_string(scope) else {
                return;
            };
            let ks = k_js.to_rust_string_lossy(scope);
            let vs_raw = v_js.to_rust_string_lossy(scope);
            let vs = super::headers_api::normalize_header_value(&vs_raw);
            if !super::headers_api::is_http_token(&ks)
                || ks.chars().any(|c| (c as u32) > 255)
                || vs
                    .chars()
                    .any(|c| (c as u32) > 255 || matches!(c, '\0' | '\r' | '\n'))
            {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': Invalid header name or value.",
                    "SyntaxError",
                );
                return;
            }
            if let Some(hdrs) =
                get_prop(scope, bag, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let mut existing_key: Option<Local<v8::Value>> = None;
                let mut existing_val = String::new();
                if let Some(keys) = hdrs.get_own_property_names(scope, Default::default()) {
                    for i in 0..keys.length() {
                        if let Some(k) = keys.get_index(scope, i) {
                            if k.to_rust_string_lossy(scope).eq_ignore_ascii_case(&ks) {
                                existing_val = hdrs
                                    .get(scope, k)
                                    .map(|v| v.to_rust_string_lossy(scope))
                                    .unwrap_or_default();
                                existing_key = Some(k);
                                break;
                            }
                        }
                    }
                }
                if let Some(ek) = existing_key {
                    let combined = format!("{existing_val}, {vs}");
                    let vv = v8_str(scope, &combined);
                    let _ = hdrs.set(scope, ek, vv.into());
                } else {
                    let kv = v8_str(scope, &ks);
                    let vv = v8_str(scope, vs);
                    let _ = hdrs.set(scope, kv.into(), vv.into());
                }
            }
        }
        2 => {
            // getResponseHeader(name)
            let want = args.get(0).to_rust_string_lossy(scope).to_ascii_lowercase();
            if let Some(rh) = get_prop(scope, bag, "responseHeaders")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(val) = header_ci(scope, rh, &want) {
                    rv.set(v8_str(scope, &val).into());
                    return;
                }
            }
            rv.set(v8::null(scope).into());
        }
        3 => {
            // getAllResponseHeaders()
            let mut lines: Vec<String> = Vec::new();
            if let Some(rh) = get_prop(scope, bag, "responseHeaders")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(keys) = rh.get_own_property_names(scope, Default::default()) {
                    for i in 0..keys.length() {
                        if let Some(k) = keys.get_index(scope, i) {
                            let ks = k.to_rust_string_lossy(scope);
                            let vs = rh
                                .get(scope, k)
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            lines.push(format!("{ks}: {vs}"));
                        }
                    }
                }
            }
            rv.set(v8_str(scope, &lines.join("\r\n")).into());
        }
        4 => {
            // overrideMimeType(mime)
            set_prop(scope, bag, "overrideMime", args.get(0));
        }
        5 => {
            // send(body)
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let sent = get_prop(scope, bag, "sent").is_some_and(|v| v.boolean_value(scope));
            if rs != 1 || sent {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to execute 'send' on 'XMLHttpRequest': The object's state must be OPENED.",
                    "InvalidStateError",
                );
                return;
            }
            if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope)) {
                return;
            }
            let t_sent = v8::Boolean::new(scope, true);
            set_prop(scope, bag, "sent", t_sent.into());
            let Some(xs) = lift_slot(scope, global, this) else {
                return;
            };
            let Some(url_v) = get_prop(scope, bag, "url").filter(|v| v.is_string()) else {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to execute 'send' on 'XMLHttpRequest': The object may not be sent yet.",
                    "InvalidStateError",
                );
                return;
            };
            let bag_inc = get_prop(scope, bag, "incumbentWin")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or_else(|| super::iframe_nav_d1n::active_incumbent_window(scope, global));
            let mut url = url_v.to_rust_string_lossy(scope);
            if !url.starts_with("data:") && !url.starts_with("blob:") {
                let base_s = super::iframe_nav_d1n::window_base_url(scope, global, bag_inc);
                v8::tc_scope!(let tc, scope);
                if let Some(uc) = get_prop(tc, global, "URL")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let uv = v8_str(tc, &url);
                    let bv = v8_str(tc, &base_s);
                    if let Some(u) = uc.new_instance(tc, &[uv.into(), bv.into()]) {
                        if let Some(href) = get_prop(tc, u, "href") {
                            url = href.to_rust_string_lossy(tc);
                        }
                    }
                }
            }

            let body = args.get(0);
            let is_async = get_prop(scope, bag, "async").is_some_and(|v| v.boolean_value(scope));
            // CSP3 `connect-src` gate for local `data:`/`blob:` and synchronous XHR
            // (async `http(s)` XHR delegates to `__ditingFetchShim`, which runs the same check).
            let csp_blocked = get_prop(scope, global, "_OPS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ops| {
                    let kv = v8_str(scope, "connect");
                    let uv = v8_str(scope, &url);
                    let ev = v8_str(scope, "");
                    call_method(
                        scope,
                        ops,
                        "op_csp_allows_url",
                        &[kv.into(), uv.into(), ev.into()],
                    )
                })
                .is_some_and(|v| !v.boolean_value(scope));
            let cur_seq = get_prop(scope, bag, "seq")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let seq_v = v8::Integer::new(scope, cur_seq);
            if csp_blocked {
                if is_async {
                    fire_xhr_event(scope, global, this, "loadstart");
                    let ccfg = v8::Array::new(scope, 3);
                    ccfg.set_index(scope, 0, this.into());
                    ccfg.set_index(scope, 1, bag.into());
                    ccfg.set_index(scope, 2, seq_v.into());
                    if let Some(on_catch) =
                        make_native_fn(scope, cb_xhr_resp_catch, "", 0, Some(ccfg.into()))
                    {
                        let z = v8::Integer::new(scope, 0);
                        let _ =
                            call_global(scope, global, "setTimeout", &[on_catch.into(), z.into()]);
                    }
                } else {
                    let z = v8::Integer::new(scope, 0);
                    set_prop(scope, xs, "status", z.into());
                    set_ready_state(scope, global, this, 4);
                    fire_xhr_event(scope, global, this, "error");
                    fire_xhr_event(scope, global, this, "loadend");
                    throw_dom_exception(
                        scope,
                        global,
                        "Failed to execute 'send' on 'XMLHttpRequest': Refused to connect because it violates Content Security Policy.",
                        "NetworkError",
                    );
                }
                return;
            }
            if url.starts_with("data:") || url.starts_with("blob:") {
                let rt_t0 = perf_now(scope, global);
                if is_async {
                    let cfg = v8::Array::new(scope, 5);
                    cfg.set_index(scope, 0, this.into());
                    cfg.set_index(scope, 1, bag.into());
                    let uv = v8_str(scope, &url);
                    cfg.set_index(scope, 2, uv.into());
                    let t0v = v8::Number::new(scope, rt_t0);
                    cfg.set_index(scope, 3, t0v.into());
                    cfg.set_index(scope, 4, seq_v.into());
                    if let Some(cb) =
                        make_native_fn(scope, cb_xhr_local_apply, "", 0, Some(cfg.into()))
                    {
                        let z = v8::Integer::new(scope, 0);
                        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                    }
                } else {
                    apply_local_xhr(scope, global, this, bag, &url, rt_t0);
                }
                return;
            }

            if !is_async {
                send_sync_xhr(scope, global, this, bag, xs, &url, body);
                return;
            }

            fire_xhr_event(scope, global, this, "loadstart");

            let timeout = get_prop(scope, this, "timeout")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            if timeout > 0.0 {
                let tcfg = v8::Array::new(scope, 3);
                tcfg.set_index(scope, 0, this.into());
                tcfg.set_index(scope, 1, bag.into());
                tcfg.set_index(scope, 2, seq_v.into());
                if let Some(cb) =
                    make_native_fn(scope, cb_xhr_timeout_timer, "", 0, Some(tcfg.into()))
                {
                    let tv = v8::Number::new(scope, timeout);
                    if let Some(tid) =
                        call_global(scope, global, "setTimeout", &[cb.into(), tv.into()])
                    {
                        set_prop(scope, bag, "timeoutTimer", tid);
                    }
                }
            }

            let hint = v8_str(scope, "xmlhttprequest");
            set_prop(scope, global, "_initiatorHint", hint.into());
            let uv = v8_str(scope, &url);
            let sg = get_prop(scope, global, "__ditingSignerGate")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let mut gated = false;
            if let Some(sg_obj) = sg {
                if let Some(re) = get_prop(scope, sg_obj, "re")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    gated = {
                        v8::tc_scope!(let tc, scope);
                        call_method(tc, re, "test", &[uv.into()])
                            .map(|v| v.boolean_value(tc))
                            .unwrap_or(false)
                    };
                    if !gated {
                        if let Some(hdrs) = get_prop(scope, bag, "headers")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if has_xs_header(scope, hdrs) {
                                let prev = get_prop(scope, sg_obj, "signed")
                                    .and_then(|v| v.number_value(scope))
                                    .unwrap_or(0.0);
                                let nv = v8::Number::new(scope, prev + 1.0);
                                set_prop(scope, sg_obj, "signed", nv.into());
                            }
                        }
                    }
                }
            }

            let delegated = if gated {
                sg.and_then(|sg_obj| {
                    signer_gate_hold(scope, global, wm, this, uv.into(), body, sg_obj)
                })
            } else {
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
                    v8::undefined(scope).into()
                };
                set_prop(scope, opts, "body", body_opt);
                let cors = v8_str(scope, "cors");
                set_prop(scope, opts, "mode", cors.into());
                let creds = if get_prop(scope, this, "withCredentials")
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    "include"
                } else {
                    "same-origin"
                };
                let cv = v8_str(scope, creds);
                set_prop(scope, opts, "credentials", cv.into());
                attach_xhr_worker_opts(scope, global, this, bag, opts);
                let saved_inc = bag_inc.map(|inc| {
                    super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc.into())
                });
                let res = call_global(
                    scope,
                    global,
                    "__ditingFetchShim",
                    &[uv.into(), opts.into()],
                );
                if let Some(s) = saved_inc {
                    super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
                }
                res
            };
            let null_v: Local<v8::Value> = v8::null(scope).into();
            set_prop(scope, global, "_initiatorHint", null_v);

            if let Some(del_obj) = delegated.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
                let rcfg = v8::Array::new(scope, 4);
                rcfg.set_index(scope, 0, this.into());
                rcfg.set_index(scope, 1, bag.into());
                rcfg.set_index(scope, 2, uv.into());
                rcfg.set_index(scope, 3, seq_v.into());
                let ccfg = v8::Array::new(scope, 3);
                ccfg.set_index(scope, 0, this.into());
                ccfg.set_index(scope, 1, bag.into());
                ccfg.set_index(scope, 2, seq_v.into());
                if let (Some(on_then), Some(on_catch)) = (
                    make_native_fn(scope, cb_xhr_resp_then, "", 1, Some(rcfg.into())),
                    make_native_fn(scope, cb_xhr_resp_catch, "", 1, Some(ccfg.into())),
                ) {
                    if let Some(p2) = call_method(scope, del_obj, "then", &[on_then.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, p2, "catch", &[on_catch.into()]);
                    }
                }
            }
        }
        6 => {
            // abort()
            let t = v8::Boolean::new(scope, true);
            let f = v8::Boolean::new(scope, false);
            let was_sent = get_prop(scope, bag, "sent").is_some_and(|v| v.boolean_value(scope));
            set_prop(scope, bag, "aborted", t.into());
            set_prop(scope, bag, "sent", f.into());
            clear_timeout_timer(scope, global, bag);
            abort_xhr_controller(scope, bag);
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if (rs == 1 && was_sent) || rs == 2 || rs == 3 {
                set_ready_state(scope, global, this, 4);
                fire_xhr_event(scope, global, this, "abort");
                fire_xhr_event(scope, global, this, "loadend");
            }
            if let Some(xs) = lift_slot(scope, global, this) {
                let z = v8::Integer::new(scope, 0);
                set_prop(scope, xs, "readyState", z.into());
            }
        }
        7 => {
            // get _url
            if let Some(u) = get_prop(scope, bag, "url") {
                rv.set(u);
            }
        }
        8 => {
            // set _url
            set_prop(scope, bag, "url", args.get(0));
        }
        9 => {
            // get responseType
            let v = lift_slot(scope, global, this)
                .and_then(|xs| get_prop(scope, xs, "responseType"))
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        10 => {
            // set responseType
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if rs >= 3 {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to set the 'responseType' property on 'XMLHttpRequest': The object's state must not be LOADING or DONE.",
                    "InvalidStateError",
                );
                return;
            }
            let is_async = get_prop(scope, bag, "async").is_some_and(|v| v.boolean_value(scope));
            let is_worker_xhr = get_prop(scope, this, "__diting_worker_wid")
                .is_some_and(|v| v.is_string() && v.boolean_value(scope));
            if !is_async
                && !is_worker_xhr
                && get_prop(scope, global, "document").is_some_and(|v| !v.is_null_or_undefined())
            {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be changed for synchronous requests made from a document.",
                    "InvalidAccessError",
                );
                return;
            }
            let val = args.get(0).to_rust_string_lossy(scope);
            if matches!(
                val.as_str(),
                "" | "arraybuffer" | "blob" | "document" | "json" | "text"
            ) {
                if let Some(xs) = lift_slot(scope, global, this) {
                    let sv = v8_str(scope, &val);
                    set_prop(scope, xs, "responseType", sv.into());
                }
            }
        }
        11 => {
            // get timeout
            let v = lift_slot(scope, global, this)
                .and_then(|xs| get_prop(scope, xs, "timeout"))
                .filter(|v| v.is_number())
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(v);
        }
        12 => {
            // set timeout
            let is_async = get_prop(scope, bag, "async").is_some_and(|v| v.boolean_value(scope));
            let is_worker_xhr = get_prop(scope, this, "__diting_worker_wid")
                .is_some_and(|v| v.is_string() && v.boolean_value(scope));
            if !is_async
                && !is_worker_xhr
                && get_prop(scope, global, "document").is_some_and(|v| !v.is_null_or_undefined())
            {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to set the 'timeout' property on 'XMLHttpRequest': Timeouts cannot be set for synchronous requests made from a document.",
                    "InvalidAccessError",
                );
                return;
            }
            let n = args.get(0).uint32_value(scope).unwrap_or(0);
            if let Some(xs) = lift_slot(scope, global, this) {
                let nv = v8::Integer::new_from_unsigned(scope, n);
                set_prop(scope, xs, "timeout", nv.into());
            }
        }
        _ => {}
    }
}

pub fn install_xhr(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(wm) = new_weak_map(scope, global) else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, wm.into());

    if let Some(f) = make_native_fn(
        scope,
        cb_signer_gate_hold,
        "__ditingSignerGateHold",
        4,
        Some(slot),
    ) {
        let k = v8_str(scope, "__ditingSignerGateHold");
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }

    // XMLHttpRequestEventTarget extends EventTarget
    if let Some((et_ctor, et_proto)) = build_sub_iface(
        scope,
        global,
        "XMLHttpRequestEventTarget",
        0,
        "EventTarget",
        cb_xhret_ctor,
        None,
    ) {
        seal_iface(scope, et_ctor, et_proto);
        let _ = call_global(scope, global, "_markNative", &[et_ctor.into()]);
        let arr = v8::Array::new(scope, 7);
        for (i, name) in [
            "onloadstart",
            "onprogress",
            "onabort",
            "onerror",
            "onload",
            "ontimeout",
            "onloadend",
        ]
        .iter()
        .enumerate()
        {
            let s = v8_str(scope, name);
            arr.set_index(scope, i as u32, s.into());
        }
        let _ = call_global(scope, global, "__acc", &[et_ctor.into(), arr.into()]);
    }

    // XMLHttpRequest extends XMLHttpRequestEventTarget
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "XMLHttpRequest",
        0,
        "XMLHttpRequestEventTarget",
        cb_xhr_ctor,
        Some(slot),
    ) {
        for (name, val) in XHR_CONSTS {
            let k = v8_str(scope, name);
            let v = v8::Integer::new(scope, val);
            let _ = ctor.define_own_property(scope, k.into(), v.into(), PropertyAttribute::NONE);
            let _ =
                proto.define_own_property(scope, k.into(), v.into(), PropertyAttribute::READ_ONLY);
        }
        for (name, len, op, mark) in [
            ("open", 2, 0, true),
            ("setRequestHeader", 2, 1, true),
            ("getResponseHeader", 1, 2, true),
            ("getAllResponseHeaders", 0, 3, true),
            ("overrideMimeType", 1, 4, false),
            ("send", 0, 5, true),
            ("abort", 0, 6, true),
        ] {
            let os = mk_op(scope, global, slot, op);
            if let Some(f) = make_native_fn(scope, cb_xhr_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
                if mark {
                    let _ = call_global(scope, global, "_markNative", &[f.into()]);
                }
            }
        }
        for (prop_name, g_op, s_op, enumerable) in [
            ("_url", 7, 8, false),
            ("responseType", 9, 10, true),
            ("timeout", 11, 12, true),
        ] {
            let ug = mk_op(scope, global, slot, g_op);
            let us = mk_op(scope, global, slot, s_op);
            let gn = format!("get {prop_name}");
            let sn = format!("set {prop_name}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_xhr_method, &gn, 0, Some(ug)),
                make_native_fn(scope, cb_xhr_method, &sn, 1, Some(us)),
            ) {
                if let Some(oc) = get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let desc = v8::Object::new(scope);
                    let ev = v8::Boolean::new(scope, enumerable);
                    let t = v8::Boolean::new(scope, true);
                    set_prop(scope, desc, "get", gf.into());
                    set_prop(scope, desc, "set", sf.into());
                    set_prop(scope, desc, "enumerable", ev.into());
                    set_prop(scope, desc, "configurable", t.into());
                    let uk = v8_str(scope, prop_name);
                    let _ = call_method(
                        scope,
                        oc,
                        "defineProperty",
                        &[proto.into(), uk.into(), desc.into()],
                    );
                }
            }
        }
        seal_iface(scope, ctor, proto);
        let arr = v8::Array::new(scope, 1);
        let rs = v8_str(scope, "onreadystatechange");
        arr.set_index(scope, 0, rs.into());
        let _ = call_global(scope, global, "__acc", &[ctor.into(), arr.into()]);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
    }
}
