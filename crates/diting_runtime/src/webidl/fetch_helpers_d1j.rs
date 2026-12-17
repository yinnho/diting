//! Phase D1j: Fetch byte codecs, WHATWG data: URL parser, AbortSignal race, and timing helpers.
//!
//! Replaces: `fetch_helpers.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::alloc_patch_slot;

pub(crate) fn fetch_helpers_d1j_external_refs() -> [RawCb; 14] {
    [
        cb_base64_to_u8,
        cb_body_to_u8,
        cb_bytes_to_binary_string,
        cb_bytes_to_base64,
        cb_concat_bytes,
        cb_array_buffer_from_bytes,
        cb_install_wasm_streaming,
        cb_wasm_instantiate_streaming,
        cb_wasm_then_source,
        cb_wasm_then_ab,
        cb_data_url_bytes,
        cb_race_abort_signal,
        cb_race_helper,
        cb_record_fetch_timing,
    ]
}

// =========================================================================
// Pure-Rust Base64 & WHATWG data: URL helpers
// =========================================================================

const B64_ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_val(b: u8) -> u8 {
    match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => 0,
    }
}

pub(crate) fn decode_base64_clean(raw: &str) -> Vec<u8> {
    let clean: Vec<u8> = raw
        .bytes()
        .filter(|b| !matches!(b, b'\r' | b'\n' | b' ' | b'\t' | b'\x0c' | b'\x0b'))
        .collect();
    if clean.is_empty() {
        return Vec::new();
    }
    let padding = if clean.ends_with(b"==") {
        2
    } else if clean.ends_with(b"=") {
        1
    } else {
        0
    };
    let out_len = ((clean.len() * 3) >> 2).saturating_sub(padding);
    let mut out = Vec::with_capacity(out_len);
    let mut i = 0usize;
    while i < clean.len() {
        let a = clean.get(i).copied().map(b64_val).unwrap_or(0) as u32;
        let b = clean.get(i + 1).copied().map(b64_val).unwrap_or(0) as u32;
        let c = match clean.get(i + 2).copied() {
            Some(b'=') | None => 0,
            Some(ch) => b64_val(ch) as u32,
        };
        let d = match clean.get(i + 3).copied() {
            Some(b'=') | None => 0,
            Some(ch) => b64_val(ch) as u32,
        };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        if out.len() < out_len {
            out.push(((n >> 16) & 0xff) as u8);
        }
        if out.len() < out_len {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if out.len() < out_len {
            out.push((n & 0xff) as u8);
        }
        i += 4;
    }
    out
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i < bytes.len() {
        let a = bytes[i];
        let b = bytes.get(i + 1).copied();
        let d = bytes.get(i + 2).copied();
        out.push(B64_ALPHA[(a >> 2) as usize] as char);
        out.push(B64_ALPHA[(((a & 3) << 4) | (b.unwrap_or(0) >> 4)) as usize] as char);
        if let Some(bv) = b {
            out.push(B64_ALPHA[(((bv & 15) << 2) | (d.unwrap_or(0) >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if let Some(dv) = d {
            out.push(B64_ALPHA[(dv & 63) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn percent_decode_to_bytes(s: &str) -> Vec<u8> {
    let raw = s.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(raw[i + 1]), hex_nibble(raw[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

pub(super) fn vec_to_u8_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: &[u8],
) -> Local<'s, v8::Uint8Array> {
    let ab = v8::ArrayBuffer::new(scope, data.len());
    if !data.is_empty() {
        let store = ab.get_backing_store();
        for (i, &b) in data.iter().enumerate() {
            store[i].set(b);
        }
    }
    v8::Uint8Array::new(scope, ab, 0, data.len()).unwrap()
}

pub(super) fn read_bytes_from_val(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Vec<u8> {
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
        let mut buf = vec![0u8; view.byte_length()];
        if !buf.is_empty() {
            view.copy_contents(&mut buf);
        }
        return buf;
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        let store = ab.get_backing_store();
        return store.iter().map(|c| c.get()).collect();
    }
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        let len = get_prop(scope, obj, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(64 * 1024 * 1024);
        let mut buf = Vec::with_capacity((len as usize).min(65_536));
        for i in 0..len {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                break;
            }
            let b = obj
                .get_index(scope, i)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0) as u8;
            buf.push(b);
        }
        return buf;
    }
    Vec::new()
}

pub(super) use super::v8_util::read_slot_arr as read_arr;

// =========================================================================
// fetch_helpers.js callbacks
// =========================================================================

unsafe extern "C" fn cb_base64_to_u8(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let b64 = args.get(0);
    let raw = if b64.boolean_value(scope) {
        b64.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let bytes = decode_base64_clean(&raw);
    rv.set(vec_to_u8_array(scope, &bytes).into());
}

unsafe extern "C" fn cb_body_to_u8(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let body = args.get(0);
    if body.is_null_or_undefined() {
        rv.set(vec_to_u8_array(scope, &[]).into());
        return;
    }
    if body.is_uint8_array() {
        rv.set(body);
        return;
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(body) {
        let len = ab.byte_length();
        let Some(u8a) = v8::Uint8Array::new(scope, ab, 0, len) else {
            return;
        };
        rv.set(u8a.into());
        return;
    }
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(body) {
        let len = view.byte_length();
        if let Some(ab) = view.buffer(scope) {
            let off = view.byte_offset();
            let Some(u8a) = v8::Uint8Array::new(scope, ab, off, len) else {
                return;
            };
            rv.set(u8a.into());
            return;
        }
        let mut tmp = vec![0u8; len];
        let copied = view.copy_contents(&mut tmp);
        tmp.truncate(copied);
        rv.set(vec_to_u8_array(scope, &tmp).into());
        return;
    }
    if let Ok(obj) = Local::<v8::Object>::try_from(body) {
        if let Some(b) = get_prop(scope, obj, "_bytes") {
            if b.is_uint8_array() {
                rv.set(b);
                return;
            }
        }
    }
    let s = body.to_rust_string_lossy(scope);
    rv.set(vec_to_u8_array(scope, s.as_bytes()).into());
}

unsafe extern "C" fn cb_bytes_to_binary_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let bytes = read_bytes_from_val(scope, args.get(0));
    let s = v8::String::new_from_one_byte(scope, &bytes, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8_str(scope, ""));
    rv.set(s.into());
}

unsafe extern "C" fn cb_bytes_to_base64(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let bytes = read_bytes_from_val(scope, args.get(0));
    let b64 = encode_base64(&bytes);
    rv.set(v8_str(scope, &b64).into());
}

unsafe extern "C" fn cb_concat_bytes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(arrays) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(vec_to_u8_array(scope, &[]).into());
        return;
    };
    let len = get_prop(scope, arrays, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut chunks = Vec::with_capacity((len as usize).min(4_096));
    let mut total = 0usize;
    for i in 0..len {
        if (i & 1023) == 1023 && scope.is_execution_terminating() {
            break;
        }
        if let Some(el) = arrays.get_index(scope, i) {
            let b = read_bytes_from_val(scope, el);
            total += b.len();
            chunks.push(b);
        }
    }
    let mut out = Vec::with_capacity(total);
    for c in chunks {
        out.extend_from_slice(&c);
    }
    rv.set(vec_to_u8_array(scope, &out).into());
}

unsafe extern "C" fn cb_array_buffer_from_bytes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let bytes = read_bytes_from_val(scope, args.get(0));
    let ab = v8::ArrayBuffer::new(scope, bytes.len());
    if !bytes.is_empty() {
        let store = ab.get_backing_store();
        for (i, &b) in bytes.iter().enumerate() {
            store[i].set(b);
        }
    }
    rv.set(ab.into());
}

unsafe extern "C" fn cb_wasm_then_ab(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let imports = args.data();
    if let Some(wa) =
        get_prop(scope, global, "WebAssembly").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(res) = call_method(scope, wa, "instantiate", &[args.get(0), imports]) {
            rv.set(res);
        }
    }
}

unsafe extern "C" fn cb_wasm_then_source(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let slot = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let imports = ctx
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let resp = args.get(0);
    if let Ok(ro) = Local::<v8::Object>::try_from(resp) {
        if get_prop(scope, ro, "arrayBuffer").is_some_and(|v| v.is_function()) {
            if let Some(ab_p) = call_method(scope, ro, "arrayBuffer", &[]) {
                if let Some(pctor) = get_prop(scope, global, "Promise")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(p) = call_method(scope, pctor, "resolve", &[ab_p])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let cb = mk_fn(scope, cb_wasm_then_ab, "", 1, imports);
                        if let Some(res) = call_method(scope, p, "then", &[cb.into()]) {
                            rv.set(res);
                            return;
                        }
                    }
                }
            }
        }
    }
    let Some(wa) =
        get_prop(scope, global, "WebAssembly").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(native) = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(res) = native.call(scope, wa.into(), &[resp, imports]) {
            rv.set(res);
            return;
        }
    }
    if let Some(res) = call_method(scope, wa, "instantiate", &[resp, imports]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_wasm_instantiate_streaming(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let source = args.get(0);
    let imports = args.get(1);
    let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(p) = call_method(scope, pctor, "resolve", &[source])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ctx = v8::Array::new(scope, 2);
        let sv = v8::Integer::new(scope, slot);
        ctx.set_index(scope, 0, sv.into());
        ctx.set_index(scope, 1, imports);
        let cb = mk_fn(scope, cb_wasm_then_source, "", 1, ctx.into());
        if let Some(res) = call_method(scope, p, "then", &[cb.into()]) {
            rv.set(res);
        }
    }
}

fn do_install_wasm_streaming_fallback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) {
    let Some(wa) =
        get_prop(scope, global, "WebAssembly").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(cur) = get_prop(scope, wa, "instantiateStreaming")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, cur, "__ditingFallback").is_some_and(|v| v.boolean_value(scope)) {
            return;
        }
        if let Some(arr) = read_arr(scope, global, slot) {
            arr.set_index(scope, 0, cur.into());
        }
    }
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let fb = mk_fn(
        scope,
        cb_wasm_instantiate_streaming,
        "instantiateStreaming",
        2,
        data,
    );
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, fb.into(), "__ditingFallback", tv.into());
    set_prop(scope, wa, "instantiateStreaming", fb.into());
}

unsafe extern "C" fn cb_install_wasm_streaming(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    do_install_wasm_streaming_fallback(scope, global, slot);
}

fn parse_data_url_mime(raw_meta: &str) -> (String, bool) {
    let mut trimmed = raw_meta.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let mut is_b64 = false;
    if let Some(semi) = trimmed.rfind(';') {
        let tail = trimmed[semi + 1..].trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
        if tail.eq_ignore_ascii_case("base64") {
            is_b64 = true;
            trimmed = &trimmed[..semi];
        }
    }
    let normalized = if trimmed.starts_with(';') {
        format!("text/plain{trimmed}")
    } else {
        trimmed.to_string()
    };
    if normalized.is_empty() {
        return ("text/plain;charset=US-ASCII".to_string(), is_b64);
    }
    let mut parts = normalized.split(';');
    let essence = parts.next().unwrap_or("").trim_matches([' ', '\t']);
    let valid_essence = essence.split_once('/').is_some_and(|(ty, sub)| {
        !ty.is_empty()
            && !sub.is_empty()
            && super::headers_api::is_http_token(ty)
            && super::headers_api::is_http_token(sub)
    });
    if !valid_essence {
        return ("text/plain;charset=US-ASCII".to_string(), is_b64);
    }
    let mut out = essence.to_ascii_lowercase();
    let mut seen_params: Vec<String> = Vec::new();
    for raw_param in parts {
        let p = raw_param.trim_matches([' ', '\t']);
        let Some((k, v)) = p.split_once('=') else {
            continue;
        };
        let k_lc = k.to_ascii_lowercase();
        if k_lc.is_empty() || !super::headers_api::is_http_token(&k_lc) {
            continue;
        }
        let v_trimmed = v.trim_end_matches([' ', '\t']);
        if v_trimmed.is_empty() || seen_params.iter().any(|s| s == &k_lc) {
            continue;
        }
        seen_params.push(k_lc.clone());
        let val_out = if let Some(rest) = v_trimmed.strip_prefix('"') {
            let mut unquoted = String::new();
            let mut chars = rest.chars();
            let mut esc = false;
            for ch in chars.by_ref() {
                if esc {
                    unquoted.push(ch);
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    break;
                } else {
                    unquoted.push(ch);
                }
            }
            if esc {
                unquoted.push('\\');
            }
            if !unquoted.is_empty() && super::headers_api::is_http_token(&unquoted) {
                unquoted
            } else {
                let mut q = String::with_capacity(unquoted.len() + 2);
                q.push('"');
                for ch in unquoted.chars() {
                    if ch == '"' || ch == '\\' {
                        q.push('\\');
                    }
                    q.push(ch);
                }
                q.push('"');
                q
            }
        } else if super::headers_api::is_http_token(v_trimmed) {
            v_trimmed.to_string()
        } else {
            let mut q = String::with_capacity(v_trimmed.len() + 2);
            q.push('"');
            for ch in v_trimmed.chars() {
                if ch == '"' || ch == '\\' {
                    q.push('\\');
                }
                q.push(ch);
            }
            q.push('"');
            q
        };
        out.push(';');
        out.push_str(&k_lc);
        out.push('=');
        out.push_str(&val_out);
    }
    (out, is_b64)
}

fn forgiving_base64_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut cleaned: Vec<u8> = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ') {
            continue;
        }
        cleaned.push(b);
    }
    if cleaned.len().is_multiple_of(4) {
        if cleaned.ends_with(b"==") {
            cleaned.truncate(cleaned.len() - 2);
        } else if cleaned.ends_with(b"=") {
            cleaned.truncate(cleaned.len() - 1);
        }
    }
    if cleaned.len() % 4 == 1 {
        return None;
    }
    if !cleaned
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return None;
    }
    let rem = cleaned.len() % 4;
    if rem != 0 {
        cleaned.resize(cleaned.len() + (4 - rem), b'=');
    }
    let s = std::str::from_utf8(&cleaned).ok()?;
    Some(decode_base64_clean(s))
}

