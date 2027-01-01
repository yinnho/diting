//! Native `Element` attribute operations (`getAttribute`,
//! `setAttribute`, `setAttributeNS`, `removeAttribute`, `removeAttributeNS`,
//! `getAttributeNames`, `hasAttribute`, `hasAttributes`, `toggleAttribute`),
//! split out of `domcore_elem_d2.rs`.

#[path = "domcore_elem_attr_fast.rs"]
mod fast;

#[cfg(test)]
pub(crate) use fast::FAST_EL_SET_ATTR_HITS;
pub(crate) use fast::{
    FAST_EL_SET_ATTR, cached_ns_uri_str, elem_doc_realm_id_fast, record_attr_realm_from_root_info,
    set_element_attr_ns_direct, set_element_attr_ns_vals, try_fast_plain_attr_write_iso,
};
use fast::{v8_str_ref_ascii, write_plain_attr_str_with_realm, write_plain_attr_with_realm};

use crate::webidl::core::v8_util::{priv_call, priv_get, priv_get_obj, priv_set, webidl_cb};
use std::borrow::Cow;
use std::mem::MaybeUninit;

use v8::Local;

use super::dom_tokens_life::{with_dom_core_tree_host_fast, with_dom_tree_fast};
use super::domcore_elem_ext::popover_type_maybe_changed;
use super::domcore_node::{nid_i32, nid_val, v8_text_str};
use crate::dom_core::mutate::{fmt_i32_ascii, with_v8_str_fast};
use crate::dom_wrapper::{
    DOM_BRAND_HTML, DOM_BRAND_MATHML, DOM_BRAND_SVG, dom_node_nid_and_brand,
    dom_node_nid_and_brand_fast, has_creation_realms, has_surrogate_attrs,
    remove_attr_creation_realm,
};
use crate::layout_host::DomAttrWrite;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_ladders::check_min_args;
use crate::webidl::finalize::finalize_window::make_native_fn_fast;
use crate::webidl::html::{forms_act, html_controls_sel, html_selectedcontent, htmlelem_img_win};
use crate::webidl::security::{csp_report, trusted_types};
use crate::webidl::svg::svg_values::svg_dmth;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static ANY_SURROGATE_ATTR_EVER: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub(crate) fn any_surrogate_attr_ever() -> bool {
    ANY_SURROGATE_ATTR_EVER.load(Ordering::Relaxed)
}

pub(crate) struct CspSetAttrState<'s> {
    pub(crate) csp_global: Local<'s, v8::Object>,
    pub(crate) prev_tgt: Local<'s, v8::Value>,
    pub(crate) is_style: bool,
}

type SetAttrCspBeforeFn = for<'s> fn(
    &mut v8::PinScope<'s, '_>,
    Local<'_, v8::Object>,
    &str,
    Local<'_, v8::Value>,
) -> Option<Option<CspSetAttrState<'s>>>;

type SetAttrCspFinishFn =
    fn(&mut v8::PinScope<'_, '_>, Local<'_, v8::Object>, CspSetAttrState<'_>, bool);

struct CspSetAttrHooks {
    is_cssom_depth: fn() -> bool,
    before: SetAttrCspBeforeFn,
    finish: SetAttrCspFinishFn,
}

static CSP_SET_ATTR_HOOKS: OnceLock<CspSetAttrHooks> = OnceLock::new();

pub(crate) fn register_csp_set_attr_hooks(
    is_cssom_depth: fn() -> bool,
    before: SetAttrCspBeforeFn,
    finish: SetAttrCspFinishFn,
) {
    let _ = CSP_SET_ATTR_HOOKS.set(CspSetAttrHooks {
        is_cssom_depth,
        before,
        finish,
    });
}

const PRIV_RAW_SURROGATE_ATTRS: &[u8] = b"diting#rawDomAttrs";

/// True when `s` contains an unpaired UTF-16 surrogate code unit (0xD800..=0xDFFF).
pub(crate) fn v8_str_has_unpaired_surrogate(
    scope: &mut v8::PinScope<'_, '_>,
    s: Local<'_, v8::String>,
) -> bool {
    if s.contains_only_onebyte() {
        return false;
    }
    let mut u16s = vec![0u16; s.length()];
    s.write_v2(scope, 0, &mut u16s, v8::WriteFlags::empty());
    std::char::decode_utf16(u16s).any(|r| r.is_err())
}

#[inline]
fn raw_surrogate_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    (any_surrogate_attr_ever() && has_surrogate_attrs(scope))
        .then(|| priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS))
        .flatten()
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
        let map = priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS).unwrap_or_else(|| {
            let m = v8::Object::new(scope);
            priv_set(scope, el, PRIV_RAW_SURROGATE_ATTRS, m.into());
            m
        });
        ANY_SURROGATE_ATTR_EVER.store(true, Ordering::Relaxed);
        crate::dom_wrapper::mark_surrogate_attrs_present(scope);
        let k = v8_str(scope, attr_lower);
        let _ = map.set(scope, k.into(), val_s.into());
    } else if let Some(map) = raw_surrogate_map(scope, el) {
        let k = v8_str(scope, attr_lower);
        let _ = map.delete(scope, k.into());
    }
}

pub(crate) fn clear_raw_attr_surrogate(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr_lower: &str,
) {
    if let Some(map) = raw_surrogate_map(scope, el) {
        let k = v8_str(scope, attr_lower);
        let _ = map.delete(scope, k.into());
    }
}

pub(crate) fn get_raw_attr_surrogate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
    attr_lower: &str,
) -> Option<Local<'s, v8::Value>> {
    let map = raw_surrogate_map(scope, el)?;
    let k = v8_str(scope, attr_lower);
    map.get(scope, k.into()).filter(|v| v.is_string())
}

