//! Native `Element` attribute operations (`getAttribute`,
//! `setAttribute`, `setAttributeNS`, `removeAttribute`, `removeAttributeNS`,
//! `getAttributeNames`, `hasAttribute`, `hasAttributes`, `toggleAttribute`),
//! split out of `domcore_elem_d2.rs`.

use crate::webidl::core::v8_util::{priv_call, priv_get, priv_get_obj, priv_set, webidl_cb};
use std::borrow::Cow;
use std::mem::MaybeUninit;

use v8::Local;

use super::domcore_elem_ext::popover_type_maybe_changed;
use super::domcore_node::{nid_i32, nid_val, v8_text_str};
use crate::dom_direct::with_dom_tree_ref;
use crate::dom_wrapper::{
    DOM_BRAND_HTML, dom_node_nid_and_brand, has_creation_realms, has_surrogate_attrs,
    record_attr_creation_realm, remove_attr_creation_realm, v8_str_ascii_fast,
};
use crate::layout_host::DomAttrWrite;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_ladders::check_min_args;
use crate::webidl::finalize::finalize_window::{
    SyncCFunction, SyncCFunctionInfo, make_native_fn_fast,
};
use crate::webidl::html::{forms_act, html_controls_sel, html_selectedcontent, htmlelem_img_win};
use crate::webidl::security::{csp_report, trusted_types};
use crate::webidl::svg::svg_values::svg_dmth;
use std::sync::OnceLock;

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
        let map = match priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS) {
            Some(m) => m,
            None => {
                let m = v8::Object::new(scope);
                priv_set(scope, el, PRIV_RAW_SURROGATE_ATTRS, m.into());
                m
            }
        };
        crate::dom_wrapper::mark_surrogate_attrs_present(scope);
        let k = v8_str(scope, attr_lower);
        let _ = map.set(scope, k.into(), val_s.into());
    } else if has_surrogate_attrs(scope)
        && let Some(map) = priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS)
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
    if has_surrogate_attrs(scope)
        && let Some(map) = priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS)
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
    if !has_surrogate_attrs(scope) {
        return None;
    }
    let map = priv_get_obj(scope, el, PRIV_RAW_SURROGATE_ATTRS)?;
    let k = v8_str(scope, attr_lower);
    map.get(scope, k.into()).filter(|v| v.is_string())
}

