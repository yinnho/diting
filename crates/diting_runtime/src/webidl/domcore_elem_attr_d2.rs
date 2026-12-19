//! Phase D2b: Native `Element` attribute operations (`getAttribute`,
//! `setAttribute`, `setAttributeNS`, `removeAttribute`, `removeAttributeNS`,
//! `getAttributeNames`, `hasAttribute`, `hasAttributes`, `toggleAttribute`),
//! split out of `domcore_elem_d2.rs`.

use std::borrow::Cow;
use std::mem::MaybeUninit;

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use super::domcore_elem_ext_d2::popover_type_maybe_changed;
use super::domcore_node_d2::{nid_i32, nid_val, v8_text_str};
use super::svg_values_d1q::svg_dmth;
use crate::dom_host::{with_dom_host_ref, DomAttrWrite};
use crate::dom_wrapper::{dom_node_nid_and_brand, DOM_BRAND_HTML};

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
    let conn = host_conn
        .or_else(|| nid_opt.and_then(|nid| with_dom_host_ref(scope, |h| h.is_connected(nid))));
    if let Some(c) = conn {
        if c {
            return true;
        }
        if matches!(
            crate::dom_wrapper::cached_realm_doc_flags(scope),
            Some((0, _))
        ) {
            return false;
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
    if let Some(cctx) = this.get_creation_context(scope) {
        if cctx != scope.get_current_context() {
            return cctx.global(scope);
        }
    }
    v8::Local::new(scope, global)
}

#[inline]
fn resolve_elem_global_opt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let base = global_opt
        .map(|g| Local::new(scope, g))
        .unwrap_or_else(|| scope.get_current_context().global(scope));
    resolve_elem_global(scope, base, this)
}

pub(crate) fn get_element_attr_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    n_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    get_element_attr_impl(scope, Some(global), this, n_arg)
}

