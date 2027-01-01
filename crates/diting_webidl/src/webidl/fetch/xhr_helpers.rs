//! Pure-Rust XHR decoding (BOM + overrideMime + UTF-8 JSON),
//! `responseXML` / `responseType="document"` DOM parsing, `blob:` HTTP Range
//! slicing, send-body validation (`SharedArrayBuffer` / `toString()`),
//! `window.stop()` abort hook, and shared XHR response-clearing/upload helpers.

use super::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use super::xhr::{
    clear_timeout_timer, fire_xhr_event, fire_xhr_progress_event, lift_slot, set_ready_state,
};
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_str, idx_i32, idx_obj, priv_get_set, priv_set, prop_bool, prop_f64, prop_fn,
    prop_i32, prop_obj, prop_str_lossy, prop_u32, set_prop_bool, set_prop_i32, set_prop_str,
};
use v8::{FunctionCallbackArguments, Local, ReturnValue};

/// Parse `overrideMimeType(raw)` per WHATWG XHR §4.5.3:
/// Returns `(effective_override_mime, optional_override_charset)`.
/// If `raw` cannot be parsed as a valid `type/subtype` MIME type, it overrides
/// the MIME type to `"application/octet-stream"` with NO charset override.
pub(crate) fn xhr_parse_override_mime(raw: &str) -> (String, String) {
    super::xhr_resp::parse_override_mime_spec(raw)
}

pub(crate) fn effective_xhr_mime(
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

/// WHATWG XHR §4.7.2: Decode `responseText` bytes. When `responseType` is `""`,
/// an XML MIME type sniffs `<?xml ... encoding="..."?>` if no BOM or header
/// charset is present; `text/html` and `responseType === "text"` NEVER sniff.
pub(crate) fn decode_xhr_response_text<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bytes: Local<'_, v8::Value>,
    content_type: &str,
    bag: Option<Local<'_, v8::Object>>,
    rtype: &str,
) -> Local<'s, v8::String> {
    decode_xhr_bytes_inner(
        scope,
        global,
        bytes,
        content_type,
        bag,
        rtype.is_empty(),
        false,
    )
}

pub(crate) fn decode_xhr_doc_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bytes: Local<'_, v8::Value>,
    content_type: &str,
    bag: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::String> {
    decode_xhr_bytes_inner(scope, global, bytes, content_type, bag, true, true)
}

