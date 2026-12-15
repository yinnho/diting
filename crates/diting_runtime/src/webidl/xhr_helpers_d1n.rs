//! Phase D1n-3b: Pure-Rust XHR decoding (BOM + overrideMime + UTF-8 JSON),
//! `responseXML` / `responseType="document"` DOM parsing, `blob:` HTTP Range
//! slicing, send-body validation (`SharedArrayBuffer` / `toString()`),
//! `window.stop()` abort hook, and shared XHR response-clearing/upload helpers.

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::xhr_d1n::{
    clear_timeout_timer, fire_xhr_event, fire_xhr_progress_event, lift_slot, set_ready_state,
    throw_dom_exception,
};
use v8::{FunctionCallbackArguments, Local, ReturnValue};

/// Parse `overrideMimeType(raw)` per WHATWG XHR §4.5.3:
/// Returns `(effective_override_mime, optional_override_charset)`.
/// If `raw` cannot be parsed as a valid `type/subtype` MIME type, it overrides
/// the MIME type to `"application/octet-stream"` with NO charset override.
pub(super) fn xhr_parse_override_mime(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    let essence = trimmed.split(';').next().unwrap_or("").trim();
    let valid = essence.split_once('/').is_some_and(|(t, sub)| {
        let t = t.trim();
        let sub = sub.trim();
        !t.is_empty()
            && !sub.is_empty()
            && !sub.contains('/')
            && super::headers_api::is_http_token(t)
            && super::headers_api::is_http_token(sub)
    });
    if !valid {
        return ("application/octet-stream".to_string(), String::new());
    }
    let cs = super::xhr_gate_d1n::extract_charset(trimmed);
    (trimmed.to_string(), cs)
}