/// Decode a WHATWG `data:` URL into `(mime, bytes)`, returning `None` on
/// malformed syntax or an invalid base64 payload.
pub(crate) fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let no_frag = url.split('#').next().unwrap_or(url);
    if !no_frag
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
        return None;
    }
    let comma = no_frag.find(',')?;
    let raw_meta = no_frag.get(5..comma).unwrap_or("");
    let (mime, is_b64) = parse_data_url_mime(raw_meta);
    let payload = &no_frag[comma + 1..];
    let decoded_payload = percent_decode_to_bytes(payload);
    let bytes = if is_b64 {
        forgiving_base64_decode(&decoded_payload)?
    } else {
        decoded_payload
    };
    Some((mime, bytes))
}

unsafe extern "C" fn cb_data_url_bytes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let url = args.get(0).to_rust_string_lossy(scope);
    let no_frag = url.split('#').next().unwrap_or(&url);
    let Some(comma) = no_frag.find(',') else {
        throw_type_error(scope, "Invalid data: URL");
        return;
    };
    let raw_meta = no_frag.get(5..comma).unwrap_or("");
    let (mime, is_b64) = parse_data_url_mime(raw_meta);
    let payload = &no_frag[comma + 1..];
    let decoded_payload = percent_decode_to_bytes(payload);
    let bytes = if is_b64 {
        let Some(b) = forgiving_base64_decode(&decoded_payload) else {
            throw_type_error(scope, "Invalid data: URL base64 payload");
            return;
        };
        b
    } else {
        decoded_payload
    };
    let out = v8::Object::new(scope);
    let b_arr = vec_to_u8_array(scope, &bytes);
    let mv = v8_str(scope, &mime);
    set_prop(scope, out, "bytes", b_arr.into());
    set_prop(scope, out, "mime", mv.into());
    rv.set(out.into());
}