fn decode_xhr_bytes_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bytes: Local<'_, v8::Value>,
    content_type: &str,
    bag: Option<Local<'_, v8::Object>>,
    allow_xml_decl_sniff: bool,
    allow_html_meta_sniff: bool,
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
    let td_ctor = prop_fn(scope, global, "TextDecoder");
    if let Some(ctor) = td_ctor {
        let mut candidates: Vec<String> = Vec::new();
        if let Some(b) = bom_label {
            candidates.push(b.to_string());
        } else {
            let override_cs = bag
                .and_then(|b| get_prop(scope, b, "overrideCharset"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            if let Some(oc) = override_cs {
                candidates.push(oc);
            } else {
                let ct_cs = super::xhr_gate::extract_charset(content_type);
                if !ct_cs.is_empty() {
                    candidates.push(ct_cs);
                }
            }
            if (allow_xml_decl_sniff || allow_html_meta_sniff) && candidates.is_empty() {
                let eff_m = effective_xhr_mime(scope, bag, content_type);
                let eff_e = eff_m
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let is_xml_mime =
                    eff_e == "text/xml" || eff_e == "application/xml" || eff_e.ends_with("+xml");
                let is_html_mime = eff_e.is_empty() || eff_e == "text/html";
                if ((allow_xml_decl_sniff && is_xml_mime)
                    || (allow_html_meta_sniff && is_html_mime))
                    && let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bytes)
                {
                    let n = view.byte_length().min(512);
                    let mut buf = vec![0u8; n];
                    if n > 0 {
                        view.copy_contents(&mut buf);
                        let sniffed = if is_xml_mime {
                            sniff_xml_decl_charset(&buf)
                        } else {
                            sniff_html_meta_charset(&buf)
                        };
                        if let Some(s) = sniffed {
                            candidates.push(s);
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
            let is_replacement = prop_obj(scope, global, "_OPS")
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
                    .and_then(as_str)
            };
            if let Some(s) = decoded {
                return s;
            }
        }
        if let Some(s) = ctor
            .new_instance(scope, &[])
            .and_then(|td| call_method(scope, td, "decode", &[bytes]))
            .and_then(as_str)
        {
            return s;
        }
    }
    v8_str(scope, "")
}

/// WHATWG XHR §4.7.3: JSON responses ALWAYS decode raw bytes as UTF-8,
/// ignoring any `charset=` parameter in `Content-Type` or `overrideMimeType`.
pub(crate) fn parse_xhr_json_utf8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    buf: Local<'_, v8::Value>,
    fallback_text: Local<'_, v8::String>,
) -> Local<'s, v8::Value> {
    let utf8_str: Local<v8::String> = {
        let u8_v: Option<Local<v8::Value>> = if buf.is_uint8_array() {
            Some(buf)
        } else if buf.is_array_buffer() {
            prop_fn(scope, global, "Uint8Array")
                .and_then(|c| c.new_instance(scope, &[buf]))
                .map(Into::into)
        } else {
            None
        };
        u8_v.and_then(|u8a| {
            let ctor = prop_fn(scope, global, "TextDecoder")?;
            v8::tc_scope!(let tc, scope);
            ctor.new_instance(tc, &[])
                .and_then(|td| call_method(tc, td, "decode", &[u8a]))
                .and_then(as_str)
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

/// Sniff `<?xml ... encoding="..."?>` from the head of an XML payload.
fn sniff_xml_decl_charset(bytes: &[u8]) -> Option<String> {
    let head: String = bytes[..bytes.len().min(512)]
        .iter()
        .map(|&b| if b < 0x80 { b as char } else { ' ' })
        .collect();
    let low = head.to_ascii_lowercase();
    if let Some(xml_pos) = low.find("<?xml")
        && let Some(end) = low[xml_pos..].find("?>")
    {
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
    None
}

/// Sniff `<meta charset="...">` from the head of an HTML document payload.
fn sniff_html_meta_charset(bytes: &[u8]) -> Option<String> {
    let head: String = bytes[..bytes.len().min(512)]
        .iter()
        .map(|&b| if b < 0x80 { b as char } else { ' ' })
        .collect();
    let low = head.to_ascii_lowercase();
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
pub(crate) fn serialize_xhr_document(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    body: Local<'_, v8::Value>,
) -> Option<(String, &'static str)> {
    if !body.is_object()
        || !crate::webidl::core::value_families::is_instance_of_global(
            scope, global, body, "Document",
        )
    {
        return None;
    }
    let doc = as_obj(body)?;
    let ctype = get_prop(scope, doc, "contentType")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    let is_xml_mime = ctype == "text/xml" || ctype == "application/xml" || ctype.ends_with("+xml");
    let is_html = !is_xml_mime
        && (ctype == "text/html"
            || !ctype.is_empty()
            || crate::webidl::core::value_families::is_instance_of_global(
                scope,
                global,
                body,
                "HTMLDocument",
            ));
    if is_html {
        let mut out = String::new();
        let mut serialized_children = false;
        if let Some(cn) = prop_obj(scope, doc, "childNodes") {
            let len = prop_u32(scope, cn, "length").unwrap_or(0);
            if len > 0 {
                serialized_children = true;
                for i in 0..len {
                    let Some(node) = idx_obj(scope, cn, i) else {
                        continue;
                    };
                    let ntype = prop_i32(scope, node, "nodeType").unwrap_or(0);
                    match ntype {
                        10 => {
                            let nm = prop_str_lossy(scope, node, "name")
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
                            let d = prop_str_lossy(scope, node, "data").unwrap_or_default();
                            out.push_str("<!--");
                            out.push_str(&d);
                            out.push_str("-->");
                        }
                        7 => {
                            let t = prop_str_lossy(scope, node, "target").unwrap_or_default();
                            let d = prop_str_lossy(scope, node, "data").unwrap_or_default();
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
        if !serialized_children
            && let Some(de) = prop_obj(scope, doc, "documentElement")
            && let Some(oh) = get_prop(scope, de, "outerHTML").filter(|v| v.is_string())
        {
            out.push_str(&oh.to_rust_string_lossy(scope));
        }
        return Some((out, "text/html;charset=UTF-8"));
    }
    let ser = prop_fn(scope, global, "XMLSerializer")
        .and_then(|c| c.new_instance(scope, &[]))
        .and_then(|s| call_method(scope, s, "serializeToString", &[body]))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    Some((ser, "application/xml;charset=UTF-8"))
}

/// WHATWG XHR §4.7.3: Build the Document for `responseXML` / `responseType === "document"`.
pub(crate) fn parse_xhr_document<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: Local<'_, v8::String>,
    eff_ct: &str,
    rtype: &str,
    response_url: &str,
    bag: Option<Local<'_, v8::Object>>,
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
    let Some(dp_ctor) = prop_fn(scope, global, "DOMParser") else {
        return v8::null(scope).into();
    };
    let mime_arg = if is_html {
        "text/html"
    } else if matches!(
        essence.as_str(),
        "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml"
    ) {
        essence.as_str()
    } else {
        "application/xml"
    };
    v8::tc_scope!(let tc, scope);
    let Some(dp) = dp_ctor.new_instance(tc, &[]) else {
        return v8::null(tc).into();
    };
    if is_xml && text.to_rust_string_lossy(tc).trim().is_empty() {
        return v8::null(tc).into();
    }
    let mv = v8_str(tc, mime_arg);
    let Some(doc) = crate::webidl::security::trusted_types::with_skip_attr_tt_check(|| {
        call_method(tc, dp, "parseFromString", &[text.into(), mv.into()])
    })
    .and_then(as_obj) else {
        return v8::null(tc).into();
    };
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return v8::null(tc).into();
    }
    if is_xml {
        let pe = v8_str(tc, "parsererror");
        let has_err = call_method(tc, doc, "getElementsByTagName", &[pe.into()])
            .and_then(as_obj)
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
        crate::webidl::html::htmlelem_core::def_own_hidden(tc, doc, "_url", uv.into());
    }
    if let Some(lm) = bag
        .and_then(|b| prop_obj(tc, b, "responseHeaders"))
        .and_then(|rh| {
            let keys = rh.get_own_property_names(tc, Default::default())?;
            for i in 0..keys.length() {
                if let Some(k) = keys.get_index(tc, i)
                    && k.to_rust_string_lossy(tc)
                        .eq_ignore_ascii_case("last-modified")
                {
                    return rh
                        .get(tc, k)
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc));
                }
            }
            None
        })
        .filter(|s| !s.trim().is_empty())
    {
        let lv = v8_str(tc, &lm);
        crate::webidl::html::htmlelem_core::def_own_hidden(tc, doc, "_lastModified", lv.into());
    }
    doc.into()
}

pub(crate) fn xhr_empty_response_for_type<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rtype: &str,
) -> Local<'s, v8::Value> {
    if rtype.is_empty() || rtype == "text" {
        v8_str(scope, "").into()
    } else {
        v8::null(scope).into()
    }
}

pub(crate) fn xhr_clear_response_fields(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    if let Some(xs) = lift_slot(scope, global, xhr) {
        let rtype = prop_str_lossy(scope, xs, "responseType").unwrap_or_default();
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
pub(crate) fn xhr_upload_has_listeners(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
) -> bool {
    let Some(upload) = lift_slot(scope, global, xhr)
        .and_then(|xs| get_prop(scope, xs, "upload"))
        .and_then(as_obj)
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
pub(crate) fn xhr_finish_upload_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    kind: &str,
) {
    let was_upload = prop_bool(scope, bag, "uploadActive");
    if !was_upload {
        return;
    }
    set_prop_bool(scope, bag, "uploadActive", false);
    let Some(upload) = lift_slot(scope, global, xhr)
        .and_then(|xs| get_prop(scope, xs, "upload"))
        .and_then(as_obj)
    else {
        return;
    };
    let total = prop_f64(scope, bag, "uploadTotal").unwrap_or(0.0);
    if kind == "load" {
        let comp = total > 0.0;
        fire_xhr_progress_event(scope, global, upload, "progress", total, total, comp);
        if prop_bool(scope, bag, "aborted") {
            return;
        }
        fire_xhr_progress_event(scope, global, upload, "load", total, total, comp);
        if prop_bool(scope, bag, "aborted") {
            return;
        }
        fire_xhr_progress_event(scope, global, upload, "loadend", total, total, comp);
    } else {
        fire_xhr_progress_event(scope, global, upload, kind, 0.0, 0.0, false);
        fire_xhr_progress_event(scope, global, upload, "loadend", 0.0, 0.0, false);
    }
}

/// Validate `xhr.open()` URL against the active base URL (XHR §4.5.1).
pub(crate) fn xhr_validate_open_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_s: &str,
) -> bool {
    let inc = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global);
    let base_s = crate::webidl::iframe::iframe_nav::window_base_url(scope, global, inc);
    let ok = {
        v8::tc_scope!(let tc, scope);
        let Some(uc) = prop_fn(tc, global, "URL") else {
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
            diting_runtime::tc_reset_safe!(tc);
        }
        inst.is_some() && !caught
    };
    if !ok {
        throw_dom_exception(
            scope,
            &format!("Failed to execute 'open' on 'XMLHttpRequest': Invalid URL '{url_s}'."),
            "SyntaxError",
        );
    }
    ok
}

/// Validate & convert `xhr.send(body)` against WebIDL `XMLHttpRequestBodyInit`:
/// reject `SharedArrayBuffer` / views backed by `SharedArrayBuffer` with `TypeError`,
/// and perform single-pass `ToString` coercion for plain ES objects (returning the
/// converted `v8::String` so `toString()` is never invoked a second time downstream).
pub(crate) fn xhr_validate_send_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    body: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if body.is_null_or_undefined() || body.is_string() {
        return Some(body);
    }
    if body.is_shared_array_buffer() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to execute 'send' on 'XMLHttpRequest': The provided ArrayBufferView value must not be shared.",
        );
        return None;
    }
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(body) {
        if let Some(buf_v) = get_prop(scope, view.into(), "buffer")
            && buf_v.is_shared_array_buffer()
        {
            crate::webidl::core::convert::throw_type_error(
                scope,
                "Failed to execute 'send' on 'XMLHttpRequest': The provided ArrayBufferView value must not be shared.",
            );
            return None;
        }
        return Some(body);
    }
    if body.is_array_buffer() {
        return Some(body);
    }
    for ctor_name in ["Blob", "FormData", "URLSearchParams", "Document"] {
        if let Some(ctor) = prop_obj(scope, global, ctor_name)
            && crate::webidl::dom::event_hooks::is_instance_of_ctor(scope, body, ctor)
        {
            return Some(body);
        }
    }
    // WebIDL USVString conversion: throws TypeError if toString() returns non-primitive or throws.
    if body.is_symbol() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to execute 'send' on 'XMLHttpRequest': Cannot convert a Symbol value to a string",
        );
        return None;
    }
    body.to_string(scope).map(Into::into)
}

pub(crate) fn xhr_register_stop_hook(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    xhr_unregister_stop_hook(scope, global, bag);
    let hooks = match priv_get_set(scope, global, b"diting#g:onStop") {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            priv_set(scope, global, b"diting#g:onStop", s.into());
            s
        }
    };
    let seq = prop_i32(scope, bag, "seq").unwrap_or(0);
    let data = v8::Array::new(scope, 3);
    data.set_index(scope, 0, xhr.into());
    data.set_index(scope, 1, bag.into());
    let sv = v8::Integer::new(scope, seq);
    data.set_index(scope, 2, sv.into());
    if let Some(cb) = v8::Function::builder(
        |sc: &mut v8::PinScope<'_, '_>,
         args: FunctionCallbackArguments<'_>,
         rv: ReturnValue<'_>| {
            diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc, args, _rv| {
                let Some(arr) = as_arr(args.data()) else {
                    return;
                };
                let (Some(x), Some(b)) = (idx_obj(sc, arr, 0), idx_obj(sc, arr, 1)) else {
                    return;
                };
                let exp_seq = idx_i32(sc, arr, 2).unwrap_or(0);
                let cur_seq = prop_i32(sc, b, "seq").unwrap_or(0);
                let rs = prop_i32(sc, x, "readyState").unwrap_or(0);
                if cur_seq != exp_seq || prop_bool(sc, b, "aborted") || rs == 4 {
                    return;
                }
                let gl = sc.get_current_context().global(sc);
                set_prop_bool(sc, b, "stopPending", true);
                clear_timeout_timer(sc, gl, b);
                super::xhr_gate::abort_xhr_controller(sc, b);
                // XHR / HTML stop(): abort the in-flight fetch via a queued task so
                // readyState remains OPENED synchronously and a subsequent open() cancels it.
                if let Some(task) = v8::Function::builder(
                    |sc2: &mut v8::PinScope<'_, '_>,
                     a2: FunctionCallbackArguments<'_>,
                     rv2: ReturnValue<'_>| {
                        diting_runtime::op_reg::guard_v8_fn(sc2, a2, rv2, |sc2, a2, _rv2| {
                            let Some(arr2) = as_arr(a2.data()) else {
                                return;
                            };
                            let (Some(x2), Some(b2)) =
                                (idx_obj(sc2, arr2, 0), idx_obj(sc2, arr2, 1))
                            else {
                                return;
                            };
                            let es = idx_i32(sc2, arr2, 2).unwrap_or(0);
                            let cs = prop_i32(sc2, b2, "seq").unwrap_or(0);
                            let rs2 = prop_i32(sc2, x2, "readyState").unwrap_or(0);
                            if cs != es || prop_bool(sc2, b2, "aborted") || rs2 == 4 {
                                return;
                            }
                            let gl2 = sc2.get_current_context().global(sc2);
                            xhr_abort_impl(sc2, gl2, x2, b2);
                        });
                    },
                )
                .data(arr.into())
                .build(sc)
                {
                    let z = v8::Integer::new(sc, 0);
                    let _ = call_global(sc, gl, "setTimeout", &[task.into(), z.into()]);
                }
            });
        },
    )
    .data(data.into())
    .build(scope)
    {
        if let Some(aw) = prop_obj(scope, bag, "assocWin") {
            let aw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, aw);
            if !aw.strict_equals(global.into()) {
                priv_set(
                    scope,
                    cb.into(),
                    crate::webidl::iframe::iframe_win_native::PRIV_FN_REALM_WIN,
                    aw.into(),
                );
            }
        }
        let _ = hooks.add(scope, cb.into());
        set_prop(scope, bag, "stopHook", cb.into());
    }
}

