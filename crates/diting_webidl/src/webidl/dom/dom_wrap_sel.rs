//! DOM wrapper birth/identity machinery and input text-selection / date sanitization.
//!
//! Replaces:
//! - `domwrap.js`
//! - `input_selection.js`

use crate::webidl::core::v8_helpers::{def_hidden_fn, rv_str};
use crate::webidl::core::v8_util::{priv_delete, priv_get, priv_get_arr, priv_get_fn, priv_set};
use v8::{self, Local};

use super::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{alloc_patch_slot, define_accessor};

pub(crate) const PRIV_SEL_START: &[u8] = b"diting#ns_sel_start";
pub(crate) const PRIV_SEL_END: &[u8] = b"diting#ns_sel_end";
pub(crate) const PRIV_SEL_DIR: &[u8] = b"diting#ns_sel_dir";
pub(crate) const PRIV_DATE_DRAFT: &[u8] = b"diting#ns_date_draft";

#[inline]
pub(crate) fn sel_start_get(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<u32> {
    priv_get(scope, el, PRIV_SEL_START)
        .filter(|v| !v.is_null())
        .and_then(|v| v.uint32_value(scope))
}

#[inline]
pub(crate) fn sel_start_set(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, val: u32) {
    let vv = v8::Integer::new_from_unsigned(scope, val);
    priv_set(scope, el, PRIV_SEL_START, vv.into());
}

#[inline]
pub(crate) fn sel_end_get(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<u32> {
    priv_get(scope, el, PRIV_SEL_END)
        .filter(|v| !v.is_null())
        .and_then(|v| v.uint32_value(scope))
}

#[inline]
pub(crate) fn sel_end_set(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, val: u32) {
    let vv = v8::Integer::new_from_unsigned(scope, val);
    priv_set(scope, el, PRIV_SEL_END, vv.into());
}

#[inline]
pub(crate) fn sel_dir_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    priv_get(scope, el, PRIV_SEL_DIR).filter(|v| !v.is_null())
}

#[inline]
pub(crate) fn sel_dir_set(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, dir: &str) {
    let ds = v8_str(scope, dir);
    priv_set(scope, el, PRIV_SEL_DIR, ds.into());
}

#[inline]
pub(crate) fn date_draft_set(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    priv_set(scope, el, PRIV_DATE_DRAFT, val);
}

#[inline]
pub(crate) fn date_draft_delete(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    priv_delete(scope, el, PRIV_DATE_DRAFT);
}

pub(crate) fn mk_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    make_native_fn(scope, cb, name, len, Some(data)).unwrap()
}

pub(crate) fn mk_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    make_ctor(scope, cb, name, len, Some(data)).unwrap()
}

pub(crate) fn def_acc_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    getter: RawCb,
    setter: Option<RawCb>,
    data: Option<Local<'s, v8::Value>>,
) {
    let gn = format!("get {name}");
    let g = make_native_fn(scope, getter, &gn, 0, data);
    let s = setter.and_then(|cb| {
        let sn = format!("set {name}");
        make_native_fn(scope, cb, &sn, 1, data)
    });
    let k: Local<v8::Name> = v8_str(scope, name).into();
    define_accessor(scope, proto, k, g, s);
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_node_id, cb_doc_get, cb_doc_set,
    cb_ns_mirror_selection, cb_ns_is_text_entry, cb_ns_sanitize_date_value,
);

// ============================================================================
// 1. domwrap.js
// ============================================================================

use crate::dom_wrapper::{
    DOM_BRAND_CDATA, DOM_BRAND_COMMENT, DOM_BRAND_DOCTYPE, DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT,
    DOM_BRAND_FRAGMENT, DOM_BRAND_HTML, DOM_BRAND_MATHML, DOM_BRAND_PI, DOM_BRAND_SHADOW_ROOT,
    DOM_BRAND_SVG, DOM_BRAND_TEXT, HTML_TAG_FORM, HTML_TAG_SELECT, alloc_dom_node_from_ctor,
    alloc_dom_node_from_template, build_dom_obj_template, cached_html_tag_template,
    dom_brand_with_tag, dom_node_nid_val, known_html_tag_id, reset_cached_main_doc_info,
    store_html_tag_template, wrapper_birth, wrapper_get_fast,
};
use crate::layout_host::DomWrapMeta;
use crate::webidl::core::v8_util::{istr, read_slot_obj, webidl_cb};

#[inline]
fn istr_or_v8<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if s.is_ascii() {
        istr(scope, s.as_bytes())
    } else {
        v8_str(scope, s)
    }
}

#[inline]
fn get_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    bytes: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, bytes);
    obj.get(scope, k.into())
}

#[inline]
fn wrap_state_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::wrapState");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn cached_doc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::cachedDoc");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(crate) fn cached_main_document<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let pk = cached_doc_priv_key(scope);
    global
        .get_private(scope, pk)
        .filter(|v| v.is_object() && !v.is_null())
}

#[inline]
pub(crate) fn is_main_document_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    let doc = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, doc).unwrap_or(doc);
    if let Some(cached) = cached_main_document(scope, global)
        && cached.strict_equals(doc.into())
    {
        return true;
    }
    get_key(scope, global, b"document").is_some_and(|d| d.strict_equals(doc.into()))
}

