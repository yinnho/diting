//! Phase D2b: Native `Element` attribute operations (`getAttribute`,
//! `setAttribute`, `setAttributeNS`, `removeAttribute`, `removeAttributeNS`,
//! `getAttributeNames`, `hasAttribute`, `hasAttributes`, `toggleAttribute`),
//! split out of `domcore_elem_d2.rs`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use super::bootstrap_d2::bump_mutation_epoch;
use super::domcore_elem_ext_d2::popover_type_maybe_changed;
use super::domcore_node_d2::{nid_i32, nid_val, ops_obj};
use super::svg_values_d1q::svg_dmth;
use crate::dom_host::{with_dom_host, DomAttrWrite};

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn is_elem_connected_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    host_conn: Option<bool>,
) -> bool {
    let conn =
        host_conn.or_else(|| nid_opt.and_then(|nid| with_dom_host(scope, |h| h.is_connected(nid))));
    if let Some(c) = conn {
        if c {
            return true;
        }
        let k = istr(scope, b"diting:foreign_doc_state");
        let pk = v8::Private::for_api(scope, Some(k));
        if global
            .get_private(scope, pk)
            .and_then(|v| v.int32_value(scope))
            == Some(0)
        {
            return false;
        }
    }
    get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
}

#[inline]
fn resolve_elem_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if with_dom_host(scope, |_| ()).is_some() {
        if let Some(cctx) = this.get_creation_context(scope) {
            if cctx != scope.get_current_context() {
                return cctx.global(scope);
            }
        }
        return v8::Local::new(scope, global);
    }
    if ops_obj(scope, global)
        .and_then(|ops| get_prop(scope, ops, "op_get_attribute"))
        .is_some_and(|v| v.is_function())
    {
        return v8::Local::new(scope, global);
    }
    this.get_creation_context(scope)
        .map(|ctx| ctx.global(scope))
        .unwrap_or_else(|| v8::Local::new(scope, global))
}

pub(crate) fn get_element_attr_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    n_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let global = resolve_elem_global(scope, global, this);
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0) {
        let n_js = n_arg.to_string(scope)?;
        let n_rust = n_js.to_rust_string_lossy(scope);
        if let Some((val_opt, is_nonce, host_conn)) = with_dom_host(scope, |h| {
            let val = h.get_attribute(nid, &n_rust).or_else(|| {
                if n_rust.bytes().any(|b| b.is_ascii_uppercase()) && h.wrap_meta(nid).is_html_ns {
                    let lower = n_rust.to_ascii_lowercase();
                    h.get_attribute(nid, &lower)
                } else {
                    None
                }
            });
            let is_nonce = val.is_some() && n_rust.eq_ignore_ascii_case("nonce");
            let host_conn = is_nonce && h.is_connected(nid);
            (val, is_nonce, host_conn)
        }) {
            let Some(val_s) = val_opt else {
                return Some(v8::null(scope).into());
            };
            let res: Local<v8::Value> = v8_str(scope, &val_s).into();
            // HTML §2.6.9 cryptographic nonce hiding: connected elements hide their
            // `nonce` content attribute (returning "") while preserving [[CryptographicNonce]].
            if is_nonce {
                if super::trusted_types_d2::get_crypto_nonce_slot(scope, this).is_none()
                    && !val_s.is_empty()
                {
                    super::trusted_types_d2::set_crypto_nonce_slot(scope, this, res);
                }
                if is_elem_connected_fast(scope, global, this, Some(nid), Some(host_conn)) {
                    return Some(v8::String::empty(scope).into());
                }
            }
            return Some(res);
        }
    }
    let ops = ops_obj(scope, global)?;
    let nid = nid_val(scope, this);
    let v = call_method(scope, ops, "op_get_attribute", &[nid, n_arg])?;
    let res = if v.is_null() {
        if let Some(ln) = call_global(scope, global, "_htmlAttrName", &[this.into(), n_arg])
            .filter(|x| !x.strict_equals(n_arg))
        {
            call_method(scope, ops, "op_get_attribute", &[nid, ln]).unwrap_or(v)
        } else {
            v
        }
    } else {
        v
    };
    // HTML §2.6.9 cryptographic nonce hiding: connected elements hide their
    // `nonce` content attribute (returning "") while preserving [[CryptographicNonce]].
    if !res.is_null_or_undefined()
        && n_arg
            .to_string(scope)
            .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("nonce"))
    {
        if super::trusted_types_d2::get_crypto_nonce_slot(scope, this).is_none()
            && !res.to_rust_string_lossy(scope).is_empty()
        {
            super::trusted_types_d2::set_crypto_nonce_slot(scope, this, res);
        }
        if get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope)) {
            return Some(v8::String::empty(scope).into());
        }
    }
    Some(res)
}

