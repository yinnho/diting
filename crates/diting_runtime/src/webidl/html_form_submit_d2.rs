//! Native `HTMLFormElement` submission (`submit`, `requestSubmit`,
//! `navigate_form_submit`, HTML §4.10.21.3 planned navigation for iframe
//! targets, and CSP `form-action` hook).
//!
//! Split out of `htmlelem_form_iframe_d2.rs` to stay under the 1,500-line cap.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::fetch_helpers_d1j::encode_base64 as base64_encode;
use super::form_data_d1e::read_control_val;
use super::htmlelem_core_d2::def_own_hidden;
use super::htmlelem_form_iframe_d2::{
    collect_form_associated_controls, find_named_iframe_element, resolve_url_against,
};
use super::svg_values_d1q::{el_get_attr, el_has_attr, svg_throw_dom, svg_throw_type};

// External refs (`cb_form_submit`, `cb_form_request_submit`, `cb_form_planned_nav`)
// are registered in `htmlelem_form_iframe_external_refs()`.

enum SubmitEntry<'s> {
    Text(String, String),
    File(String, Local<'s, v8::Object>),
}

fn collect_submit_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    sub_obj: Option<Local<'_, v8::Object>>,
) -> Vec<SubmitEntry<'s>> {
    if let Some(fd_ctor) =
        get_prop(scope, global, "FormData").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if super::value_families::is_instance_of_global(scope, global, el.into(), "HTMLFormElement")
        {
            let mut argv: Vec<Local<v8::Value>> = vec![el.into()];
            if let Some(so) = sub_obj {
                argv.push(so.into());
            }
            let sk_name = v8_str(scope, "__diting_form_submitting");
            let sub_key = v8::Private::for_api(scope, Some(sk_name));
            let bt = v8::Boolean::new(scope, true);
            let bf = v8::Boolean::new(scope, false);
            let _ = el.set_private(scope, sub_key, bt.into());
            v8::tc_scope!(let tc, scope);
            let fd_res = fd_ctor.new_instance(tc, &argv);
            let _ = el.set_private(tc, sub_key, bf.into());
            if let Some(fd_obj) = fd_res {
                let mut entries = Vec::new();
                if let Some(pairs) =
                    get_prop(tc, fd_obj, "_d").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let len = pairs.length();
                    for i in 0..len {
                        let Some(pair) = pairs
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        else {
                            continue;
                        };
                        let Some(k_s) = pair
                            .get_index(tc, 0)
                            .and_then(|v| v.to_string(tc))
                            .map(|s| s.to_rust_string_lossy(tc))
                        else {
                            continue;
                        };
                        let val_v = pair
                            .get_index(tc, 1)
                            .unwrap_or_else(|| v8_str(tc, "").into());
                        if super::value_families::is_instance_of_global(tc, global, val_v, "File") {
                            if let Ok(fo) = Local::<v8::Object>::try_from(val_v) {
                                entries.push(SubmitEntry::File(k_s, fo));
                                continue;
                            }
                        }
                        let val_s = val_v
                            .to_string(tc)
                            .map(|s| s.to_rust_string_lossy(tc))
                            .unwrap_or_default();
                        entries.push(SubmitEntry::Text(k_s, val_s));
                    }
                }
                return entries;
            } else {
                tc.reset();
            }
        }
    }
    let fields: Local<v8::Object> =
        collect_form_associated_controls(scope, global, el, "input, select, textarea, button")
            .into();
    let flen = get_prop(scope, fields, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut entries = Vec::new();
    for i in 0..flen {
        let Some(f) = fields
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(name) = el_get_attr(scope, f, "name").filter(|s| !s.is_empty()) else {
            continue;
        };
        if el_get_attr(scope, f, "disabled").is_some() {
            continue;
        }
        let tag = get_prop(scope, f, "localName")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let ftype = el_get_attr(scope, f, "type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if (ftype == "checkbox" || ftype == "radio")
            && !get_prop(scope, f, "checked").is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        if matches!(ftype.as_str(), "reset" | "button") {
            continue;
        }
        if (ftype == "submit" || tag == "button")
            && !sub_obj.is_some_and(|so| Local::<v8::Value>::from(f).strict_equals(so.into()))
        {
            continue;
        }
        if ftype == "file" {
            if let Some(fo) =
                get_prop(scope, f, "files").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let file_n = get_prop(scope, fo, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for j in 0..file_n {
                    if let Some(file) = fo
                        .get_index(scope, j)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        entries.push(SubmitEntry::File(name.clone(), file));
                    }
                }
            }
            continue;
        }
        let mut val = read_control_val(scope, f, &tag);
        if tag.eq_ignore_ascii_case("textarea")
            && el_get_attr(scope, f, "wrap").is_some_and(|w| w.eq_ignore_ascii_case("hard"))
        {
            let cols = el_get_attr(scope, f, "cols")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(20);
            val = hard_wrap_textarea_value(&val, cols);
        }
        entries.push(SubmitEntry::Text(name, val));
    }
    entries
}