#[inline]
fn alloc_leaf_dom_packed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cache_slot: usize,
    leaf_idx: u32,
    ctor_name: &str,
    nid: i32,
    brand: i32,
) -> Option<Local<'s, v8::Object>> {
    if let Some(tmpl) = crate::dom_wrapper::cached_leaf_dom_template(scope, cache_slot)
        && let Some(obj) = alloc_dom_node_from_template(scope, tmpl, nid, brand)
    {
        return Some(obj);
    }
    let ctor = intrinsic_dom_ctor(scope, global, leaf_idx, ctor_name)?;
    let ctor_obj: Local<v8::Object> = ctor.into();
    if let Some(proto) =
        get_key(scope, ctor_obj, b"prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some((tmpl, alloc_fn)) = build_dom_obj_template(scope, proto)
    {
        crate::dom_wrapper::store_leaf_dom_template(scope, cache_slot, tmpl, alloc_fn);
        if let Some(obj) = alloc_dom_node_from_template(scope, tmpl, nid, brand) {
            return Some(obj);
        }
    }
    alloc_dom_node_from_ctor(scope, ctor_obj, nid, brand)
}

#[inline]
pub(crate) fn mint_comment<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    alloc_leaf_dom_packed(scope, global, 0, 0, "Comment", nid, DOM_BRAND_COMMENT)
}

#[inline]
pub(crate) fn mint_cdata<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    crate::dom_wrapper::mark_cdata_present(scope);
    let ctor = intrinsic_dom_ctor(scope, global, 1, "CDATASection")?;
    alloc_dom_node_from_ctor(scope, ctor.into(), nid, DOM_BRAND_TEXT | DOM_BRAND_CDATA)
}

#[inline]
pub(crate) fn mint_pi<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
    target: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = intrinsic_dom_ctor(scope, global, 2, "ProcessingInstruction")?;
    let obj = alloc_dom_node_from_ctor(scope, ctor.into(), nid, DOM_BRAND_PI)?;
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, obj, "_target", target);
    Some(obj)
}

#[inline]
pub(crate) fn mint_doc_fragment<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    alloc_leaf_dom_packed(
        scope,
        global,
        2,
        3,
        "DocumentFragment",
        nid,
        DOM_BRAND_FRAGMENT,
    )
}

#[inline]
pub(crate) fn mint_text<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    alloc_leaf_dom_packed(scope, global, 1, 4, "Text", nid, DOM_BRAND_TEXT)
}

#[inline]
pub(crate) fn mint_html_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    let obj = alloc_leaf_dom_packed(scope, global, 3, 5, "HTMLDocument", nid, DOM_BRAND_DOCUMENT)?;
    super::webmcp_api::stamp_document_brand(scope, obj);
    Some(obj)
}

#[inline]
pub(crate) fn mint_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    let obj = alloc_leaf_dom_packed(scope, global, 4, 11, "Document", nid, DOM_BRAND_DOCUMENT)?;
    super::webmcp_api::stamp_document_brand(scope, obj);
    Some(obj)
}

#[inline]
pub(crate) fn mint_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    alloc_leaf_dom_packed(scope, global, 5, 6, "Node", nid, 0)
}

#[inline]
pub(crate) fn mint_doctype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
    name: Local<'_, v8::Value>,
    public_id: Local<'_, v8::Value>,
    system_id: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = intrinsic_dom_ctor(scope, global, 7, "DocumentType")
        .or_else(|| priv_get_fn(scope, global, b"diting#g:dtCtorSlot"))?;
    let obj = alloc_dom_node_from_ctor(scope, ctor.into(), nid, DOM_BRAND_DOCTYPE)?;
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, obj, "_name", name);
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, obj, "_publicId", public_id);
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, obj, "_systemId", system_id);
    Some(obj)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mint_shadow_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
    host: Local<'_, v8::Value>,
    _is_closed: bool,
    _is_manual: bool,
    _delegates_focus: bool,
    _clonable: bool,
    _serializable: bool,
) -> Option<Local<'s, v8::Object>> {
    let brand = DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT;
    let obj = if crate::dom_wrapper::has_creation_realms(scope)
        && let Ok(ho) = Local::<v8::Object>::try_from(host)
        && let Some(hnid) = crate::dom_wrapper::dom_node_nid(scope, ho).filter(|&n| n >= 0)
        && let rid = crate::dom_wrapper::node_creation_realm(scope, hnid)
        && rid != 0
        && let Some(tmpl) = crate::dom_wrapper::cached_realm_leaf_template(
            scope,
            rid,
            crate::dom_wrapper::LEAF_SLOT_SHADOW_ROOT,
        )
        && let Some(o) = alloc_dom_node_from_template(scope, tmpl, nid, brand)
    {
        o
    } else if let Some(tmpl) = crate::dom_wrapper::cached_leaf_dom_template(
        scope,
        crate::dom_wrapper::LEAF_SLOT_SHADOW_ROOT,
    ) && let Some(o) = alloc_dom_node_from_template(scope, tmpl, nid, brand)
    {
        o
    } else {
        let ctor = intrinsic_dom_ctor(scope, global, 8, "ShadowRoot")
            .or_else(|| priv_get_fn(scope, global, b"diting#g:srCtorSlot"))?;
        let ctor_obj: Local<v8::Object> = ctor.into();
        if let Some(proto) = get_key(scope, ctor_obj, b"prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            && let Some((tmpl, alloc_fn)) = build_dom_obj_template(scope, proto)
        {
            crate::dom_wrapper::store_leaf_dom_template(
                scope,
                crate::dom_wrapper::LEAF_SLOT_SHADOW_ROOT,
                tmpl,
                alloc_fn,
            );
            alloc_dom_node_from_template(scope, tmpl, nid, brand)
                .or_else(|| alloc_dom_node_from_ctor(scope, ctor_obj, nid, brand))?
        } else {
            alloc_dom_node_from_ctor(scope, ctor_obj, nid, brand)?
        }
    };
    Some(obj)
}