pub(crate) fn xhr_unregister_stop_hook(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    if let Some(cb) = get_prop(scope, bag, "stopHook").filter(|v| v.is_function()) {
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, bag, "stopHook", nv);
        if let Some(hooks) = priv_get_set(scope, global, b"diting#g:onStop") {
            let _ = hooks.delete(scope, cb);
        }
    }
}

/// Parse single byte-range specifier (`bytes=start-end`, `bytes=start-`, `bytes=-suffix`)
/// for `blob:` URL Range requests (Fetch §4.2 / RFC 9110 §14.1.2).
/// Per Fetch §4.2, any malformed, multi-range, or unsatisfiable Range header on a
/// `blob:` URL produces a network error (`Err(())`).
pub(crate) fn parse_blob_range_header(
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
pub(crate) fn xhr_abort_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    let t = v8::Boolean::new(scope, true);
    let f = v8::Boolean::new(scope, false);
    let was_sent = prop_bool(scope, bag, "sent");
    let rs = prop_i32(scope, xhr, "readyState").unwrap_or(0);
    set_prop(scope, bag, "aborted", t.into());
    set_prop(scope, bag, "sent", f.into());
    xhr_unregister_stop_hook(scope, global, bag);
    xhr_unregister_active_for_win(scope, xhr, bag);
    super::xhr_gate::abort_xhr_controller(scope, bag);

    if (rs == 1 && was_sent) || rs == 2 || rs == 3 {
        let abort_seq = prop_i32(scope, bag, "seq").unwrap_or(0);
        xhr_clear_response_fields(scope, global, xhr, bag);
        set_ready_state(scope, global, xhr, 4);
        let seq_now = prop_i32(scope, bag, "seq").unwrap_or(0);
        if seq_now == abort_seq {
            xhr_finish_upload_events(scope, global, xhr, bag, "abort");
        }
        // WHATWG XHR §4.6.4: `abort` and `loadend` fire unconditionally even if
        // `onreadystatechange` or `upload.onabort` re-entrantly called `open()`.
        fire_xhr_event(scope, global, xhr, "abort");
        fire_xhr_event(scope, global, xhr, "loadend");
        let seq_now3 = prop_i32(scope, bag, "seq").unwrap_or(0);
        if seq_now3 == abort_seq
            && let Some(xs) = lift_slot(scope, global, xhr)
        {
            set_prop_i32(scope, xs, "readyState", 0);
        }
    } else if rs == 4 {
        xhr_clear_response_fields(scope, global, xhr, bag);
        if let Some(xs) = lift_slot(scope, global, xhr) {
            set_prop_i32(scope, xs, "readyState", 0);
        }
    }
    // XHR §4.6.4: when readyState is UNSENT (0) or OPENED (1) with send() flag unset,
    // abort() leaves readyState unchanged and fires no events.
}

