//! Native `Element` attribute operations (`getAttribute`,
//! `setAttribute`, `setAttributeNS`, `removeAttribute`, `removeAttributeNS`,
//! `getAttributeNames`, `hasAttribute`, `hasAttributes`, `toggleAttribute`),
//! split out of `domcore_elem_d2.rs`.

use crate::webidl::core::v8_util::{priv_call, webidl_cb};
use std::borrow::Cow;
use std::mem::MaybeUninit;

use v8::Local;

use super::domcore_elem_ext::popover_type_maybe_changed;
use super::domcore_node::{nid_i32, nid_val, v8_text_str};
use crate::dom_wrapper::{DOM_BRAND_HTML, dom_node_nid_and_brand};
use crate::layout_host::DomAttrWrite;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::svg::svg_values::svg_dmth;

const PRIV_RAW_SURROGATE_ATTRS: &[u8] = b"diting#rawDomAttrs";

/// True when `s` contains an unpaired UTF-16 surrogate code unit (0xD800..=0xDFFF).
pub(crate) fn v8_str_has_unpaired_surrogate(
    scope: &mut v8::PinScope<'_, '_>,
    s: Local<'_, v8::String>,
) -> bool {
    if s.contains_only_onebyte() {
        return false;
    }
    let len = s.length();
    let mut u16s = vec![0u16; len];
    s.write_v2(scope, 0, &mut u16s, v8::WriteFlags::empty());
    let mut i = 0usize;
    while i < u16s.len() {
        let cu = u16s[i];
        if (0xD800..=0xDBFF).contains(&cu) {
            if i + 1 < u16s.len() && (0xDC00..=0xDFFF).contains(&u16s[i + 1]) {
                i += 2;
                continue;
            }
            return true;
        }
        if (0xDC00..=0xDFFF).contains(&cu) {
            return true;
        }
        i += 1;
    }
    false
}

/// Record or clear an exact UTF-16 `DOMString` attribute sidecar on `el` so
/// lone surrogates round-trip losslessly across `setAttribute` / `getAttribute`
/// and reflected `DOMString` IDL attributes, with zero allocation for valid UTF-8.
pub(crate) fn sync_raw_attr_surrogate(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr_lower: &str,
    val_s: Local<'_, v8::String>,
) {
    if v8_str_has_unpaired_surrogate(scope, val_s) {
        let map =
            match crate::webidl::core::v8_util::priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS) {
                Some(m) => m,
                None => {
                    let m = v8::Object::new(scope);
                    crate::webidl::core::v8_util::priv_set(
                        scope,
                        el,
                        PRIV_RAW_SURROGATE_ATTRS,
                        m.into(),
                    );
                    m
                }
            };
        crate::dom_wrapper::mark_surrogate_attrs_present(scope);
        let k = v8_str(scope, attr_lower);
        let _ = map.set(scope, k.into(), val_s.into());
    } else if crate::dom_wrapper::has_surrogate_attrs(scope)
        && let Some(map) =
            crate::webidl::core::v8_util::priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS)
    {
        let k = v8_str(scope, attr_lower);
        let _ = map.delete(scope, k.into());
    }
}

pub(crate) fn clear_raw_attr_surrogate(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr_lower: &str,
) {
    if !crate::dom_wrapper::has_surrogate_attrs(scope) {
        return;
    }
    if let Some(map) =
        crate::webidl::core::v8_util::priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS)
    {
        let k = v8_str(scope, attr_lower);
        let _ = map.delete(scope, k.into());
    }
}

pub(crate) fn get_raw_attr_surrogate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
    attr_lower: &str,
) -> Option<Local<'s, v8::Value>> {
    if !crate::dom_wrapper::has_surrogate_attrs(scope) {
        return None;
    }
    let map = crate::webidl::core::v8_util::priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS)?;
    let k = v8_str(scope, attr_lower);
    map.get(scope, k.into()).filter(|v| v.is_string())
}