#[inline]
fn get_element_attr_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    n_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let n_js = n_arg.to_string(scope)?;
    let mut n_buf = [MaybeUninit::<u8>::uninit(); 128];
    let n_rust = n_js.to_rust_cow_lossy(scope, &mut n_buf);
    let (nid, is_html_brand) = match dom_node_nid_and_brand(scope, this) {
        Some((n, b)) if n >= 0 => (n, (b & DOM_BRAND_HTML) != 0),
        _ => match nid_i32(scope, this).filter(|&n| n >= 0) {
            Some(n) => (n, false),
            None => return Some(v8::null(scope).into()),
        },
    };
    let Some((val_opt, is_nonce, host_conn)) = with_dom_host_ref(scope, |h| {
        let val = h.get_attribute(nid, &n_rust).or_else(|| {
            if n_rust.bytes().any(|b| b.is_ascii_uppercase())
                && (is_html_brand || h.wrap_meta(nid).is_html_ns)
            {
                let lower = n_rust.to_ascii_lowercase();
                h.get_attribute(nid, &lower)
            } else {
                None
            }
        });
        let is_nonce = val.is_some() && n_rust.eq_ignore_ascii_case("nonce");
        let host_conn = is_nonce && h.is_connected(nid);
        (val, is_nonce, host_conn)
    }) else {
        return Some(v8::null(scope).into());
    };
    let Some(val_s) = val_opt else {
        return Some(v8::null(scope).into());
    };
    let res: Local<v8::Value> = v8_text_str(scope, &val_s).into();
    // HTML §2.6.9 cryptographic nonce hiding: connected elements hide their
    // `nonce` content attribute (returning "") while preserving [[CryptographicNonce]].
    if is_nonce {
        let global = resolve_elem_global_opt(scope, global_opt, this);
        if super::trusted_types_d2::get_crypto_nonce_slot(scope, this).is_none()
            && !val_s.is_empty()
        {
            super::trusted_types_d2::set_crypto_nonce_slot(scope, this, res);
        }
        if is_elem_connected_fast(scope, global, this, Some(nid), Some(host_conn)) {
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
    match get_element_attr_impl(scope, None, args.this(), args.get(0)) {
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
    if !w.sc.is_empty() {
        super::domcore_sub_d2::enqueue_slotchange_i32s(scope, global, &w.sc);
    }
}

/// Cold reaction path for `cb_el_class_name_set` when a `"class"` write has
/// MutationObserver / custom-element / named-delta / slotchange reactions or
/// occurred on a connected element (animation/transition scheduling).
#[inline(never)]
pub(super) fn finish_class_name_write(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    w: &DomAttrWrite,
) {
    let global = resolve_elem_global_opt(scope, None, this);
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, w, true);
    }
    if w.sh {
        let _ = call_global(
            scope,
            global,
            "__prepareInsertedStylesheetLink",
            &[this.into()],
        );
    }
    if w.conn && super::anim_transition_d1n::has_any_anim_or_transition_source(scope, global) {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
}

#[inline]
fn is_special_set_attr(n_str: &str) -> bool {
    match n_str.as_bytes().first().copied() {
        Some(b'c') => n_str == "class",
        Some(b'd' | b'D') => n_str.eq_ignore_ascii_case("disabled"),
        Some(b'f' | b'F') => n_str.eq_ignore_ascii_case("form"),
        Some(b'h') => n_str == "href",
        Some(b'i' | b'I') => n_str.eq_ignore_ascii_case("id"),
        Some(b'n') => matches!(n_str, "nonce" | "name"),
        Some(b'o') => n_str == "open" || n_str.starts_with("on"),
        Some(b'p') => n_str == "popover",
        Some(b's') => matches!(n_str, "style" | "src" | "srcdoc" | "selected"),
        Some(b't') => n_str == "type",
        Some(b'x') => n_str == "xlink:href",
        _ => false,
    }
}

#[inline]
fn is_face_sync_attr(n_str: &str) -> bool {
    n_str.eq_ignore_ascii_case("disabled")
        || n_str.eq_ignore_ascii_case("form")
        || n_str.eq_ignore_ascii_case("id")
}

/// Fast path for `_htmlAttrName`: only invoke the namespace check when the
/// attribute name actually contains ASCII uppercase letters.
#[inline]
fn normalize_html_attr_name_cow<'s, 'b>(
    scope: &mut v8::PinScope<'s, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    is_html_brand: bool,
    name_arg: Local<'_, v8::Value>,
    buf: &'b mut [MaybeUninit<u8>; 128],
) -> Option<(Option<Local<'s, v8::String>>, Cow<'b, str>)> {
    let raw_s = name_arg.to_string(scope)?;
    let raw = raw_s.to_rust_cow_lossy(scope, buf);
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some((Some(raw_s), raw));
    }
    if is_html_brand {
        return Some((None, Cow::Owned(raw.to_ascii_lowercase())));
    }
    if let Some(nid) = nid_opt {
        if with_dom_host_ref(scope, |h| h.wrap_meta(nid).is_html_ns).unwrap_or(false) {
            return Some((None, Cow::Owned(raw.to_ascii_lowercase())));
        }
        return Some((Some(raw_s), raw));
    }
    let global = resolve_elem_global_opt(scope, global_opt, this);
    let n_v = call_global(scope, global, "_htmlAttrName", &[this.into(), raw_s.into()])
        .and_then(|v| v.to_string(scope))?;
    let n_str = n_v.to_rust_string_lossy(scope);
    Some((Some(n_v), Cow::Owned(n_str)))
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
    let nid = nid_i32(scope, el).filter(|&n| n >= 0)?;
    with_dom_host_ref(scope, |h| {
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
    })?
}

pub(crate) fn set_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
    val_arg: Local<'_, v8::Value>,
) {
    set_element_attr_impl(scope, Some(global), this, name_arg, val_arg);
}

