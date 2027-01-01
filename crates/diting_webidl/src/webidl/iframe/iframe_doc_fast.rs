//! Fast-path node creation for `_IframeDocument.{createElement, createElementNS,
//! createTextNode, createComment, createDocumentFragment}`.
//!
//! Eliminates the 4-lookup `Document.prototype.createElement*` V8 bounce,
//! duplicate `owner_doc_set` / `WeakSet.has` / `doc_realm_id` /
//! `record_node_creation_realm` calls, and per-element `set_prototype` V8
//! hidden-class mutations by allocating directly from per-realm cached C++
//! `ObjectTemplate`s (HTML tags, `Text`, `Comment`) and top-context-built
//! 3-field packed allocators (SVG tags, `DocumentFragment`).

#[path = "iframe_doc_create_extra.rs"]
mod extra;

use std::mem::MaybeUninit;
use std::sync::OnceLock;

use diting_dom::diting_html5ever::{LocalName, QualName, ns};
use diting_dom::{DomTree, NodeData};
use v8::Local;

use crate::dom_wrapper::{
    DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_HTML, DOM_BRAND_SVG,
    DOM_BRAND_TEXT, HTML_TAG_FORM, HTML_TAG_SELECT, HTML_TAG_TEMPLATE, IframeChildElemFast,
    alloc_dom_node_from_template, build_dom_obj_template, build_dom_packed_alloc_fn,
    cached_ce_binds_ever_fast, cached_realm_html_tag_template, cached_realm_leaf_template,
    dom_brand_with_tag, dom_node_nid, dom_node_nid_and_brand, dom_node_nid_and_brand_fast,
    iframe_fast_doc_alloc_get, iframe_fast_doc_alloc_set, iframe_fast_doc_head_or_body,
    iframe_fast_doc_iframe_el, iframe_fast_doc_is_html_and_rid, iframe_fast_doc_realm_id,
    iframe_fast_doc_root_nid, iframe_fast_doc_root_obj, iframe_fast_doc_win,
    iframe_fast_register_doc, iframe_fast_set_doc_root_nid, known_html_tag_id,
    record_node_creation_realm, stamp_dom_packed, store_realm_html_tag_template,
    store_realm_leaf_template, v8_str_ascii_fast, with_fast_dom_tree, wrapper_get_fast,
    wrapper_insert_weak_with_realm,
};
use crate::webidl::core::v8_util::{
    PRIV_OWNER_DOC, as_fn, as_obj, idx_obj, istr, owner_doc_get, priv_get, priv_get_arr,
    priv_get_bool, priv_get_obj, priv_key_bytes, priv_set, prop_obj, prop_str_lossy,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::dom::custom_elements_core::{cer_has_defs, cer_has_extends, is_valid_ce_name};
use crate::webidl::fetch::blob_form::get_prop;
use crate::webidl::iframe::{iframe_context, iframe_proto};

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const SVG_NS: &str = "http://www.w3.org/2000/svg";
/// `KNOWN_HTML_TAGS` slot for `"section"` (tag_id = 48), whose host interface is
/// directly `HTMLElement.prototype`. Reused as the per-realm `ObjectTemplate`
/// cache slot for plain `HTMLElement`-inheriting tags (hyphenated Angular /
/// custom-element tags when the iframe defines no custom elements, and extra
/// plain HTML tags like `center`/`ruby`).
const HTML_TAG_PLAIN_SLOT: u8 = 48;

/// Private `v8::Array` on `_IframeDocument` caching top-context-built 3-field
/// packed allocator `v8::Function`s whose `.prototype` is already the iframe's
/// child-realm mirror prototype (slot `0` = `DocumentFragment`, slots `1..=36`
/// = `KNOWN_SVG_TAGS`). Built in `top_ctx` so unload never retains `child_ctx`.
const PRIV_IFRAME_DOC_ALLOCS: &[u8] = b"diting#iframeDocAllocs";
pub(super) const PRIV_IFRAME_IS_HTML: &[u8] = b"diting#iframeIsHtml";
/// Private slot caching `_IframeDocument._customElementRegistry` to avoid
/// per-`createElement` JS property lookup (`Object::Get`) when `ce_binds_ever`
/// is set (e.g. Perf-Dashboard / WebComponents).
pub(super) const PRIV_IFRAME_CER: &[u8] = b"diting#iframeCer";

const KNOWN_SVG_TAGS: [&str; 36] = [
    "svg",
    "g",
    "path",
    "rect",
    "circle",
    "line",
    "text",
    "tspan",
    "defs",
    "clipPath",
    "polygon",
    "polyline",
    "ellipse",
    "use",
    "symbol",
    "marker",
    "mask",
    "pattern",
    "linearGradient",
    "radialGradient",
    "stop",
    "title",
    "desc",
    "style",
    "a",
    "image",
    "foreignObject",
    "filter",
    "feGaussianBlur",
    "feOffset",
    "feBlend",
    "feColorMatrix",
    "feDropShadow",
    "feMerge",
    "feMergeNode",
    "metadata",
];

static KNOWN_SVG_LOCAL_NAMES: OnceLock<[LocalName; 36]> = OnceLock::new();

#[inline]
fn known_svg_tag_index(tag: &str) -> Option<usize> {
    match tag {
        "svg" => Some(0),
        "g" => Some(1),
        "path" => Some(2),
        "rect" => Some(3),
        "circle" => Some(4),
        "line" => Some(5),
        "text" => Some(6),
        "tspan" => Some(7),
        "defs" => Some(8),
        "clipPath" => Some(9),
        "polygon" => Some(10),
        "polyline" => Some(11),
        "ellipse" => Some(12),
        "use" => Some(13),
        "symbol" => Some(14),
        "marker" => Some(15),
        "mask" => Some(16),
        "pattern" => Some(17),
        "linearGradient" => Some(18),
        "radialGradient" => Some(19),
        "stop" => Some(20),
        "title" => Some(21),
        "desc" => Some(22),
        "style" => Some(23),
        "a" => Some(24),
        "image" => Some(25),
        "foreignObject" => Some(26),
        "filter" => Some(27),
        "feGaussianBlur" => Some(28),
        "feOffset" => Some(29),
        "feBlend" => Some(30),
        "feColorMatrix" => Some(31),
        "feDropShadow" => Some(32),
        "feMerge" => Some(33),
        "feMergeNode" => Some(34),
        "metadata" => Some(35),
        _ => None,
    }
}

#[inline]
fn create_known_svg_element(dom: &DomTree, svg_idx: usize) -> i32 {
    let table = KNOWN_SVG_LOCAL_NAMES
        .get_or_init(|| std::array::from_fn(|i| LocalName::from(KNOWN_SVG_TAGS[i])));
    dom.new_node(NodeData::Element {
        name: QualName::new(None, ns!(svg), table[svg_idx].clone()),
        attrs: Vec::new(),
        template_contents: None,
        mathml_annotation_xml_integration_point: false,
        live_value: None,
        live_checked: None,
        live_indeterminate: false,
    })
    .raw() as i32
}

#[inline]
pub(super) fn register_iframe_doc_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    iframe_el_val: Local<'_, v8::Value>,
    is_html: bool,
) {
    let el_obj = as_obj(iframe_el_val);
    let el_nid = el_obj
        .and_then(|el| {
            dom_node_nid_and_brand_fast(el)
                .map(|(n, _)| n)
                .or_else(|| dom_node_nid(scope, el))
        })
        .unwrap_or(-1);
    let is_aux = el_obj.is_some_and(|el| priv_get_bool(scope, el, b"diting#isAuxPopup"));
    iframe_fast_register_doc(scope, this, el_obj, el_nid, is_html, is_aux);
}