// race helper kinds:
// 0: Promise executor (captures resolve/reject into ctx[1]/ctx[2])
// 1: onAbort handler -> ctx = [1, settledArr, signal, onAbortHolder, reject, opCall]
// 2: opCall.then ok -> ctx = [2, settledArr, signal, onAbortHolder, resolve]
// 3: opCall.then err -> ctx = [3, settledArr, signal, onAbortHolder, reject]
// 4: noop
unsafe extern "C" fn cb_race_helper(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        0 => {
            ctx.set_index(scope, 1, args.get(0));
            ctx.set_index(scope, 2, args.get(1));
        }
        1..=3 => {
            let Some(settled) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if settled
                .get_index(scope, 0)
                .is_some_and(|v| v.boolean_value(scope))
            {
                return;
            }
            let tv = v8::Boolean::new(scope, true);
            settled.set_index(scope, 0, tv.into());
            if let (Some(sig), Some(on_ab)) = (
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 3)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|a| a.get_index(scope, 0)),
            ) {
                let ab_s = v8_str(scope, "abort");
                let _ = call_method(scope, sig, "removeEventListener", &[ab_s.into(), on_ab]);
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if kind == 1 {
                let reason = ctx
                    .get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|s| get_prop(scope, s, "reason"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(rej) = ctx
                    .get_index(scope, 4)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = rej.call(scope, undef, &[reason]);
                }
                if let Some(op_call) = ctx
                    .get_index(scope, 5)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nc = v8::Array::new(scope, 1);
                    let k4 = v8::Integer::new(scope, 4);
                    nc.set_index(scope, 0, k4.into());
                    let noop = mk_fn(scope, cb_race_helper, "", 0, nc.into());
                    let _ = call_method(scope, op_call, "then", &[noop.into(), noop.into()]);
                }
            } else if let Some(cb) = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = cb.call(scope, undef, &[args.get(0)]);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_race_abort_signal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(signal) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Ok(op_call) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let cap = v8::Array::new(scope, 3);
    let k0 = v8::Integer::new(scope, 0);
    cap.set_index(scope, 0, k0.into());
    let exec = mk_fn(scope, cb_race_helper, "", 2, cap.into());
    let Some(prom) = pctor.new_instance(scope, &[exec.into()]) else {
        return;
    };
    let (Some(res_fn), Some(rej_fn)) = (cap.get_index(scope, 1), cap.get_index(scope, 2)) else {
        rv.set(prom.into());
        return;
    };
    let settled = v8::Array::new(scope, 1);
    let fv = v8::Boolean::new(scope, false);
    settled.set_index(scope, 0, fv.into());
    let on_ab_holder = v8::Array::new(scope, 1);

    let ab_ctx = v8::Array::new(scope, 6);
    let k1 = v8::Integer::new(scope, 1);
    ab_ctx.set_index(scope, 0, k1.into());
    ab_ctx.set_index(scope, 1, settled.into());
    ab_ctx.set_index(scope, 2, signal.into());
    ab_ctx.set_index(scope, 3, on_ab_holder.into());
    ab_ctx.set_index(scope, 4, rej_fn);
    ab_ctx.set_index(scope, 5, op_call.into());
    let on_ab = mk_fn(scope, cb_race_helper, "", 0, ab_ctx.into());
    on_ab_holder.set_index(scope, 0, on_ab.into());

    if get_prop(scope, signal, "aborted").is_some_and(|v| v.boolean_value(scope)) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = on_ab.call(scope, undef, &[]);
        rv.set(prom.into());
        return;
    }
    let ab_s = v8_str(scope, "abort");
    let _ = call_method(
        scope,
        signal,
        "addEventListener",
        &[ab_s.into(), on_ab.into()],
    );

    let ok_ctx = v8::Array::new(scope, 5);
    let k2 = v8::Integer::new(scope, 2);
    ok_ctx.set_index(scope, 0, k2.into());
    ok_ctx.set_index(scope, 1, settled.into());
    ok_ctx.set_index(scope, 2, signal.into());
    ok_ctx.set_index(scope, 3, on_ab_holder.into());
    ok_ctx.set_index(scope, 4, res_fn);
    let ok_cb = mk_fn(scope, cb_race_helper, "", 1, ok_ctx.into());

    let err_ctx = v8::Array::new(scope, 5);
    let k3 = v8::Integer::new(scope, 3);
    err_ctx.set_index(scope, 0, k3.into());
    err_ctx.set_index(scope, 1, settled.into());
    err_ctx.set_index(scope, 2, signal.into());
    err_ctx.set_index(scope, 3, on_ab_holder.into());
    err_ctx.set_index(scope, 4, rej_fn);
    let err_cb = mk_fn(scope, cb_race_helper, "", 1, err_ctx.into());

    let _ = call_method(scope, op_call, "then", &[ok_cb.into(), err_cb.into()]);
    rv.set(prom.into());
}