pub(super) fn effective_xhr_mime(
    scope: &mut v8::PinScope<'_, '_>,
    bag: Option<Local<'_, v8::Object>>,
    content_type: &str,
) -> String {
    if let Some(om) = bag
        .and_then(|b| get_prop(scope, b, "overrideMime"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.trim().is_empty())
    {
        return om;
    }
    content_type.to_string()
}

/// Decode XHR response bytes per WHATWG XHR §4.7.2 & Encoding §7:
/// 1. BOM sniff (`EF BB BF` UTF-8, `FF FE` UTF-16LE, `FE FF` UTF-16BE) takes precedence.
/// 2. Otherwise use `overrideMimeType`'s `charset=` (if valid) else `Content-Type`'s `charset=`.
/// 3. Fallback to UTF-8.
pub(super) fn decode_xhr_bytes_with_bom_and_charset<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bytes: Local<'_, v8::Value>,
    content_type: &str,
    bag: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::String> {
    let raw_head = if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bytes) {
        let n = view.byte_length().min(3);
        let mut head = [0u8; 3];
        if n > 0 {
            view.copy_contents(&mut head[..n]);
        }
        (n, head)
    } else {
        (0, [0u8; 3])
    };
    let bom_label: Option<&str> = if raw_head.0 >= 3 && raw_head.1 == [0xEF, 0xBB, 0xBF] {
        Some("utf-8")
    } else if raw_head.0 >= 2 && raw_head.1[0] == 0xFF && raw_head.1[1] == 0xFE {
        Some("utf-16le")
    } else if raw_head.0 >= 2 && raw_head.1[0] == 0xFE && raw_head.1[1] == 0xFF {
        Some("utf-16be")
    } else {
        None
    };
    let td_ctor = get_prop(scope, global, "TextDecoder")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let Some(ctor) = td_ctor {
        let mut candidates: Vec<String> = Vec::new();
        if let Some(b) = bom_label {
            candidates.push(b.to_string());
        } else {
            if let Some(oc) = bag
                .and_then(|b| get_prop(scope, b, "overrideCharset"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
            {
                candidates.push(oc);
            }
            let ct_cs = super::xhr_gate_d1n::extract_charset(content_type);
            if !ct_cs.is_empty() {
                candidates.push(ct_cs);
            }
            if candidates.is_empty() {
                let eff_m = effective_xhr_mime(scope, bag, content_type);
                let eff_e = eff_m
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let is_doc_mime = eff_e.is_empty()
                    || eff_e == "text/html"
                    || eff_e == "text/xml"
                    || eff_e == "application/xml"
                    || eff_e.ends_with("+xml");
                if is_doc_mime {
                    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bytes) {
                        let n = view.byte_length().min(512);
                        let mut buf = vec![0u8; n];
                        if n > 0 {
                            view.copy_contents(&mut buf);
                            if let Some(sniffed) = sniff_doc_decl_charset(&buf) {
                                candidates.push(sniffed);
                            }
                        }
                    }
                }
            }
        }
        for label in candidates {
            let is_utf8 = label.eq_ignore_ascii_case("utf-8") || label.eq_ignore_ascii_case("utf8");
            if is_utf8 {
                break;
            }
            // WHATWG Encoding §4.2: the "replacement" encoding is rejected by
            // `TextDecoder` but still valid for XHR/document decoding (non-empty -> U+FFFD).
            let is_replacement = get_prop(scope, global, "_OPS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ops| {
                    let lv = v8_str(scope, &label);
                    call_method(scope, ops, "op_encoding_for_label", &[lv.into()])
                })
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "replacement");
            if is_replacement {
                let len = Local::<v8::ArrayBufferView>::try_from(bytes)
                    .map(|v| v.byte_length())
                    .unwrap_or(0);
                return v8_str(scope, if len == 0 { "" } else { "\u{FFFD}" });
            }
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

/// WHATWG XHR §4.7.3: JSON responses ALWAYS decode raw bytes as UTF-8,
/// ignoring any `charset=` parameter in `Content-Type` or `overrideMimeType`.
pub(super) fn parse_xhr_json_utf8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    buf: Local<'_, v8::Value>,
    fallback_text: Local<'_, v8::String>,
) -> Local<'s, v8::Value> {
    let utf8_str: Local<v8::String> = {
        let u8_v: Option<Local<v8::Value>> = if buf.is_uint8_array() {
            Some(buf)
        } else if buf.is_array_buffer() {
            get_prop(scope, global, "Uint8Array")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[buf]))
                .map(Into::into)
        } else {
            None
        };
        u8_v.and_then(|u8a| {
            let ctor = get_prop(scope, global, "TextDecoder")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            v8::tc_scope!(let tc, scope);
            ctor.new_instance(tc, &[])
                .and_then(|td| call_method(tc, td, "decode", &[u8a]))
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
        })
        .unwrap_or(fallback_text)
    };
    v8::tc_scope!(let tc, scope);
    v8::json::parse(tc, utf8_str).unwrap_or_else(|| v8::null(tc).into())
}

fn is_valid_mime_essence(essence: &str) -> bool {
    essence.split_once('/').is_some_and(|(t, sub)| {
        let t = t.trim();
        let sub = sub.trim();
        !t.is_empty()
            && !sub.is_empty()
            && !sub.contains('/')
            && super::headers_api::is_http_token(t)
            && super::headers_api::is_http_token(sub)
    })
}