pub(crate) fn has_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    n_arg: Local<'_, v8::Value>,
) -> bool {
    get_element_attr_native(scope, global, this, n_arg).is_some_and(|v| !v.is_null_or_undefined())
}

pub(super) unsafe extern "C" fn cb_el_get_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "getAttribute")
    {
        return;
    }
    let this = args.this();
    let n_arg = args.get(0);
    let global = scope.get_current_context().global(scope);
    match get_element_attr_native(scope, global, this, n_arg) {
        Some(v) => rv.set(v),
        None => rv.set_null(),
    }
}

#[inline]
fn handle_dom_attr_write(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    w: &DomAttrWrite,
    check_nd: bool,
) {
    if check_nd {
        if let Some(names) = &w.nd {
            let arr = v8::Array::new(scope, names.len() as i32);
            for (i, n) in names.iter().enumerate() {
                let s = v8_str(scope, n);
                arr.set_index(scope, i as u32, s.into());
            }
            let _ = call_global(scope, global, "_namedDelta", &[arr.into()]);
        }
    }
    if let Some(ce) = &w.ce {
        let a1: Local<v8::Value> = v8_str(scope, &ce.local).into();
        let a2: Local<v8::Value> = ce
            .old
            .as_deref()
            .map(|s| v8_str(scope, s).into())
            .unwrap_or_else(|| v8::null(scope).into());
        let a3: Local<v8::Value> = ce
            .new
            .as_deref()
            .map(|s| v8_str(scope, s).into())
            .unwrap_or_else(|| v8::null(scope).into());
        let a4: Local<v8::Value> = ce
            .ns
            .as_deref()
            .map(|s| v8_str(scope, s).into())
            .unwrap_or_else(|| v8::null(scope).into());
        let _ = call_global(
            scope,
            global,
            "__diting_ceAttrInvoke",
            &[this.into(), a1, a2, a3, a4],
        );
    }
    if w.mo {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
}

fn handle_attr_op_result(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    ar_v: Local<'_, v8::Value>,
    check_nd: bool,
) -> Option<Local<'static, v8::Object>> {
    let Ok(ar) = Local::<v8::Object>::try_from(ar_v) else {
        return None;
    };
    if check_nd {
        if let Some(nd) = get_prop(scope, ar, "nd").filter(|v| v.is_array()) {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    if let Some(ce) = get_prop(scope, ar, "ce").and_then(|v| Local::<v8::Array>::try_from(v).ok()) {
        let u = v8::undefined(scope);
        let a1 = ce.get_index(scope, 1).unwrap_or_else(|| u.into());
        let a2 = ce.get_index(scope, 2).unwrap_or_else(|| u.into());
        let a3 = ce.get_index(scope, 3).unwrap_or_else(|| u.into());
        let a4 = ce.get_index(scope, 4).unwrap_or_else(|| u.into());
        let _ = call_global(
            scope,
            global,
            "__diting_ceAttrInvoke",
            &[this.into(), a1, a2, a3, a4],
        );
    }
    if get_prop(scope, ar, "mo").is_some_and(|v| v.boolean_value(scope)) {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if let Some(sc) = get_prop(scope, ar, "sc").filter(|v| v.is_array()) {
        super::domcore_sub_d2::enqueue_slotchange_nids(scope, global, sc);
    }
    None
}

#[inline]
fn attr_result_connected(scope: &mut v8::PinScope<'_, '_>, ar_v: Local<'_, v8::Value>) -> bool {
    if ar_v.is_boolean() {
        return ar_v.boolean_value(scope);
    }
    if let Ok(ar) = Local::<v8::Object>::try_from(ar_v) {
        return get_prop(scope, ar, "c").is_some_and(|v| v.boolean_value(scope));
    }
    false
}

/// Fast path for `_htmlAttrName`: only invoke the namespace check when the
/// attribute name actually contains ASCII uppercase letters.
#[inline]
fn normalize_html_attr_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::String>, String)> {
    let raw_s = name_arg.to_string(scope)?;
    let raw = raw_s.to_rust_string_lossy(scope);
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some((raw_s, raw));
    }
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0) {
        if let Some(is_html) = with_dom_host(scope, |h| h.wrap_meta(nid).is_html_ns) {
            if is_html {
                let lower = raw.to_ascii_lowercase();
                return Some((v8_str(scope, &lower), lower));
            }
            return Some((raw_s, raw));
        }
    }
    let n_v = call_global(scope, global, "_htmlAttrName", &[this.into(), raw_s.into()])
        .and_then(|v| v.to_string(scope))?;
    let n_str = n_v.to_rust_string_lossy(scope);
    Some((n_v, n_str))
}