#[inline]
pub(super) fn v8_arg_to_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::String>> {
    Local::<v8::String>::try_from(v)
        .ok()
        .map(|s| Local::new(scope, s))
        .or_else(|| v.to_string(scope))
}

#[inline]
fn attr_lookup_is_html(
    h: crate::dom_direct::DirectDom<'_>,
    nid: i32,
    brand: i32,
    has_upper: bool,
) -> bool {
    if (brand & DOM_BRAND_HTML) != 0 {
        true
    } else if (brand & (DOM_BRAND_SVG | DOM_BRAND_MATHML)) != 0 || !has_upper {
        false
    } else {
        h.wrap_meta(nid).is_html_ns
    }
}

#[inline]
fn nid_and_brand(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> (Option<i32>, i32) {
    match dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this)) {
        Some((n, b)) => ((n >= 0).then_some(n), b),
        None => (nid_i32(scope, this).filter(|&n| n >= 0), 0),
    }
}

#[inline]
fn resolve_elem_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(c) = this.get_creation_context(scope) {
        let g = c.global(scope);
        return crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, g)
            .unwrap_or(g);
    }
    crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global))
}

#[inline]
pub(super) fn resolve_elem_global_opt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let base = global_opt
        .map(|g| Local::new(scope, g))
        .unwrap_or_else(|| crate::webidl::iframe::iframe_fast_apis::top_global_of(scope));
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
    _global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    n_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let n_js = v8_arg_to_str(scope, n_arg)?;
    let (Some(nid), brand) = nid_and_brand(scope, this) else {
        return Some(v8::null(scope).into());
    };
    let (val_opt, is_nonce, surr_key) = with_v8_str_fast(scope, n_js, |scope, n_rust| {
        let has_upper = n_rust.bytes().any(|b| b.is_ascii_uppercase());
        let Some((val, is_html_lookup)) = with_dom_tree_fast(scope, |h| {
            let is_html = attr_lookup_is_html(h, nid, brand, has_upper);
            let val = if is_html && has_upper {
                h.get_attribute(nid, &n_rust.to_ascii_lowercase())
            } else {
                h.get_attribute(nid, n_rust)
            };
            (val, is_html)
        }) else {
            return (None, false, None);
        };
        let is_nonce = val.is_some() && n_rust.eq_ignore_ascii_case("nonce");
        let surr_key = (val.is_some() && any_surrogate_attr_ever()).then(|| {
            if is_html_lookup && has_upper {
                n_rust.to_ascii_lowercase()
            } else {
                n_rust.to_string()
            }
        });
        (val, is_nonce, surr_key)
    });
    let Some(val_s) = val_opt else {
        return Some(v8::null(scope).into());
    };
    if let Some(attr_key) = surr_key
        && let Some(raw_v) = get_raw_attr_surrogate(scope, this, &attr_key)
    {
        return Some(raw_v);
    }
    let res: Local<v8::Value> = v8_text_str(scope, &val_s).into();
    if is_nonce && !val_s.is_empty() && trusted_types::get_crypto_nonce_slot(scope, this).is_none()
    {
        trusted_types::set_crypto_nonce_slot(scope, this, res);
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

webidl_cb!(pub(crate) fn cb_el_get_attr(scope, args, mut rv) {
    if !check_min_args(scope, args.length(), 1, "Element", "getAttribute") {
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
        super::dom_patches_api::invoke_ce_attr_changed_direct(
            scope,
            Some(global),
            this,
            &ce.local,
            ce.old.as_deref(),
            ce.new.as_deref(),
            ce.ns.as_deref(),
            true,
        );
    }
    if w.mo {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if !w.sc.is_empty() {
        super::domcore_sub::enqueue_slotchange_i32s(scope, global, &w.sc);
    }
}

#[inline]
pub(crate) fn schedule_anim_checks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    if crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global) {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
}

#[inline]
pub(super) fn prop_str_lossy(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    k: &str,
) -> String {
    get_prop(scope, obj, k)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

#[inline]
fn is_conn_or_iframe_root(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    get_prop(scope, obj, "isConnected").is_some_and(|v| v.boolean_value(scope))
        || super::domcore_scan::in_iframe_doc_root(scope, obj.into())
}

#[inline]
pub(super) fn copy_bytes_off_heap<'a>(
    bytes: &[u8],
    stack: &'a mut [u8; 256],
    heap: &'a mut Vec<u8>,
) -> &'a [u8] {
    if bytes.len() <= stack.len() {
        stack[..bytes.len()].copy_from_slice(bytes);
        &stack[..bytes.len()]
    } else {
        heap.clear();
        heap.extend_from_slice(bytes);
        heap.as_slice()
    }
}

#[inline]
pub(super) fn finish_attr_write_and_sheet(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    w: &DomAttrWrite,
) {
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
}

#[inline]
pub(super) fn maybe_prepare_script_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    want_ns: &str,
) {
    if prop_str_lossy(scope, this, "namespaceURI") == want_ns
        && get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__prepareInsertedScript", &[this.into()]);
    }
}

struct SpecialAttrSnap<'s> {
    old_input_type: Option<String>,
    popover_prev: Option<Local<'s, v8::Value>>,
    details_had_open: bool,
    had_on_attr: bool,
    sc_prev_opt: Option<Local<'s, v8::Object>>,
}