pub(super) fn hard_wrap_textarea_value(val: &str, cols: usize) -> String {
    if cols == 0 {
        return val.to_string();
    }
    let normalized = super::form_data_d1e::normalize_form_crlf(val);
    let mut out_lines: Vec<String> = Vec::new();
    for line in normalized.split("\r\n") {
        let chars: Vec<char> = line.chars().collect();
        if chars.len() <= cols {
            out_lines.push(line.to_string());
            continue;
        }
        let mut pos = 0usize;
        while pos < chars.len() {
            let rem = chars.len() - pos;
            if rem <= cols {
                out_lines.push(chars[pos..].iter().collect());
                break;
            }
            let end = pos + cols;
            let break_at = (pos..end)
                .rev()
                .find(|&i| chars[i] == ' ' || chars[i] == '\t')
                .map(|i| i + 1)
                .unwrap_or(end);
            out_lines.push(chars[pos..break_at].iter().collect());
            pos = break_at;
        }
    }
    // HTML §4.10.10 textarea wrapping transformation inserts U+000A LF
    // (form submission encodings normalize LF -> CRLF separately).
    out_lines.join("\n")
}

fn next_planned_nav_seq(scope: &mut v8::PinScope<'_, '_>, form: Local<'_, v8::Object>) -> u32 {
    let prev = get_prop(scope, form, "__diting_planned_nav_seq")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let next = prev.wrapping_add(1);
    let seq = if next == 0 { 1 } else { next };
    let sv = v8::Integer::new_from_unsigned(scope, seq);
    def_own_hidden(scope, form, "__diting_planned_nav_seq", sv.into());
    seq
}

/// HTML §4.10.21.3 planned navigation for iframe targets: queues a 0ms task
/// whose sequence number is checked before executing `load_iframe_request_impl`
/// so any subsequent `submit()` / `requestSubmit()` supersedes the earlier one.
#[allow(clippy::too_many_arguments)]
fn schedule_planned_form_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    form: Local<'_, v8::Object>,
    fe: Local<'_, v8::Object>,
    seq: u32,
    url: &str,
    method: &str,
    headers_json: &str,
    body: &str,
) {
    let payload = v8::Array::new(scope, 7);
    payload.set_index(scope, 0, form.into());
    payload.set_index(scope, 1, fe.into());
    let sv = v8::Integer::new_from_unsigned(scope, seq);
    payload.set_index(scope, 2, sv.into());
    let uv = v8_str(scope, url);
    let mv = v8_str(scope, method);
    let hv = v8_str(scope, headers_json);
    let bv = v8_str(scope, body);
    payload.set_index(scope, 3, uv.into());
    payload.set_index(scope, 4, mv.into());
    payload.set_index(scope, 5, hv.into());
    payload.set_index(scope, 6, bv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_form_planned_nav)
        .data(payload.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

pub(crate) unsafe extern "C" fn cb_form_planned_nav(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(payload) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(form) = payload
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(fe) = payload
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let expected_seq = payload
        .get_index(scope, 2)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let current_seq = get_prop(scope, form, "__diting_planned_nav_seq")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if expected_seq == 0 || current_seq != expected_seq {
        return;
    }
    let url = payload
        .get_index(scope, 3)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let method = payload
        .get_index(scope, 4)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "GET".to_string());
    let headers_json = payload
        .get_index(scope, 5)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "{}".to_string());
    let body = payload
        .get_index(scope, 6)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    super::htmlelem_iframe_d2::load_iframe_request_impl(
        scope,
        global,
        fe,
        &url,
        &method,
        &headers_json,
        &body,
        true,
    );
}

fn check_form_action_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_url: &str,
) -> bool {
    let Some(hook) = get_prop(scope, global, "__diting_checkElementCsp")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return true;
    };
    let dir_v = v8_str(scope, "form-action");
    let url_v = v8_str(scope, target_url);
    hook.call(scope, global.into(), &[dir_v.into(), url_v.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true)
}