#[inline]
fn normalize_input_type_str(raw: String) -> String {
    match raw.as_str() {
        "hidden" | "text" | "search" | "tel" | "url" | "email" | "password" | "date" | "month"
        | "week" | "time" | "datetime-local" | "number" | "range" | "color" | "checkbox"
        | "radio" | "file" | "submit" | "image" | "reset" | "button" => raw,
        _ => "text".to_string(),
    }
}

#[inline]
fn normalized_input_type(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<String> {
    if let Some(nid) = nid_i32(scope, el).filter(|&n| n >= 0) {
        if let Some(res) = with_dom_host(scope, |h| {
            let raw_tag = h.raw_tag_name(nid);
            let ln = raw_tag.split_once(':').map(|(_, r)| r).unwrap_or(&raw_tag);
            if ln != "input" {
                return None;
            }
            let raw = h
                .get_attribute(nid, "type")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "text".to_string());
            Some(normalize_input_type_str(raw))
        }) {
            return res;
        }
    }
    if get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .as_deref()
        != Some("input")
    {
        return None;
    }
    let tk = v8_str(scope, "type");
    let raw = call_method(scope, el, "getAttribute", &[tk.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_else(|| "text".to_string());
    Some(normalize_input_type_str(raw))
}

pub(crate) fn set_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
    val_arg: Local<'_, v8::Value>,
) {
    let global = resolve_elem_global(scope, global, this);
    let Some((n_v, n_str)) = normalize_html_attr_name(scope, global, this, name_arg) else {
        return;
    };
    let val_s = if super::trusted_types_d2::is_skip_attr_tt_check() {
        let Some(s) = val_arg.to_string(scope) else {
            return;
        };
        s
    } else {
        let Some(s) = super::trusted_types_d2::check_element_attribute_tt(
            scope, global, this, &n_str, None, val_arg,
        ) else {
            return;
        };
        s
    };
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let mut dom_val_s = val_s;
    if n_str == "nonce" {
        super::trusted_types_d2::set_crypto_nonce_slot(scope, this, val_s.into());
        if is_elem_connected_fast(scope, global, this, nid_opt, None) {
            dom_val_s = v8::String::empty(scope);
        }
    }
    if n_str == "style" {
        let style_s = val_s.to_rust_string_lossy(scope);
        let _ = super::csp_report_d2::check_element_csp(scope, global, "style-attr", "", &style_s);
    }
    if n_str == "href" {
        let is_base_conn = if let Some(nid) = nid_opt {
            with_dom_host(scope, |h| {
                h.raw_tag_name(nid).eq_ignore_ascii_case("base") && h.is_connected(nid)
            })
        } else {
            None
        }
        .unwrap_or_else(|| {
            get_prop(scope, this, "tagName")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("BASE"))
                && get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
        });
        if is_base_conn {
            let href_s = val_s.to_rust_string_lossy(scope);
            let _ = super::csp_report_d2::check_element_csp(scope, global, "base-uri", &href_s, "");
        }
    }
    let old_input_type = if n_str == "type" {
        normalized_input_type(scope, this)
    } else {
        None
    };
    let popover_prev = if n_str == "popover" {
        get_prop(scope, this, "popover")
    } else {
        None
    };
    let details_had_open = if n_str == "open" {
        nid_opt
            .and_then(|nid| with_dom_host(scope, |h| h.get_attribute(nid, "open").is_some()))
            .unwrap_or_else(|| {
                call_method(scope, this, "hasAttribute", &[n_v.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            })
    } else {
        false
    };
    bump_mutation_epoch(scope, global);
    // `slot`/`name` can emit shadow-DOM `slotchange` (`sc`) which `DomAttrWrite`
    // does not carry; route those rare writes through `_OPS`.
    let host_write = if n_str != "slot" && n_str != "name" {
        nid_opt.and_then(|nid| {
            let dom_val_str = dom_val_s.to_rust_string_lossy(scope);
            with_dom_host(scope, |h| h.set_attribute(nid, &n_str, &dom_val_str, ""))
        })
    } else {
        None
    };
    let (is_sh, is_conn) = if let Some(w) = host_write {
        handle_dom_attr_write(scope, global, this, &w, true);
        (w.sh, w.conn)
    } else {
        let Some(ops) = ops_obj(scope, global) else {
            return;
        };
        let nid = nid_val(scope, this);
        let emp = v8_str(scope, "");
        let Some(ar_v) = call_method(
            scope,
            ops,
            "op_set_attribute",
            &[nid, n_v.into(), dom_val_s.into(), emp.into()],
        ) else {
            return;
        };
        handle_attr_op_result(scope, global, this, ar_v, true);
        let sh = Local::<v8::Object>::try_from(ar_v)
            .ok()
            .and_then(|ar| get_prop(scope, ar, "sh"))
            .is_some_and(|v| v.boolean_value(scope));
        (sh, attr_result_connected(scope, ar_v))
    };
    if n_str == "open" || n_str == "name" {
        super::dom_shims_d1d::on_details_attr_changed(
            scope,
            global,
            this,
            &n_str,
            details_had_open,
            true,
        );
    }
    if let Some(prev) = popover_prev {
        popover_type_maybe_changed(scope, global, this, prev);
    }
    if is_sh {
        let _ = call_global(
            scope,
            global,
            "__prepareInsertedStylesheetLink",
            &[this.into()],
        );
    }
    if n_str == "src" || n_str == "srcdoc" {
        let is_frame_el = get_prop(scope, this, "tagName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| {
                let tag = s.to_rust_string_lossy(scope);
                tag.eq_ignore_ascii_case("IFRAME") || tag.eq_ignore_ascii_case("FRAME")
            });
        let is_live_frame = is_frame_el
            && (get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
                || super::domcore_scan_d2::in_iframe_doc_root(scope, this.into()));
        if is_live_frame {
            if n_str == "src" {
                let vs = val_s.to_rust_string_lossy(scope);
                if !vs.is_empty() && vs != "about:blank" {
                    let _ = call_global(
                        scope,
                        global,
                        "__diting_loadIframeSrc",
                        &[this.into(), val_s.into()],
                    );
                }
            } else if get_prop(scope, this, "tagName")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("IFRAME"))
            {
                let nl = v8::null(scope);
                super::htmlelem_core_d2::def_own_hidden(scope, this, "_iframeLoadUrl", nl.into());
                let sd = v8_str(scope, "about:srcdoc");
                let _ = call_global(
                    scope,
                    global,
                    "__diting_loadIframeSrc",
                    &[this.into(), sd.into()],
                );
            }
        } else if n_str == "src" {
            let tag = get_prop(scope, this, "tagName")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if tag.eq_ignore_ascii_case("SCRIPT") {
                let is_html = get_prop(scope, this, "namespaceURI")
                    .filter(|v| v.is_string())
                    .is_some_and(|v| {
                        v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml"
                    });
                if is_html
                    && get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_global(tc, global, "__prepareInsertedScript", &[this.into()]);
                }
            } else {
                let is_video_or_audio =
                    tag.eq_ignore_ascii_case("VIDEO") || tag.eq_ignore_ascii_case("AUDIO");
                let is_media_el = is_video_or_audio
                    || tag.eq_ignore_ascii_case("SOURCE")
                    || tag.eq_ignore_ascii_case("TRACK");
                if is_media_el && !val_s.to_rust_string_lossy(scope).trim().is_empty() {
                    super::js_nav_d2::schedule_media_src_csp(scope, global, this);
                    if is_video_or_audio {
                        super::htmlelem_media_img_d2::media_meta_load_for_el(
                            scope,
                            global,
                            this,
                            Some(val_s.into()),
                        );
                    }
                }
            }
        }
    }
    if n_str == "href" || n_str == "xlink:href" {
        let is_svg_script = get_prop(scope, this, "localName")
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "script")
            && get_prop(scope, this, "namespaceURI")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/2000/svg");
        if is_svg_script
            && get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(tc, global, "__prepareInsertedScript", &[this.into()]);
        }
    }
    if (n_str == "class" || n_str == "style") && is_conn {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if n_str.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(scope, global, this, &n_str, true);
    }
    if n_str == "selected" {
        super::html_controls_sel_d1n::sync_option_selected_attr(scope, global, this, true);
    }
    if matches!(n_str.as_str(), "type" | "name" | "form") {
        super::forms_act_d1i::enforce_radio_group_exclusivity(scope, this);
    } else if n_str == "disabled" {
        if let Some(foc) = get_prop(scope, global, "__diting_focused").filter(|v| v.is_object()) {
            if call_global(scope, global, "_isFormControlDisabled", &[foc])
                .is_some_and(|v| v.boolean_value(scope))
            {
                let _ = call_global(scope, global, "_fireBlurFamily", &[foc]);
            }
        }
    } else if let Some(old_t) = old_input_type {
        if let Some(new_t) = normalized_input_type(scope, this) {
            super::html_input_sanitize_d1n::sanitize_input_on_type_change(
                scope, global, this, &old_t, &new_t,
            );
        }
    }
    super::face_d1q::sync_face_after_attr(scope, global, this, &n_str);
}

