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
use super::htmlelem_core_d2::{
    build_elem_sub_ctor, cb_resolved_src_get, def_own_hidden, html_interface_impl, push_hide_list,
    reflect_construct_val,
};
use super::svg_lists_d1q::reflect_get;
use super::svg_values_d1q::{
    check_svg_iface, el_get_attr, el_has_attr, el_rm_attr, set_num, svg_dacc, svg_dmth, svg_proto,
    svg_throw_dom, svg_throw_type,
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

unsafe extern "C" fn cb_iframe_unused(_: *const FunctionCallbackInfo) {}

// ---------- Form encoding & _navigateFormSubmit -----------------------------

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

fn resolve_url_against(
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
    if !target_trim.is_empty() {
        let tl = target_trim.to_ascii_lowercase();
        if !matches!(tl.as_str(), "_self" | "_top" | "_parent") {
            return;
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

    let qsel = v8_str(scope, "input, select, textarea, button");
    let Some(fields) = call_method(scope, el, "querySelectorAll", &[qsel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let flen = get_prop(scope, fields, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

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

    let mut pairs = Vec::new();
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
        pairs.push(format!(
            "{}={}",
            form_url_encode(&name),
            form_url_encode(&val)
        ));
    }
    let encoded = pairs.join("&");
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
        let sep = if target_url.contains('?') { '&' } else { '?' };
        let full = if encoded.is_empty() {
            target_url
        } else {
            format!("{target_url}{sep}{encoded}")
        };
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
    let sel = v8_str(
        scope,
        "input, select, textarea, button, fieldset, output, object",
    );
    let Some(nl) = call_method(scope, args.this(), "querySelectorAll", &[sel.into()]) else {
        return;
    };
    let kind = v8_str(scope, "controls");
    let global = scope.get_current_context().global(scope);
    if let Some(col) = call_global(scope, global, "__diting_mkCollection", &[nl, kind.into()]) {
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
    navigate_form_submit(scope, global, args.this(), args.get(0));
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
    let hit = get_prop(scope, target, "elements")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|els| call_method(scope, els, "namedItem", &[prop]))
        .map(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or(false);
    rv.set_bool(hit);
}

// ---------- Iframe loader & HTMLIFrameElement -------------------------------

fn in_iframe_doc(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let mut cur: Option<Local<v8::Value>> = Some(el.into());
    for _ in 0..512 {
        let Some(cv) = cur.filter(|v| !v.is_null_or_undefined()) else {
            return false;
        };
        let Ok(co) = Local::<v8::Object>::try_from(cv) else {
            return false;
        };
        if get_prop(scope, co, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return true;
        }
        cur = get_prop(scope, co, "parentNode");
    }
    false
}

fn build_iframe_doc_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    html: &str,
    url: &str,
    use_def_hidden: bool,
) {
    let Some(doc_ctor) = get_prop(scope, global, "_IframeDocument")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(win_ctor) = get_prop(scope, global, "_IframeWindow")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let hv = v8_str(scope, html);
    let uv = v8_str(scope, url);
    let Some(idoc) = doc_ctor.new_instance(scope, &[hv.into(), uv.into(), el.into()]) else {
        return;
    };
    let Some(iwin) = win_ctor.new_instance(scope, &[idoc.into(), uv.into(), el.into()]) else {
        return;
    };
    def_own_hidden(scope, el, "_iframeDoc", idoc.into());
    def_own_hidden(scope, el, "_iframeWin", iwin.into());
    if !use_def_hidden {
        let nl = v8::null(scope);
        def_own_hidden(scope, el, "_iframeXWin", nl.into());
    }
}

fn finish_empty_iframe_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    fin_url: &str,
) {
    build_iframe_doc_win(
        scope,
        global,
        el,
        "<!DOCTYPE html><html><head></head><body></body></html>",
        fin_url,
        false,
    );
    let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);
    {
        v8::tc_scope!(let tc, scope);
        let nav_s = v8_str(tc, "navigated");
        let _ = call_global(
            tc,
            global,
            "__diting_frameEvent",
            &[nav_s.into(), el.into()],
        );
    }
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let lv = v8_str(scope, "load");
        if let Some(ev) = ev_ctor.new_instance(scope, &[lv.into()]) {
            let _ = call_method(scope, el, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn page_origin_str(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "document_url");
    let raw = call_global(tc, global, "_domParse", &[cmd.into()])
        .filter(|v| v.boolean_value(tc))
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_else(|| "about:blank".to_string());
    let Some(url_ctor) =
        get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return String::new();
    };
    let uv = v8_str(tc, &raw);
    url_ctor
        .new_instance(tc, &[uv.into()])
        .and_then(|uo| get_prop(tc, uo, "origin"))
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_default()
}

pub(crate) fn load_iframe_src_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    url: &str,
    force: bool,
) {
    let srcdoc = el_get_attr(scope, el, "srcdoc");
    if let (Some(sd), false) = (srcdoc, force) {
        let cur_u = get_prop(scope, el, "_iframeLoadUrl")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        if cur_u == "about:srcdoc" && cur_seq > 0.0 {
            return;
        }
        let seq = cur_seq + 1.0;
        let seq_num = v8::Number::new(scope, seq);
        let sd_url = v8_str(scope, "about:srcdoc");
        def_own_hidden(scope, el, "_iframeLoadSeq", seq_num.into());
        def_own_hidden(scope, el, "_iframeLoadUrl", sd_url.into());
        v8::tc_scope!(let tc, scope);
        build_iframe_doc_win(tc, global, el, &sd, "about:srcdoc", false);
        let pwin = get_prop(tc, el, "_parentWin").unwrap_or_else(|| v8::undefined(tc).into());
        let _ = call_global(tc, global, "_registerIframe", &[el.into(), pwin]);
        let seq_v = v8::Number::new(tc, seq);
        let _ = call_global(tc, global, "_runSrcdocScripts", &[el.into(), seq_v.into()]);
        if let Some(ex) = tc.exception() {
            tc.reset();
            let _ = call_global(tc, global, "__diting_reportUncaughtError", &[ex]);
        }
        return;
    }

    let mut full_url = url.to_string();
    if !full_url.contains("://") {
        let parent_href = get_prop(scope, el, "_parentWin")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|pw| get_prop(scope, pw, "location"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|loc| get_prop(scope, loc, "href"))
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"));
        let base = parent_href.unwrap_or_else(|| {
            call_global(scope, global, "_docBase", &[])
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
        if let Some(res) = resolve_url_against(scope, global, url, &base) {
            full_url = res;
        }
    }

    let cur_u = get_prop(scope, el, "_iframeLoadUrl")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    if !force && cur_u == full_url && cur_seq > 0.0 {
        return;
    }
    let seq = cur_seq + 1.0;
    let seq_num = v8::Number::new(scope, seq);
    let fu_s = v8_str(scope, &full_url);
    def_own_hidden(scope, el, "_iframeLoadSeq", seq_num.into());
    def_own_hidden(scope, el, "_iframeLoadUrl", fu_s.into());
    let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);
    let page_origin = page_origin_str(scope, global);

    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, el.into());
    let sv = v8::Number::new(scope, seq);
    ctx.set_index(scope, 1, sv.into());
    let fuv = v8_str(scope, &full_url);
    ctx.set_index(scope, 2, fuv.into());
    let pov = v8_str(scope, &page_origin);
    ctx.set_index(scope, 3, pov.into());

    let Some(res0) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let p0 = res0.get_promise(scope);
    let u = v8::undefined(scope);
    let _ = res0.resolve(scope, u.into());
    let (Some(f_start), Some(f_ok), Some(f_err)) = (
        v8::Function::builder_raw(cb_iframe_fetch_start)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_iframe_fetch_ok)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_iframe_fetch_err)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) else {
        return;
    };
    if let Some(p1) = p0.then(scope, f_start) {
        if p1.then2(scope, f_ok, f_err).is_some() {
            let cnt = get_prop(scope, global, "__diting_inflightIframes")
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(0.0);
            set_num(scope, global, "__diting_inflightIframes", cnt + 1.0);
        }
    }
}

unsafe extern "C" fn cb_iframe_fetch_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(full_url) = ctx.get_index(scope, 2) else {
        return;
    };
    let Some(page_origin) = ctx.get_index(scope, 3) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let get_s = v8_str(scope, "GET");
    let hdr_s = v8_str(scope, "{}");
    let empty_s = v8_str(scope, "");
    let mode_s = v8_str(scope, "no-cors");
    let cred_s = v8_str(scope, "include");
    let ref_s = v8_str(scope, "\0about:client");
    if let Some(p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            full_url,
            get_s.into(),
            hdr_s.into(),
            empty_s.into(),
            page_origin,
            mode_s.into(),
            cred_s.into(),
            ref_s.into(),
        ],
    ) {
        rv.set(p);
    }
}