#[inline]
pub(super) fn set_iframe_doc_root_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    if let Some(rnid) = dom_node_nid_and_brand_fast(root)
        .map(|(n, _)| n)
        .or_else(|| dom_node_nid(scope, root))
        && rnid >= 0
    {
        iframe_fast_set_doc_root_nid(scope, this, rnid);
    }
}

#[inline]
pub(super) fn iframe_doc_root_obj_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(root) = iframe_fast_doc_root_obj(scope, this) {
        return Some(root);
    }
    let k = istr(scope, b"_root");
    let root = this.get(scope, k.into()).and_then(as_obj)?;
    set_iframe_doc_root_fast(scope, this, root);
    Some(root)
}

#[inline]
pub(super) fn iframe_doc_root_nid_fast(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<i32> {
    if let Some(rnid) = iframe_fast_doc_root_nid(scope, doc) {
        return Some(rnid);
    }
    let root = iframe_doc_root_obj_fast(scope, doc)?;
    dom_node_nid_and_brand_fast(root)
        .map(|(n, _)| n)
        .or_else(|| dom_node_nid(scope, root))
}

#[inline]
pub(super) fn iframe_doc_el_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    iframe_fast_doc_iframe_el(scope, this).or_else(|| priv_get_obj(scope, this, b"diting#iframeEl"))
}

fn find_iframe_root_child_nid(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
    is_head: bool,
) -> Option<Option<i32>> {
    let (rnid, _) =
        dom_node_nid_and_brand_fast(root).or_else(|| dom_node_nid_and_brand(scope, root))?;
    if rnid < 0 {
        return None;
    }
    with_fast_dom_tree(scope, |h| {
        let view = h.0.read_view();
        let mut cur = view.get(diting_dom::NodeId::new(rnid as u32))?.first_child;
        let cap = view.node_slot_count();
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = view.get(cid) else {
                break;
            };
            if let Some(q) = node.as_element()
                && q.prefix.as_deref().is_none_or(str::is_empty)
            {
                let loc = q.local.as_str();
                let hit = if is_head {
                    loc.eq_ignore_ascii_case("head")
                } else {
                    loc.eq_ignore_ascii_case("body") || loc.eq_ignore_ascii_case("frameset")
                };
                if hit {
                    return Some(Some(cid.raw() as i32));
                }
            }
            cur = node.next_sibling;
        }
        Some(None)
    })
    .flatten()
}

pub(super) fn iframe_doc_head_or_body_acc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    is_head: bool,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    match iframe_fast_doc_head_or_body(scope, this, is_head) {
        IframeChildElemFast::Wrapped(obj) => {
            rv.set(obj.into());
            return;
        }
        IframeChildElemFast::UnwrappedNid(nid) => {
            let top_g =
                iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
            rv.set(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                scope, top_g, nid,
            ));
            return;
        }
        IframeChildElemFast::Null => {
            rv.set_null();
            return;
        }
        IframeChildElemFast::Miss => {}
    }
    if let Some(root) = iframe_doc_root_obj_fast(scope, this) {
        if let Some(found) = find_iframe_root_child_nid(scope, root, is_head) {
            match found {
                Some(nid) => {
                    if let Some(hit) = wrapper_get_fast(scope, nid) {
                        rv.set(hit.into());
                    } else {
                        let top_g = iframe_context::top_global_for_child_global(scope, global)
                            .unwrap_or(global);
                        rv.set(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                            scope, top_g, nid,
                        ));
                    }
                }
                None => rv.set_null(),
            }
            return;
        }
        let k_ch = istr(scope, b"children");
        if let Some(ch) = root.get(scope, k_ch.into()).and_then(as_obj) {
            let k_len = istr(scope, b"length");
            let len = ch
                .get(scope, k_len.into())
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(el) = idx_obj(scope, ch, i) {
                    let tn = prop_str_lossy(scope, el, "tagName").unwrap_or_default();
                    let hit = if is_head {
                        tn.eq_ignore_ascii_case("HEAD")
                    } else {
                        tn.eq_ignore_ascii_case("BODY") || tn.eq_ignore_ascii_case("FRAMESET")
                    };
                    if hit {
                        rv.set(el.into());
                        return;
                    }
                }
            }
            rv.set_null();
            return;
        }
    }
    let k_fb = istr(scope, if is_head { b"_head" } else { b"_body" });
    if let Some(v) = this.get(scope, k_fb.into()) {
        rv.set(v);
    }
}