pub(crate) fn xhr_query_in_doc_charset(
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
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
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

/// WHATWG XHR §4.5.1 / §4.6.3: Check whether the XHR's associated Document is
/// still fully active (attached iframe/popup and same navigation generation).
/// If not, throw an `InvalidStateError` `DOMException` in the associated realm.
pub(crate) fn xhr_check_doc_fully_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    method: &str,
) -> bool {
    let Some(aw) = prop_obj(scope, bag, "assocWin") else {
        return true;
    };
    let mut active = !prop_bool(scope, aw, "closed");
    if active && let Some(fe) = prop_obj(scope, bag, "assocFrameEl") {
        let expected_seq = prop_i32(scope, bag, "assocLoadSeq").unwrap_or(0);
        let cur_seq = prop_i32(scope, fe, "_iframeLoadSeq").unwrap_or(0);
        let is_aux = prop_bool(scope, fe, "_isAuxPopup");
        let is_reg = prop_bool(scope, fe, "_iframeRegistered");
        if (!is_aux && !is_reg) || cur_seq != expected_seq {
            active = false;
        }
        // Walk ancestor frames so a nested iframe inside a navigated/detached
        // parent iframe or popup is also detected as non-fully-active.
        let mut cur_fe = fe;
        for _ in 0..16 {
            if !active {
                break;
            }
            let Some(pw) = prop_obj(scope, cur_fe, "_parentWin") else {
                break;
            };
            if pw.strict_equals(global.into()) {
                break;
            }
            if prop_bool(scope, pw, "closed") {
                active = false;
                break;
            }
            let Some(pfe) = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, pw) else {
                break;
            };
            if !prop_bool(scope, pfe, "_isAuxPopup") && !prop_bool(scope, pfe, "_iframeRegistered")
            {
                active = false;
                break;
            }
            cur_fe = pfe;
        }
    }
    if active {
        return true;
    }
    let msg = format!(
        "Failed to execute '{method}' on 'XMLHttpRequest': The associated document is not fully active."
    );
    if let Some(de_ctor) = prop_fn(scope, aw, "DOMException") {
        let mv = v8_str(scope, &msg);
        let nv = v8_str(scope, "InvalidStateError");
        if let Some(ex) = de_ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            scope.throw_exception(ex.into());
            return false;
        }
    }
    throw_dom_exception(scope, &msg, "InvalidStateError");
    false
}