unsafe extern "C" fn cb_iframe_fetch_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let inflight = get_prop(scope, global, "__diting_inflightIframes")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    set_num(
        scope,
        global,
        "__diting_inflightIframes",
        (inflight - 1.0).max(0.0),
    );
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let seq = ctx
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-2.0);
    if cur_seq != seq {
        return;
    }
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();

    let parsed = args
        .get(0)
        .to_string(scope)
        .and_then(|s| {
            v8::tc_scope!(let tc, scope);
            v8::json::parse(tc, s)
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let status = parsed
        .and_then(|p| get_prop(scope, p, "status"))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let fin_url = parsed
        .and_then(|p| {
            get_prop(scope, p, "final_url")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, p, "url").filter(|v| v.boolean_value(scope)))
        })
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or(full_url);

    if (200..=399).contains(&status) {
        let mut ct = String::new();
        if let Some(hdrs) = parsed
            .and_then(|p| get_prop(scope, p, "headers"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(names) = hdrs.get_own_property_names(scope, Default::default()) {
                for i in 0..names.length() {
                    if let Some(k) = names.get_index(scope, i) {
                        let ks = k
                            .to_string(scope)
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if ks.eq_ignore_ascii_case("content-type") {
                            ct = hdrs
                                .get(scope, k)
                                .and_then(|v| v.to_string(scope))
                                .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
                                .unwrap_or_default();
                            break;
                        }
                    }
                }
            }
        }
        if ct.contains("pdf") || ct.contains("wordprocessingml") || ct == "application/octet-stream"
        {
            finish_empty_iframe_load(scope, global, el, &fin_url);
            return;
        }
        let html = parsed
            .and_then(|p| get_prop(scope, p, "body"))
            .filter(|v| v.is_string())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        build_iframe_doc_win(scope, global, el, &html, &fin_url, false);
        let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
        let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);
        let seq_v = v8::Number::new(scope, seq);
        let _ = call_global(
            scope,
            global,
            "_runSrcdocScripts",
            &[el.into(), seq_v.into()],
        );
        return;
    }
    finish_empty_iframe_load(scope, global, el, &fin_url);
}