/// Sniff `<?xml ... encoding="..."?>` or `<meta charset="...">` from the head
/// of a document payload when no BOM or header charset was provided.
fn sniff_doc_decl_charset(bytes: &[u8]) -> Option<String> {
    let head = std::str::from_utf8(&bytes[..bytes.len().min(512)]).ok()?;
    let low = head.to_ascii_lowercase();
    if let Some(xml_pos) = low.find("<?xml") {
        if let Some(end) = low[xml_pos..].find("?>") {
            let decl = &head[xml_pos..xml_pos + end];
            let decl_low = &low[xml_pos..xml_pos + end];
            if let Some(ep) = decl_low.find("encoding") {
                let rest = decl[ep + 8..].trim_start();
                if let Some(rest) = rest.strip_prefix('=') {
                    let rest = rest.trim_start();
                    let q = rest.as_bytes().first().copied();
                    if q == Some(b'"') || q == Some(b'\'') {
                        let qc = q.unwrap() as char;
                        let inner = &rest[1..];
                        if let Some(e) = inner.find(qc) {
                            let label = inner[..e].trim();
                            if !label.is_empty() {
                                return Some(label.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(mp) = low.find("charset=") {
        let rest = &head[mp + 8..];
        let rest = rest.trim_start_matches(['"', '\'', ' ']);
        let end = rest
            .find(['"', '\'', ';', '>', ' ', '\t', '\r', '\n'])
            .unwrap_or(rest.len());
        let label = rest[..end].trim();
        if !label.is_empty() {
            return Some(label.to_string());
        }
    }
    None
}

/// WHATWG XHR §4.6.3: Serialize a `Document` passed to `xhr.send(doc)`:
/// - HTML document -> HTML serialization + default `text/html;charset=UTF-8`
/// - XML document -> `XMLSerializer` + default `application/xml;charset=UTF-8`
///
/// Lone UTF-16 surrogates are replaced with U+FFFD via UTF-8 conversion.
pub(super) fn serialize_xhr_document(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    body: Local<'_, v8::Value>,
) -> Option<(String, &'static str)> {
    if !body.is_object()
        || !super::value_families::is_instance_of_global(scope, global, body, "Document")
    {
        return None;
    }
    let doc = Local::<v8::Object>::try_from(body).ok()?;
    let ctype = get_prop(scope, doc, "contentType")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    let is_html = ctype == "text/html"
        || (ctype.is_empty()
            && super::value_families::is_instance_of_global(scope, global, body, "HTMLDocument"));
    if is_html {
        let mut out = String::new();
        let mut serialized_children = false;
        if let Some(cn) =
            get_prop(scope, doc, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, cn, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if len > 0 {
                serialized_children = true;
                for i in 0..len {
                    let Some(node) = cn
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let ntype = get_prop(scope, node, "nodeType")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    match ntype {
                        10 => {
                            let nm = get_prop(scope, node, "name")
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_else(|| "html".to_string());
                            out.push_str("<!DOCTYPE ");
                            out.push_str(&nm);
                            out.push('>');
                        }
                        1 => {
                            if let Some(oh) =
                                get_prop(scope, node, "outerHTML").filter(|v| v.is_string())
                            {
                                out.push_str(&oh.to_rust_string_lossy(scope));
                            }
                        }
                        8 => {
                            let d = get_prop(scope, node, "data")
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            out.push_str("<!--");
                            out.push_str(&d);
                            out.push_str("-->");
                        }
                        7 => {
                            let t = get_prop(scope, node, "target")
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            let d = get_prop(scope, node, "data")
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            out.push_str("<?");
                            out.push_str(&t);
                            out.push(' ');
                            out.push_str(&d);
                            out.push('>');
                        }
                        _ => {}
                    }
                }
            }
        }
        if !serialized_children {
            if let Some(de) = get_prop(scope, doc, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(oh) = get_prop(scope, de, "outerHTML").filter(|v| v.is_string()) {
                    out.push_str(&oh.to_rust_string_lossy(scope));
                }
            }
        }
        return Some((out, "text/html;charset=UTF-8"));
    }
    let ser = get_prop(scope, global, "XMLSerializer")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))
        .and_then(|s| call_method(scope, s, "serializeToString", &[body]))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    Some((ser, "application/xml;charset=UTF-8"))
}

/// WHATWG XHR §4.7.3: Build the Document for `responseXML` / `responseType === "document"`.
pub(super) fn parse_xhr_document<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: Local<'_, v8::String>,
    eff_ct: &str,
    rtype: &str,
    response_url: &str,
) -> Local<'s, v8::Value> {
    let raw_essence = eff_ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let essence = if raw_essence.is_empty() || !is_valid_mime_essence(&raw_essence) {
        "text/xml".to_string()
    } else {
        raw_essence
    };
    let is_html = rtype == "document" && essence == "text/html";
    let is_xml = (rtype.is_empty() || rtype == "document")
        && (essence == "text/xml" || essence == "application/xml" || essence.ends_with("+xml"));
    if !is_html && !is_xml {
        return v8::null(scope).into();
    }
    let Some(dp_ctor) =
        get_prop(scope, global, "DOMParser").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return v8::null(scope).into();
    };
    let mime_arg = if is_html {
        "text/html"
    } else {
        essence.as_str()
    };
    v8::tc_scope!(let tc, scope);
    let Some(dp) = dp_ctor.new_instance(tc, &[]) else {
        return v8::null(tc).into();
    };
    if is_xml && text.to_rust_string_lossy(tc).trim().is_empty() {
        return v8::null(tc).into();
    }
    let mv = v8_str(tc, mime_arg);
    let Some(doc) = call_method(tc, dp, "parseFromString", &[text.into(), mv.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return v8::null(tc).into();
    };
    if tc.has_caught() {
        tc.reset();
        return v8::null(tc).into();
    }
    if is_xml {
        let pe = v8_str(tc, "parsererror");
        let has_err = call_method(tc, doc, "getElementsByTagName", &[pe.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|list| get_prop(tc, list, "length"))
            .and_then(|v| v.uint32_value(tc))
            .is_some_and(|n| n > 0);
        let has_root =
            get_prop(tc, doc, "documentElement").is_some_and(|v| !v.is_null_or_undefined());
        if has_err || !has_root {
            return v8::null(tc).into();
        }
    }
    if !response_url.is_empty() {
        let uv = v8_str(tc, response_url);
        super::htmlelem_core_d2::def_own_hidden(tc, doc, "_url", uv.into());
    }
    doc.into()
}

pub(super) fn xhr_empty_response_for_type<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rtype: &str,
) -> Local<'s, v8::Value> {
    if rtype.is_empty() || rtype == "text" {
        v8_str(scope, "").into()
    } else {
        v8::null(scope).into()
    }
}

pub(super) fn xhr_clear_response_fields(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    if let Some(xs) = lift_slot(scope, global, xhr) {
        let rtype = get_prop(scope, xs, "responseType")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let z = v8::Integer::new(scope, 0);
        let emp = v8_str(scope, "");
        let null_v: Local<v8::Value> = v8::null(scope).into();
        let resp_v = xhr_empty_response_for_type(scope, &rtype);
        set_prop(scope, xs, "status", z.into());
        set_prop(scope, xs, "statusText", emp.into());
        set_prop(scope, xs, "responseText", emp.into());
        set_prop(scope, xs, "responseURL", emp.into());
        set_prop(scope, xs, "responseXML", null_v);
        set_prop(scope, xs, "response", resp_v);
    }
    let eh = v8::Object::new(scope);
    set_prop(scope, bag, "responseHeaders", eh.into());
}

/// WHATWG XHR §4.6.3: Check whether `xhr.upload` has any registered event
/// listeners (`addEventListener` or `on*` event handler properties) at `send()` time.
pub(super) fn xhr_upload_has_listeners(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
) -> bool {
    let Some(upload) = lift_slot(scope, global, xhr)
        .and_then(|xs| get_prop(scope, xs, "upload"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if crate::native::event_target::has_any_listeners(scope, upload) {
        return true;
    }
    for prop in [
        "onloadstart",
        "onprogress",
        "onabort",
        "onerror",
        "onload",
        "ontimeout",
        "onloadend",
    ] {
        if get_prop(scope, upload, prop).is_some_and(|v| v.is_function()) {
            return true;
        }
    }
    false
}

/// Finish any in-flight `xhr.upload` event sequence (`"load"`, `"abort"`, `"error"`, `"timeout"`).
pub(super) fn xhr_finish_upload_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    kind: &str,
) {
    let was_upload = get_prop(scope, bag, "uploadActive").is_some_and(|v| v.boolean_value(scope));
    if !was_upload {
        return;
    }
    let fv = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "uploadActive", fv.into());
    let Some(upload) = lift_slot(scope, global, xhr)
        .and_then(|xs| get_prop(scope, xs, "upload"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let total = get_prop(scope, bag, "uploadTotal")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if kind == "load" {
        let comp = total > 0.0;
        fire_xhr_progress_event(scope, global, upload, "progress", total, total, comp);
        if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope)) {
            return;
        }
        fire_xhr_progress_event(scope, global, upload, "load", total, total, comp);
        if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope)) {
            return;
        }
        fire_xhr_progress_event(scope, global, upload, "loadend", total, total, comp);
    } else {
        fire_xhr_progress_event(scope, global, upload, kind, 0.0, 0.0, false);
        fire_xhr_progress_event(scope, global, upload, "loadend", 0.0, 0.0, false);
    }
}

/// Validate `xhr.open()` URL against the active base URL (XHR §4.5.1).
pub(super) fn xhr_validate_open_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_s: &str,
) -> bool {
    let inc = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let base_s = super::iframe_nav_d1n::window_base_url(scope, global, inc);
    let ok = {
        v8::tc_scope!(let tc, scope);
        let Some(uc) =
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return true;
        };
        let uv = v8_str(tc, url_s);
        let bv = v8_str(tc, &base_s);
        let inst = if base_s.is_empty() || base_s == "about:blank" {
            uc.new_instance(tc, &[uv.into()])
        } else {
            uc.new_instance(tc, &[uv.into(), bv.into()])
        };
        let caught = tc.has_caught();
        if caught {
            tc.reset();
        }
        inst.is_some() && !caught
    };
    if !ok {
        throw_dom_exception(
            scope,
            global,
            &format!("Failed to execute 'open' on 'XMLHttpRequest': Invalid URL '{url_s}'."),
            "SyntaxError",
        );
    }
    ok
}