unsafe extern "C" fn cb_record_fetch_timing(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(perf) =
        get_prop(scope, global, "performance").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !get_prop(scope, perf, "_recordResource").is_some_and(|v| v.is_function()) {
        return;
    }
    let t0 = args.get(0).number_value(scope).unwrap_or(0.0);
    let url_v = args.get(1);
    let url_s = if url_v.boolean_value(scope) {
        url_v.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let init_v = args.get(2);
    let init_s = if init_v.boolean_value(scope) {
        init_v.to_rust_string_lossy(scope)
    } else {
        "fetch".to_string()
    };
    if init_s == "__skip__" {
        return;
    }
    if let Some(ex_fn) = get_prop(scope, global, "__diting_recordFetchTimingEx")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = ex_fn.call(
            scope,
            global.into(),
            &[
                args.get(0),
                args.get(1),
                args.get(2),
                args.get(3),
                args.get(4),
            ],
        );
        return;
    }
    let parsed = Local::<v8::Object>::try_from(args.get(3)).ok();
    let opts = Local::<v8::Object>::try_from(args.get(4)).ok();
    let now = call_method(scope, perf, "now", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(t0);
    let dur = (now - t0).max(0.0);
    let status = parsed
        .and_then(|p| get_prop(scope, p, "status"))
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);

    let o = v8::Object::new(scope);
    let nv = v8_str(scope, &url_s);
    let stv = v8::Number::new(scope, t0);
    let duv = v8::Number::new(scope, dur);
    let iv = v8_str(scope, &init_s);
    let rsv = v8::Number::new(scope, status);
    set_prop(scope, o, "name", nv.into());
    set_prop(scope, o, "startTime", stv.into());
    set_prop(scope, o, "duration", duv.into());
    set_prop(scope, o, "initiatorType", iv.into());
    set_prop(scope, o, "responseStatus", rsv.into());

    let headers = parsed
        .and_then(|p| get_prop(scope, p, "headers"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(h) = headers {
        if let Some(ct) = get_prop(scope, h, "content-type")
            .filter(|v| v.boolean_value(scope))
            .or_else(|| get_prop(scope, h, "Content-Type").filter(|v| v.boolean_value(scope)))
        {
            let cts = ct.to_rust_string_lossy(scope);
            let first = cts.split(';').next().unwrap_or("").trim();
            let cv = v8_str(scope, first);
            set_prop(scope, o, "contentType", cv.into());
        }
    }

    let mut body_size = 0usize;
    if let Some(p) = parsed {
        if let Some(b64) = get_prop(scope, p, "bodyBase64").filter(|v| v.boolean_value(scope)) {
            let s = b64.to_rust_string_lossy(scope);
            if !s.is_empty() {
                body_size = decode_base64_clean(&s).len();
            }
        } else if let Some(b) = get_prop(scope, p, "body").filter(|v| v.is_string()) {
            body_size = b.to_rust_string_lossy(scope).encode_utf16().count();
        }
    }
    let mut xfer = 0usize;
    if body_size > 0 {
        let mut hb = 0usize;
        if let Some(h) = headers {
            if let Some(names) =
                h.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..names.length() {
                    if let Some(k) = names.get_index(scope, i) {
                        let ks = k.to_rust_string_lossy(scope);
                        let vs = h
                            .get(scope, k)
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        hb += ks.encode_utf16().count() + vs.encode_utf16().count() + 4;
                    }
                }
            }
        }
        xfer = body_size + hb;
    }
    let bsv = v8::Number::new(scope, body_size as f64);
    let xv = v8::Number::new(scope, xfer as f64);
    set_prop(scope, o, "encodedBodySize", bsv.into());
    set_prop(scope, o, "decodedBodySize", bsv.into());
    set_prop(scope, o, "transferSize", xv.into());

    if let Some(op) = opts {
        if let Some(names) = op.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
            for i in 0..names.length() {
                if let Some(k) = names.get_index(scope, i) {
                    if let Some(v) = op.get(scope, k) {
                        o.set(scope, k, v);
                    }
                }
            }
        }
    }
    let _ = call_method(scope, perf, "_recordResource", &[o.into()]);
}

