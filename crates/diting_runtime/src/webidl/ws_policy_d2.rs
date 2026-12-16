//! Shared WebSocket security/policy helpers (`targetAddressSpace` validation,
//! trailing-`#` fragment check, mixed-content blocking, iframe `connect-src`
//! CSP enforcement, `op_ws_open` option encoding) and `WebSocketError`.
//!
//! Split partner of `ws_stream_d2.rs` to stay under the 1,500-line cap.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{new_dom_exception, throw_dom_exception, throw_type_error};
use super::finalize::obj_helpers;
use super::finalize_window::{define_accessor, make_native_fn, RawCb};
use super::worker_d1m::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(super) const PRIV_WS_ERR_CODE: &str = "diting:ws_err_close_code";
pub(super) const PRIV_WS_ERR_REASON: &str = "diting:ws_err_reason";

pub(super) fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn get_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key(scope, name);
    (obj.has_private(scope, pk) == Some(true))
        .then(|| obj.get_private(scope, pk))
        .flatten()
}

pub(super) fn set_priv(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let pk = priv_key(scope, name);
    let _ = obj.set_private(scope, pk, val);
}

pub(super) fn mk_rt_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    data: Local<'s, v8::Value>,
    len: i32,
) -> Option<Local<'s, v8::Function>> {
    v8::Function::builder_raw(cb)
        .data(data)
        .length(len)
        .build(scope)
}

pub(super) fn encode_base64_std(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn json_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Validates the optional `targetAddressSpace` enum (`"loopback" | "local" | "public"`).
pub(super) fn validate_ws_target_address_space(
    scope: &mut v8::PinScope<'_, '_>,
    opts: Local<'_, v8::Object>,
    ctor_name: &str,
) -> Result<Option<String>, ()> {
    let Some(val) = get_prop(scope, opts, "targetAddressSpace") else {
        return Ok(None);
    };
    if val.is_undefined() {
        return Ok(None);
    }
    let Some(sv) = val.to_string(scope) else {
        return Err(());
    };
    let s = sv.to_rust_string_lossy(scope);
    match s.as_str() {
        "loopback" | "local" | "public" => Ok(Some(s)),
        _ => {
            let msg = format!(
                "Failed to construct '{ctor_name}': Failed to read the 'targetAddressSpace' property: The provided value '{s}' is not a valid enum value of type IPAddressSpace."
            );
            throw_type_error(scope, &msg);
            Err(())
        }
    }
}

/// Returns `true` if the raw URL string or parsed `URL` carries a fragment
/// identifier (including an empty trailing `#`, which `URL.hash` reports as `""`).
pub(super) fn has_ws_url_fragment(
    scope: &mut v8::PinScope<'_, '_>,
    raw_url: &str,
    parsed: Local<'_, v8::Object>,
) -> bool {
    if raw_url.contains('#') {
        return true;
    }
    get_prop(scope, parsed, "hash")
        .map(|v| !v.to_rust_string_lossy(scope).is_empty())
        .unwrap_or(false)
}

fn is_potentially_trustworthy_ws_host(host: &str) -> bool {
    let h = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h == "::1" {
        return true;
    }
    if let Ok(v4) = h.parse::<std::net::Ipv4Addr>() {
        return v4.octets()[0] == 127;
    }
    if let Ok(v6) = h.parse::<std::net::Ipv6Addr>() {
        return v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.octets()[0] == 127);
    }
    false
}

/// W3C Mixed Content Level 2 §4.3: an `https:` (or `blob:https:`) context blocks
/// insecure `ws://` connections to non-potentially-trustworthy hosts.
pub(super) fn is_ws_mixed_content_blocked(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iwin: Option<Local<'_, v8::Object>>,
    ws_url: &str,
) -> bool {
    let Ok(target) = url::Url::parse(ws_url) else {
        return false;
    };
    if target.scheme() != "ws" {
        return false;
    }
    if target
        .host_str()
        .is_some_and(is_potentially_trustworthy_ws_host)
    {
        return false;
    }
    let ctx_url = super::iframe_nav_d1n::window_base_url(scope, global, iwin);
    let low = ctx_url.to_ascii_lowercase();
    if low.starts_with("https:") || low.starts_with("blob:https:") {
        return true;
    }
    if iwin.is_none() {
        let loc_https = get_prop(scope, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(scope, l, "protocol"))
            .map(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("https:"))
            .unwrap_or(false);
        if loc_https {
            return true;
        }
    }
    false
}