pub(crate) fn xhr_register_active_for_win(
    scope: &mut v8::PinScope<'_, '_>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    let Some(aw) = prop_obj(scope, bag, "assocWin") else {
        return;
    };
    let aw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, aw);
    let set = match priv_get_set(scope, aw, b"diting#winActiveXhrs") {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            priv_set(scope, aw, b"diting#winActiveXhrs", s.into());
            s
        }
    };
    let _ = set.add(scope, xhr.into());
}

pub(crate) fn xhr_unregister_active_for_win(
    scope: &mut v8::PinScope<'_, '_>,
    xhr: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    let Some(aw) = prop_obj(scope, bag, "assocWin") else {
        return;
    };
    let aw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, aw);
    if let Some(set) = priv_get_set(scope, aw, b"diting#winActiveXhrs") {
        let _ = set.delete(scope, xhr.into());
    }
}

/// Terminate in-flight XHRs associated with a departing/detached iframe or popup
/// window with error steps (`readyState = 4`, empty response, `error` + `loadend`).
pub(crate) fn terminate_window_xhrs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    terminate_window_xhrs_impl(scope, global, win, true);
}

/// Abort in-flight XHRs when navigating a browsing context (HTML §7.4.6.4):
/// cancels fetch controllers, timers, and `diting#g:onStop` hooks so the old
/// realm can be collected, without dispatching `abort`, `error`, or `loadend`.
pub(crate) fn terminate_window_xhrs_silent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    terminate_window_xhrs_impl(scope, global, win, false);
}