unsafe extern "C" fn cb_iframe_fetch_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let inflight = get_prop(scope, global, "__diting_inflightIframes")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    set_num(
        scope,
        global,
        "__diting_inflightIframes",
        (inflight - 1.0).max(0.0),
    );
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let seq = ctx
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-2.0);
    if cur_seq != seq {
        return;
    }
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    finish_empty_iframe_load(scope, global, el, &full_url);
}

unsafe extern "C" fn cb_load_iframe_src_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let url = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let force = args.get(2).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    load_iframe_src_impl(scope, global, el, &url, force);
}

unsafe extern "C" fn cb_iframe_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    let sk = v8_str(scope, "src");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, sk.into(), v);
    if v.boolean_value(scope) {
        let Some(vs_js) = v.to_string(scope) else {
            return;
        };
        let vs = vs_js.to_rust_string_lossy(scope);
        if vs != "about:blank"
            && (get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
                || in_iframe_doc(scope, this))
        {
            load_iframe_src_impl(scope, global, this, &vs, true);
        }
    }
}

unsafe extern "C" fn cb_iframe_srcdoc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let s = el_get_attr(scope, args.this(), "srcdoc").unwrap_or_default();
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_iframe_srcdoc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    if v.is_null_or_undefined() {
        el_rm_attr(scope, this, "srcdoc");
        return;
    }
    let sk = v8_str(scope, "srcdoc");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, sk.into(), v);
    let is_conn = get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope));
    if !is_conn && in_iframe_doc(scope, this) {
        let nl = v8::null(scope);
        def_own_hidden(scope, this, "_iframeLoadUrl", nl.into());
        load_iframe_src_impl(scope, global, this, "about:srcdoc", false);
    }
}