pub(super) fn http_reason_phrase(status: i32) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        418 => "I'm a teapot",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

pub(super) fn resolve_fetch_status_text<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parsed: Local<'_, v8::Object>,
    is_null_filtered: bool,
    status: i32,
) -> Local<'s, v8::Value> {
    if is_null_filtered || status == 0 {
        return v8_str(scope, "").into();
    }
    if let Some(s) = get_prop(scope, parsed, "status_text")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
    {
        return v8_str(scope, &s).into();
    }
    v8_str(scope, http_reason_phrase(status)).into()
}

pub fn install_fetch_helpers(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    set_prop(scope, global, "__fetchInterceptEnabled", fv.into());
    set_prop(scope, global, "__fetchInterceptCallback", nv.into());

    let wasm_box = v8::Array::new(scope, 1);
    wasm_box.set_index(scope, 0, nv.into());
    let wslot = alloc_patch_slot(scope, global, wasm_box.into());
    let wdata: Local<v8::Value> = v8::Integer::new(scope, wslot).into();

    let f_b64d = make_native_fn(scope, cb_base64_to_u8, "_base64ToUint8Array", 1, None).unwrap();
    let f_body = make_native_fn(scope, cb_body_to_u8, "_bodyToUint8Array", 1, None).unwrap();
    let f_b2bs = make_native_fn(
        scope,
        cb_bytes_to_binary_string,
        "_bytesToBinaryString",
        1,
        None,
    )
    .unwrap();
    let f_b2b64 = make_native_fn(scope, cb_bytes_to_base64, "_bytesToBase64", 1, None).unwrap();
    let f_cat = make_native_fn(scope, cb_concat_bytes, "_concatBytes", 1, None).unwrap();
    let f_ab = make_native_fn(
        scope,
        cb_array_buffer_from_bytes,
        "_arrayBufferFromBytes",
        1,
        None,
    )
    .unwrap();
    let f_wasm = mk_fn(
        scope,
        cb_install_wasm_streaming,
        "_installWasmStreamingFallback",
        0,
        wdata,
    );
    let f_data = make_native_fn(scope, cb_data_url_bytes, "_dataUrlBytes", 1, None).unwrap();
    let f_race = make_native_fn(scope, cb_race_abort_signal, "_raceAbortSignal", 2, None).unwrap();
    let f_rec = make_native_fn(
        scope,
        cb_record_fetch_timing,
        "__recordFetchTiming",
        5,
        None,
    )
    .unwrap();

    install_hidden_val(scope, global, "__recordFetchTiming", f_rec.into());
    install_hidden_val(scope, global, "_arrayBufferFromBytes", f_ab.into());
    install_hidden_val(scope, global, "_base64ToUint8Array", f_b64d.into());
    install_hidden_val(scope, global, "_bodyToUint8Array", f_body.into());
    install_hidden_val(scope, global, "_bytesToBase64", f_b2b64.into());
    install_hidden_val(scope, global, "_bytesToBinaryString", f_b2bs.into());
    install_hidden_val(scope, global, "_concatBytes", f_cat.into());
    install_hidden_val(scope, global, "_dataUrlBytes", f_data.into());
    install_hidden_val(
        scope,
        global,
        "_installWasmStreamingFallback",
        f_wasm.into(),
    );
    install_hidden_val(scope, global, "_raceAbortSignal", f_race.into());

    do_install_wasm_streaming_fallback(scope, global, wslot);
}