fn terminate_window_xhrs_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    fire_events: bool,
) {
    let win =
        crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    let Some(set) = priv_get_set(scope, win, b"diting#winActiveXhrs") else {
        return;
    };
    let arr = set.as_array(scope);
    set.clear();
    for i in 0..arr.length() {
        let Some(xhr) = idx_obj(scope, arr, i) else {
            continue;
        };
        let Some(bag) =
            crate::webidl::core::v8_util::priv_get_obj(scope, xhr, super::xhr::PRIV_XHR_BAG)
        else {
            continue;
        };
        if !prop_bool(scope, bag, "sent") || prop_bool(scope, bag, "aborted") {
            continue;
        }
        set_prop_bool(scope, bag, "aborted", true);
        set_prop_bool(scope, bag, "sent", false);
        clear_timeout_timer(scope, global, bag);
        xhr_unregister_stop_hook(scope, global, bag);
        super::xhr_gate::abort_xhr_controller(scope, bag);
        if fire_events {
            xhr_clear_response_fields(scope, global, xhr, bag);
            set_ready_state(scope, global, xhr, 4);
            xhr_finish_upload_events(scope, global, xhr, bag, "error");
            fire_xhr_event(scope, global, xhr, "error");
            fire_xhr_event(scope, global, xhr, "loadend");
        }
    }
}