#[inline]
pub(super) fn doc_realm_id_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> u32 {
    if let Some(rid) = iframe_fast_doc_realm_id(scope, this)
        && rid != 0
    {
        return rid;
    }
    if let Some(rid) = priv_get(scope, this, iframe_proto::PRIV_DOC_REALM_ID)
        .and_then(|v| v.uint32_value(scope))
        .filter(|&r| r != 0)
    {
        crate::dom_wrapper::iframe_fast_set_doc_realm(scope, this, rid);
        return rid;
    }
    iframe_proto::doc_realm_id(scope, this)
}

#[inline]
pub(super) fn finish_new_iframe_node(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: i32,
    rid: u32,
    el: Local<'_, v8::Object>,
) {
    wrapper_insert_weak_with_realm(scope, nid, el, rid);
    // `el` is a freshly minted packed 3-field DOM wrapper (never a Proxy/membrane),
    // so set `PRIV_OWNER_DOC` directly without `priv_unwrapped` / intl checks.
    let pk = priv_key_bytes(scope, PRIV_OWNER_DOC);
    let _ = el.set_private(scope, pk, this.into());
}

#[inline]
pub(super) fn get_cached_doc_alloc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    slot: u32,
) -> Option<Local<'s, v8::Function>> {
    if let Some(f) = iframe_fast_doc_alloc_get(scope, this, slot as usize) {
        return Some(f);
    }
    let f = priv_get_arr(scope, this, PRIV_IFRAME_DOC_ALLOCS)
        .and_then(|a| a.get_index(scope, slot))
        .and_then(as_fn)?;
    iframe_fast_doc_alloc_set(scope, this, slot as usize, f);
    Some(f)
}

#[inline(never)]
pub(super) fn build_and_cache_doc_alloc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    slot: u32,
    host_proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let win = iframe_fast_doc_win(scope, this).or_else(|| prop_obj(scope, this, "_win"))?;
    if priv_get(scope, win, iframe_context::PRIV_IFRAME_DISPOSED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return None;
    }
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let child_proto = iframe_proto::win_child_proto(scope, top_g, win, host_proto);
    let arr = match priv_get_arr(scope, this, PRIV_IFRAME_DOC_ALLOCS) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, extra::IFRAME_DOC_ALLOC_SLOTS);
            priv_set(scope, this, PRIV_IFRAME_DOC_ALLOCS, a.into());
            a
        }
    };
    if let Some(top_ctx) = top_g.get_creation_context(scope)
        && top_ctx != scope.get_current_context()
    {
        let cscope = &mut v8::ContextScope::new(scope, top_ctx);
        if let Some(f) = build_dom_packed_alloc_fn(cscope, child_proto) {
            arr.set_index(cscope, slot, f.into());
            iframe_fast_doc_alloc_set(cscope, this, slot as usize, f);
        }
    } else if let Some(f) = build_dom_packed_alloc_fn(scope, child_proto) {
        arr.set_index(scope, slot, f.into());
        iframe_fast_doc_alloc_set(scope, this, slot as usize, f);
    }
    arr.get_index(scope, slot).and_then(as_fn)
}

#[inline(never)]
fn resolve_svg_host_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    tag_s: Local<'_, v8::String>,
) -> Option<Local<'s, v8::Object>> {
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let ws_k = istr(scope, b"diting::wrapState");
    let ws_pk = v8::Private::for_api(scope, Some(ws_k));
    let svg_ctor = top_g
        .get_private(scope, ws_pk)
        .and_then(as_obj)
        .and_then(|st| {
            let k = istr(scope, b"svgTags");
            st.get(scope, k.into())
        })
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .and_then(|m| m.get(scope, tag_s.into()))
        .and_then(as_obj)
        .or_else(|| {
            priv_get(scope, top_g, b"diting#g:domNative")
                .and_then(as_obj)
                .and_then(|dn| get_prop(scope, dn, "SVGElement"))
                .and_then(as_obj)
        })
        .or_else(|| prop_obj(scope, top_g, "SVGElement"))?;
    get_prop(scope, svg_ctor, "prototype").and_then(as_obj)
}

#[inline(never)]
fn build_and_cache_realm_leaf_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
    leaf_slot: usize,
    ctor_name: &str,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    let win = iframe_fast_doc_win(scope, this).or_else(|| prop_obj(scope, this, "_win"))?;
    if priv_get(scope, win, iframe_context::PRIV_IFRAME_DISPOSED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let host_proto = prop_obj(scope, top_g, ctor_name)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let child_proto = iframe_proto::win_child_proto(scope, top_g, win, host_proto);
    let (tmpl, alloc_fn) = build_dom_obj_template(scope, child_proto)?;
    store_realm_leaf_template(scope, rid, leaf_slot, tmpl, alloc_fn);
    Some(tmpl)
}