// =========================================================================
// Shared FormData multipart serializer & Fetch/CORS response-header filter
// =========================================================================

pub(super) enum MultipartPartVal {
    Text(Vec<u8>),
    Blob {
        escaped_filename: Vec<u8>,
        content_type: String,
        bytes: Vec<u8>,
    },
}

pub(super) struct MultipartPart {
    pub(super) escaped_name: Vec<u8>,
    pub(super) value: MultipartPartVal,
}

pub(super) fn normalize_multipart_newlines(s: &str) -> String {
    if !s.bytes().any(|b| matches!(b, b'\r' | b'\n')) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                out.push_str("\r\n");
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
            }
            '\n' => out.push_str("\r\n"),
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn escape_multipart_name(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\n' => out.extend_from_slice(b"%0A"),
            b'\r' => out.extend_from_slice(b"%0D"),
            b'"' => out.extend_from_slice(b"%22"),
            _ => out.push(b),
        }
    }
    out
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

fn multipart_boundary_collides(parts: &[MultipartPart], boundary: &str) -> bool {
    let needle = boundary.as_bytes();
    parts.iter().any(|p| {
        contains_subslice(&p.escaped_name, needle)
            || match &p.value {
                MultipartPartVal::Text(v) => contains_subslice(v, needle),
                MultipartPartVal::Blob {
                    escaped_filename,
                    content_type,
                    bytes,
                } => {
                    contains_subslice(escaped_filename, needle)
                        || content_type.contains(boundary)
                        || contains_subslice(bytes, needle)
                }
            }
    })
}