pub(crate) fn xhr_open_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
) {
    if !xhr_check_doc_fully_active(scope, global, bag, "open") {
        return;
    }
    if args.length() < 2 {
        crate::webidl::core::convert::throw_type_error(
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
    let open_user: Option<String> = if args.length() >= 4 && !args.get(3).is_null_or_undefined() {
        let Some(us) = args.get(3).to_string(scope) else {
            return;
        };
        Some(us.to_rust_string_lossy(scope))
    } else {
        None
    };
    let open_pass: Option<String> = if args.length() >= 5 && !args.get(4).is_null_or_undefined() {
        let Some(ps) = args.get(4).to_string(scope) else {
            return;
        };
        Some(ps.to_rust_string_lossy(scope))
    } else {
        None
    };
    let is_worker_xhr = crate::webidl::core::v8_util::get_priv_bool(
        scope,
        this,
        crate::webidl::core::v8_util::PRIV_XHR_IS_WORKER,
    );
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
                "Failed to execute 'open' on 'XMLHttpRequest': Synchronous requests must not set a timeout.",
                "InvalidAccessError",
            );
            return;
        }
    }
    let prev_rs = prop_i32(scope, this, "readyState").unwrap_or(0);
    let next_seq = prop_i32(scope, bag, "seq").unwrap_or(0).wrapping_add(1);
    set_prop_i32(scope, bag, "seq", next_seq);
    clear_timeout_timer(scope, global, bag);
    set_prop_str(scope, bag, "method", &norm);
    let enc_url = xhr_query_in_doc_charset(scope, global, &url_s);
    // XHR §4.5.1: resolve the request URL against the document base URL at open()
    // time so subsequent <base> mutations before send() do not redirect the request.
    let resolved_url = if !enc_url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:") || p.eq_ignore_ascii_case("blob:"))
    {
        let inc = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global);
        let base_s = crate::webidl::iframe::iframe_nav::window_base_url(scope, global, inc);
        let mut out_u = enc_url.clone();
        v8::tc_scope!(let tc, scope);
        if let Some(uc) = prop_fn(tc, global, "URL") {
            let uv = v8_str(tc, &enc_url);
            let bv = v8_str(tc, &base_s);
            let inst = if base_s.is_empty() || base_s == "about:blank" {
                uc.new_instance(tc, &[uv.into()])
            } else {
                uc.new_instance(tc, &[uv.into(), bv.into()])
            };
            if let Some(u) = inst
                && let Some(href) = get_prop(tc, u, "href")
            {
                out_u = href.to_rust_string_lossy(tc);
            }
        }
        out_u
    } else {
        enc_url.clone()
    };
    let (clean_resolved_url, auth_pair) =
        extract_xhr_basic_auth(&resolved_url, open_user, open_pass);
    let uv = v8_str(scope, &enc_url);
    set_prop(scope, bag, "url", uv.into());
    set_prop(scope, bag, "rawUrl", uv.into());
    set_prop_str(scope, bag, "resolvedUrl", &clean_resolved_url);
    if let Some((au, ap)) = auth_pair {
        let encoded = format!(
            "{}:{}",
            super::fetch_helpers::encode_base64(au.as_bytes()),
            super::fetch_helpers::encode_base64(ap.as_bytes()),
        );
        set_prop_str(scope, bag, "basicAuth", &encoded);
    } else {
        let nl = v8::null(scope);
        set_prop(scope, bag, "basicAuth", nl.into());
    }
    if let Some(inc) = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global) {
        set_prop(scope, bag, "incumbentWin", inc.into());
    }
    // FileAPI §8.3: snapshot blob: URL entry at open() time so revoking
    // the URL between open() and send() still resolves the opened Blob.
    let null_snap: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, bag, "_blobSnap", null_snap);
    if enc_url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("blob:"))
    {
        let inc_win = prop_obj(scope, bag, "incumbentWin");
        let (co, cp) = crate::webidl::worker::worker_core::context_partition_key_for_win(
            scope, global, inc_win,
        );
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
                set_prop_str(scope, sb, "type", &entry.mime);
                set_prop(scope, bag, "_blobSnap", sb.into());
            }
        }
    }
    set_prop_bool(scope, bag, "async", is_async);
    let h1 = v8::Object::new(scope);
    let h2 = v8::Object::new(scope);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, bag, "headers", h1.into());
    set_prop(scope, bag, "responseHeaders", h2.into());
    set_prop(scope, bag, "aborted", f.into());
    set_prop(scope, bag, "sent", f.into());
    set_prop(scope, bag, "stopPending", f.into());
    xhr_unregister_stop_hook(scope, global, bag);
    xhr_clear_response_fields(scope, global, this, bag);
    if prev_rs != 1 {
        set_ready_state(scope, global, this, 1);
    }
}