pub(super) unsafe extern "C" fn cb_el_set_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "Element", "setAttribute")
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    set_element_attr_native(scope, global, args.this(), args.get(0), args.get(1));
}

pub(super) unsafe extern "C" fn cb_el_set_attr_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        "Element",
        "setAttributeNS",
    ) {
        return;
    }
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        let rs = s.to_rust_string_lossy(scope);
        if rs.is_empty() {
            None
        } else {
            Some(rs)
        }
    };
    let Some(n_s) = args.get(1).to_string(scope) else {
        return;
    };
    let qn_rust = n_s.to_rust_string_lossy(scope);
    let Some((norm_ns, _, local_name)) =
        super::dom_names::validate_and_extract_attr(scope, ns_opt, &qn_rust)
    else {
        return;
    };
    let ns_s = v8_str(scope, norm_ns.as_deref().unwrap_or(""));
    let global = scope.get_current_context().global(scope);
    let local_lower = local_name.to_ascii_lowercase();
    let v_s = if super::trusted_types_d2::is_skip_attr_tt_check() {
        let Some(s) = args.get(2).to_string(scope) else {
            return;
        };
        s
    } else {
        let Some(s) = super::trusted_types_d2::check_element_attribute_tt(
            scope,
            global,
            this,
            &local_lower,
            norm_ns.as_deref(),
            args.get(2),
        ) else {
            return;
        };
        s
    };
    bump_mutation_epoch(scope, global);
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let host_write = if norm_ns.is_some() || (qn_rust != "slot" && qn_rust != "name") {
        nid_opt.and_then(|nid| {
            let v_rust = v_s.to_rust_string_lossy(scope);
            with_dom_host(scope, |h| h.set_attribute(nid, &qn_rust, &v_rust, ns_str))
        })
    } else {
        None
    };
    let is_conn = if let Some(w) = host_write {
        handle_dom_attr_write(scope, global, this, &w, false);
        w.conn
    } else {
        let Some(ops) = ops_obj(scope, global) else {
            return;
        };
        let nid = nid_val(scope, this);
        let Some(ar_v) = call_method(
            scope,
            ops,
            "op_set_attribute",
            &[nid, n_s.into(), v_s.into(), ns_s.into()],
        ) else {
            return;
        };
        handle_attr_op_result(scope, global, this, ar_v, false);
        attr_result_connected(scope, ar_v)
    };
    let ln = qn_rust.to_ascii_lowercase();
    if ns_arg.is_null_or_undefined() && ln.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(scope, global, this, &ln, true);
    }
    if (ln == "class" || ln == "style") && is_conn {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    let is_script_attr = (local_lower == "href"
        && (norm_ns.is_none() || norm_ns.as_deref() == Some("http://www.w3.org/1999/xlink")))
        || (local_lower == "src" && norm_ns.is_none());
    if is_script_attr
        && get_prop(scope, this, "localName")
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "script")
        && get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
    {
        let ns_uri = get_prop(scope, this, "namespaceURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let trigger = (local_lower == "src" && ns_uri == "http://www.w3.org/1999/xhtml")
            || (local_lower == "href" && ns_uri == "http://www.w3.org/2000/svg");
        if trigger {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(tc, global, "__prepareInsertedScript", &[this.into()]);
        }
    }
}