pub(super) fn serialize_multipart_parts(
    parts: &[MultipartPart],
    base_boundary: &str,
) -> (Vec<u8>, String) {
    let mut salt = 0u64;
    let boundary = loop {
        let cand = if salt == 0 {
            base_boundary.to_string()
        } else {
            format!("{base_boundary}_{salt:x}")
        };
        if !multipart_boundary_collides(parts, &cand) {
            break cand;
        }
        salt = salt.wrapping_add(1);
    };
    let mut raw: Vec<u8> = Vec::new();
    for p in parts {
        raw.extend_from_slice(b"--");
        raw.extend_from_slice(boundary.as_bytes());
        raw.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        raw.extend_from_slice(&p.escaped_name);
        raw.push(b'"');
        match &p.value {
            MultipartPartVal::Text(val_bytes) => {
                raw.extend_from_slice(b"\r\n\r\n");
                raw.extend_from_slice(val_bytes);
                raw.extend_from_slice(b"\r\n");
            }
            MultipartPartVal::Blob {
                escaped_filename,
                content_type,
                bytes,
            } => {
                raw.extend_from_slice(b"; filename=\"");
                raw.extend_from_slice(escaped_filename);
                raw.extend_from_slice(b"\"\r\nContent-Type: ");
                raw.extend_from_slice(content_type.as_bytes());
                raw.extend_from_slice(b"\r\n\r\n");
                raw.extend_from_slice(bytes);
                raw.extend_from_slice(b"\r\n");
            }
        }
    }
    raw.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (raw, boundary)
}

/// Iterate a JS `FormData` object's `.entries()` and serialize it into
/// `multipart/form-data` bytes + collision-free boundary, shared by `fetch()`
/// and `XMLHttpRequest.send()`.
pub(super) fn serialize_formdata_multipart(
    scope: &mut v8::PinScope<'_, '_>,
    fd_val: Local<'_, v8::Value>,
    base_boundary: &str,
) -> (Vec<u8>, String) {
    let mut parts: Vec<MultipartPart> = Vec::new();
    if let Ok(fd_obj) = Local::<v8::Object>::try_from(fd_val) {
        if let Some(it) = call_method(scope, fd_obj, "entries", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            const MAX_MP_PARTS: usize = 65_536;
            const MAX_MP_BYTES: usize = 128 * 1024 * 1024;
            let mut mp_bytes = 0usize;
            while let Some(step) = call_method(scope, it, "next", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if parts.len() >= MAX_MP_PARTS
                    || mp_bytes > MAX_MP_BYTES
                    || ((parts.len() & 0x3ff) == 0 && scope.is_execution_terminating())
                {
                    break;
                }
                if get_prop(scope, step, "done").is_some_and(|v| v.boolean_value(scope)) {
                    break;
                }
                let Some(pair) = get_prop(scope, step, "value")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                else {
                    continue;
                };
                let raw_k = pair
                    .get_index(scope, 0)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let norm_k = normalize_multipart_newlines(&raw_k);
                let escaped_name = escape_multipart_name(norm_k.as_bytes());
                let v = pair
                    .get_index(scope, 1)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let blob_pair = Local::<v8::Object>::try_from(v).ok().and_then(|vo| {
                    let bb = get_prop(scope, vo, "_bytes")
                        .filter(|b| b.is_uint8_array())
                        .map(|b| read_bytes_from_val(scope, b))?;
                    Some((vo, bb))
                });
                if let Some((vo, bb)) = blob_pair {
                    // Per HTML multipart serialization, filenames are escaped
                    // without normalizing bare \n or \r to \r\n first.
                    let fname = get_prop(scope, vo, "name")
                        .filter(|x| !x.is_null_or_undefined())
                        .map(|x| x.to_rust_string_lossy(scope))
                        .unwrap_or_else(|| "blob".to_string());
                    let escaped_filename = escape_multipart_name(fname.as_bytes());
                    let ftype = get_prop(scope, vo, "type")
                        .filter(|x| x.boolean_value(scope))
                        .map(|x| x.to_rust_string_lossy(scope))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "application/octet-stream".to_string());
                    mp_bytes = mp_bytes.saturating_add(bb.len());
                    parts.push(MultipartPart {
                        escaped_name,
                        value: MultipartPartVal::Blob {
                            escaped_filename,
                            content_type: ftype,
                            bytes: bb,
                        },
                    });
                } else {
                    let vs = v.to_rust_string_lossy(scope);
                    let norm_v = normalize_multipart_newlines(&vs);
                    let tb = norm_v.into_bytes();
                    mp_bytes = mp_bytes.saturating_add(tb.len());
                    parts.push(MultipartPart {
                        escaped_name,
                        value: MultipartPartVal::Text(tb),
                    });
                }
            }
        }
    }
    serialize_multipart_parts(&parts, base_boundary)
}