/// Validate `xhr.send(body)` against WebIDL `XMLHttpRequestBodyInit`:
/// reject `SharedArrayBuffer` / views backed by `SharedArrayBuffer` with `TypeError`,
/// and validate `ToString` coercion for plain ES objects.
pub(super) fn xhr_validate_send_body(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    body: Local<'_, v8::Value>,
) -> bool {
    if body.is_null_or_undefined() || body.is_string() {
        return true;
    }
    if body.is_shared_array_buffer() {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'send' on 'XMLHttpRequest': The provided ArrayBufferView value must not be shared.",
        );
        return false;
    }
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(body) {
        if let Some(buf_v) = get_prop(scope, view.into(), "buffer") {
            if buf_v.is_shared_array_buffer() {
                super::convert::throw_type_error(
                    scope,
                    "Failed to execute 'send' on 'XMLHttpRequest': The provided ArrayBufferView value must not be shared.",
                );
                return false;
            }
        }
        return true;
    }
    if body.is_array_buffer() {
        return true;
    }
    for ctor_name in ["Blob", "FormData", "URLSearchParams", "Document"] {
        if let Some(ctor) =
            get_prop(scope, global, ctor_name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if super::event_hooks_d1j::is_instance_of_ctor(scope, body, ctor) {
                return true;
            }
        }
    }
    // WebIDL USVString conversion: throws TypeError if toString() returns non-primitive or throws.
    if body.is_symbol() {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'send' on 'XMLHttpRequest': Cannot convert a Symbol value to a string",
        );
        return false;
    }
    body.to_string(scope).is_some()
}