#[inline]
fn snapshot_special_attr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    n_s: &str,
    check_had_on: bool,
) -> SpecialAttrSnap<'s> {
    if (n_s == "class" || n_s == "style")
        && nid_opt.is_some_and(|nid| {
            crate::webidl::anim::anim_transition::may_need_mutation_trans_snap_scope(scope, nid)
        })
    {
        crate::webidl::anim::anim_transition::ensure_before_change_snapshot_for_mutation(
            scope, global, this,
        );
    }
    let old_input_type = (n_s == "type")
        .then(|| normalized_input_type(scope, this))
        .flatten();
    let popover_prev = (n_s == "popover")
        .then(|| get_prop(scope, this, "popover"))
        .flatten();
    let details_had_open = n_s == "open"
        && nid_opt
            .and_then(|nid| with_dom_tree_fast(scope, |h| h.has_attribute_ns(nid, "", "open")))
            .unwrap_or(false);
    let had_on_attr = if check_had_on {
        n_s.starts_with("on")
            && nid_opt
                .and_then(|nid| with_dom_tree_fast(scope, |h| h.get_attribute(nid, n_s).is_some()))
                .unwrap_or(false)
    } else {
        true
    };
    let sc_prev_opt = if matches!(n_s, "size" | "disabled") {
        html_selectedcontent::snapshot_select_opt_before_attr(scope, global, this, n_s)
    } else {
        None
    };
    SpecialAttrSnap {
        old_input_type,
        popover_prev,
        details_had_open,
        had_on_attr,
        sc_prev_opt,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn post_special_attr_common(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    brand: i32,
    n_s: &str,
    is_set: bool,
    is_conn: bool,
    snap: SpecialAttrSnap<'_>,
) {
    if let Some(prev) = snap.popover_prev {
        popover_type_maybe_changed(scope, global, this, prev);
    }
    if (n_s == "class" || n_s == "style") && is_conn {
        schedule_anim_checks(scope, global, this);
    }
    if n_s.starts_with("on") {
        super::domcore_elem_query::invalidate_inline_handler(
            scope,
            global,
            this,
            n_s,
            snap.had_on_attr,
        );
    }
    match n_s {
        "selected" => html_controls_sel::sync_option_selected_attr(scope, global, this, is_set),
        "multiple" if !is_set => {
            html_controls_sel::sync_select_multiple_removed(scope, global, this)
        }
        "size" | "disabled" => {
            html_selectedcontent::on_select_related_attr_mutated(
                scope,
                global,
                this,
                n_s,
                snap.sc_prev_opt,
            );
        }
        _ => {}
    }
    if matches!(n_s, "type" | "name" | "form") {
        forms_act::enforce_radio_group_exclusivity(scope, this);
    } else if n_s == "id" && (brand & DOM_BRAND_SVG) == 0 {
        forms_act::enforce_radio_group_for_form_id_change(scope, this);
    }
    if let Some(old_t) = snap.old_input_type
        && let Some(new_t) = normalized_input_type(scope, this)
    {
        crate::webidl::html::html_controls::flush_input_sel_at_end_to_priv(scope, this);
        crate::webidl::html::html_input_sanitize::sanitize_input_on_type_change(
            scope, global, this, &old_t, &new_t,
        );
        if is_set && new_t == "image" && old_t != "image" {
            let sk = v8_str(scope, "src");
            if call_method(scope, this, "getAttribute", &[sk.into()])
                .filter(|v| v.is_string())
                .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty())
            {
                htmlelem_img_win::trigger_img_load(scope, global, this);
            }
        }
    }
    if is_face_sync_attr(n_s) && (brand & DOM_BRAND_SVG) == 0 {
        crate::webidl::window::face::sync_face_after_attr(scope, global, this, n_s);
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
    finish_attr_write_and_sheet(scope, global, this, w);
    if w.conn {
        schedule_anim_checks(scope, global, this);
        if let Some(doc) = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                crate::dom_wrapper::cached_main_doc_fast(scope).or_else(|| {
                    get_prop(scope, global, "document")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                })
            })
            && super::domcore_elem::doc_has_csp_cached(scope, global, doc)
        {
            super::domhit_subres::schedule_doc_css_resources_microtask(scope, global, doc);
        }
    }
}

#[inline]
pub(super) fn is_special_set_attr_for_brand(n: &str, has_upper: bool, brand: i32) -> bool {
    if (brand & DOM_BRAND_SVG) != 0 {
        let b = n.as_bytes();
        if b.len() <= 1 {
            return false;
        }
        let b0 = b[0] | 32;
        if !has_upper {
            return match b0 {
                b'c' => n == "class",
                b'h' => n == "href",
                b'i' => n == "id",
                b'n' => n == "name" || n == "nonce",
                b'o' => b[1] == b'n',
                b's' => n == "style",
                b'x' => n == "xlink:href",
                _ => false,
            };
        }
        return match b0 {
            b'o' => (b[1] | 32) == b'n',
            b'i' => n.eq_ignore_ascii_case("id"),
            b's' => n.eq_ignore_ascii_case("style"),
            _ => false,
        };
    }
    is_special_set_attr_checked(n, has_upper)
}

#[inline]
pub(super) fn is_special_set_attr_checked(n: &str, has_upper: bool) -> bool {
    let b = n.as_bytes();
    if b.len() <= 1 {
        return false;
    }
    let b0 = b[0] | 32;
    if !has_upper {
        return match b0 {
            b'c' => n == "class",
            b'd' => n == "disabled" || n == "data",
            b'f' => n == "form",
            b'h' => n == "href",
            b'i' => n == "id",
            b'n' => n == "name" || n == "nonce",
            b'o' => b[1] == b'n' || n == "open",
            b'p' => n == "popover",
            b's' => matches!(n, "style" | "src" | "srcdoc" | "selected" | "srcset"),
            b't' => n == "type",
            b'x' => n == "xlink:href",
            _ => false,
        };
    }
    match b0 {
        b'o' => (b[1] | 32) == b'n',
        b'd' => n.eq_ignore_ascii_case("disabled") || n.eq_ignore_ascii_case("data"),
        b'f' => n.eq_ignore_ascii_case("form"),
        b'i' => n.eq_ignore_ascii_case("id"),
        b's' => n.eq_ignore_ascii_case("style"),
        _ => false,
    }
}