#[inline(never)]
fn build_and_cache_realm_html_tag_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
    tag_id: u8,
    lower_tag: &str,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    let win = iframe_fast_doc_win(scope, this).or_else(|| prop_obj(scope, this, "_win"))?;
    if priv_get(scope, win, iframe_context::PRIV_IFRAME_DISPOSED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let html_ctor = if tag_id == HTML_TAG_PLAIN_SLOT {
        priv_get(scope, top_g, b"diting#g:domNative")
            .and_then(as_obj)
            .and_then(|dn| get_prop(scope, dn, "HTMLElement"))
            .and_then(as_obj)
            .or_else(|| prop_obj(scope, top_g, "HTMLElement"))?
    } else {
        let ws_k = istr(scope, b"diting::wrapState");
        let ws_pk = v8::Private::for_api(scope, Some(ws_k));
        top_g
            .get_private(scope, ws_pk)
            .and_then(as_obj)
            .and_then(|st| {
                let k = istr(scope, b"htmlTags");
                st.get(scope, k.into())
            })
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            .and_then(|m| {
                let tk = istr(scope, lower_tag.as_bytes());
                m.get(scope, tk.into())
            })
            .and_then(as_obj)
            .or_else(|| {
                priv_get(scope, top_g, b"diting#g:domNative")
                    .and_then(as_obj)
                    .and_then(|dn| get_prop(scope, dn, "HTMLElement"))
                    .and_then(as_obj)
            })
            .or_else(|| prop_obj(scope, top_g, "HTMLElement"))?
    };
    let host_proto = get_prop(scope, html_ctor, "prototype").and_then(as_obj)?;
    let child_proto = iframe_proto::win_child_proto(scope, top_g, win, host_proto);
    let (tmpl, alloc_fn) = build_dom_obj_template(scope, child_proto)?;
    store_realm_html_tag_template(scope, rid, tag_id, tmpl, alloc_fn);
    Some(tmpl)
}

#[inline]
fn wrap_iframe_doc_fragment_nid_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    if nid < 0 {
        return None;
    }
    let alloc_fn = get_cached_doc_alloc(scope, this, 0).or_else(|| {
        let global = scope.get_current_context().global(scope);
        let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
        let hp = prop_obj(scope, top_g, "DocumentFragment")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)?;
        build_and_cache_doc_alloc(scope, top_g, this, 0, hp)
    })?;
    let el = alloc_fn.new_instance(scope, &[])?;
    stamp_dom_packed(el, Some(nid), DOM_BRAND_FRAGMENT);
    finish_new_iframe_node(scope, this, nid, rid, el);
    Some(el)
}

#[inline]
fn create_iframe_doc_fragment_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
) -> Option<Local<'s, v8::Object>> {
    let nid = with_fast_dom_tree(scope, |h| h.create_document_fragment())?;
    wrap_iframe_doc_fragment_nid_fast(scope, this, rid, nid)
}

#[inline]
fn try_create_known_html_in_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
    tag_id: u8,
    lower_tag: &str,
) -> Option<Local<'s, v8::Object>> {
    if tag_id == 0 {
        return None;
    }
    if matches!(tag_id, HTML_TAG_FORM | HTML_TAG_SELECT) {
        return extra::try_create_form_or_select_in_iframe(scope, this, rid, tag_id);
    }
    let tmpl = cached_realm_html_tag_template(scope, rid, tag_id)
        .or_else(|| build_and_cache_realm_html_tag_template(scope, this, rid, tag_id, lower_tag))?;
    let nid = with_fast_dom_tree(scope, |h| h.create_known_html_element(tag_id))?;
    if nid < 0 {
        return None;
    }
    let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, tag_id);
    let el = alloc_dom_node_from_template(scope, tmpl, nid, brand)?;
    finish_new_iframe_node(scope, this, nid, rid, el);
    if tag_id == HTML_TAG_TEMPLATE
        && let Some(content_nid) = with_fast_dom_tree(scope, |h| h.template_contents(nid))
        && let Some(frag) = wrap_iframe_doc_fragment_nid_fast(scope, this, rid, content_nid)
    {
        let global = scope.get_current_context().global(scope);
        let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
        let this_l = Local::new(scope, this);
        let tpl_doc =
            crate::webidl::html::htmlelem_sub::appropriate_template_owner_doc(scope, top_g, this_l);
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, frag, "_templateHost", el.into());
        let pk = priv_key_bytes(scope, PRIV_OWNER_DOC);
        let _ = frag.set_private(scope, pk, tpl_doc.into());
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            el,
            "_templateContent",
            frag.into(),
        );
    }
    Some(el)
}

#[inline]
fn is_extra_plain_html_tag(lower: &str) -> bool {
    matches!(
        lower,
        "acronym"
            | "big"
            | "center"
            | "nobr"
            | "noembed"
            | "noframes"
            | "plaintext"
            | "rb"
            | "rp"
            | "rt"
            | "rtc"
            | "ruby"
            | "strike"
            | "tt"
    )
}

#[inline]
fn try_create_plain_html_elem_in_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
    lower_tag: &str,
) -> Option<Local<'s, v8::Object>> {
    let tmpl = cached_realm_html_tag_template(scope, rid, HTML_TAG_PLAIN_SLOT).or_else(|| {
        build_and_cache_realm_html_tag_template(scope, this, rid, HTML_TAG_PLAIN_SLOT, "section")
    })?;
    let nid = with_fast_dom_tree(scope, |h| h.create_element(lower_tag, HTML_NS))?;
    if nid < 0 {
        return None;
    }
    let el = alloc_dom_node_from_template(scope, tmpl, nid, DOM_BRAND_ELEMENT | DOM_BRAND_HTML)?;
    finish_new_iframe_node(scope, this, nid, rid, el);
    Some(el)
}

const PRIV_DOC_PROTO: &[u8] = b"diting#g:docProto";