#[inline]
fn html_elem_fallback_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    priv_get(scope, global, b"diting#g:domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| get_key(scope, dn, b"HTMLElement"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .or_else(|| get_key(scope, global, b"Element"))
        .unwrap_or_else(|| v8::undefined(scope).into())
}

#[inline]
fn resolve_html_ctor_for_tag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    ln: &str,
    lnv: Local<'_, v8::Value>,
    allow_unknown_upper: bool,
) -> Local<'s, v8::Value> {
    if ln != "form" {
        if let Some(html_map) =
            get_key(scope, state, b"htmlTags").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            && let Some(c) = html_map
                .get(scope, lnv)
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        {
            return c;
        }
    } else if let Some(hf) = priv_get(scope, global, b"diting#g:domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| get_key(scope, dn, b"HTMLFormElement"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        return hf;
    }
    // HTML §4.13.3: standard HTML elements that use the `HTMLElement` interface
    // directly, plus valid custom element names (containing `-`), instantiate
    // `HTMLElement`; all other unknown HTML local names instantiate `HTMLUnknownElement`.
    let is_known_plain_html = matches!(
        ln,
        "abbr"
            | "acronym"
            | "address"
            | "article"
            | "aside"
            | "b"
            | "bdi"
            | "bdo"
            | "big"
            | "center"
            | "cite"
            | "code"
            | "dd"
            | "dfn"
            | "dt"
            | "em"
            | "figcaption"
            | "figure"
            | "footer"
            | "header"
            | "hgroup"
            | "i"
            | "kbd"
            | "main"
            | "mark"
            | "nav"
            | "nobr"
            | "noembed"
            | "noframes"
            | "noscript"
            | "plaintext"
            | "rb"
            | "rp"
            | "rt"
            | "rtc"
            | "ruby"
            | "s"
            | "samp"
            | "search"
            | "section"
            | "small"
            | "strike"
            | "strong"
            | "sub"
            | "summary"
            | "sup"
            | "tt"
            | "u"
            | "var"
            | "wbr"
    );
    if !is_known_plain_html
        && !super::custom_elements_core::is_valid_ce_name(ln)
        && (allow_unknown_upper || !ln.is_empty())
        && let Some(unk) = get_key(scope, global, b"HTMLUnknownElement")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        return unk;
    }
    html_elem_fallback_ctor(scope, global)
}

fn element_class_for_meta<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    meta: &DomWrapMeta,
) -> Local<'s, v8::Value> {
    if meta.is_html_ns {
        if !meta.raw_tag.is_empty() {
            let ln = meta
                .raw_tag
                .split_once(':')
                .map(|(_, r)| r)
                .unwrap_or(&meta.raw_tag);
            let lnv = istr_or_v8(scope, ln);
            return resolve_html_ctor_for_tag(scope, global, state, ln, lnv.into(), false);
        }
        return html_elem_fallback_ctor(scope, global);
    }
    if meta.is_svg_ns {
        if !meta.raw_tag.is_empty() {
            let ln = meta
                .raw_tag
                .split_once(':')
                .map(|(_, r)| r)
                .unwrap_or(&meta.raw_tag);
            let lnv = istr_or_v8(scope, ln);
            if let Some(svg_map) =
                get_key(scope, state, b"svgTags").and_then(|v| Local::<v8::Map>::try_from(v).ok())
                && let Some(c) = svg_map
                    .get(scope, lnv.into())
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            {
                return c;
            }
        }
        return priv_get(scope, global, b"diting#g:domNative")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|dn| get_key(scope, dn, b"SVGElement"))
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .or_else(|| get_key(scope, global, b"Element"))
            .unwrap_or_else(|| v8::undefined(scope).into());
    }
    if meta.is_mathml_ns {
        if let Some(mc) = intrinsic_dom_ctor(scope, global, 9, "MathMLElement") {
            return mc.into();
        }
        if let Some(mfn) = priv_get(scope, global, b"diting#g:mathElementClass")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            && let Some(res) = mfn.call(scope, global.into(), &[])
        {
            return res;
        }
    }
    intrinsic_dom_ctor(scope, global, 10, "Element")
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into())
}

fn is_invalid_nid(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    if v.is_null_or_undefined() {
        return true;
    }
    match v.number_value(scope) {
        Some(n) => n.is_nan() || n < 0.0,
        None => true,
    }
}

fn attach_mathml_a_rellist(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    crate::webidl::svg::svg_values::svg_dacc(
        scope,
        el,
        "relList",
        crate::webidl::html::htmlelem_svg_canvas::cb_svg_a_rellist_get,
        None,
        None,
    );
}

fn maybe_proxy_form<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor: Local<'s, v8::Value>,
    el: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    let is_form = priv_get(scope, global, b"diting#g:domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| get_key(scope, dn, b"HTMLFormElement"))
        .map(|hf| hf.strict_equals(ctor))
        .unwrap_or(false);
    if is_form
        && let Some(handler) = get_key(scope, global, b"_formNamedProxy")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some(p) = crate::webidl::core::dispatch::new_platform_proxy(scope, el, handler)
    {
        return p.into();
    }
    let is_select = get_key(scope, global, b"HTMLSelectElement")
        .map(|hs| hs.strict_equals(ctor))
        .unwrap_or(false);
    if is_select
        && let Some(handler) = get_key(scope, global, b"_selectIndexedProxy")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some(p) = crate::webidl::core::dispatch::new_platform_proxy(scope, el, handler)
    {
        return p.into();
    }
    el.into()
}