pub(super) fn xhr_register_stop_hook(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    xhr_unregister_stop_hook(scope, global, bag);
    let hk_key = v8_str(scope, "__diting_onStop");
    let hooks = match global
        .get(scope, hk_key.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            let _ = global.define_own_property(
                scope,
                hk_key.into(),
                s.into(),
                v8::PropertyAttribute::DONT_ENUM,
            );
            s
        }
    };
    let seq = get_prop(scope, bag, "seq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let data = v8::Array::new(scope, 3);
    data.set_index(scope, 0, xhr.into());
    data.set_index(scope, 1, bag.into());
    let sv = v8::Integer::new(scope, seq);
    data.set_index(scope, 2, sv.into());
    if let Some(cb) = v8::Function::builder(
        |sc: &mut v8::PinScope<'_, '_>,
         args: FunctionCallbackArguments<'_>,
         _rv: ReturnValue<'_>| {
            let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
                return;
            };
            let (Some(x), Some(b)) = (
                arr.get_index(sc, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                arr.get_index(sc, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            let exp_seq = arr
                .get_index(sc, 2)
                .and_then(|v| v.int32_value(sc))
                .unwrap_or(0);
            let cur_seq = get_prop(sc, b, "seq")
                .and_then(|v| v.int32_value(sc))
                .unwrap_or(0);
            let rs = get_prop(sc, x, "readyState")
                .and_then(|v| v.int32_value(sc))
                .unwrap_or(0);
            if cur_seq != exp_seq
                || get_prop(sc, b, "aborted").is_some_and(|v| v.boolean_value(sc))
                || rs == 4
            {
                return;
            }
            let gl = sc.get_current_context().global(sc);
            let tv = v8::Boolean::new(sc, true);
            set_prop(sc, b, "stopPending", tv.into());
            clear_timeout_timer(sc, gl, b);
            super::xhr_gate_d1n::abort_xhr_controller(sc, b);
            // XHR / HTML stop(): abort the in-flight fetch via a queued task so
            // readyState remains OPENED synchronously and a subsequent open() cancels it.
            if let Some(task) = v8::Function::builder(
                |sc2: &mut v8::PinScope<'_, '_>,
                 a2: FunctionCallbackArguments<'_>,
                 _rv2: ReturnValue<'_>| {
                    let Ok(arr2) = Local::<v8::Array>::try_from(a2.data()) else {
                        return;
                    };
                    let (Some(x2), Some(b2)) = (
                        arr2.get_index(sc2, 0)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                        arr2.get_index(sc2, 1)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ) else {
                        return;
                    };
                    let es = arr2
                        .get_index(sc2, 2)
                        .and_then(|v| v.int32_value(sc2))
                        .unwrap_or(0);
                    let cs = get_prop(sc2, b2, "seq")
                        .and_then(|v| v.int32_value(sc2))
                        .unwrap_or(0);
                    let rs2 = get_prop(sc2, x2, "readyState")
                        .and_then(|v| v.int32_value(sc2))
                        .unwrap_or(0);
                    if cs != es
                        || get_prop(sc2, b2, "aborted").is_some_and(|v| v.boolean_value(sc2))
                        || rs2 == 4
                    {
                        return;
                    }
                    let gl2 = sc2.get_current_context().global(sc2);
                    xhr_abort_impl(sc2, gl2, x2, b2);
                },
            )
            .data(arr.into())
            .build(sc)
            {
                let z = v8::Integer::new(sc, 0);
                let _ = call_global(sc, gl, "setTimeout", &[task.into(), z.into()]);
            }
        },
    )
    .data(data.into())
    .build(scope)
    {
        let _ = hooks.add(scope, cb.into());
        set_prop(scope, bag, "stopHook", cb.into());
    }
}