fn percent_decode_userinfo(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// WHATWG XHR §4.5.1 steps 9–10: extract URL userinfo, override with explicit
/// non-null/non-undefined `username`/`password` arguments to `open()`, and
/// strip credentials from the wire URL.
fn extract_xhr_basic_auth(
    resolved_url: &str,
    open_user: Option<String>,
    open_pass: Option<String>,
) -> (String, Option<(String, String)>) {
    let Ok(mut parsed) = url::Url::parse(resolved_url) else {
        let auth = if open_user.is_some() || open_pass.is_some() {
            Some((open_user.unwrap_or_default(), open_pass.unwrap_or_default()))
        } else {
            None
        };
        return (resolved_url.to_string(), auth);
    };
    let url_user = if parsed.username().is_empty() {
        None
    } else {
        Some(percent_decode_userinfo(parsed.username()))
    };
    let url_pass = parsed.password().map(percent_decode_userinfo);
    let eff_user = open_user.or(url_user);
    let eff_pass = open_pass.or(url_pass);
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    let auth = if eff_user.is_some() || eff_pass.is_some() {
        Some((eff_user.unwrap_or_default(), eff_pass.unwrap_or_default()))
    } else {
        None
    };
    (parsed.to_string(), auth)
}

pub(crate) fn xhr_set_request_header_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
) {
    if args.length() < 2 {
        crate::webidl::core::convert::throw_type_error(
            scope,
            &format!(
                "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let rs = prop_i32(scope, this, "readyState").unwrap_or(0);
    let sent = prop_bool(scope, bag, "sent");
    if rs != 1 || sent {
        throw_dom_exception(
            scope,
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
        crate::webidl::core::convert::throw_type_error(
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
            "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': Invalid header name or value.",
            "SyntaxError",
        );
        return;
    }
    if super::xhr_resp::is_forbidden_xhr_request_header(&ks, vs) {
        return;
    }
    if let Some(hdrs) = prop_obj(scope, bag, "headers") {
        let mut existing_key: Option<Local<v8::Value>> = None;
        let mut existing_val = String::new();
        if let Some(keys) = hdrs.get_own_property_names(scope, Default::default()) {
            for i in 0..keys.length() {
                if let Some(k) = keys.get_index(scope, i)
                    && k.to_rust_string_lossy(scope).eq_ignore_ascii_case(&ks)
                {
                    existing_val = hdrs
                        .get(scope, k)
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    existing_key = Some(k);
                    break;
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