#[inline]
fn nid_and_html_brand(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> (Option<i32>, bool) {
    match dom_node_nid_and_brand(scope, this) {
        Some((n, b)) => ((n >= 0).then_some(n), (b & DOM_BRAND_HTML) != 0),
        None => (nid_i32(scope, this).filter(|&n| n >= 0), false),
    }
}

#[inline]
fn write_plain_attr_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: i32,
    n_s: &str,
    val_s: Local<'_, v8::String>,
) -> Option<DomAttrWrite> {
    let mut ascii_buf = [0u8; 2048];
    let mut val_buf = [MaybeUninit::<u8>::uninit(); 256];
    let val_cow = if let Some(a) = v8_str_ascii_fast(scope, val_s, &mut ascii_buf) {
        Cow::Borrowed(a)
    } else {
        val_s.to_rust_cow_lossy(scope, &mut val_buf)
    };
    let check_realm = has_creation_realms(scope);
    let (existed, w) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
        let existed = check_realm
            && dom
                .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                    n.get_attribute(n_s).is_some()
                })
                .unwrap_or(false);
        (existed, c.set_attribute(dom, h, nid, n_s, &val_cow, ""))
    })?;
    if check_realm && !existed {
        let rid = elem_doc_realm_id_fast(scope, this, nid);
        record_attr_creation_realm(scope, nid, "", n_s, rid);
    }
    Some(w)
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
    let (Some(nid), is_html_brand) = nid_and_html_brand(scope, this) else {
        return Some(v8::null(scope).into());
    };
    let Some((val_opt, is_nonce, host_conn, is_html_lookup)) = with_dom_tree_ref(scope, |h| {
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
    }) else {
        return Some(v8::null(scope).into());
    };
    let Some(val_s) = val_opt else {
        return Some(v8::null(scope).into());
    };
    if has_surrogate_attrs(scope) {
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
        fn opt_v<'s>(s: &mut v8::PinScope<'s, '_>, o: Option<&str>) -> Local<'s, v8::Value> {
            o.map(|x| v8_str(s, x).into())
                .unwrap_or_else(|| v8::null(s).into())
        }
        let a1: Local<v8::Value> = v8_str(scope, &ce.local).into();
        let a2 = opt_v(scope, ce.old.as_deref());
        let a3 = opt_v(scope, ce.new.as_deref());
        let a4 = opt_v(scope, ce.ns.as_deref());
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

#[inline]
fn schedule_anim_checks(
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
fn prop_str_lossy(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, k: &str) -> String {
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
fn copy_bytes_off_heap<'a>(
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
fn finish_attr_write_and_sheet(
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
fn maybe_prepare_script_attr(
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
    let old_input_type = (n_s == "type")
        .then(|| normalized_input_type(scope, this))
        .flatten();
    let popover_prev = (n_s == "popover")
        .then(|| get_prop(scope, this, "popover"))
        .flatten();
    let details_had_open = n_s == "open"
        && nid_opt
            .and_then(|nid| with_dom_tree_ref(scope, |h| h.has_attribute_ns(nid, "", "open")))
            .unwrap_or(false);
    let had_on_attr = if check_had_on {
        n_s.starts_with("on")
            && nid_opt
                .and_then(|nid| with_dom_tree_ref(scope, |h| h.get_attribute(nid, n_s).is_some()))
                .unwrap_or(false)
    } else {
        true
    };
    let sc_prev_opt =
        html_selectedcontent::snapshot_select_opt_before_attr(scope, global, this, n_s);
    SpecialAttrSnap {
        old_input_type,
        popover_prev,
        details_had_open,
        had_on_attr,
        sc_prev_opt,
    }
}

#[inline]
fn post_special_attr_common(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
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
    if n_s == "selected" {
        html_controls_sel::sync_option_selected_attr(scope, global, this, is_set);
    } else if !is_set && n_s == "multiple" {
        html_controls_sel::sync_select_multiple_removed(scope, global, this);
    } else if n_s == "size" || n_s == "disabled" {
        html_selectedcontent::on_select_related_attr_mutated(
            scope,
            global,
            this,
            n_s,
            snap.sc_prev_opt,
        );
    }
    if matches!(n_s, "type" | "name" | "form") {
        forms_act::enforce_radio_group_exclusivity(scope, this);
    } else if n_s == "id" {
        forms_act::enforce_radio_group_for_form_id_change(scope, this);
    }
    if let Some(old_t) = snap.old_input_type
        && let Some(new_t) = normalized_input_type(scope, this)
    {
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
    if is_face_sync_attr(n_s) {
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
        Some(b'o' | b'O') => {
            n_str == "open"
                || (n_str.len() >= 2 && n_str.as_bytes()[..2].eq_ignore_ascii_case(b"on"))
        }
        Some(b'p') => n_str == "popover",
        Some(b's' | b'S') => {
            matches!(n_str, "style" | "src" | "srcdoc" | "selected" | "srcset")
                || n_str.eq_ignore_ascii_case("style")
        }
        Some(b't') => n_str == "type",
        Some(b'x') => n_str == "xlink:href",
        _ => false,
    }
}

#[inline]
fn elem_doc_realm_id_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: i32,
) -> u32 {
    if !has_creation_realms(scope) {
        return 0;
    }
    let root_info = with_dom_tree_ref(scope, |dom| {
        if dom.is_connected(nid) {
            return Some(0i32);
        }
        let mut cur = nid;
        for _ in 0..512 {
            let p = dom.parent_node(cur);
            if p < 0 {
                break;
            }
            cur = p;
        }
        (cur != nid).then_some(cur)
    })
    .flatten();
    if root_info == Some(0) {
        return 0;
    }
    if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, el.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return crate::webidl::iframe::iframe_proto::doc_realm_id(scope, od);
    }
    if let Some(root_nid) = root_info
        && let Some(rid) = crate::dom_wrapper::cached_iframe_root_realm(scope, root_nid)
    {
        return rid;
    }
    crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, el)
}

#[inline]
fn maybe_trigger_live_frame_src(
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
        if with_dom_tree_ref(scope, |h| h.wrap_meta(nid).is_html_ns).unwrap_or(false) {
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
    with_dom_tree_ref(scope, |h| {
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

fn set_element_attr_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
    val_arg: Local<'_, v8::Value>,
    run_csp_hook: bool,
) {
    let (nid_opt, is_html_brand) = nid_and_html_brand(scope, this);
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
        if let Some(w) = write_plain_attr_with_realm(scope, this, nid, n_s, val_s) {
            if n_s.starts_with("aria-") {
                super::named_access::on_elem_attr_mutated(scope, this, n_s);
            }
            if !w.has_reactions() && !w.sh {
                return;
            }
            let global = resolve_elem_global_opt(scope, global_opt, this);
            finish_attr_write_and_sheet(scope, global, this, &w);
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

    let ok = set_element_attr_special_body(scope, global_opt, this, nid_opt, n_s, val_arg);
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
    n_s: &str,
    val_arg: Local<'_, v8::Value>,
) -> bool {
    let global = resolve_elem_global_opt(scope, global_opt, this);
    let needs_tt = !trusted_types::is_skip_attr_tt_check()
        && (matches!(n_s, "src" | "srcdoc" | "href") || n_s.starts_with("on"));
    let Some(val_s) = (if !needs_tt {
        val_arg.to_string(scope)
    } else {
        trusted_types::check_element_attribute_tt(scope, global, this, n_s, None, val_arg)
    }) else {
        return false;
    };
    sync_raw_attr_surrogate(scope, this, n_s, val_s);
    if n_s == "nonce" {
        trusted_types::set_crypto_nonce_slot(scope, this, val_s.into());
    }
    if n_s == "style"
        && !CSP_SET_ATTR_HOOKS
            .get()
            .is_some_and(|h| (h.is_cssom_depth)())
    {
        let mut s_buf = [MaybeUninit::<u8>::uninit(); 256];
        let style_s = val_s.to_rust_cow_lossy(scope, &mut s_buf);
        let _ = csp_report::check_element_csp(scope, global, "style-attr", "", &style_s);
    }
    if n_s == "href"
        && nid_opt
            .and_then(|nid| {
                with_dom_tree_ref(scope, |h| {
                    h.raw_tag_name(nid).eq_ignore_ascii_case("base") && h.is_connected(nid)
                })
            })
            .unwrap_or(false)
    {
        let mut h_buf = [MaybeUninit::<u8>::uninit(); 256];
        let href_s = val_s.to_rust_cow_lossy(scope, &mut h_buf);
        let _ = csp_report::check_element_csp(scope, global, "base-uri", &href_s, "");
    }
    let snap = snapshot_special_attr(scope, global, this, nid_opt, n_s, false);
    let Some(w) = nid_opt.and_then(|nid| write_plain_attr_with_realm(scope, this, nid, n_s, val_s))
    else {
        return true;
    };
    finish_attr_write_and_sheet(scope, global, this, &w);
    super::named_access::on_elem_attr_mutated(scope, this, n_s);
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
            if is_media && !val_s.to_rust_string_lossy(scope).trim().is_empty() {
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
                let has_src_or_srcset = !val_s.to_rust_string_lossy(scope).trim().is_empty()
                    || crate::webidl::svg::svg_values::el_get_attr(scope, this, "srcset")
                        .is_some_and(|v| !v.trim().is_empty());
                let suppressed =
                    priv_get(scope, this, htmlelem_img_win::PRIV_IMG_SUPPRESS_ATTR_LOAD)
                        .is_some_and(|v| v.boolean_value(scope));
                if is_html && !is_lazy && has_src_or_srcset && !suppressed {
                    htmlelem_img_win::trigger_img_load(scope, global, this);
                }
            } else if tag.eq_ignore_ascii_case("INPUT")
                && !val_s.to_rust_string_lossy(scope).trim().is_empty()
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
            let len = get_prop(scope, ch, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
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
        && prop_str_lossy(scope, this, "localName") == "script"
    {
        maybe_prepare_script_attr(scope, global, this, "http://www.w3.org/2000/svg");
    }
    post_special_attr_common(scope, global, this, n_s, true, w.conn, snap);
    if n_s == "disabled"
        && let Some(foc) = priv_get(scope, global, b"diting#g:focused").filter(|v| v.is_object())
        && call_global(scope, global, "_isFormControlDisabled", &[foc])
            .is_some_and(|v| v.boolean_value(scope))
    {
        let _ = call_global(scope, global, "_fireBlurFamily", &[foc]);
    }
    true
}

#[inline(never)]
fn finish_fast_set_attr_cold(
    recv: Local<v8::Object>,
    nid: i32,
    bytes: &[u8],
    existed: bool,
    w: &DomAttrWrite,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_bytes_off_heap(bytes, &mut stack, &mut heap);
    // SAFETY: `opts` originates from this active Fast API callback.
    v8::callback_scope!(unsafe scope, opts);
    if !existed && let Ok(n_s) = std::str::from_utf8(stable) {
        let rid = elem_doc_realm_id_fast(scope, recv, nid);
        record_attr_creation_realm(scope, nid, "", n_s, rid);
    }
    if w.has_reactions() || w.sh {
        let global = resolve_elem_global_opt(scope, None, recv);
        finish_attr_write_and_sheet(scope, global, recv, w);
    }
}

#[inline(never)]
fn fast_el_set_attr_slow(
    recv: Local<v8::Object>,
    bytes: &[u8],
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_bytes_off_heap(bytes, &mut stack, &mut heap);
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    let Some(name_s) = v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
    else {
        return;
    };
    set_element_attr_impl(scope, None, recv, name_s.into(), val, true);
}

#[inline]
fn try_fast_set_attr_exec(
    isolate: &v8::Isolate,
    nid: i32,
    n_s: &str,
    val_s: Local<v8::String>,
) -> Option<(bool, DomAttrWrite)> {
    let mut stack_buf = [0u8; 2048];
    let mut heap_buf: Vec<u8> = Vec::new();
    let val_str = if !val_s.is_onebyte() {
        return None;
    } else if val_s.length() <= stack_buf.len() {
        v8_str_ascii_fast(isolate, val_s, &mut stack_buf)?
    } else {
        heap_buf.resize(val_s.length(), 0);
        v8_str_ascii_fast(isolate, val_s, &mut heap_buf)?
    };
    let has_surr_or_cr = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(isolate) {
        let w = fp.wrappers.get();
        w.is_null() || unsafe { &*w }.borrow().has_surrogate_or_creation_realm(nid)
    } else {
        let addr = diting_runtime::isolate_identity(isolate);
        crate::dom_wrapper::has_surrogate_attrs_by_addr(addr)
            || crate::dom_wrapper::needs_attr_realm_slow_path_by_addr(addr, nid)
    };
    if has_surr_or_cr
        && crate::dom_wrapper::has_surrogate_attrs_by_addr(diting_runtime::isolate_identity(
            isolate,
        ))
    {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_core_tree(isolate, |c, dom, h| {
        let existed = !has_surr_or_cr
            || dom
                .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                    n.get_attribute(n_s).is_some()
                })
                .unwrap_or(false);
        (
            existed,
            c.set_attribute(dom, Some(h), nid, n_s, val_str, ""),
        )
    })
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
            && !n_s.starts_with("aria-")
            && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv)
            && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && let Ok(val_s) = Local::<v8::String>::try_from(val)
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some((existed, w)) = try_fast_set_attr_exec(isolate, nid, n_s, val_s) {
                if !existed || w.has_reactions() || w.sh {
                    finish_fast_set_attr_cold(recv, nid, bytes, existed, &w, opts);
                }
                return;
            }
        }
        fast_el_set_attr_slow(recv, bytes, val, opts);
    });
}

static FAST_EL_SET_ATTR_INFO: SyncCFunctionInfo = {
    use v8::fast_api::{CFunctionInfo, Int64Representation, Type};
    SyncCFunctionInfo(CFunctionInfo::new(
        Type::Void.as_info(),
        &[
            Type::V8Value.as_info(),
            Type::SeqOneByteString.as_info(),
            Type::V8Value.as_info(),
            Type::CallbackOptions.as_info(),
        ],
        Int64Representation::Number,
    ))
};

pub(crate) static FAST_EL_SET_ATTR: SyncCFunction = SyncCFunction::new(
    fast_el_set_attr as *const std::ffi::c_void,
    &FAST_EL_SET_ATTR_INFO,
);

webidl_cb!(pub(crate) fn cb_el_set_attr(scope, args) {
    if !check_min_args(scope, args.length(), 2, "Element", "setAttribute") {
        return;
    }
    set_element_attr_impl(scope, None, args.this(), args.get(0), args.get(1), true);
});

webidl_cb!(pub(crate) fn cb_el_set_attr_ns(scope, args) -> Option<()> {
    if !check_min_args(scope, args.length(), 3, "Element", "setAttributeNS") {
        return None;
    }
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let s = ns_arg.to_string(scope)?;
        let rs = s.to_rust_string_lossy(scope);
        (!rs.is_empty()).then_some(rs)
    };
    let n_s = args.get(1).to_string(scope)?;
    let mut qn_buf = [MaybeUninit::<u8>::uninit(); 128];
    let qn_rust = n_s.to_rust_cow_lossy(scope, &mut qn_buf);
    let (norm_ns, _, local_name) =
        super::dom_names::validate_and_extract_attr(scope, ns_opt, &qn_rust)?;
    let local_lower: Cow<'_, str> = if local_name.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(local_name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(local_name.as_str())
    };
    let needs_tt = !trusted_types::is_skip_attr_tt_check()
        && (matches!(local_lower.as_ref(), "src" | "srcdoc" | "href")
            || local_lower.starts_with("on"));
    let v_arg = args.get(2);
    let v_s = if !needs_tt {
        match Local::<v8::String>::try_from(v_arg) {
            Ok(s) => s,
            Err(_) => v_arg.to_string(scope)?,
        }
    } else {
        let global = scope.get_current_context().global(scope);
        trusted_types::check_element_attribute_tt(
            scope, global, this, &local_lower, norm_ns.as_deref(), v_arg,
        )?
    };
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    if norm_ns.is_none() {
        sync_raw_attr_surrogate(scope, this, &qn_rust, v_s);
        if local_lower.as_ref() != qn_rust.as_ref() {
            clear_raw_attr_surrogate(scope, this, &local_lower);
        }
    }
    let check_realm = has_creation_realms(scope);
    let (existed, w) = nid_opt.and_then(|nid| {
        let mut ascii_buf = [0u8; 2048];
        let mut v_buf = [MaybeUninit::<u8>::uninit(); 256];
        let v_rust = if let Some(a) = v8_str_ascii_fast(scope, v_s, &mut ascii_buf) {
            Cow::Borrowed(a)
        } else {
            v_s.to_rust_cow_lossy(scope, &mut v_buf)
        };
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            let existed = check_realm
                && dom
                    .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                        n.get_attribute_ns(ns_str, &local_name).is_some()
                    })
                    .unwrap_or(false);
            (existed, c.set_attribute_ns_strict(dom, h, nid, &qn_rust, &v_rust, ns_str, false))
        })
    })?;
    if check_realm && !existed && let Some(nid) = nid_opt {
        let rid = elem_doc_realm_id_fast(scope, this, nid);
        record_attr_creation_realm(scope, nid, ns_str, &local_name, rid);
    }
    let is_null_ns = norm_ns.is_none();
    let is_on_ci =
        is_null_ns && qn_rust.len() >= 2 && qn_rust.as_bytes()[..2].eq_ignore_ascii_case(b"on");
    let is_cls_sty = is_null_ns
        && (qn_rust.eq_ignore_ascii_case("class") || qn_rust.eq_ignore_ascii_case("style"));
    let is_src_doc = is_null_ns && matches!(local_lower.as_ref(), "src" | "srcdoc");
    let is_script_attr = (local_lower.as_ref() == "href"
        && (is_null_ns || norm_ns.as_deref() == Some("http://www.w3.org/1999/xlink")))
        || (local_lower.as_ref() == "src" && is_null_ns);
    if !w.has_reactions() && !is_on_ci && !(is_cls_sty && w.conn) && !is_src_doc && !is_script_attr {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    if is_on_ci {
        let ln = qn_rust.to_ascii_lowercase();
        super::domcore_elem_query::invalidate_inline_handler(scope, global, this, &ln, true);
    }
    if is_cls_sty && w.conn {
        schedule_anim_checks(scope, global, this);
    }
    if is_src_doc {
        let _ = maybe_trigger_live_frame_src(scope, global, this, local_lower.as_ref() == "src", v_s);
    }
    if is_script_attr && prop_str_lossy(scope, this, "localName") == "script" {
        let want_ns = if local_lower.as_ref() == "src" {
            "http://www.w3.org/1999/xhtml"
        } else {
            "http://www.w3.org/2000/svg"
        };
        maybe_prepare_script_attr(scope, global, this, want_ns);
    }
});