pub(super) fn xhr_unregister_stop_hook(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    if let Some(cb) = get_prop(scope, bag, "stopHook").filter(|v| v.is_function()) {
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, bag, "stopHook", nv);
        let hk_key = v8_str(scope, "__diting_onStop");
        if let Some(hooks) = global
            .get(scope, hk_key.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let _ = hooks.delete(scope, cb);
        }
    }
}

/// Parse single byte-range specifier (`bytes=start-end`, `bytes=start-`, `bytes=-suffix`)
/// for `blob:` URL Range requests (Fetch §4.2 / RFC 9110 §14.1.2).
/// Per Fetch §4.2, any malformed, multi-range, or unsatisfiable Range header on a
/// `blob:` URL produces a network error (`Err(())`).
pub(super) fn parse_blob_range_header(
    range_val: &str,
    total_len: usize,
) -> Result<(usize, usize), ()> {
    let trimmed = range_val.trim();
    let rest_after_bytes = trimmed
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("bytes"))
        .map(|_| &trimmed[5..])
        .ok_or(())?;
    let rest_after_ws = rest_after_bytes.trim_start_matches([' ', '\t']);
    let spec = rest_after_ws.strip_prefix('=').ok_or(())?.trim();
    if spec.contains(',') {
        return Err(());
    }
    let (start_s, end_s) = spec.split_once('-').ok_or(())?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() && end_s.is_empty() {
        return Err(());
    }
    if start_s.is_empty() {
        if !end_s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        let suffix: usize = end_s.parse().map_err(|_| ())?;
        if suffix == 0 || total_len == 0 {
            return Err(());
        }
        let start = total_len.saturating_sub(suffix);
        return Ok((start, total_len - 1));
    }
    if !start_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let start: usize = start_s.parse().map_err(|_| ())?;
    if end_s.is_empty() {
        if start >= total_len {
            return Err(());
        }
        return Ok((start, total_len - 1));
    }
    if !end_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let end: usize = end_s.parse().map_err(|_| ())?;
    if start > end || start >= total_len {
        return Err(());
    }
    let clamped_end = end.min(total_len - 1);
    Ok((start, clamped_end))
}