#[inline]
fn alloc_html_elem_with_tag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor_obj: Local<'_, v8::Object>,
    nid_i32: i32,
    tag_id: u8,
) -> Option<Local<'s, v8::Object>> {
    let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, tag_id);
    if tag_id != 0 && tag_id != HTML_TAG_FORM && tag_id != HTML_TAG_SELECT {
        if let Some(tmpl) = cached_html_tag_template(scope, tag_id) {
            return alloc_dom_node_from_template(scope, tmpl, nid_i32, brand);
        }
        let pk = istr(scope, b"prototype");
        let proto = ctor_obj
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        let (tmpl, alloc_fn) = build_dom_obj_template(scope, proto)?;
        store_html_tag_template(scope, tag_id, tmpl, alloc_fn);
        return alloc_dom_node_from_template(scope, tmpl, nid_i32, brand);
    }
    alloc_dom_node_from_ctor(scope, ctor_obj, nid_i32, brand)
}

fn wrap_elem_from_meta<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid_i32: i32,
    meta: &DomWrapMeta,
) -> Option<Local<'s, v8::Object>> {
    if meta.is_html_ns {
        let tag_id = if !meta.raw_tag.contains(':') {
            known_html_tag_id(&meta.raw_tag)
        } else {
            0
        };
        if tag_id != 0
            && tag_id != HTML_TAG_FORM
            && tag_id != HTML_TAG_SELECT
            && let Some(tmpl) = cached_html_tag_template(scope, tag_id)
        {
            let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, tag_id);
            return alloc_dom_node_from_template(scope, tmpl, nid_i32, brand);
        }
        let ctor_v = element_class_for_meta(scope, global, state, meta);
        let ctor_obj = Local::<v8::Object>::try_from(ctor_v).ok()?;
        let el = alloc_html_elem_with_tag(scope, ctor_obj, nid_i32, tag_id)?;
        let ln = meta
            .raw_tag
            .split_once(':')
            .map(|(_, r)| r)
            .unwrap_or(&meta.raw_tag);
        if ln == "form" || ln == "select" {
            let proxied = maybe_proxy_form(scope, global, ctor_v, el);
            return Local::<v8::Object>::try_from(proxied).ok();
        }
        return Some(el);
    }
    let ctor_v = element_class_for_meta(scope, global, state, meta);
    let ctor_obj = Local::<v8::Object>::try_from(ctor_v).ok()?;
    let brand = if meta.is_svg_ns {
        DOM_BRAND_ELEMENT | DOM_BRAND_SVG
    } else if meta.is_mathml_ns {
        DOM_BRAND_ELEMENT | DOM_BRAND_MATHML
    } else {
        DOM_BRAND_ELEMENT
    };
    let el = alloc_dom_node_from_ctor(scope, ctor_obj, nid_i32, brand)?;
    let ln = meta
        .raw_tag
        .split_once(':')
        .map(|(_, r)| r)
        .unwrap_or(&meta.raw_tag);
    if meta.is_mathml_ns && ln == "a" {
        attach_mathml_a_rellist(scope, el);
    }
    Some(el)
}

fn wrap_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if is_invalid_nid(scope, nid) {
        return v8::null(scope).into();
    }
    let Some(nid_i32) = nid.int32_value(scope).filter(|&n| n >= 0) else {
        return v8::null(scope).into();
    };
    if let Some(hit) = wrapper_get_fast(scope, nid_i32) {
        return hit.into();
    }
    let Some(meta) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.wrap_meta(nid_i32)) else {
        return v8::undefined(scope).into();
    };
    let node_obj: Option<Local<'s, v8::Object>> = match meta.node_type {
        1 => wrap_elem_from_meta(scope, global, state, nid_i32, &meta),
        3 => {
            let is_cdata = crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_cdata(nid_i32))
                .unwrap_or(false)
                || (crate::dom_wrapper::has_cdata_present(scope)
                    && priv_get(scope, global, b"diting#g:cdataNids")
                        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                        .and_then(|s| s.has(scope, nid))
                        .unwrap_or(false));
            if is_cdata {
                mint_cdata(scope, global, nid_i32)
            } else {
                mint_text(scope, global, nid_i32)
            }
        }
        8 => mint_comment(scope, global, nid_i32),
        9 => mint_html_doc(scope, global, nid_i32),
        7 => {
            let nm = crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_name(nid_i32))
                .unwrap_or_default();
            let nm_v = v8_str(scope, &nm);
            mint_pi(scope, global, nid_i32, nm_v.into())
        }
        11 => {
            let host_nid =
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.shadow_host_of(nid_i32))
                    .unwrap_or(-1);
            if host_nid >= 0 {
                let host_v = v8::Integer::new(scope, host_nid);
                let host_obj = wrap_impl(scope, global, state, host_v.into());
                let meta =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.shadow_root_meta(host_nid))
                        .flatten()
                        .unwrap_or_default();
                mint_shadow_root(
                    scope,
                    global,
                    nid_i32,
                    host_obj,
                    meta.is_closed,
                    meta.manual_slots,
                    meta.delegates_focus,
                    meta.clonable,
                    meta.serializable,
                )
                .inspect(|sr_obj| {
                    if let Ok(ho) = Local::<v8::Object>::try_from(host_obj) {
                        crate::webidl::html::htmlelem_core::def_own_hidden(
                            scope,
                            ho,
                            "_shadowRoot",
                            (*sr_obj).into(),
                        );
                    }
                })
            } else {
                mint_doc_fragment(scope, global, nid_i32)
            }
        }
        10 => {
            let (nm_s, pub_raw, sys_raw) =
                crate::dom_direct::with_dom_tree_ref(scope, |h| h.doctype_info(nid_i32))
                    .flatten()
                    .unwrap_or_default();
            let nm = v8_str(scope, &nm_s);
            let pub_s = v8_str(scope, &pub_raw);
            let sys_s = v8_str(scope, &sys_raw);
            mint_doctype(
                scope,
                global,
                nid_i32,
                nm.into(),
                pub_s.into(),
                sys_s.into(),
            )
        }
        _ => mint_node(scope, global, nid_i32),
    };
    let Some(n) = node_obj else {
        return v8::undefined(scope).into();
    };
    wrapper_birth(scope, nid_i32, n);
    crate::dom_wrapper::maybe_cache_realm_template_from_obj(scope, nid_i32, n);
    if meta.node_type == 1
        && meta.is_html_ns
        && (meta.raw_tag == "selectedcontent" || meta.raw_tag == "select")
    {
        crate::webidl::html::html_selectedcontent::maybe_hydrate_parser_node(
            scope,
            global,
            n,
            &meta.raw_tag,
        );
    }
    n.into()
}