#[inline]
fn iframe_root_quick_match(scope: &v8::PinScope<'_, '_>, root_nid: i32, sel: &str) -> Option<bool> {
    let b = sel.as_bytes();
    if b.is_empty() || !sel.is_ascii() {
        return None;
    }
    if b.iter().any(|&c| {
        matches!(
            c,
            b' ' | b'\t'
                | b'\n'
                | b'\r'
                | b'\x0C'
                | b','
                | b':'
                | b'['
                | b']'
                | b'*'
                | b'>'
                | b'+'
                | b'~'
                | b'\\'
                | b'|'
                | b'('
                | b')'
        )
    }) {
        return None;
    }
    if let Some(id_want) = sel.strip_prefix('#') {
        if id_want.is_empty() || id_want.as_bytes().iter().any(|&c| c == b'.' || c == b'#') {
            return None;
        }
        return with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let node = rv.get(diting_dom::NodeId::new(root_nid as u32))?;
            let Some(attr_id) = node.get_attribute("id") else {
                return Some(false);
            };
            if h.0.is_quirks() {
                return Some(attr_id.eq_ignore_ascii_case(id_want));
            }
            Some(attr_id == id_want)
        })
        .flatten();
    }
    if let Some(cls_want) = sel.strip_prefix('.') {
        if cls_want.is_empty() || cls_want.as_bytes().iter().any(|&c| c == b'.' || c == b'#') {
            return None;
        }
        return with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let node = rv.get(diting_dom::NodeId::new(root_nid as u32))?;
            let Some(attr_cls) = node.get_attribute("class") else {
                return Some(false);
            };
            let quirks = h.0.is_quirks();
            Some(attr_cls.split([' ', '\t', '\n', '\r', '\x0C']).any(|tok| {
                if quirks {
                    tok.eq_ignore_ascii_case(cls_want)
                } else {
                    tok == cls_want
                }
            }))
        })
        .flatten();
    }
    if b[0].is_ascii_alphabetic()
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let el = rv
                .get(diting_dom::NodeId::new(root_nid as u32))?
                .as_element()?;
            let loc = el.local.as_str();
            if h.0.is_xml_document() {
                Some(loc == sel)
            } else {
                Some(loc.eq_ignore_ascii_case(sel))
            }
        })
        .flatten();
    }
    None
}

pub(super) fn iframe_root_matches_fast(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
    root_nid: Option<i32>,
    sel_v: Local<'_, v8::Value>,
    sel_str: &str,
) -> bool {
    if let Some(nid) = root_nid.filter(|&n| n >= 0) {
        if let Some(hit) = iframe_root_quick_match(scope, nid, sel_str) {
            return hit;
        }
        if let Some(hit) =
            crate::webidl::dom::domcore_query_fast::matches_fast_in_scope(scope, nid, sel_str)
        {
            return hit;
        }
        if !sel_str.as_bytes().contains(&b':') {
            return crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.matches_selector(nid, sel_str)
            })
            .and_then(Result::ok)
            .unwrap_or(false);
        }
    }
    v8::tc_scope!(let tc, scope);
    let m = call_method(tc, root, "matches", &[sel_v]).is_some_and(|v| v.boolean_value(tc));
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    m
}

/// Wrap `nid_i` from either the top context or a child iframe context without
/// instantiating top-context `DomWrapperTable` templates inside a child context.
#[inline]
pub(crate) fn wrap_nid_in_top_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid_i: i32,
) -> Local<'s, v8::Value> {
    if let Some(obj) = wrapper_get_fast(scope, nid_i) {
        return obj.into();
    }
    let cur_ctx = scope.get_current_context();
    let cur_g = cur_ctx.global(scope);
    let top_g = iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    if let Some(top_ctx) = top_g.get_creation_context(scope).filter(|c| *c != cur_ctx) {
        let cscope = &mut v8::ContextScope::new(scope, top_ctx);
        crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(cscope, top_g, nid_i)
    } else {
        crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, top_g, nid_i)
    }
}

pub(super) fn handle_iframe_doc_get_elem_by_id(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    rv.set_null();
    let arg0 = args.get(0);
    let mut id_buf = [0u8; 128];
    let id_owned: String;
    let id: &str = if let Ok(s) = Local::<v8::String>::try_from(arg0) {
        if s.length() == 0 {
            return;
        }
        if let Some(a) = v8_str_ascii_fast(scope, s, &mut id_buf) {
            a
        } else {
            id_owned = s.to_rust_string_lossy(scope);
            &id_owned
        }
    } else {
        id_owned = arg0.to_rust_string_lossy(scope);
        &id_owned
    };
    if id.is_empty() {
        return;
    }
    if let Some(Some(nid)) = super::iframe_doc_get_element_by_id_nid(scope, this, id) {
        rv.set(wrap_nid_in_top_ctx(scope, nid.raw() as i32));
    }
}

