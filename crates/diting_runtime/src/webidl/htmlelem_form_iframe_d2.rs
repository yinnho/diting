//! Phase D2a: Native `HTMLFormElement` (`_navigateFormSubmit`, `submit`,
//! `requestSubmit`, `reset`, `_formNamedProxy`) and `HTMLIFrameElement`
//! (`_loadIframeSrc` / `__diting_loadIframeSrc`, `src`, `srcdoc`,
//! `contentDocument`, `contentWindow`).
//!
//! Replaces lines 242–592 of `htmlelem.js`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{build_elem_sub_ctor, push_hide_list, reflect_construct_val};
use super::htmlelem_iframe_d2::{
    cb_iframe_content_doc_get, cb_iframe_content_win_get, cb_iframe_fetch_err, cb_iframe_fetch_ok,
    cb_iframe_fetch_start, cb_iframe_src_set, cb_iframe_srcdoc_get, cb_iframe_srcdoc_set,
    cb_iframe_unused, cb_load_iframe_src_fn, install_iframe,
};
use super::svg_lists_d1q::reflect_get;
use super::svg_values_d1q::{
    el_get_attr, el_has_attr, svg_dacc, svg_dmth, svg_proto, svg_throw_dom, svg_throw_type,
};

pub(crate) fn htmlelem_form_iframe_external_refs() -> [RawCb; 20] {
    [
        cb_htmlform_ctor,
        cb_form_elements_get,
        cb_form_length_get,
        cb_form_action_get,
        cb_form_action_set,
        cb_form_submit,
        cb_form_request_submit,
        cb_form_reset,
        cb_form_px_get,
        cb_form_px_has,
        cb_load_iframe_src_fn,
        cb_iframe_fetch_start,
        cb_iframe_fetch_ok,
        cb_iframe_fetch_err,
        cb_iframe_src_set,
        cb_iframe_srcdoc_get,
        cb_iframe_srcdoc_set,
        cb_iframe_content_doc_get,
        cb_iframe_content_win_get,
        cb_iframe_unused,
    ]
}

// ---------- Form encoding & _navigateFormSubmit -----------------------------

