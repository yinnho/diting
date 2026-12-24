//! Native `HTMLFormElement` submission (`submit`, `requestSubmit`,
//! `navigate_form_submit`, HTML §4.10.21.3 planned navigation for iframe
//! targets, and CSP `form-action` hook).
//!
//! Split out of `htmlelem_form_iframe_d2.rs` to stay under the 1,500-line cap.

use v8::Local;

use super::htmlelem_core::def_own_hidden;
use super::htmlelem_form_iframe::{
    collect_form_associated_controls, find_named_iframe_element, resolve_url_against,
};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, idx_str_lossy, idx_u32, prop_bool, prop_fn, prop_obj, prop_to_str,
    prop_u32, webidl_cb,
};
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::fetch::fetch_helpers::encode_base64 as base64_encode;
use crate::webidl::fetch::form_data::read_control_val;
use crate::webidl::svg::svg_values::{el_get_attr, el_has_attr, svg_throw_dom, svg_throw_type};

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
    if let Some(fd_ctor) = prop_fn(scope, global, "FormData") {
        if crate::webidl::core::value_families::is_instance_of_global(
            scope,
            global,
            el.into(),
            "HTMLFormElement",
        ) {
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
                    crate::webidl::fetch::form_data::form_data_entries_v8(tc, fd_obj)
                {
                    for (k_s, val_v) in pairs {
                        if crate::webidl::core::value_families::is_instance_of_global(
                            tc, global, val_v, "File",
                        ) {
                            if let Some(fo) = as_obj(val_v) {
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
    let flen = prop_u32(scope, fields, "length").unwrap_or(0);
    let mut entries = Vec::new();
    for i in 0..flen {
        let Some(f) = idx_obj(scope, fields, i) else {
            continue;
        };
        let Some(name) = el_get_attr(scope, f, "name").filter(|s| !s.is_empty()) else {
            continue;
        };
        if el_get_attr(scope, f, "disabled").is_some() {
            continue;
        }
        let tag = prop_to_str(scope, f, "localName").unwrap_or_default();
        let ftype = el_get_attr(scope, f, "type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if (ftype == "checkbox" || ftype == "radio") && !prop_bool(scope, f, "checked") {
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
            if let Some(fo) = prop_obj(scope, f, "files") {
                let file_n = prop_u32(scope, fo, "length").unwrap_or(0);
                for j in 0..file_n {
                    if let Some(file) = idx_obj(scope, fo, j) {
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

pub(crate) fn hard_wrap_textarea_value(val: &str, cols: usize) -> String {
    if cols == 0 {
        return val.to_string();
    }
    let normalized = crate::webidl::fetch::form_data::normalize_form_crlf(val);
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

pub(crate) fn next_planned_nav_seq(
    scope: &mut v8::PinScope<'_, '_>,
    target_nav: Local<'_, v8::Object>,
) -> u32 {
    let prev = prop_u32(scope, target_nav, "__diting_planned_nav_seq").unwrap_or(0);
    let next = prev.wrapping_add(1);
    let seq = if next == 0 { 1 } else { next };
    let sv = v8::Integer::new_from_unsigned(scope, seq);
    def_own_hidden(scope, target_nav, "__diting_planned_nav_seq", sv.into());
    seq
}

fn next_form_planned_nav_seq(scope: &mut v8::PinScope<'_, '_>, form: Local<'_, v8::Object>) -> u32 {
    let prev = prop_u32(scope, form, "__diting_form_planned_nav_seq").unwrap_or(0);
    let next = prev.wrapping_add(1);
    let seq = if next == 0 { 1 } else { next };
    let sv = v8::Integer::new_from_unsigned(scope, seq);
    def_own_hidden(scope, form, "__diting_form_planned_nav_seq", sv.into());
    seq
}

fn consume_form_user_activation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    form: Local<'_, v8::Object>,
) {
    let fl = v8::Boolean::new(scope, false);
    if let Some(ua) = prop_obj(scope, form, "ownerDocument")
        .and_then(|d| get_prop(scope, d, "defaultView"))
        .and_then(as_obj)
        .and_then(|w| get_prop(scope, w, "navigator"))
        .and_then(as_obj)
        .and_then(|n| get_prop(scope, n, "userActivation"))
        .and_then(as_obj)
    {
        set_prop(scope, ua, "_isActive", fl.into());
    }
    if let Some(ua) = prop_obj(scope, global, "navigator")
        .and_then(|n| get_prop(scope, n, "userActivation"))
        .and_then(as_obj)
    {
        set_prop(scope, ua, "_isActive", fl.into());
    }
    if let Some(ua) =
        crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:userActivation")
    {
        set_prop(scope, ua, "_isActive", fl.into());
    }
}

/// Re-encode a raw form `action` URL's query portion using the document's
/// character encoding (WHATWG URL §4.3 query state with encoding override)
/// before passing it to `new URL(...)`, which otherwise always UTF-8 encodes.
fn encode_action_query_for_charset(action: &str, doc_enc: &str) -> Option<String> {
    let enc_l = doc_enc.trim().to_ascii_lowercase();
    if enc_l.is_empty()
        || enc_l == "utf-8"
        || enc_l == "utf8"
        || enc_l == "utf-16"
        || enc_l == "utf-16be"
        || enc_l == "utf-16le"
    {
        return None;
    }
    let q_idx = action.find('?')?;
    let after_q = &action[q_idx + 1..];
    let (raw_q, frag) = match after_q.find('#') {
        Some(h) => (&after_q[..h], &after_q[h..]),
        None => (after_q, ""),
    };
    if raw_q.is_ascii() {
        return None;
    }
    let bytes = crate::webidl::fetch::form_data::encode_form_bytes(raw_q, doc_enc);
    let mut out = String::with_capacity(action.len() + 16);
    out.push_str(&action[..=q_idx]);
    for &b in &bytes {
        if !(0x20..=0x7E).contains(&b) || matches!(b, b' ' | b'"' | b'#' | b'<' | b'>' | b'\'') {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        } else {
            out.push(b as char);
        }
    }
    out.push_str(frag);
    Some(out)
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
    fe_seq: u32,
    form_seq: u32,
    url: &str,
    method: &str,
    headers_json: &str,
    body: &str,
) {
    let payload = v8::Array::new(scope, 8);
    payload.set_index(scope, 0, form.into());
    payload.set_index(scope, 1, fe.into());
    let sv = v8::Integer::new_from_unsigned(scope, fe_seq);
    payload.set_index(scope, 2, sv.into());
    let uv = v8_str(scope, url);
    let mv = v8_str(scope, method);
    let hv = v8_str(scope, headers_json);
    let bv = v8_str(scope, body);
    let fsv = v8::Integer::new_from_unsigned(scope, form_seq);
    payload.set_index(scope, 3, uv.into());
    payload.set_index(scope, 4, mv.into());
    payload.set_index(scope, 5, hv.into());
    payload.set_index(scope, 6, bv.into());
    payload.set_index(scope, 7, fsv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_form_planned_nav)
        .data(payload.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

webidl_cb!(pub(crate) fn cb_form_planned_nav(scope, args) -> Option<()> {
    let payload = as_arr(args.data())?;
    let form = idx_obj(scope, payload, 0)?;
    let fe = idx_obj(scope, payload, 1)?;
    let expected_fe_seq = idx_u32(scope, payload, 2).unwrap_or(0);
    let expected_form_seq = idx_u32(scope, payload, 7).unwrap_or(0);
    let current_fe_seq = prop_u32(scope, fe, "__diting_planned_nav_seq").unwrap_or(0);
    let current_form_seq = prop_u32(scope, form, "__diting_form_planned_nav_seq").unwrap_or(0);
    if expected_fe_seq == 0
        || current_fe_seq != expected_fe_seq
        || expected_form_seq == 0
        || current_form_seq != expected_form_seq
    {
        return None;
    }
    let url = idx_str_lossy(scope, payload, 3).unwrap_or_default();
    let method = idx_str_lossy(scope, payload, 4).unwrap_or_else(|| "GET".to_string());
    let headers_json = idx_str_lossy(scope, payload, 5).unwrap_or_else(|| "{}".to_string());
    let body = idx_str_lossy(scope, payload, 6).unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    super::htmlelem_iframe::load_iframe_request_impl(
        scope,
        global,
        fe,
        &url,
        &method,
        &headers_json,
        &body,
        true,
    );
});

fn check_form_action_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_url: &str,
) -> bool {
    let Some(hook) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:checkElementCsp")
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
    if !prop_bool(scope, form, "isConnected") {
        return false;
    }
    let Some(doc) = get_prop(scope, form, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
    else {
        return false;
    };
    if prop_bool(scope, doc, "_detachedDoc") {
        return false;
    }
    if let Some(fe) = prop_obj(scope, doc, "_iframeEl") {
        return prop_bool(scope, fe, "isConnected")
            && prop_obj(scope, fe, "_iframeDoc").is_some_and(|cur| cur.strict_equals(doc.into()));
    }
    get_prop(scope, doc, "defaultView").is_some_and(|v| v.is_object() && !v.is_null())
}

fn find_ancestor_dialog<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = prop_obj(scope, start, "parentNode");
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
        cur = prop_obj(scope, node, "parentNode");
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
    let sub_obj = as_obj(submitter_val).filter(|_| !submitter_val.is_null_or_undefined());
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
                    v8_str(scope, "").into()
                };
                super::html_dialog::dialog_close_from_form(scope, global, dialog, ret_val);
            }
        }
        return;
    }
    let sub_attr = |scope: &mut v8::PinScope<'_, '_>, k: &str| -> Option<String> {
        sub_obj
            .and_then(|so| el_get_attr(scope, so, k))
            .filter(|s| !s.is_empty())
    };
    let doc_obj_early =
        prop_obj(scope, el, "ownerDocument").or_else(|| prop_obj(scope, global, "document"));
    let base_target = doc_obj_early
        .and_then(|d| {
            let q = v8_str(scope, "base[target]");
            call_method(scope, d, "querySelector", &[q.into()]).and_then(as_obj)
        })
        .and_then(|b| el_get_attr(scope, b, "target"))
        .filter(|s| !s.is_empty());
    let target = sub_attr(scope, "formtarget")
        .or_else(|| el_get_attr(scope, el, "target").filter(|s| !s.is_empty()))
        .or(base_target)
        .unwrap_or_default();
    let target_trim = target.trim();
    let mut iframe_target: Option<Local<'_, v8::Object>> = None;
    let mut popup_target: Option<String> = None;
    if !target_trim.is_empty() {
        let tl = target_trim.to_ascii_lowercase();
        if !matches!(tl.as_str(), "_self" | "_top" | "_parent") {
            iframe_target = find_named_iframe_element(scope, global, target_trim);
            if iframe_target.is_none() {
                popup_target = Some(target_trim.to_string());
            }
        }
    }
    if iframe_target.is_none()
        && (target_trim.is_empty() || target_trim.eq_ignore_ascii_case("_self"))
    {
        if let Some(fe) = prop_obj(scope, el, "ownerDocument")
            .and_then(|d| get_prop(scope, d, "defaultView"))
            .and_then(as_obj)
            .and_then(|w| get_prop(scope, w, "frameElement"))
            .and_then(as_obj)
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
    let doc_obj =
        prop_obj(scope, el, "ownerDocument").or_else(|| prop_obj(scope, global, "document"));
    let doc_url = doc_obj
        .and_then(|d| get_prop(scope, d, "URL"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| {
            prop_obj(scope, global, "location")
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
    let target_url = if action.is_empty() {
        doc_url
    } else {
        let action_enc =
            encode_action_query_for_charset(&action, &doc_enc).unwrap_or_else(|| action.clone());
        resolve_url_against(scope, global, &action_enc, &base_url).unwrap_or(action_enc)
    };

    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let entries = collect_submit_entries(scope, global, el, sub_obj);
    if !form_can_navigate(scope, el) {
        return;
    }
    if !check_form_action_csp(scope, global, &target_url) {
        return;
    }
    let form_owner_win = doc_obj
        .and_then(|d| prop_obj(scope, d, "defaultView"))
        .unwrap_or_else(|| Local::new(scope, global));
    if crate::webidl::perf::js_nav::is_js_url(&target_url) {
        let self_fe = prop_obj(scope, form_owner_win, "_iframeEl")
            .or_else(|| doc_obj.and_then(|d| prop_obj(scope, d, "_iframeEl")));
        let self_target = || match self_fe {
            Some(fe) => (crate::webidl::perf::js_nav::TARGET_IFRAME, Some(fe)),
            None => (crate::webidl::perf::js_nav::TARGET_SELF, None),
        };
        let (tkind, tobj) = if let Some(fe) = iframe_target {
            (crate::webidl::perf::js_nav::TARGET_IFRAME, Some(fe))
        } else if let Some(tname) = popup_target {
            let ttrim = tname.trim();
            let owner_name = crate::webidl::core::v8_util::prop_str(scope, form_owner_win, "name")
                .unwrap_or_default();
            let global_name =
                crate::webidl::core::v8_util::prop_str(scope, global, "name").unwrap_or_default();
            if !ttrim.is_empty() && (ttrim == owner_name || ttrim == global_name) {
                self_target()
            } else {
                let mut found_named: Option<Local<'_, v8::Object>> = None;
                if let Some(d) = doc_obj {
                    let sel = v8_str(scope, "iframe[name],frame[name]");
                    if let Some(list) =
                        call_method(scope, d, "querySelectorAll", &[sel.into()]).and_then(as_obj)
                    {
                        let len = prop_u32(scope, list, "length").unwrap_or(0);
                        for i in 0..len {
                            if let Some(f) = idx_obj(scope, list, i) {
                                if el_get_attr(scope, f, "name").as_deref() == Some(ttrim) {
                                    found_named = Some(f);
                                    break;
                                }
                            }
                        }
                    }
                }
                if found_named.is_none() {
                    if let Some(np_map) = crate::webidl::core::v8_util::priv_get(
                        scope,
                        global,
                        b"diting#g:namedPopups",
                    )
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                    {
                        let nk = v8_str(scope, ttrim);
                        if let Some(np) = np_map.get(scope, nk.into()).and_then(as_obj) {
                            if !prop_bool(scope, np, "closed") {
                                found_named = prop_obj(scope, np, "_ditingAuxEl").or_else(|| {
                                    crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el(
                                        scope, global, np,
                                    )
                                });
                            }
                        }
                    }
                }
                if let Some(fe) = found_named {
                    (crate::webidl::perf::js_nav::TARGET_IFRAME, Some(fe))
                } else {
                    let rel_raw = el_get_attr(scope, el, "rel").unwrap_or_default();
                    let rel_tokens: Vec<String> = rel_raw
                        .split_ascii_whitespace()
                        .map(|t| t.to_ascii_lowercase())
                        .collect();
                    let has_noopener = rel_tokens
                        .iter()
                        .any(|t| t == "noreferrer" || t == "noopener")
                        || (ttrim.eq_ignore_ascii_case("_blank")
                            && !rel_tokens.iter().any(|t| t == "opener"));
                    let kind = if has_noopener {
                        crate::webidl::perf::js_nav::TARGET_BLANK_NOOPENER
                    } else {
                        crate::webidl::perf::js_nav::TARGET_BLANK_OPENER
                    };
                    (kind, None)
                }
            }
        } else {
            self_target()
        };
        let saved = crate::webidl::iframe::iframe_nav::swap_incumbent_window(
            scope,
            global,
            form_owner_win.into(),
        );
        crate::webidl::perf::js_nav::queue_js_nav(
            scope,
            global,
            &target_url,
            tkind,
            tobj,
            Some(el),
        );
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
        return;
    }
    if let Some(fe) = iframe_target {
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            fe,
            "_ditingNavInitiatorWin",
            form_owner_win.into(),
        );
    }
    let form_seq = next_form_planned_nav_seq(scope, el);
    let nav_seq = if let Some(fe) = iframe_target {
        next_planned_nav_seq(scope, fe)
    } else {
        0
    };

    if method == "POST" && enctype == "multipart/form-data" {
        let charset = crate::webidl::fetch::form_data::resolve_form_charset(
            el_get_attr(scope, el, "accept-charset").as_deref(),
        );
        let boundary = "----DitingFormBoundary7ee7f336d2";
        let mut body: Vec<u8> = Vec::new();
        for entry in entries {
            match entry {
                SubmitEntry::File(name, file) => {
                    let fname_raw = prop_to_str(scope, file, "name").unwrap_or_default();
                    let name_norm = crate::webidl::fetch::form_data::normalize_form_crlf(&name);
                    let name_enc = crate::webidl::fetch::form_data::esc_mp_bytes(
                        &crate::webidl::fetch::form_data::encode_form_bytes(&name_norm, charset),
                    );
                    let fname_enc = crate::webidl::fetch::form_data::esc_mp_bytes(
                        &crate::webidl::fetch::form_data::encode_form_bytes(&fname_raw, charset),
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
                        crate::webidl::fetch::form_data::normalize_form_crlf(&val)
                    };
                    let name_norm = crate::webidl::fetch::form_data::normalize_form_crlf(&name);
                    let name_enc = crate::webidl::fetch::form_data::esc_mp_bytes(
                        &crate::webidl::fetch::form_data::encode_form_bytes(&name_norm, charset),
                    );
                    let val_enc =
                        crate::webidl::fetch::form_data::encode_form_bytes(&eff_val, charset);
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
                "{{\"Content-Type\":\"multipart/form-data; boundary={boundary}\",\"__diting_body_b64\":\"1\",\"__diting_csp_kind\":\"form-action\"}}"
            );
            schedule_planned_form_nav(
                scope,
                global,
                el,
                fe,
                nav_seq,
                form_seq,
                &target_url,
                "POST",
                &hdrs,
                &b64_str,
            );
            return;
        }
        if let Some(tname) = popup_target {
            if submit_form_post_to_popup(
                scope,
                global,
                el,
                &tname,
                &target_url,
                &format!("POST_MULTIPART:{boundary}"),
                &b64_str,
            ) {
                return;
            }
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
    let eff_charset = if accept_cs.trim().is_empty() {
        doc_enc.clone()
    } else {
        crate::webidl::fetch::form_data::resolve_form_charset(Some(&accept_cs)).to_string()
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
                let fname = prop_to_str(scope, f, "name").unwrap_or_default();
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
        let encoded_bytes =
            crate::webidl::fetch::form_data::encode_form_bytes(&plain_body, &eff_charset);
        if let Some(fe) = iframe_target {
            let b64_str = base64_encode(&encoded_bytes);
            schedule_planned_form_nav(
                scope,
                global,
                el,
                fe,
                nav_seq,
                form_seq,
                &target_url,
                "POST",
                "{\"Content-Type\":\"text/plain\",\"__diting_body_b64\":\"1\",\"__diting_csp_kind\":\"form-action\"}",
                &b64_str,
            );
            return;
        }
        if let Some(tname) = popup_target {
            let bd_str = String::from_utf8_lossy(&encoded_bytes);
            if submit_form_post_to_popup(
                scope,
                global,
                el,
                &tname,
                &target_url,
                "POST_TEXT_PLAIN",
                &bd_str,
            ) {
                return;
            }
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
    let ac_v = v8_str(scope, &accept_cs);
    let de_v = v8_str(scope, &doc_enc);
    let encoded = call_method(
        scope,
        ops,
        "op_form_urlencode_pairs",
        &[pairs_arr.into(), ac_v.into(), de_v.into()],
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
                form_seq,
                &target_url,
                "POST",
                "{\"Content-Type\":\"application/x-www-form-urlencoded\",\"__diting_csp_kind\":\"form-action\"}",
                &encoded,
            );
            return;
        }
        if let Some(tname) = popup_target {
            if submit_form_post_to_popup(scope, global, el, &tname, &target_url, "POST", &encoded) {
                return;
            }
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
    } else if crate::webidl::perf::js_nav::is_js_url(&target_url) {
        if let Some(fe) = iframe_target {
            crate::webidl::perf::js_nav::queue_js_nav(
                scope,
                global,
                &target_url,
                crate::webidl::perf::js_nav::TARGET_IFRAME,
                Some(fe),
                Some(el),
            );
            return;
        }
        if let Some(tname) = popup_target {
            let ttrim = tname.trim();
            let self_name =
                crate::webidl::core::v8_util::prop_str(scope, global, "name").unwrap_or_default();
            if !ttrim.is_empty() && ttrim == self_name {
                crate::webidl::perf::js_nav::queue_js_nav(
                    scope,
                    global,
                    &target_url,
                    crate::webidl::perf::js_nav::TARGET_SELF,
                    None,
                    Some(el),
                );
                return;
            }
            let rel_raw = el_get_attr(scope, el, "rel").unwrap_or_default();
            let rel_tokens: Vec<String> = rel_raw
                .split_ascii_whitespace()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            let has_noopener = rel_tokens
                .iter()
                .any(|t| t == "noreferrer" || t == "noopener")
                || (ttrim.eq_ignore_ascii_case("_blank")
                    && !rel_tokens.iter().any(|t| t == "opener"));
            let kind = if has_noopener {
                crate::webidl::perf::js_nav::TARGET_BLANK_NOOPENER
            } else {
                crate::webidl::perf::js_nav::TARGET_BLANK_OPENER
            };
            crate::webidl::perf::js_nav::queue_js_nav(
                scope,
                global,
                &target_url,
                kind,
                None,
                Some(el),
            );
            return;
        }
        crate::webidl::perf::js_nav::queue_js_nav(
            scope,
            global,
            &target_url,
            crate::webidl::perf::js_nav::TARGET_SELF,
            None,
            Some(el),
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
            schedule_planned_form_nav(
                scope,
                global,
                el,
                fe,
                nav_seq,
                form_seq,
                &fe_url,
                "GET",
                "{\"__diting_csp_kind\":\"form-action\"}",
                "",
            );
            return;
        }
        if let Some(tname) = popup_target {
            consume_form_user_activation(scope, global, el);
            let rel_raw = el_get_attr(scope, el, "rel").unwrap_or_default();
            let rel_tokens: Vec<String> = rel_raw
                .split_ascii_whitespace()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            let has_noreferrer = rel_tokens.iter().any(|t| t == "noreferrer");
            let has_noopener = has_noreferrer
                || rel_tokens.iter().any(|t| t == "noopener")
                || (tname.eq_ignore_ascii_case("_blank")
                    && !rel_tokens.iter().any(|t| t == "opener"));
            let mut feats = Vec::new();
            if has_noreferrer {
                feats.push("noreferrer");
            }
            if has_noopener {
                feats.push("noopener");
            }
            let feats_s = feats.join(",");
            let uv = v8_str(scope, &full);
            let tv = v8_str(scope, &tname);
            let fv = v8_str(scope, &feats_s);
            let _ = call_global(scope, global, "open", &[uv.into(), tv.into(), fv.into()]);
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

fn submit_form_post_to_popup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    tname: &str,
    target_url: &str,
    post_method: &str,
    post_body: &str,
) -> bool {
    consume_form_user_activation(scope, global, el);
    let rel_raw = el_get_attr(scope, el, "rel").unwrap_or_default();
    let rel_tokens: Vec<String> = rel_raw
        .split_ascii_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let has_noreferrer = rel_tokens.iter().any(|t| t == "noreferrer");
    let has_noopener = has_noreferrer
        || rel_tokens.iter().any(|t| t == "noopener")
        || (tname.eq_ignore_ascii_case("_blank") && !rel_tokens.iter().any(|t| t == "opener"));
    let uv = v8_str(scope, target_url);
    let tv = v8_str(scope, tname);
    let mv = v8_str(scope, post_method);
    let bv = v8_str(scope, post_body);
    let no_v = v8::Boolean::new(scope, has_noopener);
    let nr_v = v8::Boolean::new(scope, has_noreferrer);
    call_global(
        scope,
        global,
        "__diting_openFormPostPopup",
        &[
            uv.into(),
            tv.into(),
            mv.into(),
            bv.into(),
            no_v.into(),
            nr_v.into(),
        ],
    )
    .is_some()
}

webidl_cb!(pub(crate) fn cb_form_submit(scope, global, args) {
    let no_submitter = v8::undefined(scope);
    navigate_form_submit(scope, global, args.this(), no_submitter.into());
});

webidl_cb!(pub(crate) fn cb_form_request_submit(scope, args) {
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
        let this_nid = crate::dom_wrapper::dom_node_nid(scope, this);
        let owner_same = as_obj(sub)
            .and_then(|so| get_prop(scope, so, "form"))
            .is_some_and(|f| {
                f.strict_equals(this.into())
                    || (this_nid.is_some()
                        && as_obj(f)
                            .and_then(|fo| crate::dom_wrapper::dom_node_nid_opt(scope, fo))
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
            if let Some(se_ctor) = prop_fn(tc, global, "SubmitEvent") {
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
});