pub(super) fn handle_iframe_doc_query_selector(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    is_all: bool,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let name = if is_all {
        "querySelectorAll"
    } else {
        "querySelector"
    };
    if args.length() < 1 {
        let msg = format!(
            "Failed to execute '{name}' on 'Document': 1 argument required, but only 0 present."
        );
        crate::webidl::svg::svg_values::throw_type_in_realm(scope, this, &msg);
        return;
    }
    let Some(sel_s) = crate::webidl::dom::domcore_elem_query::arg_as_v8_string(scope, args.get(0))
    else {
        return;
    };
    let Some(root) = iframe_doc_root_obj_fast(scope, this) else {
        return;
    };
    let mut sel_buf = [0u8; 256];
    let sel_owned: String;
    let sel_str: &str = match v8_str_ascii_fast(scope, sel_s, &mut sel_buf) {
        Some(a) => a,
        None => {
            sel_owned = sel_s.to_rust_string_lossy(scope);
            &sel_owned
        }
    };
    if sel_str.as_bytes().contains(&b':') && sel_str.trim() == ":root" {
        if !is_all {
            rv.set(root.into());
        } else {
            let global = scope.get_current_context().global(scope);
            let top_g =
                iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
            let arr = v8::Array::new(scope, 1);
            arr.set_index(scope, 0, root.into());
            if let Some(nl) = super::wrap_iframe_nodelist(scope, global, this, top_g, arr) {
                rv.set(nl);
            }
        }
        return;
    }
    let root_nid = iframe_doc_root_nid_fast(scope, this);
    let root_matches = iframe_root_matches_fast(scope, root, root_nid, sel_s.into(), sel_str);
    if !is_all && root_matches {
        rv.set(root.into());
        return;
    }
    // Zero-global direct path for `iframe.contentDocument.querySelector(...)`
    // on non-pseudo selectors (hot in NewsSite-Next / NewsSite-Nuxt / PerfD).
    if !is_all
        && let Some(rnid) = root_nid.filter(|&n| n >= 0)
        && !sel_str.as_bytes().contains(&b':')
    {
        let Some(res) = crate::webidl::dom::domcore_elem_query::query_selector_hit_in_scope(
            scope, rnid, sel_str,
        ) else {
            rv.set_null();
            return;
        };
        let hit_opt = match res {
            Ok(h) => h,
            Err(msg) => {
                crate::webidl::dom::domcore_node::throw_dom_in_node_realm(
                    scope,
                    root,
                    &msg,
                    "SyntaxError",
                );
                return;
            }
        };
        let Some(hit) = hit_opt else {
            rv.set_null();
            return;
        };
        if hit.is_script {
            let global = scope.get_current_context().global(scope);
            let top_g =
                iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
            if let Some((ceil, map_v)) =
                crate::webidl::dom::domcore_elem_query::parser_script_filter(scope, top_g)
            {
                let id_v: Local<v8::Value> = v8::Integer::new(scope, hit.nid).into();
                if crate::webidl::dom::domcore_elem_query::parser_map_idx(scope, map_v, id_v)
                    .is_some_and(|idx| idx > ceil)
                {
                    if let Some(nl) = call_method(scope, root, "querySelectorAll", &[sel_s.into()])
                        .and_then(as_obj)
                    {
                        rv.set(
                            nl.get_index(scope, 0)
                                .filter(|v| v.boolean_value(scope))
                                .unwrap_or_else(|| v8::null(scope).into()),
                        );
                    }
                    return;
                }
            }
        }
        rv.set(crate::webidl::dom::domcore_elem_query::wrap_query_hit_fast(
            scope, hit,
        ));
        return;
    }
    let global = scope.get_current_context().global(scope);
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let res = if let Some(rnid) = root_nid {
        let rnid_v: Local<v8::Value> = v8::Integer::new(scope, rnid).into();
        if is_all {
            crate::webidl::dom::domcore_elem_query::query_selector_all_on(
                scope,
                top_g,
                root,
                rnid_v,
                sel_s.into(),
            )
        } else {
            crate::webidl::dom::domcore_elem_query::query_selector_on(
                scope,
                top_g,
                root,
                rnid_v,
                sel_s.into(),
            )
        }
    } else {
        call_method(scope, root, name, &[sel_s.into()])
    };
    if let Some(r) = res {
        if is_all
            && root_matches
            && let Some(ro) = as_obj(r)
            && let Some(nl) = super::prepend_root_nodelist(scope, global, this, top_g, root, ro)
        {
            rv.set(nl);
            return;
        }
        rv.set(r);
    }
}

pub(super) fn handle_iframe_doc_by_tag_name(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let Some(root) = iframe_doc_root_obj_fast(scope, this) else {
        return;
    };
    let arg0 = args.get(0);
    let mut tag_buf = [0u8; 64];
    let tag_owned: String;
    let tag_s: &str = if let Ok(s) = Local::<v8::String>::try_from(arg0) {
        if let Some(a) = v8_str_ascii_fast(scope, s, &mut tag_buf) {
            a
        } else {
            tag_owned = s.to_rust_string_lossy(scope);
            &tag_owned
        }
    } else {
        tag_owned = arg0.to_rust_string_lossy(scope);
        &tag_owned
    };
    let include_root = tag_s == "*" || tag_s.eq_ignore_ascii_case("html");
    if let Some(r) = call_method(scope, root, "querySelectorAll", &[arg0]) {
        if include_root && let Some(ro) = as_obj(r) {
            let global = scope.get_current_context().global(scope);
            let top_g =
                iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
            if let Some(nl) = super::prepend_root_nodelist(scope, global, this, top_g, root, ro) {
                rv.set(nl);
                return;
            }
        }
        rv.set(r);
    }
}