fn set_element_attr_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
    val_arg: Local<'_, v8::Value>,
) {
    let (nid_opt, is_html_brand) = match dom_node_nid_and_brand(scope, this) {
        Some((n, b)) => ((n >= 0).then_some(n), (b & DOM_BRAND_HTML) != 0),
        None => (nid_i32(scope, this).filter(|&n| n >= 0), false),
    };
    let mut name_buf = [MaybeUninit::<u8>::uninit(); 128];
    let Some((_, n_str)) = normalize_html_attr_name_cow(
        scope,
        global_opt,
        this,
        nid_opt,
        is_html_brand,
        name_arg,
        &mut name_buf,
    ) else {
        return;
    };
    let n_s = n_str.as_ref();
    if !is_special_set_attr(n_s) {
        let val_s = match Local::<v8::String>::try_from(val_arg) {
            Ok(s) => s,
            Err(_) => {
                let Some(s) = val_arg.to_string(scope) else {
                    return;
                };
                s
            }
        };
        let Some(nid) = nid_opt else {
            return;
        };
        let mut ascii_buf = [0u8; 256];
        let mut val_buf = [MaybeUninit::<u8>::uninit(); 256];
        let val_cow =
            if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, val_s, &mut ascii_buf) {
                Cow::Borrowed(a)
            } else {
                val_s.to_rust_cow_lossy(scope, &mut val_buf)
            };
        if let Some(w) = with_dom_host_ref(scope, |h| h.set_attribute(nid, n_s, &val_cow, "")) {
            if !w.has_reactions() && !w.sh {
                return;
            }
            let global = resolve_elem_global_opt(scope, global_opt, this);
            if w.has_reactions() {
                handle_dom_attr_write(scope, global, this, &w, true);
            }
            if w.sh {
                let _ = call_global(
                    scope,
                    global,
                    "__prepareInsertedStylesheetLink",
                    &[this.into()],
                );
            }
        }
        return;
    }

    let global = resolve_elem_global_opt(scope, global_opt, this);
    let needs_tt = !super::trusted_types_d2::is_skip_attr_tt_check()
        && (matches!(n_s, "src" | "srcdoc" | "href") || n_s.starts_with("on"));
    let val_s = if !needs_tt {
        let Some(s) = val_arg.to_string(scope) else {
            return;
        };
        s
    } else {
        let Some(s) = super::trusted_types_d2::check_element_attribute_tt(
            scope, global, this, n_s, None, val_arg,
        ) else {
            return;
        };
        s
    };
    let mut dom_val_s = val_s;
    if n_s == "nonce" {
        super::trusted_types_d2::set_crypto_nonce_slot(scope, this, val_s.into());
        if is_elem_connected_fast(scope, global, this, nid_opt, None) {
            dom_val_s = v8::String::empty(scope);
        }
    }
    if n_s == "style" {
        let mut s_buf = [MaybeUninit::<u8>::uninit(); 256];
        let style_s = val_s.to_rust_cow_lossy(scope, &mut s_buf);
        let _ = super::csp_report_d2::check_element_csp(scope, global, "style-attr", "", &style_s);
    }
    if n_s == "href" {
        let is_base_conn = nid_opt
            .and_then(|nid| {
                with_dom_host_ref(scope, |h| {
                    h.raw_tag_name(nid).eq_ignore_ascii_case("base") && h.is_connected(nid)
                })
            })
            .unwrap_or(false);
        if is_base_conn {
            let mut h_buf = [MaybeUninit::<u8>::uninit(); 256];
            let href_s = val_s.to_rust_cow_lossy(scope, &mut h_buf);
            let _ = super::csp_report_d2::check_element_csp(scope, global, "base-uri", &href_s, "");
        }
    }
    let old_input_type = if n_s == "type" {
        normalized_input_type(scope, this)
    } else {
        None
    };
    let popover_prev = if n_s == "popover" {
        get_prop(scope, this, "popover")
    } else {
        None
    };
    let details_had_open = n_s == "open"
        && nid_opt
            .and_then(|nid| with_dom_host_ref(scope, |h| h.get_attribute(nid, "open").is_some()))
            .unwrap_or(false);
    let Some(w) = nid_opt.and_then(|nid| {
        let mut val_buf = [MaybeUninit::<u8>::uninit(); 256];
        let dom_val_str = dom_val_s.to_rust_cow_lossy(scope, &mut val_buf);
        with_dom_host_ref(scope, |h| h.set_attribute(nid, n_s, &dom_val_str, ""))
    }) else {
        return;
    };
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, true);
    }
    let (is_sh, is_conn) = (w.sh, w.conn);
    if n_s == "open" || n_s == "name" {
        super::dom_shims_d1d::on_details_attr_changed(
            scope,
            global,
            this,
            n_s,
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
    if n_s == "src" || n_s == "srcdoc" {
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
            if n_s == "src" {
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
        } else if n_s == "src" {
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
    if n_s == "href" || n_s == "xlink:href" {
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
    if (n_s == "class" || n_s == "style")
        && is_conn
        && super::anim_transition_d1n::has_any_anim_or_transition_source(scope, global)
    {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if n_s.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(scope, global, this, n_s, true);
    }
    if n_s == "selected" {
        super::html_controls_sel_d1n::sync_option_selected_attr(scope, global, this, true);
    }
    if matches!(n_s, "type" | "name" | "form") {
        super::forms_act_d1i::enforce_radio_group_exclusivity(scope, this);
    } else if n_s == "disabled" {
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
    if is_face_sync_attr(n_s) {
        super::face_d1q::sync_face_after_attr(scope, global, this, n_s);
    }
}

#[inline(never)]
unsafe fn fast_el_set_attr_slow(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    let opts = unsafe { &*options };
    let bytes = unsafe { (&*name).as_bytes() };
    v8::callback_scope!(unsafe scope, opts);
    let Some(name_s) = v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal)
    else {
        return;
    };
    set_element_attr_impl(scope, None, recv, name_s.into(), val);
}

unsafe extern "C" fn fast_el_set_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    let bytes = unsafe { (&*name).as_bytes() };
    if bytes.is_ascii() && !bytes.iter().any(|b| b.is_ascii_uppercase()) {
        // SAFETY: `bytes.is_ascii()` guarantees valid UTF-8.
        let n_s = unsafe { std::str::from_utf8_unchecked(bytes) };
        if !is_special_set_attr(n_s) {
            if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv) {
                if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 && nid >= 0 {
                    if let Ok(val_s) = Local::<v8::String>::try_from(val) {
                        let opts = unsafe { &*options };
                        let isolate = unsafe { opts.isolate_unchecked() };
                        let mut buf = [0u8; 256];
                        if let Some(val_str) =
                            crate::dom_wrapper::v8_str_ascii_fast(isolate, val_s, &mut buf)
                        {
                            let addr = isolate as *const v8::Isolate as usize;
                            if let Some(w) = crate::dom_host::with_dom_host_by_addr(addr, |h| {
                                h.set_attribute(nid, n_s, val_str, "")
                            }) {
                                if !w.has_reactions() && !w.sh {
                                    return;
                                }
                                v8::callback_scope!(unsafe scope, opts);
                                let global = resolve_elem_global_opt(scope, None, recv);
                                if w.has_reactions() {
                                    handle_dom_attr_write(scope, global, recv, &w, true);
                                }
                                if w.sh {
                                    let _ = call_global(
                                        scope,
                                        global,
                                        "__prepareInsertedStylesheetLink",
                                        &[recv.into()],
                                    );
                                }
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
    unsafe { fast_el_set_attr_slow(recv, name, val, options) };
}

static FAST_EL_SET_ATTR_INFO: super::finalize_window::SyncCFunctionInfo =
    super::finalize_window::SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::SeqOneByteString.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_EL_SET_ATTR: super::finalize_window::SyncCFunction =
    super::finalize_window::SyncCFunction::new(
        fast_el_set_attr as *const std::ffi::c_void,
        &FAST_EL_SET_ATTR_INFO,
    );

pub(super) unsafe extern "C" fn cb_el_set_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "Element", "setAttribute")
    {
        return;
    }
    set_element_attr_impl(scope, None, args.this(), args.get(0), args.get(1));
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
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let Some(w) = nid_opt.and_then(|nid| {
        let mut v_buf = [MaybeUninit::<u8>::uninit(); 256];
        let v_rust = v_s.to_rust_cow_lossy(scope, &mut v_buf);
        with_dom_host_ref(scope, |h| h.set_attribute(nid, &qn_rust, &v_rust, ns_str))
    }) else {
        return;
    };
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    let is_conn = w.conn;
    let ln = qn_rust.to_ascii_lowercase();
    if ns_arg.is_null_or_undefined() && ln.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(scope, global, this, &ln, true);
    }
    if (ln == "class" || ln == "style")
        && is_conn
        && super::anim_transition_d1n::has_any_anim_or_transition_source(scope, global)
    {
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
    let (nid_opt, is_html_brand) = match dom_node_nid_and_brand(scope, this) {
        Some((n, b)) => ((n >= 0).then_some(n), (b & DOM_BRAND_HTML) != 0),
        None => (nid_i32(scope, this).filter(|&n| n >= 0), false),
    };
    let mut name_buf = [MaybeUninit::<u8>::uninit(); 128];
    let Some((_, n_str)) = normalize_html_attr_name_cow(
        scope,
        Some(global),
        this,
        nid_opt,
        is_html_brand,
        name_arg,
        &mut name_buf,
    ) else {
        return;
    };
    let n_s = n_str.as_ref();
    let popover_prev = if n_s == "popover" {
        get_prop(scope, this, "popover")
    } else {
        None
    };
    let old_input_type = if n_s == "type" {
        normalized_input_type(scope, this)
    } else {
        None
    };
    let details_had_open = n_s == "open"
        && nid_opt
            .and_then(|nid| with_dom_host_ref(scope, |h| h.get_attribute(nid, "open").is_some()))
            .unwrap_or(false);
    let had_on_attr = n_s.starts_with("on")
        && nid_opt
            .and_then(|nid| with_dom_host_ref(scope, |h| h.get_attribute(nid, n_s).is_some()))
            .unwrap_or(false);
    let Some(w) = nid_opt
        .and_then(|nid| with_dom_host_ref(scope, |h| h.remove_attribute(nid, n_s, false, "")))
    else {
        return;
    };
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, true);
    }
    let is_conn = w.conn;
    if n_s == "open" {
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
    if (n_s == "class" || n_s == "style")
        && is_conn
        && super::anim_transition_d1n::has_any_anim_or_transition_source(scope, global)
    {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if n_s.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(
            scope,
            global,
            this,
            n_s,
            had_on_attr,
        );
    }
    if n_s == "selected" {
        super::html_controls_sel_d1n::sync_option_selected_attr(scope, global, this, false);
    } else if n_s == "multiple" {
        super::html_controls_sel_d1n::sync_select_multiple_removed(scope, global, this);
    } else if let Some(old_t) = old_input_type {
        if let Some(new_t) = normalized_input_type(scope, this) {
            super::html_input_sanitize_d1n::sanitize_input_on_type_change(
                scope, global, this, &old_t, &new_t,
            );
        }
    }
    if n_s == "nonce" {
        super::trusted_types_d2::set_crypto_nonce_slot(
            scope,
            this,
            v8::String::empty(scope).into(),
        );
    }
    if matches!(n_s, "type" | "name" | "form") {
        super::forms_act_d1i::enforce_radio_group_exclusivity(scope, this);
    }
    if is_face_sync_attr(n_s) {
        super::face_d1q::sync_face_after_attr(scope, global, this, n_s);
    }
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
    let had_on_attr = ns_arg.is_null_or_undefined()
        && ln.starts_with("on")
        && nid_opt
            .and_then(|nid| with_dom_host_ref(scope, |h| h.get_attribute(nid, &n_rust).is_some()))
            .unwrap_or(false);
    let Some(w) = nid_opt.and_then(|nid| {
        let ns_rust = if ns_arg.is_null_or_undefined() {
            String::new()
        } else {
            ns_s.to_rust_string_lossy(scope)
        };
        with_dom_host_ref(scope, |h| h.remove_attribute(nid, &n_rust, true, &ns_rust))
    }) else {
        return;
    };
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    let is_conn = w.conn;
    if ns_arg.is_null_or_undefined() && ln.starts_with("on") {
        super::domcore_elem_query_d2::invalidate_inline_handler(
            scope,
            global,
            this,
            &ln,
            had_on_attr,
        );
    }
    if (ln == "class" || ln == "style")
        && is_conn
        && super::anim_transition_d1n::has_any_anim_or_transition_source(scope, global)
    {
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
    let Some(nid_i) = nid_i32(scope, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let names = with_dom_host_ref(scope, |h| h.attribute_names(nid_i)).unwrap_or_default();
    let out = v8::Array::new(scope, names.len() as i32);
    for (i, n) in names.iter().enumerate() {
        let s = v8_str(scope, n);
        out.set_index(scope, i as u32, s.into());
    }
    rv.set(out.into());
}

#[inline(never)]
unsafe fn fast_el_has_attr_slow(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    let opts = unsafe { &*options };
    let bytes = unsafe { (&*name).as_bytes() };
    v8::callback_scope!(unsafe scope, opts);
    let Some(n_js) = v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal) else {
        return false;
    };
    let mut n_buf = [MaybeUninit::<u8>::uninit(); 128];
    let n_rust = n_js.to_rust_cow_lossy(scope, &mut n_buf);
    if let Some((nid, is_html_brand)) = match dom_node_nid_and_brand(scope, recv) {
        Some((n, b)) if n >= 0 => Some((n, (b & DOM_BRAND_HTML) != 0)),
        _ => nid_i32(scope, recv).filter(|&n| n >= 0).map(|n| (n, false)),
    } {
        if let Some(has) = with_dom_host_ref(scope, |h| {
            if h.has_attribute(nid, &n_rust) {
                return true;
            }
            if n_rust.bytes().any(|b| b.is_ascii_uppercase())
                && (is_html_brand || h.wrap_meta(nid).is_html_ns)
            {
                let lower = n_rust.to_ascii_lowercase();
                return h.has_attribute(nid, &lower);
            }
            false
        }) {
            return has;
        }
    }
    call_method(scope, recv, "getAttribute", &[n_js.into()]).is_some_and(|v| !v.is_null())
}

unsafe extern "C" fn fast_el_has_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    let bytes = unsafe { (&*name).as_bytes() };
    if bytes.is_ascii() && !bytes.iter().any(|b| b.is_ascii_uppercase()) {
        if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv) {
            if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 && nid >= 0 {
                // SAFETY: `bytes.is_ascii()` guarantees valid UTF-8.
                let n_s = unsafe { std::str::from_utf8_unchecked(bytes) };
                let addr =
                    unsafe { (&*options).isolate_unchecked() as *const v8::Isolate as usize };
                if let Some(has) =
                    crate::dom_host::with_dom_host_by_addr(addr, |h| h.has_attribute(nid, n_s))
                {
                    return has;
                }
            }
        }
    }
    unsafe { fast_el_has_attr_slow(recv, name, options) }
}

static FAST_EL_HAS_ATTR_INFO: super::finalize_window::SyncCFunctionInfo =
    super::finalize_window::SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Bool.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::SeqOneByteString.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_EL_HAS_ATTR: super::finalize_window::SyncCFunction =
    super::finalize_window::SyncCFunction::new(
        fast_el_has_attr as *const std::ffi::c_void,
        &FAST_EL_HAS_ATTR_INFO,
    );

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
    let this = args.this();
    let Some(n_js) = args.get(0).to_string(scope) else {
        return;
    };
    let mut n_buf = [MaybeUninit::<u8>::uninit(); 128];
    let n_rust = n_js.to_rust_cow_lossy(scope, &mut n_buf);
    if let Some((nid, is_html_brand)) = match dom_node_nid_and_brand(scope, this) {
        Some((n, b)) if n >= 0 => Some((n, (b & DOM_BRAND_HTML) != 0)),
        _ => nid_i32(scope, this).filter(|&n| n >= 0).map(|n| (n, false)),
    } {
        if let Some(has) = with_dom_host_ref(scope, |h| {
            if h.has_attribute(nid, &n_rust) {
                return true;
            }
            if n_rust.bytes().any(|b| b.is_ascii_uppercase())
                && (is_html_brand || h.wrap_meta(nid).is_html_ns)
            {
                let lower = n_rust.to_ascii_lowercase();
                return h.has_attribute(nid, &lower);
            }
            false
        }) {
            rv.set_bool(has);
            return;
        }
    }
    let Some(v) = call_method(scope, this, "getAttribute", &[n_js.into()]) else {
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
    if let Some(nid) = nid_i32(scope, args.this()).filter(|&n| n >= 0) {
        let non_empty = with_dom_host_ref(scope, |h| h.attribute_count(nid) > 0).unwrap_or(false);
        rv.set_bool(non_empty);
        return;
    }
    let nid = nid_val(scope, args.this());
    if !super::bootstrap_d2::check_dom_numeric_arg_val(scope, nid) {
        return;
    }
    rv.set_bool(false);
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
    let def_fast_mth = |sc: &mut v8::PinScope<'_, '_>,
                        name: &str,
                        arity: i32,
                        cb: super::finalize_window::RawCb,
                        cf: &'static super::finalize_window::SyncCFunction| {
        if let Some(f) =
            super::finalize_window::make_native_fn_fast(sc, cb, cf.as_slice(), name, arity, None)
        {
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k: Local<v8::Name> = v8_str(sc, name).into();
            let _ = ep.define_property(sc, k, &desc);
        }
    };
    svg_dmth(scope, ep, "getAttribute", 1, cb_el_get_attr, None);
    def_fast_mth(scope, "setAttribute", 2, cb_el_set_attr, &FAST_EL_SET_ATTR);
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
    def_fast_mth(scope, "hasAttribute", 1, cb_el_has_attr, &FAST_EL_HAS_ATTR);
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