fn collect_form_associated_controls<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    form: Local<'_, v8::Object>,
    selector: &str,
) -> Local<'s, v8::Array> {
    let form_nid = get_prop(scope, form, "_nid").and_then(|v| v.int32_value(scope));
    let root = call_method(scope, form, "getRootNode", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
        .unwrap_or(form);
    let has_face =
        get_prop(scope, global, "__diting_faceEver").is_some_and(|v| v.boolean_value(scope));
    let qsel = v8_str(scope, if has_face { "*" } else { selector });
    let match_sel = has_face.then(|| v8_str(scope, selector));
    let out = v8::Array::new(scope, 0);
    let Some(cands) = call_method(scope, root, "querySelectorAll", &[qsel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return out;
    };
    let len = get_prop(scope, cands, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out_i = 0u32;
    for i in 0..len {
        let Some(ctrl) = cands
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(ms) = match_sel {
            let is_fa = super::face_d1q::is_face(scope, ctrl);
            if !is_fa
                && !call_method(scope, ctrl, "matches", &[ms.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            {
                continue;
            }
        }
        let owner = super::html_input_sanitize_d1n::resolve_control_form_owner(scope, global, ctrl);
        let matches_form = if owner.strict_equals(form.into()) {
            true
        } else if let (Some(fnid), Ok(owner_obj)) = (form_nid, Local::<v8::Object>::try_from(owner))
        {
            get_prop(scope, owner_obj, "_nid").and_then(|v| v.int32_value(scope)) == Some(fnid)
        } else {
            false
        };
        if matches_form {
            out.set_index(scope, out_i, ctrl.into());
            out_i += 1;
        }
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n =
            (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8) | u32::from(bytes[i + 2]);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = u32::from(bytes[i]) << 16;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push_str("==");
    } else if rem == 2 {
        let n = (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

fn form_url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match *b {
            b' ' => out.push('+'),
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'\''
            | b'('
            | b')'
            | b'*' => out.push(*b as char),
            _ => {
                out.push('%');
                out.push(
                    char::from_digit(u32::from(*b >> 4), 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
                out.push(
                    char::from_digit(u32::from(*b & 0xF), 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
            }
        }
    }
    out
}

fn esc_mp_attr(s: &str) -> String {
    s.replace('\r', "%0D")
        .replace('\n', "%0A")
        .replace('"', "%22")
}

pub(super) fn resolve_url_against(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rel: &str,
    base: &str,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let url_ctor =
        get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let rv = v8_str(tc, rel);
    let bv = v8_str(tc, base);
    let uo = url_ctor.new_instance(tc, &[rv.into(), bv.into()])?;
    get_prop(tc, uo, "href")
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
}

fn read_control_val(
    scope: &mut v8::PinScope<'_, '_>,
    f: Local<'_, v8::Object>,
    tag: &str,
) -> String {
    if tag == "select" {
        if let Some(v) = get_prop(scope, f, "value")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| x.to_string(scope))
        {
            return v.to_rust_string_lossy(scope);
        }
        return String::new();
    }
    if tag == "textarea" {
        if let Some(v) = get_prop(scope, f, "value")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| x.to_string(scope))
        {
            return v.to_rust_string_lossy(scope);
        }
        return get_prop(scope, f, "textContent")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    if let Some(v) = get_prop(scope, f, "value").filter(|x| !x.is_undefined()) {
        return v
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    el_get_attr(scope, f, "value").unwrap_or_default()
}

/// Finds the `<iframe name=...>` element registered on this window whose
/// `name` matches a form `target` (the browsing-context name lookup).
fn find_named_iframe_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    want: &str,
) -> Option<Local<'s, v8::Object>> {
    let doc = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let sel = v8_str(scope, "iframe");
    let frames = call_method(scope, doc, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let n = get_prop(scope, frames, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..n {
        let Some(el) = frames
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if el_get_attr(scope, el, "name").as_deref() == Some(want) {
            return Some(el);
        }
    }
    None
}

fn navigate_form_submit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    submitter_val: Local<'_, v8::Value>,
) {
    let sub_obj = Local::<v8::Object>::try_from(submitter_val)
        .ok()
        .filter(|_| !submitter_val.is_null_or_undefined());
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
    let action = sub_attr(scope, "formaction")
        .or_else(|| el_get_attr(scope, el, "action"))
        .unwrap_or_default();
    let method = sub_attr(scope, "formmethod")
        .or_else(|| el_get_attr(scope, el, "method").filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "GET".to_string())
        .to_ascii_uppercase();
    let enctype = sub_attr(scope, "formenctype")
        .or_else(|| el_get_attr(scope, el, "enctype"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let base_url = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let target_url =
        resolve_url_against(scope, global, &action, &base_url).unwrap_or_else(|| action.clone());

    let fields: Local<v8::Object> =
        collect_form_associated_controls(scope, global, el, "input, select, textarea, button")
            .into();
    let flen = get_prop(scope, fields, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    // A named-iframe target can only be driven through `src` (GET); other
    // methods would need a request body the frame loader cannot carry.
    if iframe_target.is_some() && method != "GET" {
        return;
    }
    if method == "POST" && enctype == "multipart/form-data" {
        let boundary = "----DitingFormBoundary7ee7f336d2";
        let mut body: Vec<u8> = Vec::new();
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
            if ftype == "reset" || ftype == "button" {
                continue;
            }
            if ftype == "submit" || tag == "button" {
                let is_sub = sub_obj.is_some_and(|so| {
                    let fv: Local<v8::Value> = f.into();
                    fv.strict_equals(so.into())
                });
                if !is_sub {
                    continue;
                }
            }
            if ftype == "file" {
                let fl =
                    get_prop(scope, f, "files").and_then(|v| Local::<v8::Object>::try_from(v).ok());
                let file_n = fl
                    .and_then(|fo| get_prop(scope, fo, "length"))
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if let (Some(fo), true) = (fl, file_n > 0) {
                    for j in 0..file_n {
                        let Some(file) = fo
                            .get_index(scope, j)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        else {
                            continue;
                        };
                        let fname = get_prop(scope, file, "name")
                            .and_then(|v| v.to_string(scope))
                            .map(|s| esc_mp_attr(&s.to_rust_string_lossy(scope)))
                            .unwrap_or_default();
                        let ctype = get_prop(scope, file, "type")
                            .filter(|v| v.boolean_value(scope))
                            .and_then(|v| v.to_string(scope))
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_else(|| "application/octet-stream".to_string());
                        body.extend_from_slice(
                            format!(
                                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{fname}\"\r\nContent-Type: {ctype}\r\n\r\n",
                                esc_mp_attr(&name)
                            )
                            .as_bytes(),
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
                } else {
                    body.extend_from_slice(
                        format!(
                            "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n",
                            esc_mp_attr(&name)
                        )
                        .as_bytes(),
                    );
                }
                continue;
            }
            let val = read_control_val(scope, f, &tag);
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{val}\r\n",
                    esc_mp_attr(&name)
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let tu = v8_str(scope, &target_url);
        let md = v8_str(scope, &format!("POST_MULTIPART:{boundary}"));
        let b64 = v8_str(scope, &base64_encode(&body));
        let _ = call_method(
            scope,
            ops,
            "op_navigate",
            &[tu.into(), md.into(), b64.into()],
        );
        return;
    }

    let mut raw_pairs: Vec<(String, String)> = Vec::new();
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
        if matches!(ftype.as_str(), "file" | "reset" | "button") {
            continue;
        }
        if ftype == "submit" || tag == "button" {
            let is_sub = sub_obj.is_some_and(|so| {
                let fv: Local<v8::Value> = f.into();
                fv.strict_equals(so.into())
            });
            if !is_sub {
                continue;
            }
        }
        let val = read_control_val(scope, f, &tag);
        raw_pairs.push((name, val));
    }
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
        let tu = v8_str(scope, &target_url);
        let md = v8_str(scope, "POST_TEXT_PLAIN");
        let bd = v8_str(scope, &plain_body);
        let _ = call_method(
            scope,
            ops,
            "op_navigate",
            &[tu.into(), md.into(), bd.into()],
        );
        return;
    }
    let encoded = raw_pairs
        .iter()
        .map(|(name, val)| format!("{}={}", form_url_encode(name), form_url_encode(val)))
        .collect::<Vec<_>>()
        .join("&");
    if method == "POST" {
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
        let sep = if target_url.contains('?') { '&' } else { '?' };
        let full = if encoded.is_empty() {
            target_url_plain.clone()
        } else {
            format!("{target_url}{sep}{encoded}")
        };
        if let Some(fe) = iframe_target {
            let fe_url = if target_url_plain.starts_with("about:") {
                target_url_plain
            } else {
                full
            };
            let nv = v8_str(scope, &fe_url);
            let tr = v8::Boolean::new(scope, true);
            let _ = call_global(
                scope,
                global,
                "__diting_loadIframeSrc",
                &[fe.into(), nv.into(), tr.into()],
            );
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

// ---------- HTMLFormElement -------------------------------------------------

unsafe extern "C" fn cb_htmlform_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'HTMLFormElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    if args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number()
    {
        let this = args.this();
        super::htmlelem_core_d2::def_own_hidden(scope, this, "_nid", args.get(1));
        return;
    }
    let he_opt =
        read_patch_slot(scope, args.data()).or_else(|| get_prop(scope, global, "HTMLElement"));
    if let Some(he) = he_opt {
        let mut argv = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            argv.push(args.get(i));
        }
        if let Some(inst) = reflect_construct_val(scope, global, he, &argv, args.new_target()) {
            rv.set(inst);
        }
    }
}

unsafe extern "C" fn cb_form_elements_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nl = collect_form_associated_controls(
        scope,
        global,
        args.this(),
        "input, select, textarea, button, fieldset, output, object",
    );
    let kind = v8_str(scope, "controls");
    if let Some(col) = call_global(
        scope,
        global,
        "__diting_mkCollection",
        &[nl.into(), kind.into()],
    ) {
        rv.set(col);
    }
}

unsafe extern "C" fn cb_form_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(els) =
        get_prop(scope, args.this(), "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(l) = get_prop(scope, els, "length") {
            rv.set(l);
        }
    }
}

unsafe extern "C" fn cb_form_action_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let doc_base = call_global(scope, global, "_docBase", &[])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let action = el_get_attr(scope, args.this(), "action")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| doc_base.clone());
    let resolved = resolve_url_against(scope, global, &action, &doc_base).unwrap_or(action);
    rv.set(v8_str(scope, &resolved).into());
}

unsafe extern "C" fn cb_form_action_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ak = v8_str(scope, "action");
    let _ = call_method(
        scope,
        args.this(),
        "setAttribute",
        &[ak.into(), args.get(0)],
    );
}

unsafe extern "C" fn cb_form_submit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let no_submitter = v8::undefined(scope);
    navigate_form_submit(scope, global, args.this(), no_submitter.into());
}

unsafe extern "C" fn cb_form_request_submit(info: *const FunctionCallbackInfo) {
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
        let owner_same = Local::<v8::Object>::try_from(sub)
            .ok()
            .and_then(|so| get_prop(scope, so, "form"))
            .map(|f| f.strict_equals(this.into()))
            .unwrap_or(false);
        if !owner_same {
            svg_throw_dom(
                scope,
                "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not owned by this form element.",
                "NotFoundError",
            );
            return;
        }
    }
    let valid = call_global(scope, global, "__interactiveValidate", &[this.into(), sub])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if !valid {
        return;
    }
    let Some(se_ctor) = get_prop(scope, global, "SubmitEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    set_bool(scope, init, "bubbles", true);
    set_bool(scope, init, "cancelable", true);
    let sub_init: Local<v8::Value> = if sub.is_undefined() {
        v8::null(scope).into()
    } else {
        sub
    };
    set_prop(scope, init, "submitter", sub_init);
    let tv = v8_str(scope, "submit");
    let Some(sev) = se_ctor.new_instance(scope, &[tv.into(), init.into()]) else {
        return;
    };
    let kt = v8_str(scope, "isTrusted");
    let bt = v8::Boolean::new(scope, true);
    let _ = call_global(
        scope,
        global,
        "_eventState",
        &[sev.into(), kt.into(), bt.into()],
    );
    let not_cancelled = call_method(scope, this, "dispatchEvent", &[sev.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if not_cancelled {
        navigate_form_submit(scope, global, this, sub);
    }
}

unsafe extern "C" fn cb_form_reset(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    set_bool(scope, init, "bubbles", true);
    set_bool(scope, init, "cancelable", true);
    let tv = v8_str(scope, "reset");
    let Some(ev) = ev_ctor.new_instance(scope, &[tv.into(), init.into()]) else {
        return;
    };
    let ok = call_method(scope, this, "dispatchEvent", &[ev.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if !ok {
        return;
    }
    let Some(els) =
        get_prop(scope, this, "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, els, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let vk = v8_str(scope, "value");
    for i in 0..len {
        let Some(f) = els
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if super::face_d1q::is_face(scope, f) {
            if get_prop(scope, f, "formResetCallback").is_some_and(|v| v.is_function()) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, f, "formResetCallback", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            continue;
        }
        let tag = get_prop(scope, f, "localName")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if tag == "select" {
            if let Some(opts) =
                get_prop(scope, f, "options").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let olen = get_prop(scope, opts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for j in 0..olen {
                    if let Some(o) = opts
                        .get_index(scope, j)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let hs = el_has_attr(scope, o, "selected");
                        set_bool(scope, o, "_selected", hs);
                    }
                }
            }
            let _ = call_global(scope, global, "_mirrorSelectLabel", &[f.into()]);
            continue;
        }
        if tag == "input" {
            let ftype = el_get_attr(scope, f, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ftype == "checkbox" || ftype == "radio" {
                let hc = el_has_attr(scope, f, "checked");
                set_bool(scope, f, "checked", hc);
                continue;
            }
        }
        if f.has(scope, vk.into()).unwrap_or(false) {
            let def_val = if tag == "textarea" {
                get_prop(scope, f, "textContent")
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                el_get_attr(scope, f, "value").unwrap_or_default()
            };
            set_str(scope, f, "value", &def_val);
        }
    }
}

thread_local! {
    static FORM_PX_ACTIVE: std::cell::RefCell<Vec<i32>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct FormPxGuard(Option<i32>);

impl FormPxGuard {
    fn enter(nid: Option<i32>) -> Option<Self> {
        let Some(id) = nid else {
            return Some(Self(None));
        };
        let already = FORM_PX_ACTIVE.with(|c| {
            let mut v = c.borrow_mut();
            if v.contains(&id) {
                true
            } else {
                v.push(id);
                false
            }
        });
        (!already).then_some(Self(Some(id)))
    }
}

impl Drop for FormPxGuard {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            FORM_PX_ACTIVE.with(|c| {
                c.borrow_mut().retain(|&x| x != id);
            });
        }
    }
}

unsafe extern "C" fn cb_form_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let receiver = args.get(2);
    let global = scope.get_current_context().global(scope);
    let Some(v) = reflect_get(scope, global, target, prop, receiver) else {
        return;
    };
    if !v.is_undefined() || !prop.is_string() {
        rv.set(v);
        return;
    }
    let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
    let Some(_guard) = FormPxGuard::enter(fnid) else {
        rv.set_undefined();
        return;
    };
    if let Some(els) =
        get_prop(scope, target, "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ni) = call_method(scope, els, "namedItem", &[prop])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        {
            rv.set(ni);
            return;
        }
    }
    rv.set_undefined();
}

unsafe extern "C" fn cb_form_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if target.has(scope, prop).unwrap_or(false) {
        rv.set_bool(true);
        return;
    }
    if !prop.is_string() {
        rv.set_bool(false);
        return;
    }
    let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
    let Some(_guard) = FormPxGuard::enter(fnid) else {
        rv.set_bool(false);
        return;
    };
    let hit = get_prop(scope, target, "elements")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|els| call_method(scope, els, "namedItem", &[prop]))
        .map(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or(false);
    rv.set_bool(hit);
}

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_form_and_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some((he_ctor, _)) = svg_proto(scope, global, "HTMLElement") {
        let he_slot = alloc_patch_slot(scope, global, he_ctor.into());
        if let Some((fc, fp)) = build_elem_sub_ctor(
            scope,
            global,
            "HTMLFormElement",
            he_ctor,
            cb_htmlform_ctor,
            Some(he_slot),
        ) {
            set_prop(scope, global, "HTMLFormElement", fc.into());
            svg_dacc(scope, fp, "elements", cb_form_elements_get, None, None);
            svg_dacc(scope, fp, "length", cb_form_length_get, None, None);
            svg_dacc(
                scope,
                fp,
                "action",
                cb_form_action_get,
                Some(cb_form_action_set),
                None,
            );
            svg_dmth(scope, fp, "submit", 0, cb_form_submit, None);
            svg_dmth(scope, fp, "requestSubmit", 0, cb_form_request_submit, None);
            svg_dmth(scope, fp, "reset", 0, cb_form_reset, None);
        }
    }

    let form_px = v8::Object::new(scope);
    if let Some(gf) = make_native_fn(scope, cb_form_px_get, "get", 3, None) {
        set_prop(scope, form_px, "get", gf.into());
    }
    if let Some(hf) = make_native_fn(scope, cb_form_px_has, "has", 2, None) {
        set_prop(scope, form_px, "has", hf.into());
    }
    super::dispatch::mark_platform_proxy_handler(scope, form_px);
    install_hidden_val(scope, global, "_formNamedProxy", form_px.into());
    push_hide_list(scope, global, "_formNamedProxy");

    install_iframe(scope, global);
}