const CORS_SAFELISTED_RESPONSE_HEADERS: &[&str] = &[
    "cache-control",
    "content-language",
    "content-length",
    "content-type",
    "expires",
    "last-modified",
    "pragma",
];

/// Filter wire response headers per Fetch §4.1.2 (`basic`) / §4.1.3 (`cors`):
/// always strips `Set-Cookie` / `Set-Cookie2`, and for `cors` responses keeps
/// only CORS-safelisted response headers plus headers named by
/// `Access-Control-Expose-Headers` (honoring `*` wildcard only when
/// `!credentials_include`).
pub(super) fn filter_fetch_response_headers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw_hdrs: Local<'_, v8::Object>,
    cors_tainted: bool,
    credentials_include: bool,
) -> Local<'s, v8::Object> {
    let out = v8::Object::new(scope);
    let Some(keys) = raw_hdrs.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return out;
    };
    let mut entries: Vec<(String, String, Local<'s, v8::Value>)> = Vec::new();
    let mut exposed_extra: Vec<String> = Vec::new();
    let mut wildcard = false;
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(val) = raw_hdrs.get(scope, k) else {
            continue;
        };
        let key_str = k.to_rust_string_lossy(scope);
        let lower = key_str.to_ascii_lowercase();
        if cors_tainted && lower == "access-control-expose-headers" {
            let expose_val = val.to_rust_string_lossy(scope);
            let mut valid = true;
            let mut parsed: Vec<String> = Vec::new();
            let mut saw_wildcard = false;
            for tok in expose_val.split(',') {
                let raw = tok.trim_matches([' ', '\t']);
                if raw.is_empty() {
                    continue;
                }
                let is_tchar = |b: u8| {
                    b.is_ascii_alphanumeric()
                        || matches!(
                            b,
                            b'!' | b'#'
                                | b'$'
                                | b'%'
                                | b'&'
                                | b'\''
                                | b'*'
                                | b'+'
                                | b'-'
                                | b'.'
                                | b'^'
                                | b'_'
                                | b'`'
                                | b'|'
                                | b'~'
                        )
                };
                if !raw.bytes().all(is_tchar) {
                    valid = false;
                    break;
                }
                let name = raw.to_ascii_lowercase();
                if name == "*" && !credentials_include {
                    saw_wildcard = true;
                } else if !parsed.contains(&name) {
                    parsed.push(name);
                }
            }
            if valid {
                if saw_wildcard {
                    wildcard = true;
                }
                for name in parsed {
                    if !exposed_extra.contains(&name) {
                        exposed_extra.push(name);
                    }
                }
            } else {
                exposed_extra.clear();
                wildcard = false;
            }
        }
        entries.push((key_str, lower, val));
    }
    for (orig_key, lower, val) in entries {
        if matches!(lower.as_str(), "set-cookie" | "set-cookie2") {
            continue;
        }
        if cors_tainted
            && !wildcard
            && !CORS_SAFELISTED_RESPONSE_HEADERS.contains(&lower.as_str())
            && !exposed_extra.contains(&lower)
        {
            continue;
        }
        set_prop(scope, out, &orig_key, val);
    }
    out
}