#[inline(never)]
fn iframe_doc_create_slow(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    op: i32,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    let mname = match op {
        7 => "createElement",
        8 => "createElementNS",
        9 => "createTextNode",
        10 => "createComment",
        11 => "createDocumentFragment",
        _ => "createEvent",
    };
    let res = if op == 7 || op == 8 {
        let doc_proto = priv_get_obj(scope, global, PRIV_DOC_PROTO).or_else(|| {
            let dp = prop_obj(scope, global, "Document")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)?;
            priv_set(scope, global, PRIV_DOC_PROTO, dp.into());
            Some(dp)
        });
        doc_proto
            .and_then(|dp| get_prop(scope, dp, mname))
            .and_then(as_fn)
            .and_then(|f| {
                if op == 8 {
                    if args.length() >= 3 {
                        f.call(scope, this.into(), &[args.get(0), args.get(1), args.get(2)])
                    } else {
                        f.call(scope, this.into(), &[args.get(0), args.get(1)])
                    }
                } else if args.length() >= 2 {
                    f.call(scope, this.into(), &[args.get(0), args.get(1)])
                } else {
                    f.call(scope, this.into(), &[args.get(0)])
                }
            })
    } else {
        prop_obj(scope, global, "document").and_then(|doc| match op {
            11 => call_method(scope, doc, mname, &[]),
            _ => call_method(scope, doc, mname, &[args.get(0)]),
        })
    };
    if let Some(r) = res {
        if let Some(ro) = as_obj(r) {
            let already_owned = (op == 7 || op == 8) && owner_doc_get(scope, ro.into()).is_some();
            if (7..=11).contains(&op) && !already_owned {
                crate::webidl::core::v8_util::owner_doc_set(scope, global, ro.into(), this.into());
                let rid = iframe_proto::doc_realm_id(scope, this);
                if rid != 0
                    && let Some(nid) = dom_node_nid(scope, ro).filter(|&n| n >= 0)
                {
                    record_node_creation_realm(scope, nid, rid);
                }
            }
            if !already_owned {
                let top_g =
                    iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
                if let Some(win) =
                    iframe_fast_doc_win(scope, this).or_else(|| prop_obj(scope, this, "_win"))
                {
                    iframe_proto::reproto_host_obj_to_iframe(scope, top_g, win, ro);
                } else {
                    let rid = iframe_proto::doc_realm_id(scope, this);
                    if rid != 0 {
                        iframe_proto::reproto_host_obj_to_realm(scope, top_g, rid, ro);
                    }
                }
            }
        }
        rv.set(r);
    }
}

#[inline]
fn iframe_doc_cer_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(cer) = priv_get_obj(scope, this, PRIV_IFRAME_CER) {
        return Some(cer);
    }
    let cer = prop_obj(scope, this, "_customElementRegistry")?;
    priv_set(scope, this, PRIV_IFRAME_CER, cer.into());
    Some(cer)
}

#[inline]
fn can_skip_ce_bind(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    if cached_ce_binds_ever_fast(scope) == Some(false) {
        return true;
    }
    if let Some(cer) = priv_get_obj(scope, this, PRIV_IFRAME_CER) {
        return !cer_has_extends(scope, cer);
    }
    if crate::webidl::dom::custom_elements_core::iframe_doc_can_skip_ce_for_known_tag(scope, this) {
        if let Some(cer) = prop_obj(scope, this, "_customElementRegistry") {
            priv_set(scope, this, PRIV_IFRAME_CER, cer.into());
        }
        return true;
    }
    let global = scope.get_current_context().global(scope);
    get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()))
}

#[inline]
fn iframe_doc_has_no_ce_defs_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> bool {
    iframe_doc_cer_fast(scope, this).is_some_and(|cer| !cer_has_defs(scope, cer))
}