fn collect_iframe_csp_policies(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iwin: Local<'_, v8::Object>,
    iframe_url: &str,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let doc_opt =
        get_prop(scope, iwin, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let keys = [
        "__diting_csp",
        "__diting_cspHeader",
        "__diting_inheritedCsp",
        "_cspHeader",
        "_csp",
        "_respCsp",
    ];
    for target in [Some(iwin), doc_opt].into_iter().flatten() {
        for key in keys {
            if let Some(s) = get_prop(scope, target, key)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
            {
                let trimmed = s.trim();
                if !trimmed.is_empty() && !parts.iter().any(|p| p == trimmed) {
                    parts.push(trimmed.to_string());
                }
            }
        }
    }
    if let Some(doc) = doc_opt {
        v8::tc_scope!(let tc, scope);
        let tag = v8_str(tc, "meta");
        if let Some(list) = call_method(tc, doc, "getElementsByTagName", &[tag.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(tc, list, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            for i in 0..len.min(32) {
                let Some(el) = list
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let k_he = v8_str(tc, "http-equiv");
                let he = call_method(tc, el, "getAttribute", &[k_he.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                if he.trim().eq_ignore_ascii_case("content-security-policy") {
                    let k_ct = v8_str(tc, "content");
                    let ct = call_method(tc, el, "getAttribute", &[k_ct.into()])
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))
                        .unwrap_or_default();
                    let t = ct.trim();
                    if !t.is_empty() && !parts.iter().any(|p| p == t) {
                        parts.push(t.to_string());
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    let low_url = iframe_url.trim().to_ascii_lowercase();
    let is_local = low_url.is_empty()
        || low_url == "about:blank"
        || low_url == "about:srcdoc"
        || low_url.starts_with("blob:")
        || low_url.starts_with("data:");
    if parts.is_empty() && is_local {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(ser) = call_method(scope, ops, "op_csp_get_serialized", &[])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
            {
                let t = ser.trim();
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
        }
    }
    parts.join(", ")
}

pub(super) unsafe extern "C" fn cb_iframe_ws_spv_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(payload) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(iwin), Some(init)) = (
        payload
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        payload
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = get_prop(tc, global, "SecurityPolicyViolationEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ty = v8_str(tc, "securitypolicyviolation");
    let Some(ev) = ctor.new_instance(tc, &[ty.into(), init.into()]) else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    let saved = super::iframe_nav_d1n::swap_incumbent_window(tc, global, iwin.into());
    let mut stopped = false;
    if let Some(idoc) =
        get_prop(tc, iwin, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(tc, idoc, "dispatchEvent", &[ev.into()]);
        if tc.has_caught() {
            tc.reset();
        }
        stopped = get_prop(tc, ev, "cancelBubble").is_some_and(|v| v.boolean_value(tc));
    }
    if !stopped {
        let et = super::iframe_proxy_d1n::event_target_for_iframe_win(tc, global, iwin);
        let _ = call_method(tc, et, "dispatchEvent", &[ev.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
    super::iframe_nav_d1n::restore_incumbent_window(tc, global, saved);
}

/// Checks `connect-src` CSP for a WebSocket opened inside an iframe.
/// Returns `None` when not in an iframe; `Some(true)` if allowed by the iframe's
/// own policy (caller skips top-level doc CSP); `Some(false)` if blocked (and
/// queues a `securitypolicyviolation` event on the iframe's document & window).
pub(super) fn check_ws_iframe_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iwin: Option<Local<'_, v8::Object>>,
    ws_url: &str,
) -> Option<bool> {
    let iwin = iwin?;
    let iframe_url = super::iframe_nav_d1n::window_base_url(scope, global, Some(iwin));
    let policy = collect_iframe_csp_policies(scope, global, iwin, &iframe_url);
    if policy.is_empty() {
        return Some(true);
    }
    let ops =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let p_v = v8_str(scope, &policy);
    let b_v = v8_str(scope, &iframe_url);
    let k_v = v8_str(scope, "connect");
    let t_v = v8_str(scope, ws_url);
    let raw = call_method(
        scope,
        ops,
        "op_csp_check_policy",
        &[p_v.into(), b_v.into(), k_v.into(), t_v.into()],
    )
    .filter(|v| v.is_string())
    .map(|v| v.to_rust_string_lossy(scope))
    .unwrap_or_default();
    if raw.is_empty() {
        return Some(true);
    }
    let rs = v8_str(scope, &raw);
    let parsed = {
        v8::tc_scope!(let tc, scope);
        v8::json::parse(tc, rs).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    };
    let Some(arr) = parsed.filter(|a| a.length() > 0) else {
        return Some(true);
    };
    for i in 0..arr.length() {
        let Some(v) = arr
            .get_index(scope, i)
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        else {
            continue;
        };
        let init = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, init, "bubbles", tv.into());
        set_prop(scope, init, "composed", tv.into());
        let doc_u = v8_str(scope, &iframe_url);
        let blk_u = v8_str(scope, ws_url);
        let disp = v8_str(scope, "enforce");
        let st200 = v8::Integer::new(scope, 200);
        set_prop(scope, init, "documentURI", doc_u.into());
        set_prop(scope, init, "blockedURI", blk_u.into());
        set_prop(scope, init, "disposition", disp.into());
        set_prop(scope, init, "statusCode", st200.into());
        for f in ["effectiveDirective", "violatedDirective", "originalPolicy"] {
            if let Some(fv) = get_prop(scope, v, f) {
                set_prop(scope, init, f, fv);
            }
        }
        let payload = v8::Array::new(scope, 2);
        payload.set_index(scope, 0, iwin.into());
        payload.set_index(scope, 1, init.into());
        if let Some(cb) = mk_rt_fn(scope, cb_iframe_ws_spv_microtask, payload.into(), 0) {
            let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
        }
    }
    Some(false)
}

/// Encodes `op_ws_open`'s second parameter (`protocols_json`): keeps the simple
/// array format when neither `targetAddressSpace` nor `skipDocCsp` is set, and
/// emits the extended JSON object otherwise.
pub(super) fn encode_ws_open_payload(
    protocols: &[String],
    target_addr_space: Option<&str>,
    skip_doc_csp: bool,
    stream_mode: bool,
) -> String {
    let mut parr = String::from("[");
    for (i, p) in protocols.iter().enumerate() {
        if i > 0 {
            parr.push(',');
        }
        parr.push_str(&json_escape_str(p));
    }
    parr.push(']');
    if target_addr_space.is_none() && !skip_doc_csp && !stream_mode {
        return parr;
    }
    let mut obj = format!("{{\"protocols\":{parr}");
    if let Some(tas) = target_addr_space {
        obj.push_str(",\"targetAddressSpace\":");
        obj.push_str(&json_escape_str(tas));
    }
    if skip_doc_csp {
        obj.push_str(",\"skipDocCsp\":true");
    }
    if stream_mode {
        obj.push_str(",\"streamMode\":true");
    }
    obj.push('}');
    obj
}

pub(super) fn validate_close_info(
    scope: &mut v8::PinScope<'_, '_>,
    dict_val: Local<'_, v8::Value>,
    ctx_prefix: &str,
    default_null_code: bool,
) -> Result<(Option<u16>, String), ()> {
    if dict_val.is_undefined() || dict_val.is_null() {
        return Ok((
            if default_null_code { None } else { Some(0) },
            String::new(),
        ));
    }
    let Ok(obj) = Local::<v8::Object>::try_from(dict_val) else {
        let msg = format!("{ctx_prefix}: The provided value is not of type 'WebSocketCloseInfo'.");
        throw_type_error(scope, &msg);
        return Err(());
    };
    let code_v = get_prop(scope, obj, "closeCode").unwrap_or_else(|| v8::undefined(scope).into());
    let code_omitted = code_v.is_undefined();
    let mut code_opt: Option<u16> = if code_omitted {
        None
    } else {
        let Some(c) = code_v.number_value(scope) else {
            return Err(());
        };
        if !c.is_finite() {
            let msg = format!(
                "{ctx_prefix}: The close code must be either 1000, or between 3000 and 4999."
            );
            throw_dom_exception(scope, &msg, "InvalidAccessError");
            return Err(());
        }
        let n = (c.trunc() as i64).rem_euclid(65536) as u16;
        if n != 1000 && !(3000..=4999).contains(&n) {
            let msg = format!(
                "{ctx_prefix}: The close code must be either 1000, or between 3000 and 4999. {n} is neither."
            );
            throw_dom_exception(scope, &msg, "InvalidAccessError");
            return Err(());
        }
        Some(n)
    };
    let reason_v = get_prop(scope, obj, "reason").unwrap_or_else(|| v8::undefined(scope).into());
    let reason = if reason_v.is_undefined() {
        String::new()
    } else {
        let Some(rs) = reason_v.to_string(scope) else {
            return Err(());
        };
        rs.to_rust_string_lossy(scope)
    };
    if reason.len() > 123 {
        let msg = format!("{ctx_prefix}: The close reason must not be greater than 123 bytes.");
        throw_dom_exception(scope, &msg, "SyntaxError");
        return Err(());
    }
    if code_opt.is_none() && !reason.is_empty() {
        code_opt = Some(1000);
    }
    if !default_null_code && code_opt.is_none() {
        code_opt = Some(0);
    }
    Ok((code_opt, reason))
}

pub(super) fn make_ws_error_internal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    message: &str,
    close_code: Option<u16>,
    reason: &str,
) -> Local<'s, v8::Value> {
    let base = new_dom_exception(scope, message, "WebSocketError");
    let Ok(obj) = Local::<v8::Object>::try_from(base) else {
        return base;
    };
    if let Some(proto) = get_prop(scope, global, "WebSocketError")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        let _ = obj.set_prototype(scope, proto);
    }
    let cv: Local<v8::Value> = match close_code {
        Some(c) => v8::Integer::new(scope, i32::from(c)).into(),
        None => v8::null(scope).into(),
    };
    let rv_s: Local<v8::Value> = v8_str(scope, reason).into();
    set_priv(scope, obj, PRIV_WS_ERR_CODE, cv);
    set_priv(scope, obj, PRIV_WS_ERR_REASON, rv_s);
    obj.into()
}

pub(super) unsafe extern "C" fn cb_ws_err_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'WebSocketError': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let msg = if args.length() >= 1 && !args.get(0).is_undefined() {
        let Some(ms) = args.get(0).to_string(scope) else {
            return;
        };
        ms.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let init_v = if args.length() >= 2 {
        args.get(1)
    } else {
        v8::undefined(scope).into()
    };
    let Ok((code_opt, reason)) =
        validate_close_info(scope, init_v, "Failed to construct 'WebSocketError'", true)
    else {
        return;
    };
    let inst = make_ws_error_internal(scope, global, &msg, code_opt, &reason);
    rv.set(inst);
}

pub(super) unsafe extern "C" fn cb_ws_err_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let which = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let key = if which == 0 {
        PRIV_WS_ERR_CODE
    } else {
        PRIV_WS_ERR_REASON
    };
    let Some(val) = get_priv(scope, this, key) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(val);
}

pub(super) fn install_ws_error(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    let err_tmpl = v8::FunctionTemplate::builder_raw(cb_ws_err_ctor)
        .length(0)
        .build(scope);
    let err_name = v8_str(scope, "WebSocketError");
    err_tmpl.set_class_name(err_name);
    err_tmpl.read_only_prototype();
    if let Some(err_ctor) = err_tmpl.get_function(scope) {
        err_ctor.set_name(err_name);
        if let Some(err_proto) = get_prop(scope, err_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(dom_exc) = get_prop(scope, global, "DOMException")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = err_ctor.set_prototype(scope, dom_exc.into());
                if let Some(dp) = get_prop(scope, dom_exc, "prototype") {
                    let _ = err_proto.set_prototype(scope, dp);
                }
            }
            for (name, idx) in [("closeCode", 0i32), ("reason", 1i32)] {
                let d: Local<v8::Value> = v8::Integer::new(scope, idx).into();
                let gname = format!("get {name}");
                if let Some(g) = make_native_fn(scope, cb_ws_err_get, &gname, 0, Some(d)) {
                    let k = v8_str(scope, name);
                    define_accessor(scope, &h, err_proto, k.into(), Some(g), None, true, true);
                }
            }
            let _ = err_proto.define_own_property(
                scope,
                tag_sym.into(),
                err_name.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            let _ = global.define_own_property(
                scope,
                err_name.into(),
                err_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }
}