#[inline]
pub(crate) fn fmt_i64_ascii(v: i64, buf: &mut [u8; 24]) -> &str {
    if v == 0 {
        return "0";
    }
    let neg = v < 0;
    let mut u = v.unsigned_abs();
    let mut i = buf.len();
    while u > 0 {
        i -= 1;
        buf[i] = b'0' + (u % 10) as u8;
        u /= 10;
    }
    if neg {
        i -= 1;
        buf[i] = b'-';
    }
    std::str::from_utf8(&buf[i..]).unwrap()
}

#[inline]
pub(super) fn maybe_trigger_live_frame_src(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    is_src: bool,
    val_s: Local<'_, v8::String>,
) -> bool {
    let tag = prop_str_lossy(scope, this, "tagName");
    let is_iframe = tag.eq_ignore_ascii_case("IFRAME");
    if !(is_iframe || tag.eq_ignore_ascii_case("FRAME")) || !is_conn_or_iframe_root(scope, this) {
        return false;
    }
    if is_src {
        let vs = val_s.to_rust_string_lossy(scope);
        if !vs.is_empty() && vs != "about:blank" {
            let _ = priv_call(
                scope,
                global,
                b"diting#g:loadIframeSrc",
                &[this.into(), val_s.into()],
            );
        }
    } else if is_iframe {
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
    true
}

#[inline]
fn is_face_sync_attr(n_str: &str) -> bool {
    n_str.eq_ignore_ascii_case("disabled")
        || n_str.eq_ignore_ascii_case("form")
        || n_str.eq_ignore_ascii_case("id")
}

/// Fast path for `_htmlAttrName`: scans ASCII uppercase and attribute-name
/// validity in a single byte pass, returning `(name_cow, has_upper, is_valid)`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn normalize_html_attr_name_cow<'b>(
    scope: &mut v8::PinScope<'_, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    brand: i32,
    name_arg: Local<'_, v8::Value>,
    a_buf: &'b mut [u8; 128],
    buf: &'b mut [MaybeUninit<u8>; 128],
) -> Option<(Cow<'b, str>, bool, bool)> {
    let raw_s = v8_arg_to_str(scope, name_arg)?;
    let raw_ref: &v8::String = &raw_s;
    let ascii_len = v8_str_ref_ascii(scope, raw_ref, a_buf).map(str::len);
    if let Some(n) = ascii_len {
        let mut has_upper = false;
        let mut is_valid = n > 0;
        for &b in &a_buf[..n] {
            if b.is_ascii_uppercase() {
                has_upper = true;
            } else if matches!(
                b,
                b'\t' | b'\n' | 0x0C | b'\r' | b' ' | 0 | b'/' | b'=' | b'>'
            ) {
                is_valid = false;
            }
        }
        if !has_upper {
            // SAFETY: `a_buf[..n]` is verified ASCII.
            return Some((
                Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(&a_buf[..n]) }),
                false,
                is_valid,
            ));
        }
        if (brand & (DOM_BRAND_SVG | DOM_BRAND_MATHML)) != 0 {
            // SAFETY: `a_buf[..n]` is verified ASCII.
            return Some((
                Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(&a_buf[..n]) }),
                true,
                is_valid,
            ));
        }
        if (brand & DOM_BRAND_HTML) != 0 {
            a_buf[..n].make_ascii_lowercase();
            // SAFETY: `a_buf[..n]` is verified ASCII.
            return Some((
                Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(&a_buf[..n]) }),
                false,
                is_valid,
            ));
        }
        if let Some(nid) = nid_opt {
            return if with_dom_tree_fast(scope, |h| h.wrap_meta(nid).is_html_ns).unwrap_or(false) {
                a_buf[..n].make_ascii_lowercase();
                Some((
                    Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(&a_buf[..n]) }),
                    false,
                    is_valid,
                ))
            } else {
                Some((
                    Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(&a_buf[..n]) }),
                    true,
                    is_valid,
                ))
            };
        }
    } else {
        let raw = raw_ref.to_rust_cow_lossy(scope, buf);
        let mut has_upper = false;
        let mut is_valid = !raw.is_empty();
        for &b in raw.as_bytes() {
            if b.is_ascii_uppercase() {
                has_upper = true;
            } else if matches!(
                b,
                b'\t' | b'\n' | 0x0C | b'\r' | b' ' | 0 | b'/' | b'=' | b'>'
            ) {
                is_valid = false;
            }
        }
        if !has_upper {
            return Some((raw, false, is_valid));
        }
        if (brand & DOM_BRAND_HTML) != 0 {
            return Some((Cow::Owned(raw.to_ascii_lowercase()), false, is_valid));
        }
        if (brand & (DOM_BRAND_SVG | DOM_BRAND_MATHML)) != 0 {
            return Some((raw, true, is_valid));
        }
        if let Some(nid) = nid_opt {
            return if with_dom_tree_fast(scope, |h| h.wrap_meta(nid).is_html_ns).unwrap_or(false) {
                Some((Cow::Owned(raw.to_ascii_lowercase()), false, is_valid))
            } else {
                Some((raw, true, is_valid))
            };
        }
    }
    let global = resolve_elem_global_opt(scope, global_opt, this);
    let n_v = call_global(scope, global, "_htmlAttrName", &[this.into(), raw_s.into()])
        .and_then(|v| v.to_string(scope))?;
    let owned = n_v.to_rust_string_lossy(scope);
    let owned_upper = owned.bytes().any(|b| b.is_ascii_uppercase());
    let owned_valid = super::dom_names::is_valid_attribute_name(&owned);
    Some((Cow::Owned(owned), owned_upper, owned_valid))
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
    with_dom_tree_fast(scope, |h| {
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

pub(crate) fn clear_blocked_style_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let (sk, emp) = (v8_str(scope, "style"), v8_str(scope, ""));
    set_element_attr_impl(scope, Some(global), el, sk.into(), emp.into(), false);
}

pub(crate) fn set_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
    val_arg: Local<'_, v8::Value>,
) {
    set_element_attr_impl(scope, Some(global), this, name_arg, val_arg, false);
}