/// Complete `xhr.abort()` state machine per WHATWG XHR §4.6.4.
pub(super) fn xhr_abort_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    let t = v8::Boolean::new(scope, true);
    let f = v8::Boolean::new(scope, false);
    let was_sent = get_prop(scope, bag, "sent").is_some_and(|v| v.boolean_value(scope));
    let rs = get_prop(scope, xhr, "readyState")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    set_prop(scope, bag, "aborted", t.into());
    set_prop(scope, bag, "sent", f.into());
    xhr_unregister_stop_hook(scope, global, bag);
    super::xhr_gate_d1n::abort_xhr_controller(scope, bag);

    if (rs == 1 && was_sent) || rs == 2 || rs == 3 {
        let abort_seq = get_prop(scope, bag, "seq")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        xhr_clear_response_fields(scope, global, xhr, bag);
        set_ready_state(scope, global, xhr, 4);
        let seq_now = get_prop(scope, bag, "seq")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if seq_now == abort_seq {
            xhr_finish_upload_events(scope, global, xhr, bag, "abort");
        }
        let seq_now2 = get_prop(scope, bag, "seq")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if seq_now2 == abort_seq {
            fire_xhr_event(scope, global, xhr, "abort");
            fire_xhr_event(scope, global, xhr, "loadend");
        }
        let seq_now3 = get_prop(scope, bag, "seq")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if seq_now3 == abort_seq {
            if let Some(xs) = lift_slot(scope, global, xhr) {
                let z = v8::Integer::new(scope, 0);
                set_prop(scope, xs, "readyState", z.into());
            }
        }
    } else if rs == 4 {
        xhr_clear_response_fields(scope, global, xhr, bag);
        if let Some(xs) = lift_slot(scope, global, xhr) {
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, xs, "readyState", z.into());
        }
    }
    // XHR §4.6.4: when readyState is UNSENT (0) or OPENED (1) with send() flag unset,
    // abort() leaves readyState unchanged and fires no events.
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