pub(super) fn handle_iframe_doc_create_op(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    op: i32,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    match op {
        7 => {
            if args.length() >= 1 && args.get(1).is_null_or_undefined() {
                let fast_info = iframe_fast_doc_is_html_and_rid(scope, this);
                let is_html = match fast_info {
                    Some((h, _)) => h,
                    None => priv_get_bool(scope, this, PRIV_IFRAME_IS_HTML),
                };
                if is_html && let Ok(ts) = Local::<v8::String>::try_from(args.get(0)) {
                    let mut raw_buf = [0u8; 64];
                    if let Some(raw) = v8_str_ascii_fast(scope, ts, &mut raw_buf)
                        && !raw.is_empty()
                    {
                        let mut low_buf = [0u8; 64];
                        let lower = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
                            for (d, &s) in low_buf[..raw.len()].iter_mut().zip(raw.as_bytes()) {
                                *d = s.to_ascii_lowercase();
                            }
                            std::str::from_utf8(&low_buf[..raw.len()]).unwrap_or(raw)
                        } else {
                            raw
                        };
                        let tag_id = known_html_tag_id(lower);
                        if tag_id != 0 {
                            if can_skip_ce_bind(scope, this) {
                                let rid = match fast_info {
                                    Some((_, r)) if r != 0 => r,
                                    _ => doc_realm_id_fast(scope, this),
                                };
                                if rid != 0
                                    && let Some(el) = try_create_known_html_in_iframe(
                                        scope, this, rid, tag_id, lower,
                                    )
                                {
                                    rv.set(el.into());
                                    return;
                                }
                            }
                        } else if !lower.as_bytes().contains(&b':') {
                            let is_plain_ce = is_valid_ce_name(lower)
                                && iframe_doc_has_no_ce_defs_fast(scope, this);
                            let is_extra_plain = !is_plain_ce
                                && is_extra_plain_html_tag(lower)
                                && can_skip_ce_bind(scope, this);
                            if is_plain_ce || is_extra_plain {
                                let rid = match fast_info {
                                    Some((_, r)) if r != 0 => r,
                                    _ => doc_realm_id_fast(scope, this),
                                };
                                if rid != 0
                                    && let Some(el) = try_create_plain_html_elem_in_iframe(
                                        scope, this, rid, lower,
                                    )
                                {
                                    rv.set(el.into());
                                    return;
                                }
                            } else if !is_valid_ce_name(lower) && can_skip_ce_bind(scope, this) {
                                let rid = match fast_info {
                                    Some((_, r)) if r != 0 => r,
                                    _ => doc_realm_id_fast(scope, this),
                                };
                                let lower_v8 = (lower.as_ptr() == raw.as_ptr()).then_some(ts);
                                if rid != 0
                                    && let Some(el) = extra::try_create_unknown_html_in_iframe(
                                        scope, this, rid, lower, lower_v8,
                                    )
                                {
                                    rv.set(el.into());
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
        8 => {
            if args.length() >= 2
                && args.get(2).is_null_or_undefined()
                && let Ok(ns_s) = Local::<v8::String>::try_from(args.get(0))
                && let Ok(tag_s) = Local::<v8::String>::try_from(args.get(1))
            {
                let mut ns_buf = [0u8; 40];
                let mut tag_buf = [0u8; 64];
                if let (Some(ns_str), Some(tag_str)) = (
                    v8_str_ascii_fast(scope, ns_s, &mut ns_buf),
                    v8_str_ascii_fast(scope, tag_s, &mut tag_buf),
                ) {
                    if ns_str == SVG_NS {
                        if can_skip_ce_bind(scope, this)
                            && let Some(svg_idx) = known_svg_tag_index(tag_str)
                        {
                            let rid = doc_realm_id_fast(scope, this);
                            if rid != 0 {
                                let slot = (svg_idx + 1) as u32;
                                let alloc_opt =
                                    get_cached_doc_alloc(scope, this, slot).or_else(|| {
                                        let global = scope.get_current_context().global(scope);
                                        let hp = resolve_svg_host_proto(scope, global, tag_s)?;
                                        build_and_cache_doc_alloc(scope, global, this, slot, hp)
                                    });
                                if let Some(alloc_fn) = alloc_opt
                                    && let Some(nid) = with_fast_dom_tree(scope, |h| {
                                        create_known_svg_element(h.0, svg_idx)
                                    })
                                    && nid >= 0
                                    && let Some(el) = alloc_fn.new_instance(scope, &[])
                                {
                                    stamp_dom_packed(
                                        el,
                                        Some(nid),
                                        DOM_BRAND_ELEMENT | DOM_BRAND_SVG,
                                    );
                                    finish_new_iframe_node(scope, this, nid, rid, el);
                                    rv.set(el.into());
                                    return;
                                }
                            }
                        }
                    } else if ns_str == HTML_NS && !tag_str.is_empty() {
                        let tag_id = known_html_tag_id(tag_str);
                        if tag_id != 0 {
                            if can_skip_ce_bind(scope, this) {
                                let rid = doc_realm_id_fast(scope, this);
                                if rid != 0
                                    && let Some(el) = try_create_known_html_in_iframe(
                                        scope, this, rid, tag_id, tag_str,
                                    )
                                {
                                    rv.set(el.into());
                                    return;
                                }
                            }
                        } else if !tag_str.as_bytes().contains(&b':')
                            && is_valid_ce_name(tag_str)
                            && iframe_doc_has_no_ce_defs_fast(scope, this)
                        {
                            let rid = doc_realm_id_fast(scope, this);
                            if rid != 0
                                && let Some(el) =
                                    try_create_plain_html_elem_in_iframe(scope, this, rid, tag_str)
                            {
                                rv.set(el.into());
                                return;
                            }
                        }
                    }
                }
            }
        }
        9 | 10 => {
            if args.length() >= 1 {
                let rid = doc_realm_id_fast(scope, this);
                if rid != 0 {
                    let is_text = op == 9;
                    let leaf_slot = usize::from(is_text);
                    let ctor_name = if is_text { "Text" } else { "Comment" };
                    let tmpl_opt =
                        cached_realm_leaf_template(scope, rid, leaf_slot).or_else(|| {
                            build_and_cache_realm_leaf_template(
                                scope, this, rid, leaf_slot, ctor_name,
                            )
                        });
                    if let Some(tmpl) = tmpl_opt {
                        let arg0 = args.get(0);
                        let Some(ts) = Local::<v8::String>::try_from(arg0)
                            .ok()
                            .or_else(|| arg0.to_string(scope))
                        else {
                            return;
                        };
                        let nid_opt = if ts.length() == 0 {
                            with_fast_dom_tree(scope, |h| {
                                if is_text {
                                    h.create_text_node("")
                                } else {
                                    h.create_comment_node("")
                                }
                            })
                        } else {
                            let mut ascii_buf = [0u8; 256];
                            let mut cow_buf = [MaybeUninit::<u8>::uninit(); 256];
                            let text_cow =
                                if let Some(a) = v8_str_ascii_fast(scope, ts, &mut ascii_buf) {
                                    std::borrow::Cow::Borrowed(a)
                                } else {
                                    ts.to_rust_cow_lossy(scope, &mut cow_buf)
                                };
                            with_fast_dom_tree(scope, |h| {
                                if is_text {
                                    h.create_text_node(&text_cow)
                                } else {
                                    h.create_comment_node(&text_cow)
                                }
                            })
                        };
                        if let Some(nid) = nid_opt
                            && nid >= 0
                            && let Some(el) = alloc_dom_node_from_template(
                                scope,
                                tmpl,
                                nid,
                                if is_text {
                                    DOM_BRAND_TEXT
                                } else {
                                    DOM_BRAND_COMMENT
                                },
                            )
                        {
                            finish_new_iframe_node(scope, this, nid, rid, el);
                            rv.set(el.into());
                            return;
                        }
                    }
                }
            }
        }
        11 => {
            let rid = doc_realm_id_fast(scope, this);
            if rid != 0
                && let Some(el) = create_iframe_doc_fragment_fast(scope, this, rid)
            {
                rv.set(el.into());
                return;
            }
        }
        12 => {
            if let Some(ev) = extra::try_create_event_in_iframe(scope, this, args) {
                rv.set(ev.into());
                return;
            }
        }
        _ => {}
    }
    iframe_doc_create_slow(scope, this, op, args, rv);
}