fn wrap_new_html_elem_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid_i32: i32,
    lower_tag: &str,
    lower_v: Local<'s, v8::Value>,
    has_prefix: bool,
) -> Option<Local<'s, v8::Value>> {
    let tag_id = if !has_prefix {
        known_html_tag_id(lower_tag)
    } else {
        0
    };
    if tag_id != 0
        && tag_id != HTML_TAG_FORM
        && tag_id != HTML_TAG_SELECT
        && let Some(tmpl) = cached_html_tag_template(scope, tag_id)
    {
        let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, tag_id);
        let el = alloc_dom_node_from_template(scope, tmpl, nid_i32, brand)?;
        crate::dom_wrapper::wrapper_insert_weak_with_known_root(scope, nid_i32, el, nid_i32);
        return Some(el.into());
    }
    let ctor_v = resolve_html_ctor_for_tag(scope, global, state, lower_tag, lower_v, true);
    let ctor_obj = Local::<v8::Object>::try_from(ctor_v).ok()?;
    let el = alloc_html_elem_with_tag(scope, ctor_obj, nid_i32, tag_id)?;
    let n_obj = if lower_tag == "form" || lower_tag == "select" {
        let proxied = maybe_proxy_form(scope, global, ctor_v, el);
        Local::<v8::Object>::try_from(proxied).unwrap_or(el)
    } else {
        el
    };
    crate::dom_wrapper::wrapper_insert_weak_with_known_root(scope, nid_i32, n_obj, nid_i32);
    Some(n_obj.into())
}

/// Zero-allocation fast path for wrapping a plain known HTML element or leaf
/// node (`Text`, `Comment`, non-ShadowRoot `DocumentFragment`) directly from
/// its realm's cached C++ `ObjectTemplate` (skipping `wrap_meta` String
/// allocation, `wrapState` lookup, `wrapper_birth`'s double ancestor walk, and
/// `reproto_host_obj_to_realm`'s `set_prototype`).
fn try_wrap_nid_ultra_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    nid_i32: i32,
    allow_leaves: bool,
) -> Option<Local<'s, v8::Object>> {
    let (tag_id, leaf_slot, in_main_doc, root_nid) =
        crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let id = diting_dom::NodeId::new(nid_i32 as u32);
            let node = rv.get(id)?;
            let has_shadow = rv.has_shadow_roots();
            let (tag_id, leaf_slot) = match &node.data {
                diting_dom::NodeData::Element { name, .. } => {
                    if name.ns != diting_dom::diting_html5ever::ns!(html) || name.prefix.is_some() {
                        return None;
                    }
                    let tid = known_html_tag_id(name.local.as_str());
                    if tid == 0
                        || tid == HTML_TAG_FORM
                        || tid == HTML_TAG_SELECT
                        || tid == crate::dom_wrapper::HTML_TAG_SCRIPT
                    {
                        return None;
                    }
                    (tid, None)
                }
                diting_dom::NodeData::Text { .. } if allow_leaves => {
                    if h.0.is_cdata(id) {
                        return None;
                    }
                    (0, Some(1usize))
                }
                diting_dom::NodeData::Comment { .. } if allow_leaves => (0, Some(0usize)),
                diting_dom::NodeData::DocumentFragment
                    if allow_leaves && (!has_shadow || rv.shadow_host(id).is_none()) =>
                {
                    (0, Some(2usize))
                }
                _ => return None,
            };
            let has_tmpl = rv.has_template_hosts();
            let doc_id = h.0.document();
            let mut cur = id;
            for _ in 0..100_000 {
                if cur == doc_id {
                    return Some((tag_id, leaf_slot, true, doc_id.raw() as i32));
                }
                if let Some(p) = rv.get(cur).and_then(|n| n.parent) {
                    cur = p;
                    continue;
                }
                if has_shadow && let Some(host) = rv.shadow_host(cur) {
                    cur = host;
                    continue;
                }
                if has_tmpl && let Some(thost) = rv.template_host(cur) {
                    cur = thost;
                    continue;
                }
                break;
            }
            Some((tag_id, leaf_slot, cur == doc_id, cur.raw() as i32))
        })??;
    if leaf_slot == Some(1) && crate::dom_wrapper::has_cdata_present(scope) {
        return None;
    }
    let (tmpl, is_strong) = crate::dom_wrapper::resolve_fast_wrap_template(
        scope,
        nid_i32,
        tag_id,
        leaf_slot,
        in_main_doc,
        root_nid,
    )?;
    let brand = match leaf_slot {
        Some(0) => DOM_BRAND_COMMENT,
        Some(1) => DOM_BRAND_TEXT,
        Some(2) => DOM_BRAND_FRAGMENT,
        _ => dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, tag_id),
    };
    let el = alloc_dom_node_from_template(scope, tmpl, nid_i32, brand)?;
    if is_strong {
        crate::dom_wrapper::wrapper_insert_strong(scope, nid_i32, el);
    } else {
        crate::dom_wrapper::wrapper_insert_weak_with_known_root(scope, nid_i32, el, root_nid);
    }
    Some(el)
}