pub(crate) fn remove_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
) {
    let global = resolve_elem_global(scope, global, this);
    let Some((n_v, n_str)) = normalize_html_attr_name(scope, global, this, name_arg) else {
        return;
    };
    let popover_prev = if n_str == "popover" {
        get_prop(scope, this, "popover")
    } else {
        None
    };
    let old_input_type = if n_str == "type" {
        normalized_input_type(scope, this)
    } else {
        None
    };
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let details_had_open = if n_str == "open" {
        nid_opt
            .and_then(|nid| with_dom_host(scope, |h| h.get_attribute(nid, "open").is_some()))
            .unwrap_or_else(|| {
                call_method(scope, this, "hasAttribute", &[n_v.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            })
    } else {
        false
    };
    let had_on_attr = if n_str.starts_with("on") {
        nid_opt
            .and_then(|nid| with_dom_host(scope, |h| h.get_attribute(nid, &n_str).is_some()))
            .unwrap_or_else(|| {
                call_method(scope, this, "getAttribute", &[n_v.into()])
                    .is_some_and(|v| !v.is_null())
            })
    } else {
        false
    };
    bump_mutation_epoch(scope, global);
    let host_write = if n_str != "slot" && n_str != "name" {
        nid_opt.and_then(|nid| with_dom_host(scope, |h| h.remove_attribute(nid, &n_str, false, "")))
    } else {
        None
    };
    let is_conn = if let Some(w) = host_write {
        handle_dom_attr_write(scope, global, this, &w, true);
        w.conn
    } else {
        let Some(ops) = ops_obj(scope, global) else {
            return;
        };
        let nid = nid_val(scope, this);
        let bf = v8::Boolean::new(scope, false);
        let emp = v8_str(scope, "");
        let Some(ar_v) = call_method(
            scope,
            ops,
            "op_remove_attribute",
            &[nid, n_v.into(), bf.into(), emp.into()],
        ) else {
            return;
        };
        handle_attr_op_result(scope, global, this, ar_v, true);
        attr_result_connected(scope, ar_v)
    };
    if n_str == "open" {
        super::html_dialog_d2::on_dialog_open_attr_removed(scope, global, this);
        super::dom_shims_d1d::on_details_attr_changed(
            scope,
            global,
            this,
            "open",
            details_had_open,
            false,
        );
    }
    if let Some(prev) = popover_prev {
        popover_type_maybe_changed(scope, global, this, prev);
    }
    if (n_str == "class" || n_str == "style") && is_conn {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if n_str.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(
            scope,
            global,
            this,
            &n_str,
            had_on_attr,
        );
    }
    if n_str == "selected" {
        super::html_controls_sel_d1n::sync_option_selected_attr(scope, global, this, false);
    } else if n_str == "multiple" {
        super::html_controls_sel_d1n::sync_select_multiple_removed(scope, global, this);
    } else if let Some(old_t) = old_input_type {
        if let Some(new_t) = normalized_input_type(scope, this) {
            super::html_input_sanitize_d1n::sanitize_input_on_type_change(
                scope, global, this, &old_t, &new_t,
            );
        }
    }
    if n_str == "nonce" {
        super::trusted_types_d2::set_crypto_nonce_slot(
            scope,
            this,
            v8::String::empty(scope).into(),
        );
    }
    if matches!(n_str.as_str(), "type" | "name" | "form") {
        super::forms_act_d1i::enforce_radio_group_exclusivity(scope, this);
    }
    super::face_d1q::sync_face_after_attr(scope, global, this, &n_str);
}

pub(super) unsafe extern "C" fn cb_el_rm_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    remove_element_attr_native(scope, global, args.this(), args.get(0));
}

pub(super) unsafe extern "C" fn cb_el_rm_attr_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_s = if ns_arg.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        s
    };
    let Some(n_s) = args.get(1).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let n_rust = n_s.to_rust_string_lossy(scope);
    let ln = n_rust.to_ascii_lowercase();
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let had_on_attr = if ns_arg.is_null_or_undefined() && ln.starts_with("on") {
        nid_opt
            .and_then(|nid| with_dom_host(scope, |h| h.get_attribute(nid, &n_rust).is_some()))
            .unwrap_or_else(|| {
                call_method(scope, this, "getAttribute", &[n_s.into()])
                    .is_some_and(|v| !v.is_null())
            })
    } else {
        false
    };
    bump_mutation_epoch(scope, global);
    let host_write = nid_opt.and_then(|nid| {
        let ns_rust = if ns_arg.is_null_or_undefined() {
            String::new()
        } else {
            ns_s.to_rust_string_lossy(scope)
        };
        with_dom_host(scope, |h| h.remove_attribute(nid, &n_rust, true, &ns_rust))
    });
    let is_conn = if let Some(w) = host_write {
        handle_dom_attr_write(scope, global, this, &w, false);
        w.conn
    } else {
        let Some(ops) = ops_obj(scope, global) else {
            return;
        };
        let nid = nid_val(scope, this);
        let bt = v8::Boolean::new(scope, true);
        let Some(ar_v) = call_method(
            scope,
            ops,
            "op_remove_attribute",
            &[nid, n_s.into(), bt.into(), ns_s.into()],
        ) else {
            return;
        };
        handle_attr_op_result(scope, global, this, ar_v, false);
        attr_result_connected(scope, ar_v)
    };
    if ns_arg.is_null_or_undefined() && ln.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(
            scope,
            global,
            this,
            &ln,
            had_on_attr,
        );
    }
    if (ln == "class" || ln == "style") && is_conn {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
}