pub(super) fn xhr_open_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
) {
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
            &format!(
                "Failed to execute 'open' on 'XMLHttpRequest': '{m_raw}' is not a valid HTTP method."
            ),
            "SyntaxError",
        );
        return;
    }
    let up = m_raw.to_ascii_uppercase();
    if matches!(up.as_str(), "CONNECT" | "TRACE" | "TRACK") {
        throw_dom_exception(
            scope,
            global,
            &format!(
                "Failed to execute 'open' on 'XMLHttpRequest': '{m_raw}' HTTP method is insecure."
            ),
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
    if !xhr_validate_open_url(scope, global, &url_s) {
        return;
    }
    let is_async = if args.get(2).is_undefined() {
        true
    } else {
        args.get(2).boolean_value(scope)
    };
    // WebIDL USVString conversion for optional username (arg 3) & password (arg 4).
    if args.length() >= 4
        && !args.get(3).is_null_or_undefined()
        && args.get(3).to_string(scope).is_none()
    {
        return;
    }
    if args.length() >= 5
        && !args.get(4).is_null_or_undefined()
        && args.get(4).to_string(scope).is_none()
    {
        return;
    }
    let is_worker_xhr =
        super::v8_util::get_priv_bool(scope, this, super::v8_util::PRIV_XHR_IS_WORKER);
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
    // XHR §4.5.1: resolve the request URL against the document base URL at open()
    // time so subsequent <base> mutations before send() do not redirect the request.
    let resolved_url = if !enc_url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:") || p.eq_ignore_ascii_case("blob:"))
    {
        let inc = super::iframe_nav_d1n::active_incumbent_window(scope, global);
        let base_s = super::iframe_nav_d1n::window_base_url(scope, global, inc);
        let mut out_u = enc_url.clone();
        v8::tc_scope!(let tc, scope);
        if let Some(uc) =
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let uv = v8_str(tc, &enc_url);
            let bv = v8_str(tc, &base_s);
            let inst = if base_s.is_empty() || base_s == "about:blank" {
                uc.new_instance(tc, &[uv.into()])
            } else {
                uc.new_instance(tc, &[uv.into(), bv.into()])
            };
            if let Some(u) = inst {
                if let Some(href) = get_prop(tc, u, "href") {
                    out_u = href.to_rust_string_lossy(tc);
                }
            }
        }
        out_u
    } else {
        enc_url.clone()
    };
    let uv = v8_str(scope, &enc_url);
    set_prop(scope, bag, "url", uv.into());
    set_prop(scope, bag, "rawUrl", uv.into());
    let ruv = v8_str(scope, &resolved_url);
    set_prop(scope, bag, "resolvedUrl", ruv.into());
    // FileAPI §8.3: snapshot blob: URL entry at open() time so revoking
    // the URL between open() and send() still resolves the opened Blob.
    let null_snap: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, bag, "_blobSnap", null_snap);
    if enc_url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("blob:"))
    {
        let (co, cp) = super::worker_d1m::context_partition_key(scope, global);
        if let Some(entry) =
            crate::worker_bridge::blob_registry_get_for_context(scope, &enc_url, &co, &cp)
        {
            let sb = v8::Object::new(scope);
            let ab = v8::ArrayBuffer::new(scope, entry.bytes.len());
            if !entry.bytes.is_empty() {
                let store = ab.get_backing_store();
                for (i, &b) in entry.bytes.iter().enumerate() {
                    store[i].set(b);
                }
            }
            if let Some(u8a) = v8::Uint8Array::new(scope, ab, 0, entry.bytes.len()) {
                set_prop(scope, sb, "_bytes", u8a.into());
                let mv = v8_str(scope, &entry.mime);
                set_prop(scope, sb, "type", mv.into());
                set_prop(scope, bag, "_blobSnap", sb.into());
            }
        }
    }
    let av = v8::Boolean::new(scope, is_async);
    set_prop(scope, bag, "async", av.into());
    let h1 = v8::Object::new(scope);
    let h2 = v8::Object::new(scope);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "headers", h1.into());
    set_prop(scope, bag, "responseHeaders", h2.into());
    set_prop(scope, bag, "aborted", f.into());
    set_prop(scope, bag, "sent", f.into());
    set_prop(scope, bag, "stopPending", f.into());
    if let Some(inc) = super::iframe_nav_d1n::active_incumbent_window(scope, global) {
        set_prop(scope, bag, "incumbentWin", inc.into());
    }
    xhr_unregister_stop_hook(scope, global, bag);
    xhr_clear_response_fields(scope, global, this, bag);
    if prev_rs != 1 {
        set_ready_state(scope, global, this, 1);
    }
}

pub(super) fn xhr_set_request_header_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
) {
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
    if ks.chars().any(|c| (c as u32) > 255) || vs_raw.chars().any(|c| (c as u32) > 255) {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': String contains non ISO-8859-1 code point.",
        );
        return;
    }
    let vs = super::headers_api::normalize_header_value(&vs_raw);
    if !super::headers_api::is_http_token(&ks)
        || vs.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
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