/// Direct Rust entry point to wrap an existing node ID without crossing V8's
/// `_wrap` / `_wrapEl` function callback trampoline.
#[inline]
pub(crate) fn wrap_nid_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i32: i32,
) -> Local<'s, v8::Value> {
    if nid_i32 < 0 {
        return v8::null(scope).into();
    }
    if let Some(hit) = wrapper_get_fast(scope, nid_i32) {
        return hit.into();
    }
    if let Some(el) = try_wrap_nid_ultra_fast(scope, global, nid_i32, true) {
        return el.into();
    }
    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i32).into();
    let ws_pk = wrap_state_priv_key(scope);
    if let Some(state) = global
        .get_private(scope, ws_pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return wrap_impl(scope, global, state, nid_v);
    }
    v8::null(scope).into()
}

/// Direct Rust entry point to wrap an existing element node ID without
/// crossing V8's `_wrapEl` callback trampoline.
#[inline]
pub(crate) fn wrap_el_nid_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i32: i32,
) -> Option<Local<'s, v8::Object>> {
    if nid_i32 < 0 {
        return None;
    }
    if let Some(hit) = wrapper_get_fast(scope, nid_i32) {
        return Some(hit);
    }
    if let Some(el) = try_wrap_nid_ultra_fast(scope, global, nid_i32, false) {
        return Some(el);
    }
    let ws_pk = wrap_state_priv_key(scope);
    let state = global
        .get_private(scope, ws_pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let meta = crate::dom_direct::with_dom_tree_ref(scope, |h| h.wrap_meta(nid_i32))?;
    let n = wrap_elem_from_meta(scope, global, state, nid_i32, &meta)?;
    wrapper_birth(scope, nid_i32, n);
    crate::dom_wrapper::maybe_cache_realm_template_from_obj(scope, nid_i32, n);
    Some(n)
}

/// Direct Rust entry point wrapping a V8 nid value (replaces `call_global(..., "_wrap", &[nid_v])`).
#[inline]
pub(crate) fn wrap_val_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_v: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if is_invalid_nid(scope, nid_v) {
        return v8::null(scope).into();
    }
    let Some(nid_i32) = nid_v.int32_value(scope).filter(|&n| n >= 0) else {
        return v8::null(scope).into();
    };
    wrap_nid_fast(scope, global, nid_i32)
}

/// Direct Rust entry point wrapping a V8 element nid value (replaces `call_global(..., "_wrapEl", &[nid_v])`).
#[inline]
pub(crate) fn wrap_el_val_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if is_invalid_nid(scope, nid_v) {
        return None;
    }
    let nid_i32 = nid_v.int32_value(scope).filter(|&n| n >= 0)?;
    wrap_el_nid_fast(scope, global, nid_i32)
}

/// Direct Rust entry point for brand-new HTML elements (`document.createElement`
/// / `createElementNS(HTML_NS, ...)`), skipping cache lookup, `_OPS`, and V8's
/// `_wrapEl` callback hop.
#[inline]
pub(crate) fn wrap_new_html_elem_direct_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i32: i32,
    lower_tag: &str,
    lower_v: Local<'s, v8::String>,
    has_prefix: bool,
) -> Local<'s, v8::Value> {
    if nid_i32 < 0 {
        return v8::null(scope).into();
    }
    let tag_id = if !has_prefix {
        known_html_tag_id(lower_tag)
    } else {
        0
    };
    if tag_id != 0
        && tag_id != HTML_TAG_FORM
        && tag_id != HTML_TAG_SELECT
        && let Some(tmpl) = cached_html_tag_template(scope, tag_id)
    {
        let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, tag_id);
        if let Some(el) = alloc_dom_node_from_template(scope, tmpl, nid_i32, brand) {
            crate::dom_wrapper::wrapper_insert_weak_with_known_root(scope, nid_i32, el, nid_i32);
            return el.into();
        }
    }
    let ws_pk = wrap_state_priv_key(scope);
    if let Some(state) = global
        .get_private(scope, ws_pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return wrap_new_html_elem_with_state(
            scope,
            global,
            state,
            nid_i32,
            lower_tag,
            lower_v.into(),
            has_prefix,
        )
        .unwrap_or_else(|| v8::null(scope).into());
    }
    v8::null(scope).into()
}

#[inline]
pub(crate) fn wrap_new_html_elem_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i32: i32,
    lower_tag: &str,
    lower_v: Local<'s, v8::String>,
) -> Local<'s, v8::Value> {
    wrap_new_html_elem_direct_ex(
        scope,
        global,
        nid_i32,
        lower_tag,
        lower_v,
        lower_tag.contains(':'),
    )
}