#[inline]
fn resolve_elem_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(cctx) = this.get_creation_context(scope)
        && cctx != scope.get_current_context()
    {
        return cctx.global(scope);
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
    let Some((val_opt, is_nonce, host_conn, is_html_lookup)) =
        crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let is_html_lookup = is_html_brand || h.wrap_meta(nid).is_html_ns;
            let val = if is_html_lookup && n_rust.bytes().any(|b| b.is_ascii_uppercase()) {
                // DOM §4.9: on an HTML element in an HTML document, ASCII-lowercase
                // the attribute name before lookup so uppercase `getAttribute("FOO")`
                // does not match a namespaced uppercase `"FOO"` attribute.
                let lower = n_rust.to_ascii_lowercase();
                h.get_attribute(nid, &lower)
            } else {
                h.get_attribute(nid, &n_rust)
            };
            let is_nonce = val.is_some() && n_rust.eq_ignore_ascii_case("nonce");
            let host_conn = is_nonce && h.is_connected(nid);
            (val, is_nonce, host_conn, is_html_lookup)
        })
    else {
        return Some(v8::null(scope).into());
    };
    let Some(val_s) = val_opt else {
        return Some(v8::null(scope).into());
    };
    if crate::dom_wrapper::has_surrogate_attrs(scope) {
        let attr_key = if is_html_lookup && n_rust.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(n_rust.to_ascii_lowercase())
        } else {
            Cow::Borrowed(n_rust.as_ref())
        };
        if let Some(raw_v) = get_raw_attr_surrogate(scope, this, &attr_key) {
            return Some(raw_v);
        }
    }
    let res: Local<v8::Value> = v8_text_str(scope, &val_s).into();
    // Preserve [[CryptographicNonce]] slot if not yet seeded; actual DOM attribute
    // hiding happens at parse/insertion time when header-delivered CSP is active
    // (HTML §2.6.9), so subsequent `setAttribute('nonce', ...)` and `<meta>` CSP
    // keep the content attribute observable.
    if is_nonce
        && crate::webidl::security::trusted_types::get_crypto_nonce_slot(scope, this).is_none()
        && !val_s.is_empty()
    {
        crate::webidl::security::trusted_types::set_crypto_nonce_slot(scope, this, res);
    }
    let _ = (global_opt, host_conn);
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

webidl_cb!(pub(crate) fn cb_el_get_attr(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "getAttribute")
    {
        return;
    }
    match get_element_attr_impl(scope, None, args.this(), args.get(0)) {
        Some(v) => rv.set(v),
        None => rv.set_null(),
    }
});

#[inline]
pub(crate) fn handle_dom_attr_write(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    w: &DomAttrWrite,
    check_nd: bool,
) {
    if check_nd && let Some(names) = &w.nd {
        let arr = v8::Array::new(scope, names.len() as i32);
        for (i, n) in names.iter().enumerate() {
            let s = v8_str(scope, n);
            arr.set_index(scope, i as u32, s.into());
        }
        let _ = call_global(scope, global, "_namedDelta", &[arr.into()]);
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
        let _ = priv_call(
            scope,
            global,
            b"diting#g:ceAttrInvoke",
            &[this.into(), a1, a2, a3, a4],
        );
    }
    if w.mo {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if !w.sc.is_empty() {
        super::domcore_sub::enqueue_slotchange_i32s(scope, global, &w.sc);
    }
}

/// Cold reaction path for `cb_el_class_name_set` when a `"class"` write has
/// MutationObserver / custom-element / named-delta / slotchange reactions or
/// occurred on a connected element (animation/transition scheduling).
#[inline(never)]
pub(crate) fn finish_class_name_write(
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
    if w.conn
        && crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
    {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if w.conn
        && let Some(doc) = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            })
    {
        let has_csp = crate::webidl::core::v8_util::prop_obj(scope, doc, "_iframeEl").is_some()
            || get_prop(scope, global, "_OPS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|ops| {
                    crate::webidl::security::csp_report::doc_has_csp_fast(scope, ops)
                });
        if has_csp {
            super::domhit_subres::schedule_doc_css_resources_microtask(scope, global, doc);
        }
    }
}