pub(super) unsafe extern "C" fn cb_el_get_attr_names(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cmd = v8_str(scope, "attribute_names");
    let nid = nid_val(scope, args.this());
    let Some(res) = call_global(scope, global, "_domParse", &[cmd.into(), nid]) else {
        return;
    };
    if res.boolean_value(scope) {
        rv.set(res);
    } else {
        rv.set(v8::Array::new(scope, 0).into());
    }
}

pub(super) unsafe extern "C" fn cb_el_has_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "hasAttribute")
    {
        return;
    }
    let Some(v) = call_method(scope, args.this(), "getAttribute", &[args.get(0)]) else {
        return;
    };
    rv.set_bool(!v.is_null());
}

pub(super) unsafe extern "C" fn cb_el_has_attrs(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let nid_opt = nid_i32(scope, args.this()).filter(|&n| n >= 0);
    if let Some(nid) = nid_opt {
        if let Some(non_empty) = with_dom_host(scope, |h| {
            h.dom_raw("has_attributes", &nid.to_string(), "") == "1"
        }) {
            rv.set_bool(non_empty);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let cmd = v8_str(scope, "has_attributes");
    let nid = nid_val(scope, args.this());
    let Some(res) = call_global(scope, global, "_dom", &[cmd.into(), nid]) else {
        return;
    };
    let non_empty = res
        .to_string(scope)
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "1");
    rv.set_bool(non_empty);
}

pub(super) unsafe extern "C" fn cb_el_toggle_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = ns.to_rust_string_lossy(scope);
    if !super::dom_names::is_valid_attribute_name(&raw) {
        super::convert::throw_dom_exception(
            scope,
            &format!("Failed to execute 'toggleAttribute' on 'Element': The attribute name provided ('{raw}') contains an invalid character."),
            "InvalidCharacterError",
        );
        return;
    }
    let Some(pres_v) = call_method(scope, this, "hasAttribute", &[ns.into()]) else {
        return;
    };
    let present = pres_v.boolean_value(scope);
    let want = if args.length() < 2 || args.get(1).is_undefined() {
        !present
    } else {
        args.get(1).boolean_value(scope)
    };
    if want && !present {
        let emp = v8_str(scope, "");
        if super::trusted_types_d2::with_skip_attr_tt_check(|| {
            call_method(scope, this, "setAttribute", &[ns.into(), emp.into()])
        })
        .is_none()
        {
            return;
        }
        rv.set_bool(true);
        return;
    }
    if !want && present {
        if call_method(scope, this, "removeAttribute", &[ns.into()]).is_none() {
            return;
        }
        rv.set_bool(false);
        return;
    }
    rv.set_bool(want);
}