fn form_can_navigate(scope: &mut v8::PinScope<'_, '_>, form: Local<'_, v8::Object>) -> bool {
    if !get_prop(scope, form, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    let Some(doc) = get_prop(scope, form, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if get_prop(scope, doc, "_detachedDoc").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    get_prop(scope, doc, "defaultView").is_some_and(|v| v.is_object() && !v.is_null())
        || get_prop(scope, doc, "_win").is_some_and(|v| v.is_object() && !v.is_null())
        || get_prop(scope, doc, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null())
}

fn find_ancestor_dialog<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur =
        get_prop(scope, start, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..256 {
        let Some(node) = cur else {
            break;
        };
        if get_prop(scope, node, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "dialog")
        {
            return Some(node);
        }
        cur =
            get_prop(scope, node, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

pub(crate) fn navigate_form_submit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    submitter_val: Local<'_, v8::Value>,
) {
    if !form_can_navigate(scope, el) {
        return;
    }
    let ck_name = v8_str(scope, "__diting_form_constructing_entry_list");
    let constructing_key = v8::Private::for_api(scope, Some(ck_name));
    if el
        .get_private(scope, constructing_key)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let sub_obj = Local::<v8::Object>::try_from(submitter_val)
        .ok()
        .filter(|_| !submitter_val.is_null_or_undefined());
    let raw_method = if let Some(so) = sub_obj.filter(|so| el_has_attr(scope, *so, "formmethod")) {
        el_get_attr(scope, so, "formmethod").unwrap_or_default()
    } else {
        el_get_attr(scope, el, "method").unwrap_or_default()
    }
    .to_ascii_uppercase();
    if raw_method == "DIALOG" {
        // HTML §4.10.21.3 dialog submission ignores `action`, `target`, `rel`, and CSP.
        let _ = collect_submit_entries(scope, global, el, sub_obj);
        if !form_can_navigate(scope, el) {
            return;
        }
        if let Some(dialog) = find_ancestor_dialog(scope, el) {
            if el_has_attr(scope, dialog, "open") {
                let ret_val: Local<v8::Value> = if let Some(so) = sub_obj {
                    let is_img = get_prop(scope, so, "localName")
                        .and_then(|v| v.to_string(scope))
                        .is_some_and(|s| s.to_rust_string_lossy(scope) == "input")
                        && el_get_attr(scope, so, "type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("image"));
                    if is_img {
                        get_prop(scope, so, "_ditingLastClickXY")
                            .filter(|v| v.is_string())
                            .unwrap_or_else(|| v8_str(scope, "0,0").into())
                    } else if el_has_attr(scope, so, "value") {
                        get_prop(scope, so, "value")
                            .filter(|v| !v.is_undefined())
                            .unwrap_or_else(|| v8_str(scope, "").into())
                    } else {
                        v8::undefined(scope).into()
                    }
                } else {
                    v8::undefined(scope).into()
                };
                super::html_dialog_d2::dialog_close_from_form(scope, global, dialog, ret_val);
            }
        }
        return;
    }
    let sub_attr = |scope: &mut v8::PinScope<'_, '_>, k: &str| -> Option<String> {
        sub_obj
            .and_then(|so| el_get_attr(scope, so, k))
            .filter(|s| !s.is_empty())
    };
    let target = sub_attr(scope, "formtarget")
        .or_else(|| el_get_attr(scope, el, "target").filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let target_trim = target.trim();
    let mut iframe_target: Option<Local<'_, v8::Object>> = None;
    if !target_trim.is_empty() {
        let tl = target_trim.to_ascii_lowercase();
        if !matches!(tl.as_str(), "_self" | "_top" | "_parent") {
            iframe_target = find_named_iframe_element(scope, global, target_trim);
            if iframe_target.is_none() {
                return;
            }
        }
    }
    if iframe_target.is_none()
        && (target_trim.is_empty() || target_trim.eq_ignore_ascii_case("_self"))
    {
        if let Some(fe) = get_prop(scope, el, "ownerDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(scope, d, "defaultView"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|w| get_prop(scope, w, "frameElement"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            iframe_target = Some(fe);
        }
    }
    let action = if let Some(so) = sub_obj.filter(|so| el_has_attr(scope, *so, "formaction")) {
        el_get_attr(scope, so, "formaction").unwrap_or_default()
    } else {
        el_get_attr(scope, el, "action").unwrap_or_default()
    };
    let method = match raw_method.as_str() {
        "POST" => "POST",
        _ => "GET",
    };
    let raw_enctype = if let Some(so) = sub_obj.filter(|so| el_has_attr(scope, *so, "formenctype"))
    {
        el_get_attr(scope, so, "formenctype").unwrap_or_default()
    } else {
        el_get_attr(scope, el, "enctype").unwrap_or_default()
    }
    .to_ascii_lowercase();
    let enctype = match raw_enctype.as_str() {
        "multipart/form-data" | "text/plain" => raw_enctype.as_str(),
        _ => "application/x-www-form-urlencoded",
    };
    let doc_obj = get_prop(scope, el, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let doc_url = doc_obj
        .and_then(|d| get_prop(scope, d, "URL"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "about:blank".to_string())
        });
    let base_url = doc_obj
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| doc_url.clone());
    let target_url = if action.is_empty() {
        doc_url
    } else {
        resolve_url_against(scope, global, &action, &base_url).unwrap_or_else(|| action.clone())
    };

    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let entries = collect_submit_entries(scope, global, el, sub_obj);
    if !form_can_navigate(scope, el) {
        return;
    }
    if !check_form_action_csp(scope, global, &target_url) {
        return;
    }
    let nav_seq = next_planned_nav_seq(scope, el);

    if method == "POST" && enctype == "multipart/form-data" {
        let charset = super::form_data_d1e::resolve_form_charset(
            el_get_attr(scope, el, "accept-charset").as_deref(),
        );
        let boundary = "----DitingFormBoundary7ee7f336d2";
        let mut body: Vec<u8> = Vec::new();
        for entry in entries {
            match entry {
                SubmitEntry::File(name, file) => {
                    let fname_raw = get_prop(scope, file, "name")
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let name_norm = super::form_data_d1e::normalize_form_crlf(&name);
                    let name_enc = super::form_data_d1e::esc_mp_bytes(
                        &super::form_data_d1e::encode_form_bytes(&name_norm, charset),
                    );
                    let fname_enc = super::form_data_d1e::esc_mp_bytes(
                        &super::form_data_d1e::encode_form_bytes(&fname_raw, charset),
                    );
                    let ctype = get_prop(scope, file, "type")
                        .filter(|v| v.boolean_value(scope))
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_else(|| "application/octet-stream".to_string());
                    body.extend_from_slice(
                        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"")
                            .as_bytes(),
                    );
                    body.extend_from_slice(&name_enc);
                    body.extend_from_slice(b"\"; filename=\"");
                    body.extend_from_slice(&fname_enc);
                    body.extend_from_slice(
                        format!("\"\r\nContent-Type: {ctype}\r\n\r\n").as_bytes(),
                    );
                    if let Some(u8a) = get_prop(scope, file, "_bytes")
                        .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
                    {
                        let mut buf = vec![0u8; u8a.byte_length()];
                        u8a.copy_contents(&mut buf);
                        body.extend_from_slice(&buf);
                    }
                    body.extend_from_slice(b"\r\n");
                }
                SubmitEntry::Text(name, val) => {
                    let eff_val = if name.eq_ignore_ascii_case("_charset_") && val.is_empty() {
                        charset.to_string()
                    } else {
                        super::form_data_d1e::normalize_form_crlf(&val)
                    };
                    let name_norm = super::form_data_d1e::normalize_form_crlf(&name);
                    let name_enc = super::form_data_d1e::esc_mp_bytes(
                        &super::form_data_d1e::encode_form_bytes(&name_norm, charset),
                    );
                    let val_enc = super::form_data_d1e::encode_form_bytes(&eff_val, charset);
                    body.extend_from_slice(
                        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"")
                            .as_bytes(),
                    );
                    body.extend_from_slice(&name_enc);
                    body.extend_from_slice(b"\"\r\n\r\n");
                    body.extend_from_slice(&val_enc);
                    body.extend_from_slice(b"\r\n");
                }
            }
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let b64_str = base64_encode(&body);
        if let Some(fe) = iframe_target {
            let hdrs = format!(
                "{{\"Content-Type\":\"multipart/form-data; boundary={boundary}\",\"__diting_body_b64\":\"1\"}}"
            );
            schedule_planned_form_nav(
                scope,
                global,
                el,
                fe,
                nav_seq,
                &target_url,
                "POST",
                &hdrs,
                &b64_str,
            );
            return;
        }
        let tu = v8_str(scope, &target_url);
        let md = v8_str(scope, &format!("POST_MULTIPART:{boundary}"));
        let b64 = v8_str(scope, &b64_str);
        let _ = call_method(
            scope,
            ops,
            "op_navigate",
            &[tu.into(), md.into(), b64.into()],
        );
        return;
    }

    let accept_cs = el_get_attr(scope, el, "accept-charset").unwrap_or_default();
    let doc_enc = doc_obj
        .and_then(|d| get_prop(scope, d, "characterSet"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            call_global(scope, global, "_docEncoding", &[])
                .filter(|v| v.is_string() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| "UTF-8".to_string());
    let eff_charset = if accept_cs.trim().is_empty() {
        doc_enc.clone()
    } else {
        super::form_data_d1e::resolve_form_charset(Some(&accept_cs)).to_string()
    };
    let raw_pairs: Vec<(String, String)> = entries
        .into_iter()
        .map(|entry| match entry {
            SubmitEntry::Text(k, v) => {
                if k.eq_ignore_ascii_case("_charset_") && v.is_empty() {
                    (k, eff_charset.clone())
                } else {
                    (k, v)
                }
            }
            SubmitEntry::File(k, f) => {
                let fname = get_prop(scope, f, "name")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                (k, fname)
            }
        })
        .collect();
    if method == "POST" && enctype == "text/plain" {
        let normalize_crlf = |s: &str| -> String {
            let mut out = String::with_capacity(s.len());
            let bytes = s.as_bytes();
            let mut idx = 0;
            while idx < bytes.len() {
                if bytes[idx] == b'\r' {
                    out.push_str("\r\n");
                    if idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                } else if bytes[idx] == b'\n' {
                    out.push_str("\r\n");
                    idx += 1;
                } else {
                    let ch = s[idx..].chars().next().unwrap();
                    out.push(ch);
                    idx += ch.len_utf8();
                }
            }
            out
        };
        let mut plain_body = String::new();
        for (name, val) in &raw_pairs {
            plain_body.push_str(&normalize_crlf(name));
            plain_body.push('=');
            plain_body.push_str(&normalize_crlf(val));
            plain_body.push_str("\r\n");
        }
        let encoded_bytes = super::form_data_d1e::encode_form_bytes(&plain_body, &eff_charset);
        if let Some(fe) = iframe_target {
            let b64_str = base64_encode(&encoded_bytes);
            schedule_planned_form_nav(
                scope,
                global,
                el,
                fe,
                nav_seq,
                &target_url,
                "POST",
                "{\"Content-Type\":\"text/plain\",\"__diting_body_b64\":\"1\"}",
                &b64_str,
            );
            return;
        }
        let tu = v8_str(scope, &target_url);
        let md = v8_str(scope, "POST_TEXT_PLAIN");
        let bd_str = String::from_utf8_lossy(&encoded_bytes);
        let bd = v8_str(scope, &bd_str);
        let _ = call_method(
            scope,
            ops,
            "op_navigate",
            &[tu.into(), md.into(), bd.into()],
        );
        return;
    }
    let pairs_arr = v8::Array::new(scope, raw_pairs.len() as i32);
    for (idx, (k, v)) in raw_pairs.iter().enumerate() {
        let pair = v8::Array::new(scope, 2);
        let kv = v8_str(scope, k);
        let vv = v8_str(scope, v);
        pair.set_index(scope, 0, kv.into());
        pair.set_index(scope, 1, vv.into());
        pairs_arr.set_index(scope, idx as u32, pair.into());
    }
    let pairs_json = v8::json::stringify(scope, pairs_arr.into())
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "[]".to_string());
    let pj_v = v8_str(scope, &pairs_json);
    let ac_v = v8_str(scope, &accept_cs);
    let de_v = v8_str(scope, &doc_enc);
    let encoded = call_method(
        scope,
        ops,
        "op_form_urlencode_pairs",
        &[pj_v.into(), ac_v.into(), de_v.into()],
    )
    .map(|v| v.to_rust_string_lossy(scope))
    .unwrap_or_default();
    if method == "POST" {
        if let Some(fe) = iframe_target {
            schedule_planned_form_nav(
                scope,
                global,
                el,
                fe,
                nav_seq,
                &target_url,
                "POST",
                "{\"Content-Type\":\"application/x-www-form-urlencoded\"}",
                &encoded,
            );
            return;
        }
        let tu = v8_str(scope, &target_url);
        let md = v8_str(scope, "POST");
        let bd = v8_str(scope, &encoded);
        let _ = call_method(
            scope,
            ops,
            "op_navigate",
            &[tu.into(), md.into(), bd.into()],
        );
    } else {
        let target_url_plain = target_url.clone();
        // HTML §4.10.21.3 mutate action URL: strip existing query & fragment before appending `?encoded`.
        let base_no_frag = target_url.split('#').next().unwrap_or(&target_url);
        let base_no_query = base_no_frag.split('?').next().unwrap_or(base_no_frag);
        let frag = target_url.find('#').map(|i| &target_url[i..]).unwrap_or("");
        let full = if encoded.is_empty() && !base_no_query.starts_with("http") {
            format!("{base_no_query}{frag}")
        } else {
            format!("{base_no_query}?{encoded}{frag}")
        };
        if let Some(fe) = iframe_target {
            let fe_url = if target_url_plain.starts_with("about:") {
                target_url_plain
            } else {
                full
            };
            schedule_planned_form_nav(scope, global, el, fe, nav_seq, &fe_url, "GET", "{}", "");
            return;
        }
        let tu = v8_str(scope, &full);
        let md = v8_str(scope, "GET");
        let bd = v8_str(scope, "");
        let _ = call_method(
            scope,
            ops,
            "op_navigate",
            &[tu.into(), md.into(), bd.into()],
        );
    }
}

pub(crate) unsafe extern "C" fn cb_form_submit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let no_submitter = v8::undefined(scope);
    navigate_form_submit(scope, global, args.this(), no_submitter.into());
}

pub(crate) unsafe extern "C" fn cb_form_request_submit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let sub = args.get(0);
    let global = scope.get_current_context().global(scope);
    if !sub.is_null_or_undefined() {
        let is_btn = call_global(scope, global, "_isSubmitButton", &[sub])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if !is_btn {
            svg_throw_type(
                scope,
                "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not a submit button.",
            );
            return;
        }
        let this_nid = get_prop(scope, this, "_nid").and_then(|v| v.int32_value(scope));
        let owner_same = Local::<v8::Object>::try_from(sub)
            .ok()
            .and_then(|so| get_prop(scope, so, "form"))
            .is_some_and(|f| {
                f.strict_equals(this.into())
                    || (this_nid.is_some()
                        && Local::<v8::Object>::try_from(f)
                            .ok()
                            .and_then(|fo| get_prop(scope, fo, "_nid"))
                            .and_then(|v| v.int32_value(scope))
                            == this_nid)
            });
        if !owner_same {
            svg_throw_dom(
                scope,
                "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not owned by this form element.",
                "NotFoundError",
            );
            return;
        }
    }
    if !form_can_navigate(scope, this) {
        return;
    }
    let fk_name = v8_str(scope, "__diting_form_firing_sub");
    let firing_key = v8::Private::for_api(scope, Some(fk_name));
    if this
        .get_private(scope, firing_key)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    let bf = v8::Boolean::new(scope, false);
    let _ = this.set_private(scope, firing_key, bt.into());
    let (should_nav, caught) = {
        v8::tc_scope!(let tc, scope);
        let mut go = false;
        let valid = call_global(tc, global, "__interactiveValidate", &[this.into(), sub])
            .map(|v| v.boolean_value(tc))
            .unwrap_or(true);
        if !tc.has_caught() && valid {
            if let Some(se_ctor) = get_prop(tc, global, "SubmitEvent")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let init = v8::Object::new(tc);
                set_bool(tc, init, "bubbles", true);
                set_bool(tc, init, "cancelable", true);
                set_bool(tc, init, "composed", true);
                let sub_init: Local<v8::Value> = if sub.is_undefined() {
                    v8::null(tc).into()
                } else {
                    sub
                };
                set_prop(tc, init, "submitter", sub_init);
                let tv = v8_str(tc, "submit");
                if let Some(sev) = se_ctor.new_instance(tc, &[tv.into(), init.into()]) {
                    if let Some(st) = crate::native::event::state_of(tc, sev) {
                        let tr = v8::Boolean::new(tc, true);
                        st.set_index(tc, crate::native::event::S_TRUSTED, tr.into());
                    }
                    go = call_method(tc, this, "dispatchEvent", &[sev.into()])
                        .map(|v| v.boolean_value(tc))
                        .unwrap_or(true);
                }
            }
        }
        let ex = if tc.has_caught() {
            let e = tc.exception();
            tc.reset();
            e
        } else {
            None
        };
        (go && ex.is_none(), ex)
    };
    let _ = this.set_private(scope, firing_key, bf.into());
    if let Some(ex) = caught {
        scope.throw_exception(ex);
        return;
    }
    if should_nav {
        navigate_form_submit(scope, global, this, sub);
    }
}