#[inline]
fn is_special_set_attr(n_str: &str) -> bool {
    match n_str.as_bytes().first().copied() {
        Some(b'c') => n_str == "class",
        Some(b'd' | b'D') => {
            n_str.eq_ignore_ascii_case("disabled") || n_str.eq_ignore_ascii_case("data")
        }
        Some(b'f' | b'F') => n_str.eq_ignore_ascii_case("form"),
        Some(b'h') => n_str == "href",
        Some(b'i' | b'I') => n_str.eq_ignore_ascii_case("id"),
        Some(b'n') => matches!(n_str, "nonce" | "name"),
        Some(b'o') => n_str == "open" || n_str.starts_with("on"),
        Some(b'p') => n_str == "popover",
        Some(b's') => matches!(n_str, "style" | "src" | "srcdoc" | "selected" | "srcset"),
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
        if crate::dom_direct::with_dom_tree_ref(scope, |h| h.wrap_meta(nid).is_html_ns)
            .unwrap_or(false)
        {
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
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let raw_tag = h.raw_tag_name(nid);
        let ln = raw_tag.split_once(':').map(|(_, r)| r).unwrap_or(&raw_tag);
        if ln != "input" {
            return None;
        }
        let raw = h
            .get_attribute_ns(nid, "", "type")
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
    if !super::dom_names::is_valid_attribute_name(n_s) {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            &format!(
                "Failed to execute 'setAttribute' on 'Element': '{n_s}' is not a valid attribute name."
            ),
            "InvalidCharacterError",
        );
        return;
    }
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
        sync_raw_attr_surrogate(scope, this, n_s, val_s);
        let mut ascii_buf = [0u8; 256];
        let mut val_buf = [MaybeUninit::<u8>::uninit(); 256];
        let val_cow =
            if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, val_s, &mut ascii_buf) {
                Cow::Borrowed(a)
            } else {
                val_s.to_rust_cow_lossy(scope, &mut val_buf)
            };
        let check_realm = crate::dom_wrapper::has_creation_realms(scope);
        let existed = check_realm
            && crate::dom_direct::with_dom_tree_ref(scope, |h| h.has_attribute(nid, n_s))
                .unwrap_or(false);
        if let Some(w) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_attribute(dom, h, nid, n_s, &val_cow, "")
        }) {
            if check_realm && !existed {
                let rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
                if rid != 0 {
                    crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", n_s, rid);
                }
            }
            super::named_access::on_elem_attr_mutated(scope, this, n_s);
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
    let needs_tt = !crate::webidl::security::trusted_types::is_skip_attr_tt_check()
        && (matches!(n_s, "src" | "srcdoc" | "href") || n_s.starts_with("on"));
    let val_s = if !needs_tt {
        let Some(s) = val_arg.to_string(scope) else {
            return;
        };
        s
    } else {
        let Some(s) = crate::webidl::security::trusted_types::check_element_attribute_tt(
            scope, global, this, n_s, None, val_arg,
        ) else {
            return;
        };
        s
    };
    let dom_val_s = val_s;
    sync_raw_attr_surrogate(scope, this, n_s, dom_val_s);
    if n_s == "nonce" {
        crate::webidl::security::trusted_types::set_crypto_nonce_slot(scope, this, val_s.into());
    }
    if n_s == "style" {
        let mut s_buf = [MaybeUninit::<u8>::uninit(); 256];
        let style_s = val_s.to_rust_cow_lossy(scope, &mut s_buf);
        let _ = crate::webidl::security::csp_report::check_element_csp(
            scope,
            global,
            "style-attr",
            "",
            &style_s,
        );
    }
    if n_s == "href" {
        let is_base_conn = nid_opt
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |h| {
                    h.raw_tag_name(nid).eq_ignore_ascii_case("base") && h.is_connected(nid)
                })
            })
            .unwrap_or(false);
        if is_base_conn {
            let mut h_buf = [MaybeUninit::<u8>::uninit(); 256];
            let href_s = val_s.to_rust_cow_lossy(scope, &mut h_buf);
            let _ = crate::webidl::security::csp_report::check_element_csp(
                scope, global, "base-uri", &href_s, "",
            );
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
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.has_attribute_ns(nid, "", "open"))
            })
            .unwrap_or(false);
    let check_realm = crate::dom_wrapper::has_creation_realms(scope);
    let attr_existed = check_realm
        && nid_opt
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.has_attribute(nid, n_s))
            })
            .unwrap_or(false);
    let sc_prev_opt = crate::webidl::html::html_selectedcontent::snapshot_select_opt_before_attr(
        scope, global, this, n_s,
    );
    let Some(w) = nid_opt.and_then(|nid| {
        let mut val_buf = [MaybeUninit::<u8>::uninit(); 256];
        let dom_val_str = dom_val_s.to_rust_cow_lossy(scope, &mut val_buf);
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_attribute(dom, h, nid, n_s, &dom_val_str, "")
        })
    }) else {
        return;
    };
    if check_realm
        && !attr_existed
        && let Some(nid) = nid_opt
    {
        let rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
        if rid != 0 {
            crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", n_s, rid);
        }
    }
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, true);
    }
    super::named_access::on_elem_attr_mutated(scope, this, n_s);
    let (is_sh, is_conn) = (w.sh, w.conn);
    if n_s == "open" || n_s == "name" {
        super::dom_shims_events::on_details_attr_changed(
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
                || super::domcore_scan::in_iframe_doc_root(scope, this.into()));
        if is_live_frame {
            if n_s == "src" {
                let vs = val_s.to_rust_string_lossy(scope);
                if !vs.is_empty() && vs != "about:blank" {
                    let _ = priv_call(
                        scope,
                        global,
                        b"diting#g:loadIframeSrc",
                        &[this.into(), val_s.into()],
                    );
                }
            } else if get_prop(scope, this, "tagName")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("IFRAME"))
            {
                let nl = v8::null(scope);
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    scope,
                    this,
                    "_iframeLoadUrl",
                    nl.into(),
                );
                let sd = v8_str(scope, "about:srcdoc");
                let _ = priv_call(
                    scope,
                    global,
                    b"diting#g:loadIframeSrc",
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
                if is_video_or_audio {
                    let _ = crate::webidl::media::media_load::next_media_gen(scope, this);
                }
                if is_media_el && !val_s.to_rust_string_lossy(scope).trim().is_empty() {
                    crate::webidl::perf::js_nav::schedule_media_src_csp(scope, global, this);
                    if is_video_or_audio {
                        crate::webidl::html::htmlelem_media_img::media_meta_load_for_el(
                            scope,
                            global,
                            this,
                            Some(val_s.into()),
                        );
                    }
                } else if tag.eq_ignore_ascii_case("IMG") {
                    let is_html = get_prop(scope, this, "namespaceURI")
                        .filter(|v| v.is_string())
                        .is_none_or(|v| {
                            v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml"
                        });
                    let is_lazy =
                        crate::webidl::svg::svg_values::el_get_attr(scope, this, "loading")
                            .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"));
                    let has_src_or_srcset = !val_s.to_rust_string_lossy(scope).trim().is_empty()
                        || crate::webidl::svg::svg_values::el_get_attr(scope, this, "srcset")
                            .is_some_and(|v| !v.trim().is_empty());
                    let suppressed = crate::webidl::core::v8_util::priv_get(
                        scope,
                        this,
                        crate::webidl::html::htmlelem_img_win::PRIV_IMG_SUPPRESS_ATTR_LOAD,
                    )
                    .is_some_and(|v| v.boolean_value(scope));
                    if is_html && !is_lazy && has_src_or_srcset && !suppressed {
                        crate::webidl::html::htmlelem_img_win::trigger_img_load(
                            scope, global, this,
                        );
                    }
                } else if tag.eq_ignore_ascii_case("INPUT")
                    && !val_s.to_rust_string_lossy(scope).trim().is_empty()
                    && normalized_input_type(scope, this).as_deref() == Some("image")
                {
                    crate::webidl::html::htmlelem_img_win::trigger_img_load(scope, global, this);
                } else if tag.eq_ignore_ascii_case("EMBED")
                    && (get_prop(scope, this, "isConnected")
                        .is_some_and(|v| v.boolean_value(scope))
                        || super::domcore_scan::in_iframe_doc_root(scope, this.into()))
                {
                    super::domhit_subres::maybe_prepare_object_or_embed(scope, global, this.into());
                }
            }
        }
    }
    if n_s == "srcset" {
        let tag = get_prop(scope, this, "tagName")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if tag.eq_ignore_ascii_case("IMG") {
            crate::webidl::html::htmlelem_img_win::trigger_img_load(scope, global, this);
        } else if tag.eq_ignore_ascii_case("SOURCE")
            && let Some(parent) = get_prop(scope, this, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ptag = get_prop(scope, parent, "tagName")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if ptag.eq_ignore_ascii_case("PICTURE")
                && let Some(ch) = get_prop(scope, parent, "children")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, ch, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(child) = ch
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let ctag = get_prop(scope, child, "tagName")
                            .and_then(|v| v.to_string(scope))
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if ctag.eq_ignore_ascii_case("IMG") {
                            crate::webidl::html::htmlelem_img_win::trigger_img_load(
                                scope, global, child,
                            );
                        }
                    }
                }
            }
        }
    }
    if n_s == "data"
        && (get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
            || super::domcore_scan::in_iframe_doc_root(scope, this.into()))
        && get_prop(scope, this, "tagName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("OBJECT"))
    {
        super::domhit_subres::maybe_prepare_object_or_embed(scope, global, this.into());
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
        && crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
    {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if n_s.starts_with("on") {
        super::domcore_elem_query::invalidate_inline_handler(scope, global, this, n_s, true);
    }
    if n_s == "selected" {
        crate::webidl::html::html_controls_sel::sync_option_selected_attr(
            scope, global, this, true,
        );
    } else if n_s == "size" || n_s == "disabled" {
        crate::webidl::html::html_selectedcontent::on_select_related_attr_mutated(
            scope,
            global,
            this,
            n_s,
            sc_prev_opt,
        );
    }
    if matches!(n_s, "type" | "name" | "form") {
        crate::webidl::html::forms_act::enforce_radio_group_exclusivity(scope, this);
    } else if n_s == "id" {
        crate::webidl::html::forms_act::enforce_radio_group_for_form_id_change(scope, this);
    } else if n_s == "disabled"
        && let Some(foc) =
            crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused")
                .filter(|v| v.is_object())
        && call_global(scope, global, "_isFormControlDisabled", &[foc])
            .is_some_and(|v| v.boolean_value(scope))
    {
        let _ = call_global(scope, global, "_fireBlurFamily", &[foc]);
    }
    if let Some(old_t) = old_input_type
        && let Some(new_t) = normalized_input_type(scope, this)
    {
        crate::webidl::html::html_input_sanitize::sanitize_input_on_type_change(
            scope, global, this, &old_t, &new_t,
        );
        if new_t == "image" && old_t != "image" {
            let sk = v8_str(scope, "src");
            let has_src = call_method(scope, this, "getAttribute", &[sk.into()])
                .filter(|v| v.is_string())
                .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty());
            if has_src {
                crate::webidl::html::htmlelem_img_win::trigger_img_load(scope, global, this);
            }
        }
    }
    if is_face_sync_attr(n_s) {
        crate::webidl::window::face::sync_face_after_attr(scope, global, this, n_s);
    }
}

#[inline(never)]
fn fast_el_set_attr_slow(
    recv: Local<v8::Object>,
    bytes: &[u8],
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    // Copy `bytes` off the V8 GC heap BEFORE creating a V8 string: `bytes`
    // comes from `FastApiOneByteString` (a raw pointer into a V8 SeqOneByteString)
    // and `v8::String::new_from_one_byte` may trigger a moving GC before copying.
    let mut stack_buf = [0u8; 256];
    let heap_buf: Vec<u8>;
    let stable_bytes: &[u8] = if bytes.len() <= stack_buf.len() {
        stack_buf[..bytes.len()].copy_from_slice(bytes);
        &stack_buf[..bytes.len()]
    } else {
        heap_buf = bytes.to_vec();
        &heap_buf
    };
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    let Some(name_s) =
        v8::String::new_from_one_byte(scope, stable_bytes, v8::NewStringType::Normal)
    else {
        return;
    };
    set_element_attr_impl(scope, None, recv, name_s.into(), val);
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles, a non-null
// `FastApiOneByteString` matching `SeqOneByteString`, and a valid `options` ptr.
unsafe extern "C" fn fast_el_set_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `name` and `options` are non-null and valid for the duration of the call.
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        if let Ok(n_s) = std::str::from_utf8(bytes)
            && !n_s.is_empty()
            && n_s.is_ascii()
            && !n_s.bytes().any(|b| {
                b.is_ascii_uppercase()
                    || matches!(
                        b,
                        b'\t' | b'\n' | 0x0C | b'\r' | b' ' | 0 | b'/' | b'=' | b'>'
                    )
            })
            && !is_special_set_attr(n_s)
            && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv)
            && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && let Ok(val_s) = Local::<v8::String>::try_from(val)
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 256];
            if let Some(val_str) = crate::dom_wrapper::v8_str_ascii_fast(isolate, val_s, &mut buf) {
                let addr = diting_runtime::isolate_identity(isolate);
                if !crate::dom_wrapper::has_surrogate_attrs_by_addr(addr)
                    && !crate::dom_wrapper::needs_attr_realm_slow_path_by_addr(addr, nid)
                    && let Some(w) =
                        crate::dom_core::with_dom_core_tree_host_by_addr(addr, |c, dom, h| {
                            c.set_attribute(dom, h, nid, n_s, val_str, "")
                        })
                {
                    if !w.has_reactions() && !w.sh {
                        return;
                    }
                    // SAFETY: `opts` originates from this active Fast API callback.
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
        fast_el_set_attr_slow(recv, bytes, val, opts);
    });
}