pub(super) fn set_element_attr_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
    val_arg: Local<'_, v8::Value>,
    run_csp_hook: bool,
) {
    let (nid_opt, brand) = nid_and_brand(scope, this);
    let mut name_a = [0u8; 128];
    let mut name_buf = [MaybeUninit::<u8>::uninit(); 128];
    let Some((n_str, has_upper, is_valid)) = normalize_html_attr_name_cow(
        scope,
        global_opt,
        this,
        nid_opt,
        brand,
        name_arg,
        &mut name_a,
        &mut name_buf,
    ) else {
        return;
    };
    let n_s = n_str.as_ref();
    if !is_valid {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            &format!(
                "Failed to execute 'setAttribute' on 'Element': '{n_s}' is not a valid attribute name."
            ),
            "InvalidCharacterError",
        );
        return;
    }
    if !is_special_set_attr_for_brand(n_s, has_upper, brand) || n_s == "class" {
        let Some(nid) = nid_opt else {
            let _ = v8_arg_to_str(scope, val_arg);
            return;
        };
        let w_opt = if let Ok(val_s) = Local::<v8::String>::try_from(val_arg) {
            let s_ref: &v8::String = &val_s;
            let is_onebyte = s_ref.is_onebyte();
            if (!is_onebyte && !s_ref.contains_only_onebyte()) || any_surrogate_attr_ever() {
                sync_raw_attr_surrogate(scope, this, n_s, val_s);
            }
            let len = s_ref.length();
            if len == 0 {
                write_plain_attr_str_with_realm(scope, this, nid, n_s, "", true)
            } else if is_onebyte && len <= 256 {
                let mut small = [0u8; 256];
                s_ref.write_one_byte_v2(scope, 0, &mut small[..len], v8::WriteFlags::empty());
                if small[..len].is_ascii() {
                    // SAFETY: verified ASCII.
                    let vs = unsafe { std::str::from_utf8_unchecked(&small[..len]) };
                    write_plain_attr_str_with_realm(scope, this, nid, n_s, vs, true)
                } else {
                    write_plain_attr_with_realm(scope, this, nid, n_s, val_s, true)
                }
            } else if is_onebyte && len <= 1024 {
                let mut med = [0u8; 1024];
                s_ref.write_one_byte_v2(scope, 0, &mut med[..len], v8::WriteFlags::empty());
                if med[..len].is_ascii() {
                    // SAFETY: verified ASCII.
                    let vs = unsafe { std::str::from_utf8_unchecked(&med[..len]) };
                    write_plain_attr_str_with_realm(scope, this, nid, n_s, vs, true)
                } else {
                    write_plain_attr_with_realm(scope, this, nid, n_s, val_s, true)
                }
            } else {
                write_plain_attr_with_realm(scope, this, nid, n_s, val_s, true)
            }
        } else if let Ok(val_i) = Local::<v8::Int32>::try_from(val_arg) {
            if any_surrogate_attr_ever() {
                clear_raw_attr_surrogate(scope, this, n_s);
            }
            let mut ibuf = [0u8; 16];
            let val_str = fmt_i32_ascii(val_i.value(), &mut ibuf);
            write_plain_attr_str_with_realm(scope, this, nid, n_s, val_str, true)
        } else if val_arg.is_number()
            && let Some(f) = val_arg.number_value(scope)
            && f.is_finite()
            && f.fract() == 0.0
            && f.abs() <= 9_007_199_254_740_991.0
        {
            if any_surrogate_attr_ever() {
                clear_raw_attr_surrogate(scope, this, n_s);
            }
            let mut ibuf = [0u8; 24];
            let val_str = fmt_i64_ascii(f as i64, &mut ibuf);
            write_plain_attr_str_with_realm(scope, this, nid, n_s, val_str, true)
        } else {
            let Some(val_s) = v8_arg_to_str(scope, val_arg) else {
                return;
            };
            if (!val_s.is_onebyte() && !val_s.contains_only_onebyte()) || any_surrogate_attr_ever()
            {
                sync_raw_attr_surrogate(scope, this, n_s, val_s);
            }
            write_plain_attr_with_realm(scope, this, nid, n_s, val_s, true)
        };
        if let Some(w) = w_opt {
            if n_s == "class" {
                if w.has_reactions() || w.conn || w.sh {
                    finish_class_name_write(scope, this, &w);
                }
                return;
            }
            if n_s.starts_with("aria-") {
                super::named_access::on_elem_attr_mutated(scope, this, n_s);
            }
            if w.has_reactions() || w.sh {
                if let Some(ce) = &w.ce
                    && w.nd.is_none()
                    && !w.mo
                    && w.sc.is_empty()
                    && !w.sh
                {
                    let name_h = (!has_upper && ce.local.as_str() == n_s)
                        .then(|| Local::<v8::String>::try_from(name_arg).ok())
                        .flatten();
                    let new_h = ce
                        .new
                        .is_some()
                        .then(|| {
                            Local::<v8::String>::try_from(val_arg)
                                .ok()
                                .filter(|s| s.is_onebyte() || !any_surrogate_attr_ever())
                        })
                        .flatten();
                    super::dom_patches_api::invoke_ce_attr_changed_direct_v8(
                        scope,
                        global_opt.map(|g| Local::new(scope, g)),
                        Local::new(scope, this),
                        Some(nid),
                        &ce.local,
                        ce.old.as_deref(),
                        ce.new.as_deref(),
                        ce.ns.as_deref(),
                        true,
                        name_h.map(|s| Local::new(scope, s)),
                        new_h.map(|s| Local::new(scope, s)),
                    );
                } else {
                    let global = resolve_elem_global_opt(scope, global_opt, this);
                    finish_attr_write_and_sheet(scope, global, this, &w);
                }
            }
        }
        return;
    }

    let csp_state = if run_csp_hook
        && (n_s.eq_ignore_ascii_case("style")
            || (n_s.len() > 2 && n_s.as_bytes()[..2].eq_ignore_ascii_case(b"on")))
        && let Some(hooks) = CSP_SET_ATTR_HOOKS.get()
    {
        let Some(st) = (hooks.before)(scope, this, n_s, val_arg) else {
            return;
        };
        st
    } else {
        None
    };

    let ok = set_element_attr_special_body(scope, global_opt, this, nid_opt, brand, n_s, val_arg);
    if let Some(st) = csp_state
        && let Some(hooks) = CSP_SET_ATTR_HOOKS.get()
    {
        (hooks.finish)(scope, this, st, ok);
    }
}