pub(crate) fn intrinsic_dom_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    leaf_idx: u32,
    fallback_name: &str,
) -> Option<Local<'s, v8::Function>> {
    priv_get_arr(scope, global, b"diting#g:domLeafCtors")
        .and_then(|a| a.get_index(scope, leaf_idx))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, fallback_name)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        })
}

webidl_cb!(fn cb_node_id(scope, _global, args, mut rv) {
    let Ok(obj) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_undefined();
        return;
    };
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, obj) {
        rv.set_int32(nid);
    } else {
        rv.set_undefined();
    }
});

webidl_cb!(fn cb_doc_get(scope, args, mut rv) {
    if let Some(doc) = crate::dom_wrapper::cached_main_doc_fast(scope) {
        rv.set(doc.into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        rv.set_null();
        return;
    };
    if let Some(doc) = get_key(scope, state, b"doc")
        && !doc.is_null_or_undefined() && doc.boolean_value(scope) {
            rv.set(doc);
            return;
        }
    let doc_res: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let nid = crate::dom_direct::with_dom_tree_ref(tc, |h| h.document_node_id()).unwrap_or(-1);
        if nid < 0 {
            None
        } else {
            let nid_v = v8::Integer::new(tc, nid);
            let doc_v = wrap_impl(tc, global, state, nid_v.into());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                set_prop(tc, state, "doc", doc_v);
                let cd_pk = cached_doc_priv_key(tc);
                let _ = global.set_private(tc, cd_pk, doc_v);
                if let Ok(doc_obj) = Local::<v8::Object>::try_from(doc_v) {
                    // [LegacyUnforgeable] own location accessor
                    let loc_k = v8_str(tc, "location");
                    let has_own = doc_obj.has_own_property(tc, loc_k.into()).unwrap_or(false);
                    if !has_own {
                        let ld =
                            priv_get(tc, global, b"diting#g:docLocDesc")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .or_else(|| {
                                let obj_ctor = get_prop(tc, global, "Object")
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                                let doc_proto = get_prop(tc, global, "Document")
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                    .and_then(|d| get_prop(tc, d, "prototype"))?;
                                call_method(
                                    tc,
                                    obj_ctor,
                                    "getOwnPropertyDescriptor",
                                    &[doc_proto, loc_k.into()],
                                )
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            });
                        if let Some(desc_obj) = ld
                            && let Some(obj_ctor) = get_prop(tc, global, "Object")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let def = v8::Object::new(tc);
                                if let Some(g) = get_prop(tc, desc_obj, "get") {
                                    set_prop(tc, def, "get", g);
                                }
                                if let Some(s) = get_prop(tc, desc_obj, "set") {
                                    set_prop(tc, def, "set", s);
                                }
                                let tr = v8::Boolean::new(tc, true);
                                let fl = v8::Boolean::new(tc, false);
                                set_prop(tc, def, "enumerable", tr.into());
                                set_prop(tc, def, "configurable", fl.into());
                                let _ = call_method(
                                    tc,
                                    obj_ctor,
                                    "defineProperty",
                                    &[doc_obj.into(), loc_k.into(), def.into()],
                                );
                            }
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        }
                    }
                }
                let _ = call_global(tc, global, "_namedBoot", &[]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
                Some(doc_v)
            }
        }
    };
    let out = doc_res.unwrap_or_else(|| v8::null(scope).into());
    rv.set(out);
});

webidl_cb!(fn cb_doc_set(scope, global, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(state) = read_slot_obj(scope, global, slot) {
        let v = args.get(0);
        set_prop(scope, state, "doc", v);
        let cd_pk = cached_doc_priv_key(scope);
        let _ = global.set_private(scope, cd_pk, v);
        reset_cached_main_doc_info(scope);
    }
});