static FAST_EL_SET_ATTR_INFO: crate::webidl::finalize::finalize_window::SyncCFunctionInfo =
    crate::webidl::finalize::finalize_window::SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::SeqOneByteString.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_EL_SET_ATTR: crate::webidl::finalize::finalize_window::SyncCFunction =
    crate::webidl::finalize::finalize_window::SyncCFunction::new(
        fast_el_set_attr as *const std::ffi::c_void,
        &FAST_EL_SET_ATTR_INFO,
    );

webidl_cb!(pub(crate) fn cb_el_set_attr(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 2, "Element", "setAttribute")
    {
        return;
    }
    set_element_attr_impl(scope, None, args.this(), args.get(0), args.get(1));
});

webidl_cb!(pub(crate) fn cb_el_set_attr_ns(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        "Element",
        "setAttributeNS",
    ) {
        return None;
    }
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let s = ns_arg.to_string(scope)?;
        let rs = s.to_rust_string_lossy(scope);
        if rs.is_empty() {
            None
        } else {
            Some(rs)
        }
    };
    let n_s = args.get(1).to_string(scope)?;
    let qn_rust = n_s.to_rust_string_lossy(scope);
    let (norm_ns, _, local_name) = super::dom_names::validate_and_extract_attr(scope, ns_opt, &qn_rust)?;
    let global = scope.get_current_context().global(scope);
    let local_lower = local_name.to_ascii_lowercase();
    let v_s = if crate::webidl::security::trusted_types::is_skip_attr_tt_check() {

        args.get(2).to_string(scope)?
    } else {

        crate::webidl::security::trusted_types::check_element_attribute_tt(
            scope,
            global,
            this,
            &local_lower,
            norm_ns.as_deref(),
            args.get(2),
        )?
    };
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    if norm_ns.is_none() {
        sync_raw_attr_surrogate(scope, this, &qn_rust, v_s);
        if local_lower != qn_rust {
            clear_raw_attr_surrogate(scope, this, &local_lower);
        }
    }
    let check_realm = crate::dom_wrapper::has_creation_realms(scope);
    let existed = check_realm
        && nid_opt
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |h| {
                    h.has_attribute_ns(nid, ns_str, &local_name)
                })
            })
            .unwrap_or(false);
    let w = nid_opt.and_then(|nid| {
        let mut v_buf = [MaybeUninit::<u8>::uninit(); 256];
        let v_rust = v_s.to_rust_cow_lossy(scope, &mut v_buf);
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_attribute_ns_strict(dom, h, nid, &qn_rust, &v_rust, ns_str, false)
        })
    })?;
    if check_realm
        && !existed
        && let Some(nid) = nid_opt
    {
        let rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
        if rid != 0 {
            crate::dom_wrapper::record_attr_creation_realm(scope, nid, ns_str, &local_name, rid);
        }
    }
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    let is_conn = w.conn;
    let ln = qn_rust.to_ascii_lowercase();
    if norm_ns.is_none() && ln.starts_with("on") {
        super::domcore_elem_query::invalidate_inline_handler(scope, global, this, &ln, true);
    }
    if norm_ns.is_none()
        && (ln == "class" || ln == "style")
        && is_conn
        && crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
    {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if norm_ns.is_none() && (local_lower == "src" || local_lower == "srcdoc") {
        let is_frame_el = get_prop(scope, this, "tagName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| {
                let tag = s.to_rust_string_lossy(scope);
                tag.eq_ignore_ascii_case("IFRAME") || tag.eq_ignore_ascii_case("FRAME")
            });
        let is_live_frame = is_frame_el
            && (get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
                || super::domcore_scan::in_iframe_doc_root(scope, this.into()));
        if is_live_frame {
            if local_lower == "src" {
                let vs = v_s.to_rust_string_lossy(scope);
                if !vs.is_empty() && vs != "about:blank" {
                    let _ = priv_call(
                        scope,
                        global,
                        b"diting#g:loadIframeSrc",
                        &[this.into(), v_s.into()],
                    );
                }
            } else if get_prop(scope, this, "tagName")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("IFRAME"))
            {
                let nl = v8::null(scope);
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    scope,
                    this,
                    "_iframeLoadUrl",
                    nl.into(),
                );
                let sd = v8_str(scope, "about:srcdoc");
                let _ = priv_call(
                    scope,
                    global,
                    b"diting#g:loadIframeSrc",
                    &[this.into(), sd.into()],
                );
            }
        }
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
});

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
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.has_attribute_ns(nid, "", "open"))
            })
            .unwrap_or(false);
    let had_on_attr = n_s.starts_with("on")
        && nid_opt
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.get_attribute(nid, n_s).is_some())
            })
            .unwrap_or(false);
    clear_raw_attr_surrogate(scope, this, n_s);
    let removed_row = if crate::dom_wrapper::has_creation_realms(scope) {
        nid_opt.and_then(|nid| {
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.attribute_by_qname(nid, n_s))
                .flatten()
        })
    } else {
        None
    };
    let sc_prev_opt = crate::webidl::html::html_selectedcontent::snapshot_select_opt_before_attr(
        scope, global, this, n_s,
    );
    let Some(w) = nid_opt.and_then(|nid| {
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.remove_attribute(dom, h, nid, n_s, false, "")
        })
    }) else {
        return;
    };
    if let (Some(nid), Some(row)) = (nid_opt, removed_row) {
        crate::dom_wrapper::remove_attr_creation_realm(
            scope,
            nid,
            row.ns.as_deref().unwrap_or(""),
            &row.local,
        );
    }
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, true);
    }
    super::named_access::on_elem_attr_mutated(scope, this, n_s);
    let is_conn = w.conn;
    if n_s == "open" {
        crate::webidl::html::html_dialog::on_dialog_open_attr_removed(scope, global, this);
        super::dom_shims_events::on_details_attr_changed(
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
        && crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
    {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
    if n_s.starts_with("on") {
        super::domcore_elem_query::invalidate_inline_handler(scope, global, this, n_s, had_on_attr);
    }
    if n_s == "selected" {
        crate::webidl::html::html_controls_sel::sync_option_selected_attr(
            scope, global, this, false,
        );
    } else if n_s == "multiple" {
        crate::webidl::html::html_controls_sel::sync_select_multiple_removed(scope, global, this);
    } else if n_s == "size" || n_s == "disabled" {
        crate::webidl::html::html_selectedcontent::on_select_related_attr_mutated(
            scope,
            global,
            this,
            n_s,
            sc_prev_opt,
        );
    } else if let Some(old_t) = old_input_type
        && let Some(new_t) = normalized_input_type(scope, this)
    {
        crate::webidl::html::html_input_sanitize::sanitize_input_on_type_change(
            scope, global, this, &old_t, &new_t,
        );
    }
    if n_s == "nonce" {
        crate::webidl::security::trusted_types::set_crypto_nonce_slot(
            scope,
            this,
            v8::String::empty(scope).into(),
        );
    }
    if matches!(n_s, "type" | "name" | "form") {
        crate::webidl::html::forms_act::enforce_radio_group_exclusivity(scope, this);
    } else if n_s == "id" {
        crate::webidl::html::forms_act::enforce_radio_group_for_form_id_change(scope, this);
    }
    if is_face_sync_attr(n_s) {
        crate::webidl::window::face::sync_face_after_attr(scope, global, this, n_s);
    }
}

webidl_cb!(pub(crate) fn cb_el_rm_attr(scope, global, args) {
    remove_element_attr_native(scope, global, args.this(), args.get(0));
});

webidl_cb!(pub(crate) fn cb_el_rm_attr_ns(scope, args) -> Option<()> {
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_s = if ns_arg.is_null_or_undefined() {
        v8_str(scope, "")
    } else {

        ns_arg.to_string(scope)?
    };
    let n_s = args.get(1).to_string(scope)?;
    let global = scope.get_current_context().global(scope);
    let n_rust = n_s.to_rust_string_lossy(scope);
    let ln = n_rust.to_ascii_lowercase();
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let had_on_attr = ns_arg.is_null_or_undefined()
        && ln.starts_with("on")
        && nid_opt
            .and_then(|nid| crate::dom_direct::with_dom_tree_ref(scope, |h| h.get_attribute(nid, &n_rust).is_some()))
            .unwrap_or(false);
    let is_null_ns = ns_arg.is_null_or_undefined() || ns_s.length() == 0;
    if is_null_ns {
        clear_raw_attr_surrogate(scope, this, &n_rust);
        if ln != n_rust {
            clear_raw_attr_surrogate(scope, this, &ln);
        }
    }
    let ns_rust = if ns_arg.is_null_or_undefined() {
        String::new()
    } else {
        ns_s.to_rust_string_lossy(scope)
    };
    let w = nid_opt.and_then(|nid| {
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.remove_attribute(dom, h, nid, &n_rust, true, &ns_rust)
        })
    })?;
    if crate::dom_wrapper::has_creation_realms(scope)
        && let Some(nid) = nid_opt
    {
        crate::dom_wrapper::remove_attr_creation_realm(scope, nid, &ns_rust, &n_rust);
    }
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    let is_conn = w.conn;
    if is_null_ns && ln.starts_with("on") {
        super::domcore_elem_query::invalidate_inline_handler(
            scope,
            global,
            this,
            &ln,
            had_on_attr,
        );
    }
    if is_null_ns
        && (ln == "class" || ln == "style")
        && is_conn
        && crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
    {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
});

webidl_cb!(pub(crate) fn cb_el_get_attr_names(scope, args, mut rv) {
    let Some(nid_i) = nid_i32(scope, args.this()) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let names = crate::dom_direct::with_dom_tree_ref(scope, |h| h.attribute_names(nid_i)).unwrap_or_default();
    let out = v8::Array::new(scope, names.len() as i32);
    for (i, n) in names.iter().enumerate() {
        let s = v8_str(scope, n);
        out.set_index(scope, i as u32, s.into());
    }
    rv.set(out.into());
});

// Non-void V8 Fast API registration for `hasAttribute` is intentionally omitted:
// V8 152 aborts (`Builtin::kAbort(kUnsupportedDeopt)`) on lazy deopt after any
// non-void Fast API call whose slow path invokes user JS (`getAttribute`).
webidl_cb!(pub(crate) fn cb_el_has_attr(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "hasAttribute")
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
    }
        && let Some(has) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let is_html_lookup = is_html_brand || h.wrap_meta(nid).is_html_ns;
            if is_html_lookup && n_rust.bytes().any(|b| b.is_ascii_uppercase()) {
                let lower = n_rust.to_ascii_lowercase();
                return h.has_attribute(nid, &lower);
            }
            h.has_attribute(nid, &n_rust)
        }) {
            rv.set_bool(has);
            return;
        }
    let Some(v) = call_method(scope, this, "getAttribute", &[n_js.into()]) else {
        return;
    };
    rv.set_bool(!v.is_null());
});