pub(super) fn install_element_attrs(scope: &mut v8::PinScope<'_, '_>, ep: Local<'_, v8::Object>) {
    svg_dmth(scope, ep, "getAttribute", 1, cb_el_get_attr, None);
    svg_dmth(scope, ep, "setAttribute", 2, cb_el_set_attr, None);
    svg_dmth(scope, ep, "setAttributeNS", 3, cb_el_set_attr_ns, None);
    svg_dmth(scope, ep, "removeAttribute", 1, cb_el_rm_attr, None);
    svg_dmth(scope, ep, "removeAttributeNS", 2, cb_el_rm_attr_ns, None);
    svg_dmth(
        scope,
        ep,
        "getAttributeNames",
        0,
        cb_el_get_attr_names,
        None,
    );
    svg_dmth(scope, ep, "hasAttribute", 1, cb_el_has_attr, None);
    svg_dmth(scope, ep, "hasAttributes", 0, cb_el_has_attrs, None);
    svg_dmth(scope, ep, "toggleAttribute", 1, cb_el_toggle_attr, None);
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        ep,
        "Element",
        &[
            ("getAttribute", 1, false),
            ("setAttribute", 2, false),
            ("setAttributeNS", 3, false),
            ("hasAttribute", 1, false),
        ],
    );
}