fn ensure_lazy_iframe_pair(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    let lazy_url = if el_has_attr(scope, this, "srcdoc") {
        "about:srcdoc".to_string()
    } else {
        get_prop(scope, this, "src")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"))
            .unwrap_or_else(|| "about:blank".to_string())
    };
    build_iframe_doc_win(
        scope,
        global,
        this,
        "<!DOCTYPE html><html><head></head><body></body></html>",
        &lazy_url,
        true,
    );
}

unsafe extern "C" fn cb_iframe_content_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(this) = check_svg_iface(scope, global, args.this().into(), "HTMLIFrameElement") else {
        return;
    };
    if !get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
        && !in_iframe_doc(scope, this)
    {
        rv.set_null();
        return;
    }
    if let Some(idoc) = get_prop(scope, this, "_iframeDoc")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let page_origin = page_origin_str(scope, global);
        let doc_url = get_prop(scope, idoc, "_url")
            .filter(|v| v.boolean_value(scope))
            .or_else(|| get_prop(scope, this, "src").filter(|v| v.boolean_value(scope)))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let iframe_origin = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|uc| {
                    let uv = v8_str(tc, &doc_url);
                    uc.new_instance(tc, &[uv.into()])
                })
                .and_then(|uo| get_prop(tc, uo, "origin"))
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        if el_has_attr(scope, this, "srcdoc")
            || page_origin == iframe_origin
            || doc_url.is_empty()
            || doc_url == "about:blank"
            || doc_url == "about:srcdoc"
            || !doc_url.contains("://")
        {
            rv.set(idoc.into());
        } else {
            rv.set_null();
        }
        return;
    }
    ensure_lazy_iframe_pair(scope, global, this);
    if let Some(idoc) = get_prop(scope, this, "_iframeDoc") {
        rv.set(idoc);
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_iframe_content_win_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(this) = check_svg_iface(scope, global, args.this().into(), "HTMLIFrameElement") else {
        return;
    };
    if !get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
        && !in_iframe_doc(scope, this)
    {
        rv.set_null();
        return;
    }
    if get_prop(scope, this, "_iframeWin")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .is_none()
    {
        ensure_lazy_iframe_pair(scope, global, this);
    }
    if get_prop(scope, global, "__diting_frameWindowFace").is_some_and(|v| v.is_function()) {
        if let Some(face) = call_global(scope, global, "__diting_frameWindowFace", &[this.into()]) {
            rv.set(face);
            return;
        }
    }
    if let Some(w) = get_prop(scope, this, "_iframeWin") {
        rv.set(w);
    } else {
        rv.set_null();
    }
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
    install_hidden_val(scope, global, "_formNamedProxy", form_px.into());
    push_hide_list(scope, global, "_formNamedProxy");

    install_hidden_val(
        scope,
        global,
        "__diting_inflightIframes",
        v8::Integer::new(scope, 0).into(),
    );
    push_hide_list(scope, global, "__diting_inflightIframes");
    if let Some(lf) = make_native_fn(scope, cb_load_iframe_src_fn, "_loadIframeSrc", 3, None) {
        install_hidden_val(scope, global, "__diting_loadIframeSrc", lf.into());
        push_hide_list(scope, global, "__diting_loadIframeSrc");
    }

    if let Some((ic, ip)) =
        html_interface_impl(scope, global, "HTMLIFrameElement", &["iframe"], None, None)
    {
        set_prop(scope, global, "HTMLIFrameElement", ic.into());
        svg_dacc(
            scope,
            ip,
            "src",
            cb_resolved_src_get,
            Some(cb_iframe_src_set),
            None,
        );
        svg_dacc(
            scope,
            ip,
            "srcdoc",
            cb_iframe_srcdoc_get,
            Some(cb_iframe_srcdoc_set),
            None,
        );
        svg_dacc(
            scope,
            ip,
            "contentDocument",
            cb_iframe_content_doc_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            ip,
            "contentWindow",
            cb_iframe_content_win_get,
            None,
            None,
        );
    }
}