webidl_cb!(pub(crate) fn cb_el_has_attrs(scope, args, mut rv) {
    if let Some(nid) = nid_i32(scope, args.this()).filter(|&n| n >= 0) {
        let non_empty = crate::dom_direct::with_dom_tree_ref(scope, |h| h.attribute_count(nid) > 0).unwrap_or(false);
        rv.set_bool(non_empty);
        return;
    }
    let nid = nid_val(scope, args.this());
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, nid) {
        return;
    }
    rv.set_bool(false);
});

webidl_cb!(pub(crate) fn cb_el_toggle_attr(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let ns = args.get(0).to_string(scope)?;
    let raw = ns.to_rust_string_lossy(scope);
    if !super::dom_names::is_valid_attribute_name(&raw) {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            &format!("Failed to execute 'toggleAttribute' on 'Element': The attribute name provided ('{raw}') contains an invalid character."),
            "InvalidCharacterError",
        );
        return None;
    }
    let pres_v = call_method(scope, this, "hasAttribute", &[ns.into()])?;
    let present = pres_v.boolean_value(scope);
    let want = if args.length() < 2 || args.get(1).is_undefined() {
        !present
    } else {
        args.get(1).boolean_value(scope)
    };
    if want && !present {
        let emp = v8_str(scope, "");
        crate::webidl::security::trusted_types::with_skip_attr_tt_check(|| {
            call_method(scope, this, "setAttribute", &[ns.into(), emp.into()])
        })?;
        rv.set_bool(true);
        return None;
    }
    if !want && present {
        call_method(scope, this, "removeAttribute", &[ns.into()])?;
        rv.set_bool(false);
        return None;
    }
    rv.set_bool(want);
});

pub(crate) fn install_element_attrs(scope: &mut v8::PinScope<'_, '_>, ep: Local<'_, v8::Object>) {
    let def_fast_mth =
        |sc: &mut v8::PinScope<'_, '_>,
         name: &str,
         arity: i32,
         cb: crate::webidl::finalize::finalize_window::RawCb,
         cf: &'static crate::webidl::finalize::finalize_window::SyncCFunction| {
            if let Some(f) = crate::webidl::finalize::finalize_window::make_native_fn_fast(
                sc,
                cb,
                cf.as_slice(),
                name,
                arity,
                None,
            ) {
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
    svg_dmth(scope, ep, "hasAttribute", 1, cb_el_has_attr, None);
    svg_dmth(scope, ep, "hasAttributes", 0, cb_el_has_attrs, None);
    svg_dmth(scope, ep, "toggleAttribute", 1, cb_el_toggle_attr, None);
}