fn set_element_attr_special_body(
    scope: &mut v8::PinScope<'_, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    brand: i32,
    n_s: &str,
    val_arg: Local<'_, v8::Value>,
) -> bool {
    let global = resolve_elem_global_opt(scope, global_opt, this);
    let needs_tt = (matches!(n_s, "src" | "srcdoc" | "href") || n_s.starts_with("on"))
        && !trusted_types::is_skip_attr_tt_check();
    let Some(val_s) = (if !needs_tt {
        val_arg.to_string(scope)
    } else {
        trusted_types::check_element_attribute_tt(scope, global, this, n_s, None, val_arg)
    }) else {
        return false;
    };
    if !val_s.contains_only_onebyte() || any_surrogate_attr_ever() {
        sync_raw_attr_surrogate(scope, this, n_s, val_s);
    }
    if n_s == "nonce" {
        trusted_types::set_crypto_nonce_slot(scope, this, val_s.into());
    }
    if n_s == "style"
        && !CSP_SET_ATTR_HOOKS
            .get()
            .is_some_and(|h| (h.is_cssom_depth)())
    {
        with_v8_str_fast(scope, val_s, |scope, style_s| {
            let _ = csp_report::check_element_csp(scope, global, "style-attr", "", style_s);
        });
    }
    if n_s == "href"
        && nid_opt
            .and_then(|nid| {
                with_dom_tree_fast(scope, |h| {
                    h.raw_tag_name(nid).eq_ignore_ascii_case("base") && h.is_connected(nid)
                })
            })
            .unwrap_or(false)
    {
        with_v8_str_fast(scope, val_s, |scope, href_s| {
            let _ = csp_report::check_element_csp(scope, global, "base-uri", href_s, "");
        });
    }
    let snap = snapshot_special_attr(scope, global, this, nid_opt, n_s, false);
    let Some(w) =
        nid_opt.and_then(|nid| write_plain_attr_with_realm(scope, this, nid, n_s, val_s, false))
    else {
        return true;
    };
    finish_attr_write_and_sheet(scope, global, this, &w);
    if n_s == "name" || n_s == "id" {
        super::named_access::on_elem_attr_mutated(scope, this, n_s);
    }
    if n_s == "open" || n_s == "name" {
        super::dom_shims_events::on_details_attr_changed(
            scope,
            global,
            this,
            n_s,
            snap.details_had_open,
            true,
        );
    }
    if (n_s == "src" || n_s == "srcdoc")
        && !maybe_trigger_live_frame_src(scope, global, this, n_s == "src", val_s)
        && n_s == "src"
    {
        let tag = prop_str_lossy(scope, this, "tagName");
        if tag.eq_ignore_ascii_case("SCRIPT") {
            maybe_prepare_script_attr(scope, global, this, "http://www.w3.org/1999/xhtml");
        } else {
            let is_va = tag.eq_ignore_ascii_case("VIDEO") || tag.eq_ignore_ascii_case("AUDIO");
            let is_media =
                is_va || tag.eq_ignore_ascii_case("SOURCE") || tag.eq_ignore_ascii_case("TRACK");
            if is_va {
                let _ = crate::webidl::media::media_load::next_media_gen(scope, this);
            }
            let non_empty_val = !val_s.to_rust_string_lossy(scope).trim().is_empty();
            if is_media && non_empty_val {
                crate::webidl::perf::js_nav::schedule_media_src_csp(scope, global, this);
                if is_va {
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
                let is_lazy = crate::webidl::svg::svg_values::el_get_attr(scope, this, "loading")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"));
                let has_src = non_empty_val
                    || crate::webidl::svg::svg_values::el_get_attr(scope, this, "srcset")
                        .is_some_and(|v| !v.trim().is_empty());
                let suppressed =
                    priv_get(scope, this, htmlelem_img_win::PRIV_IMG_SUPPRESS_ATTR_LOAD)
                        .is_some_and(|v| v.boolean_value(scope));
                if is_html && !is_lazy && has_src && !suppressed {
                    htmlelem_img_win::trigger_img_load(scope, global, this);
                }
            } else if tag.eq_ignore_ascii_case("INPUT")
                && non_empty_val
                && normalized_input_type(scope, this).as_deref() == Some("image")
            {
                htmlelem_img_win::trigger_img_load(scope, global, this);
            } else if tag.eq_ignore_ascii_case("EMBED") && is_conn_or_iframe_root(scope, this) {
                super::domhit_subres::maybe_prepare_object_or_embed(scope, global, this.into());
            }
        }
    }
    if n_s == "srcset" {
        let tag = prop_str_lossy(scope, this, "tagName");
        if tag.eq_ignore_ascii_case("IMG") {
            htmlelem_img_win::trigger_img_load(scope, global, this);
        } else if tag.eq_ignore_ascii_case("SOURCE")
            && let Some(parent) = get_prop(scope, this, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            && prop_str_lossy(scope, parent, "tagName").eq_ignore_ascii_case("PICTURE")
            && let Some(ch) = get_prop(scope, parent, "children")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for i in 0..get_prop(scope, ch, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0)
            {
                if let Some(child) = ch
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    && prop_str_lossy(scope, child, "tagName").eq_ignore_ascii_case("IMG")
                {
                    htmlelem_img_win::trigger_img_load(scope, global, child);
                }
            }
        }
    }
    if n_s == "data"
        && is_conn_or_iframe_root(scope, this)
        && prop_str_lossy(scope, this, "tagName").eq_ignore_ascii_case("OBJECT")
    {
        super::domhit_subres::maybe_prepare_object_or_embed(scope, global, this.into());
    }
    if (n_s == "href" || n_s == "xlink:href")
        && nid_opt
            .and_then(|nid| {
                with_dom_tree_fast(scope, |h| {
                    let rv = h.0.read_view();
                    rv.get(diting_dom::NodeId::new(nid as u32))
                        .is_some_and(|n| {
                            matches!(
                                &n.data,
                                diting_dom::NodeData::Element { name, .. }
                                    if name.local.as_str() == "script"
                            )
                        })
                })
            })
            .unwrap_or_else(|| prop_str_lossy(scope, this, "localName") == "script")
    {
        maybe_prepare_script_attr(scope, global, this, "http://www.w3.org/2000/svg");
    }
    post_special_attr_common(scope, global, this, brand, n_s, true, w.conn, snap);
    if n_s == "disabled"
        && let Some(foc) = priv_get(scope, global, b"diting#g:focused").filter(|v| v.is_object())
        && call_global(scope, global, "_isFormControlDisabled", &[foc])
            .is_some_and(|v| v.boolean_value(scope))
    {
        let _ = call_global(scope, global, "_fireBlurFamily", &[foc]);
    }
    true
}

pub(crate) unsafe extern "C" fn cb_el_set_attr(info: *const v8::FunctionCallbackInfo) {
    fast::cb_el_set_attr_fast_entry(info);
}

webidl_cb!(pub(crate) fn cb_el_set_attr_ns(scope, args) -> Option<()> {
    set_element_attr_ns_direct(scope, &args, None, false)?;
});

pub(crate) fn remove_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
) {
    let (nid_opt, brand) = nid_and_brand(scope, this);
    let mut name_a = [0u8; 128];
    let mut name_buf = [MaybeUninit::<u8>::uninit(); 128];
    let Some((n_str, has_upper, _)) = normalize_html_attr_name_cow(
        scope,
        Some(global),
        this,
        nid_opt,
        brand,
        name_arg,
        &mut name_a,
        &mut name_buf,
    ) else {
        return;
    };
    let n_s = n_str.as_ref();
    let is_special_rm =
        is_special_set_attr_checked(n_s, has_upper) || matches!(n_s, "multiple" | "size");
    let special_pre = if is_special_rm {
        let g = resolve_elem_global(scope, global, this);
        let snap = snapshot_special_attr(scope, g, this, nid_opt, n_s, true);
        Some((g, snap))
    } else {
        None
    };
    clear_raw_attr_surrogate(scope, this, n_s);
    let removed_row = if has_creation_realms(scope) {
        nid_opt
            .and_then(|nid| with_dom_tree_fast(scope, |h| h.attribute_by_qname(nid, n_s)).flatten())
    } else {
        None
    };
    let Some(w) = nid_opt.and_then(|nid| {
        with_dom_core_tree_host_fast(scope, |c, dom, h| {
            c.remove_attribute(dom, h, nid, n_s, false, "")
        })
    }) else {
        return;
    };
    if let (Some(nid), Some(row)) = (nid_opt, removed_row) {
        remove_attr_creation_realm(scope, nid, row.ns.as_deref().unwrap_or(""), &row.local);
    }
    let Some((global, snap)) = special_pre else {
        if n_s.starts_with("aria-") {
            super::named_access::on_elem_attr_mutated(scope, this, n_s);
        }
        if w.has_reactions() {
            let g = resolve_elem_global(scope, global, this);
            handle_dom_attr_write(scope, g, this, &w, true);
        }
        return;
    };
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, true);
    }
    super::named_access::on_elem_attr_mutated(scope, this, n_s);
    if n_s == "open" {
        crate::webidl::html::html_dialog::on_dialog_open_attr_removed(scope, global, this);
        super::dom_shims_events::on_details_attr_changed(
            scope,
            global,
            this,
            "open",
            snap.details_had_open,
            false,
        );
    }
    post_special_attr_common(scope, global, this, 0, n_s, false, w.conn, snap);
    if n_s == "nonce" {
        trusted_types::set_crypto_nonce_slot(scope, this, v8::String::empty(scope).into());
    }
}