pub fn install_domwrap(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let html_tags = v8::Map::new(scope);
    let svg_tags = v8::Map::new(scope);

    let state = v8::Object::new(scope);
    set_prop(scope, state, "htmlTags", html_tags.into());
    set_prop(scope, state, "svgTags", svg_tags.into());
    let null_v = v8::null(scope);
    set_prop(scope, state, "doc", null_v.into());
    let ws_pk = wrap_state_priv_key(scope);
    let _ = global.set_private(scope, ws_pk, state.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    priv_set(scope, global, b"diting#g:htmlTagMap", html_tags.into());
    priv_set(scope, global, b"diting#g:svgTagMap", svg_tags.into());
    def_hidden_fn(scope, global, "_nodeId", 1, cb_node_id);

    // Lazy `document` accessor on globalThis (enumerable: true, configurable: true)
    let doc_get = mk_fn(scope, cb_doc_get, "get document", 0, slot_v);
    let doc_set = mk_fn(scope, cb_doc_set, "set document", 1, slot_v);
    let doc_k = v8_str(scope, "document");
    let mut doc_desc = v8::PropertyDescriptor::new_from_get_set(doc_get.into(), doc_set.into());
    doc_desc.set_enumerable(true);
    doc_desc.set_configurable(true);
    let _ = global.define_property(scope, doc_k.into(), &doc_desc);
}

// ============================================================================
// 2. input_selection.js
// ============================================================================

fn days_in_month(y: i32, m: i32) -> i32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn iso_weeks_in_year(y: i32) -> i32 {
    let p =
        |yy: i32| (yy + yy.div_euclid(4) - yy.div_euclid(100) + yy.div_euclid(400)).rem_euclid(7);
    if p(y) == 4 || p(y - 1) == 3 { 53 } else { 52 }
}

fn norm_time(h: &str, m: &str, s: Option<&str>, frac: Option<&str>) -> String {
    if let Some(sec) = s {
        let sn: u32 = sec.parse().unwrap_or(0);
        if sn > 0 || frac.is_some() {
            return format!("{h}:{m}:{sec}{}", frac.unwrap_or(""));
        }
    }
    format!("{h}:{m}")
}

fn parse_digits(s: &str, len: usize) -> Option<i32> {
    if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i32>().ok()
}

fn parse_time_part(s: &str) -> Option<String> {
    if !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    if b.len() < 5 || b[2] != b':' {
        return None;
    }
    let hh = &s[0..2];
    let mm = &s[3..5];
    let h = parse_digits(hh, 2)?;
    let m = parse_digits(mm, 2)?;
    if h > 23 || m > 59 {
        return None;
    }
    if b.len() == 5 {
        return Some(norm_time(hh, mm, None, None));
    }
    if b.len() < 8 || b[5] != b':' {
        return None;
    }
    let ss = &s[6..8];
    let sec = parse_digits(ss, 2)?;
    if sec > 59 {
        return None;
    }
    if b.len() == 8 {
        return Some(norm_time(hh, mm, Some(ss), None));
    }
    if b[8] != b'.' || b.len() == 9 || b.len() > 12 || !b[9..].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(norm_time(hh, mm, Some(ss), Some(&s[8..])))
}

fn parse_year_digits(s: &str) -> Option<i32> {
    if !(4..=6).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y = s.parse::<i32>().ok()?;
    (1..=275_760).contains(&y).then_some(y)
}

fn sanitize_date_str(ty: &str, raw: &str) -> String {
    if matches!(ty, "date" | "month" | "week" | "time" | "datetime-local") && !raw.is_ascii() {
        return String::new();
    }
    match ty {
        "date" => {
            let mut it = raw.split('-');
            let (Some(ys), Some(ms), Some(ds), None) = (it.next(), it.next(), it.next(), it.next())
            else {
                return String::new();
            };
            let (Some(y), Some(mo), Some(d)) = (
                parse_year_digits(ys),
                parse_digits(ms, 2),
                parse_digits(ds, 2),
            ) else {
                return String::new();
            };
            if (1..=12).contains(&mo) && d >= 1 && d <= days_in_month(y, mo) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "month" => {
            let mut it = raw.split('-');
            let (Some(ys), Some(ms), None) = (it.next(), it.next(), it.next()) else {
                return String::new();
            };
            let (Some(_), Some(mo)) = (parse_year_digits(ys), parse_digits(ms, 2)) else {
                return String::new();
            };
            if (1..=12).contains(&mo) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "week" => {
            let Some((ys, ws)) = raw.split_once("-W") else {
                return String::new();
            };
            let (Some(y), Some(w)) = (parse_year_digits(ys), parse_digits(ws, 2)) else {
                return String::new();
            };
            if w >= 1 && w <= iso_weeks_in_year(y) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "time" => parse_time_part(raw).unwrap_or_default(),
        "datetime-local" => {
            let Some((date_part, time_part)) = raw.split_once('T').or_else(|| raw.split_once(' '))
            else {
                return String::new();
            };
            if sanitize_date_str("date", date_part).is_empty() {
                return String::new();
            }
            match parse_time_part(time_part) {
                Some(t) => format!("{date_part}T{t}"),
                None => String::new(),
            }
        }
        _ => raw.to_string(),
    }
}

webidl_cb!(fn cb_ns_mirror_selection(scope, args) {
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let nid = dom_node_nid_val(tc, el);
    if nid.is_undefined() {
        return;
    }
    let s = sel_start_get(tc, el).unwrap_or(0) as usize;
    let e = sel_end_get(tc, el).unwrap_or(0) as usize;
    if let Some(nid_i) = nid.int32_value(tc).filter(|&n| n >= 0) {
        crate::dom_direct::mutate_dom_and_invalidate(tc, |d| {
            d.set_selection(nid_i, s, e);
            Some(true)
        });
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
});

webidl_cb!(fn cb_ns_is_text_entry(scope, args, mut rv) {
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let ln = get_prop(scope, el, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let res = if ln == "textarea" {
        true
    } else if ln != "input" {
        false
    } else {
        let tk = v8_str(scope, "type");
        let raw_ty = call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text".to_string());
        let eff_ty = if crate::webidl::html::html_controls::is_valid_input_type(raw_ty.as_str()) {
            raw_ty.as_str()
        } else {
            "text"
        };
        matches!(eff_ty, "text" | "search" | "url" | "tel" | "password")
    };
    rv.set_bool(res);
});

webidl_cb!(fn cb_ns_sanitize_date_value(scope, args, mut rv) {
    let ty = args.get(0).to_rust_string_lossy(scope);
    let raw = args.get(1).to_rust_string_lossy(scope);
    let out = sanitize_date_str(&ty, &raw);
    rv_str(&mut rv, scope, &out);
});

pub fn install_input_selection(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let f_mirror = mk_fn(
        scope,
        cb_ns_mirror_selection,
        "_ns_mirrorSelection",
        1,
        undef,
    );
    let f_is_text = mk_fn(scope, cb_ns_is_text_entry, "_ns_isTextEntry", 1, undef);
    let f_sanitize = mk_fn(
        scope,
        cb_ns_sanitize_date_value,
        "_ns_sanitizeDateValue",
        2,
        undef,
    );

    install_hidden_val(scope, global, "_ns_isTextEntry", f_is_text.into());
    install_hidden_val(scope, global, "_ns_mirrorSelection", f_mirror.into());
    install_hidden_val(scope, global, "_ns_sanitizeDateValue", f_sanitize.into());
}