pub(crate) fn remove_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
) {
    let (nid_opt, is_html_brand) = nid_and_html_brand(scope, this);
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
    let is_special_rm = is_special_set_attr(n_s) || matches!(n_s, "multiple" | "size");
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
            .and_then(|nid| with_dom_tree_ref(scope, |h| h.attribute_by_qname(nid, n_s)).flatten())
    } else {
        None
    };
    let Some(w) = nid_opt.and_then(|nid| {
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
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
    post_special_attr_common(scope, global, this, n_s, false, w.conn, snap);
    if n_s == "nonce" {
        trusted_types::set_crypto_nonce_slot(scope, this, v8::String::empty(scope).into());
    }
}

webidl_cb!(pub(crate) fn cb_el_rm_attr(scope, global, args) {
    remove_element_attr_native(scope, global, args.this(), args.get(0));
});

webidl_cb!(pub(crate) fn cb_el_rm_attr_ns(scope, args) -> Option<()> {
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_rust = if ns_arg.is_null_or_undefined() {
        String::new()
    } else {
        ns_arg.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let n_rust = args.get(1).to_string(scope)?.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let ln = n_rust.to_ascii_lowercase();
    let nid_opt = nid_i32(scope, this).filter(|&n| n >= 0);
    let is_null_ns = ns_rust.is_empty();
    let had_on_attr = ns_arg.is_null_or_undefined()
        && ln.starts_with("on")
        && nid_opt
            .and_then(|nid| with_dom_tree_ref(scope, |h| h.get_attribute(nid, &n_rust).is_some()))
            .unwrap_or(false);
    if is_null_ns {
        clear_raw_attr_surrogate(scope, this, &n_rust);
        if ln != n_rust {
            clear_raw_attr_surrogate(scope, this, &ln);
        }
    }
    let w = nid_opt.and_then(|nid| {
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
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
});

webidl_cb!(pub(crate) fn cb_el_get_attr_names(scope, args, mut rv) {
    let Some(nid_i) = nid_i32(scope, args.this()) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let names = with_dom_tree_ref(scope, |h| h.attribute_names(nid_i)).unwrap_or_default();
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
    let Some(n_js) = args.get(0).to_string(scope) else {
        return;
    };
    let mut n_buf = [MaybeUninit::<u8>::uninit(); 128];
    let n_rust = n_js.to_rust_cow_lossy(scope, &mut n_buf);
    if let (Some(nid), is_html_brand) = nid_and_html_brand(scope, this)
        && let Some(has) = with_dom_tree_ref(scope, |h| {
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
        let non_empty = with_dom_tree_ref(scope, |h| h.attribute_count(nid) > 0).unwrap_or(false);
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
    if let Some(f) = make_native_fn_fast(
        scope,
        cb_el_set_attr,
        FAST_EL_SET_ATTR.as_slice(),
        "setAttribute",
        2,
        None,
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<v8::Name> = v8_str(scope, "setAttribute").into();
        let _ = ep.define_property(scope, k, &desc);
    }
    svg_dmth(scope, ep, "setAttributeNS", 3, cb_el_set_attr_ns, None);
    svg_dmth(scope, ep, "removeAttribute", 1, cb_el_rm_attr, None);
    svg_dmth(scope, ep, "removeAttributeNS", 2, cb_el_rm_attr_ns, None);
    let get_names = cb_el_get_attr_names;
    svg_dmth(scope, ep, "getAttributeNames", 0, get_names, None);
    svg_dmth(scope, ep, "hasAttribute", 1, cb_el_has_attr, None);
    svg_dmth(scope, ep, "hasAttributes", 0, cb_el_has_attrs, None);
    svg_dmth(scope, ep, "toggleAttribute", 1, cb_el_toggle_attr, None);
}