webidl_cb!(pub(crate) fn cb_el_rm_attr(scope, global, args) {
    remove_element_attr_native(scope, global, args.this(), args.get(0));
});

pub(crate) fn remove_element_attr_ns_vals(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    ns_arg: Local<'_, v8::Value>,
    name_arg: Local<'_, v8::Value>,
) -> Option<()> {
    let ns_rust = if ns_arg.is_null_or_undefined() {
        String::new()
    } else {
        ns_arg.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let n_rust = name_arg.to_string(scope)?.to_rust_string_lossy(scope);
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let ln = n_rust.to_ascii_lowercase();
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let is_null_ns = ns_rust.is_empty();
    let had_on_attr = ns_arg.is_null_or_undefined()
        && ln.starts_with("on")
        && nid_opt
            .and_then(|nid| with_dom_tree_fast(scope, |h| h.get_attribute(nid, &n_rust).is_some()))
            .unwrap_or(false);
    if is_null_ns {
        clear_raw_attr_surrogate(scope, this, &n_rust);
        if ln != n_rust {
            clear_raw_attr_surrogate(scope, this, &ln);
        }
    }
    let w = nid_opt.and_then(|nid| {
        with_dom_core_tree_host_fast(scope, |c, dom, h| {
            c.remove_attribute(dom, h, nid, &n_rust, true, &ns_rust)
        })
    })?;
    if has_creation_realms(scope)
        && let Some(nid) = nid_opt
    {
        remove_attr_creation_realm(scope, nid, &ns_rust, &n_rust);
    }
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    if is_null_ns && ln.starts_with("on") {
        super::domcore_elem_query::invalidate_inline_handler(scope, global, this, &ln, had_on_attr);
    }
    if is_null_ns && (ln == "class" || ln == "style") && w.conn {
        schedule_anim_checks(scope, global, this);
    }
    Some(())
}

webidl_cb!(pub(crate) fn cb_el_rm_attr_ns(scope, args) -> Option<()> {
    remove_element_attr_ns_vals(scope, args.this(), args.get(0), args.get(1))?;
});

webidl_cb!(pub(crate) fn cb_el_get_attr_names(scope, args, mut rv) {
    let Some(nid_i) = nid_i32(scope, args.this()) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let names = with_dom_tree_fast(scope, |h| h.attribute_names(nid_i)).unwrap_or_default();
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
    if !check_min_args(scope, args.length(), 1, "Element", "hasAttribute") {
        return;
    }
    let this = args.this();
    let Some(n_js) = v8_arg_to_str(scope, args.get(0)) else {
        return;
    };
    if let (Some(nid), brand) = nid_and_brand(scope, this)
        && let Some(has) = with_v8_str_fast(scope, n_js, |scope, n_rust| {
            let has_upper = n_rust.bytes().any(|b| b.is_ascii_uppercase());
            with_dom_tree_fast(scope, |h| {
                if has_upper && attr_lookup_is_html(h, nid, brand, true) {
                    h.has_attribute(nid, &n_rust.to_ascii_lowercase())
                } else {
                    h.has_attribute(nid, n_rust)
                }
            })
        })
    {
        rv.set_bool(has);
        return;
    }
    if let Some(v) = call_method(scope, this, "getAttribute", &[n_js.into()]) {
        rv.set_bool(!v.is_null());
    }
});

webidl_cb!(pub(crate) fn cb_el_has_attrs(scope, args, mut rv) {
    if let Some(nid) = nid_i32(scope, args.this()).filter(|&n| n >= 0) {
        let non_empty = with_dom_tree_fast(scope, |h| h.attribute_count(nid) > 0).unwrap_or(false);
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
    svg_dmth(scope, ep, "getAttribute", 1, cb_el_get_attr, None);
    for (name, len, cb, fast_cf) in [
        (
            "setAttribute",
            2,
            cb_el_set_attr as crate::webidl::finalize::finalize_window::RawCb,
            &FAST_EL_SET_ATTR,
        ),
        (
            "setAttributeNS",
            3,
            cb_el_set_attr_ns as crate::webidl::finalize::finalize_window::RawCb,
            &super::domcore_elem_fast_api::FAST_EL_SET_ATTR_NS,
        ),
        (
            "removeAttributeNS",
            2,
            cb_el_rm_attr_ns as crate::webidl::finalize::finalize_window::RawCb,
            &super::domcore_elem_fast_api::FAST_EL_RM_ATTR_NS,
        ),
    ] {
        if let Some(f) = make_native_fn_fast(scope, cb, fast_cf.as_slice(), name, len, None) {
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k: Local<v8::Name> = v8_str(scope, name).into();
            let _ = ep.define_property(scope, k, &desc);
        }
    }
    for (name, len, cb) in [
        (
            "removeAttribute",
            1,
            cb_el_rm_attr as crate::webidl::finalize::finalize_window::RawCb,
        ),
        ("getAttributeNames", 0, cb_el_get_attr_names),
        ("hasAttribute", 1, cb_el_has_attr),
        ("hasAttributes", 0, cb_el_has_attrs),
        ("toggleAttribute", 1, cb_el_toggle_attr),
    ] {
        svg_dmth(scope, ep, name, len, cb, None);
    }
}
