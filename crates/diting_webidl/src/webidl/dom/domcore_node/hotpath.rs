//! Hot-path helpers for `Node` core accessors and foreign-document tracking.
//!
//! Keeps `domcore_node_d2.rs` under the god-file ratchet while eliminating
//! repeated JS `parentNode` / `WeakMap.get` walks and secondary `Function::call`
//! trampolines on common DOM reads.

use v8::{Local, ReturnValue};

use super::{is_foreign_doc_connected_v2, istr, nid_i32, nid_val, wrap_elem};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};

/// No foreign document has ever been created or assigned in this realm.
pub(crate) const FOREIGN_DOC_NONE: i32 = 0;
/// Only detached foreign documents exist (iframes, `<template>` inert docs,
/// `DOMParser` docs) — none attach nodes to a second `DomTree` `Document`.
pub(crate) const FOREIGN_DOC_DETACHED: i32 = 1;
/// A native second `DomTree` `Document` (`new Document()`, `createHTMLDocument()`,
/// `createDocument()`) or a foreign-owned `ShadowRoot` exists.
pub(crate) const FOREIGN_DOC_NATIVE: i32 = 2;

#[inline]
fn foreign_doc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:foreign_doc_state");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(crate) fn nl_tag_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:nl_tag");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(crate) fn foreign_doc_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<i32> {
    if let Some((fs, _)) = crate::dom_wrapper::cached_realm_doc_flags(scope)
        && fs >= 0
    {
        return Some(i32::from(fs));
    }
    let pk = foreign_doc_priv_key(scope);
    let val = global
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope));
    if let Some(level) = val {
        crate::dom_wrapper::set_cached_foreign_doc_state(scope, level);
    }
    val
}

pub(crate) fn init_foreign_doc_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let pk = foreign_doc_priv_key(scope);
    if let Some(cur) = global
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
    {
        crate::dom_wrapper::set_cached_foreign_doc_state(scope, cur);
        return;
    }
    let z = v8::Integer::new(scope, FOREIGN_DOC_NONE);
    let _ = global.set_private(scope, pk, z.into());
    crate::dom_wrapper::set_cached_foreign_doc_state(scope, FOREIGN_DOC_NONE);
}

pub(crate) fn raise_foreign_doc_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    level: i32,
) {
    let pk = foreign_doc_priv_key(scope);
    let cur = global
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(FOREIGN_DOC_NONE);
    let next = cur.max(level);
    if level > cur {
        let v = v8::Integer::new(scope, level);
        let _ = global.set_private(scope, pk, v.into());
    }
    crate::dom_wrapper::set_cached_foreign_doc_state(scope, next);
}

#[inline]
pub(super) fn host_or_op_is_connected(
    scope: &mut v8::PinScope<'_, '_>,
    nid: Local<'_, v8::Value>,
) -> Option<bool> {
    let nid_i = nid.int32_value(scope)?;
    crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(nid_i))
}

/// Allocate a normal (non-internalized) V8 string for arbitrary DOM text or
/// attribute values, fast-pathing the empty string without allocation.
#[inline]
pub(crate) fn v8_text_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if s.is_empty() {
        return v8::String::empty(scope);
    }
    v8::String::new(scope, s).unwrap_or_else(|| v8_str(scope, s))
}

#[inline]
fn main_doc_is_html_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:main_doc_is_html");
    v8::Private::for_api(scope, Some(k))
}

/// Fast-path HTML-vs-XML classification for the realm's main `document`.
/// Lazily caches the immutable result in a private slot on `global` once a
/// live `LayoutStyleHost` is active (never persisted during snapshot bake).
#[inline]
pub(crate) fn main_doc_is_html_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if let Some((_, mh)) = crate::dom_wrapper::cached_realm_doc_flags(scope)
        && mh >= 0
    {
        return mh != 0;
    }
    let pk = main_doc_is_html_priv_key(scope);
    if let Some(v) = global.get_private(scope, pk)
        && v.is_boolean()
    {
        let is_html = v.is_true();
        crate::dom_wrapper::set_cached_main_doc_is_html(scope, is_html);
        return is_html;
    }
    let dk = istr(scope, b"document");
    let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let is_html = crate::webidl::dom::live_collections::is_html_document(scope, doc);
    if crate::layout_host::has_layout_host(scope) {
        let bv = v8::Boolean::new(scope, is_html);
        let _ = global.set_private(scope, pk, bv.into());
        crate::dom_wrapper::set_cached_main_doc_is_html(scope, is_html);
    }
    is_html
}

/// Zero-`LayoutStyleHost` / zero-`String`-allocation `Element.prototype.tagName` for
/// known HTML elements carrying `KNOWN_HTML_TAG_ID` in `InternalField(1)`.
/// Falls back to `elem_tag_name_fast` for SVG/MathML/custom/prefixed elements.
#[inline]
pub(crate) fn elem_tag_name_v8_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    known_brand: Option<i32>,
) -> Option<Local<'s, v8::String>> {
    elem_tag_name_v8_fast_with_nid(scope, this, known_brand, None)
}

#[inline]
pub(crate) fn elem_tag_name_v8_fast_with_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    known_brand: Option<i32>,
    known_nid: Option<i32>,
) -> Option<Local<'s, v8::String>> {
    let brand = known_brand
        .or_else(|| crate::dom_wrapper::dom_node_brand_fast(this))
        .or_else(|| crate::dom_wrapper::dom_node_brand(scope, this));
    if let Some(b) = brand {
        let tag_id = crate::dom_wrapper::dom_brand_tag_id(b);
        if tag_id != 0 {
            if let Some(s) = crate::dom_wrapper::cached_html_tag_str_if_main(scope, tag_id) {
                return Some(s);
            }
            let global = scope.get_current_context().global(scope);
            let fstate = foreign_doc_state(scope, global);
            if fstate == Some(FOREIGN_DOC_NONE) {
                let doc_is_html = main_doc_is_html_fast(scope, global);
                return crate::dom_wrapper::cached_html_tag_str(scope, tag_id, doc_is_html);
            }
            if fstate == Some(FOREIGN_DOC_DETACHED)
                && let Some(nid) = known_nid.or_else(|| nid_i32(scope, this))
                && crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(nid))
                    == Some(true)
            {
                let doc_is_html = main_doc_is_html_fast(scope, global);
                return crate::dom_wrapper::cached_html_tag_str(scope, tag_id, doc_is_html);
            }
            let doc_is_html = match resolve_foreign_owner_doc(scope, global, this) {
                Some(od) => crate::webidl::dom::live_collections::is_html_document(scope, od),
                None => main_doc_is_html_fast(scope, global),
            };
            return crate::dom_wrapper::cached_html_tag_str(scope, tag_id, doc_is_html);
        }
    }
    let global = scope.get_current_context().global(scope);
    let tag = elem_tag_name_fast(scope, global, this)?;
    Some(if tag.is_empty() {
        v8::String::empty(scope)
    } else {
        v8_str(scope, &tag)
    })
}

/// Fast-path `Element.prototype.tagName` using `LayoutStyleHost::tag_name_for_doc`,
/// avoiding `namespaceURI`, `ownerDocument`, `contentType`, and `_OPS` calls.
/// Returns `None` when `LayoutStyleHost` is absent or `this` has no numeric `_nid`.
#[inline]
pub(crate) fn elem_tag_name_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<String> {
    let nid = nid_i32(scope, this)?;
    let fstate = foreign_doc_state(scope, global);
    if fstate == Some(FOREIGN_DOC_NONE) {
        let doc_is_html = if let Some((_, mh)) = crate::dom_wrapper::cached_realm_doc_flags(scope) {
            if mh >= 0 { Some(mh != 0) } else { None }
        } else {
            None
        };
        if let Some(doc_is_html) = doc_is_html {
            return crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.tag_name_for_doc(nid, doc_is_html)
            });
        }
        // Check LayoutStyleHost is active before touching `global.document`.
        if !crate::layout_host::has_layout_host(scope) {
            return None;
        }
        let doc_is_html = main_doc_is_html_fast(scope, global);
        return crate::dom_direct::with_dom_tree_ref(scope, |h| {
            h.tag_name_for_doc(nid, doc_is_html)
        });
    }
    if fstate == Some(FOREIGN_DOC_DETACHED) {
        if let Some((_, mh)) = crate::dom_wrapper::cached_realm_doc_flags(scope) {
            if mh >= 0 {
                let main_html = mh != 0;
                let direct = crate::dom_direct::with_dom_tree_ref(scope, |h| {
                    h.is_connected(nid)
                        .then(|| h.tag_name_for_doc(nid, main_html))
                })?;
                if let Some(tag) = direct {
                    return Some(tag);
                }
            } else if crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(nid))? {
                let doc_is_html = main_doc_is_html_fast(scope, global);
                return crate::dom_direct::with_dom_tree_ref(scope, |h| {
                    h.tag_name_for_doc(nid, doc_is_html)
                });
            }
        } else if crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(nid))? {
            let doc_is_html = main_doc_is_html_fast(scope, global);
            return crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.tag_name_for_doc(nid, doc_is_html)
            });
        }
    } else {
        if !crate::layout_host::has_layout_host(scope) {
            return None;
        }
    }
    let doc_is_html = match resolve_foreign_owner_doc(scope, global, this) {
        Some(od) => crate::webidl::dom::live_collections::is_html_document(scope, od),
        None => main_doc_is_html_fast(scope, global),
    };
    crate::dom_direct::with_dom_tree_ref(scope, |h| h.tag_name_for_doc(nid, doc_is_html))
}

#[inline]
pub(super) fn host_or_prop_node_type(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> i32 {
    if let Some(brand) = crate::dom_wrapper::dom_node_brand(scope, this) {
        let nt = crate::dom_wrapper::dom_brand_to_node_type(brand);
        if nt != 0 {
            return nt;
        }
    }
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0)
        && let Some(nt) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_type(nid)).filter(|&nt| nt != 0)
    {
        return nt;
    }
    get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

/// Fast-path main-document connectivity check for nodes carrying a numeric `_nid`.
///
/// - `Some(true)`: guaranteed connected to the main `document` (never a foreign doc).
/// - `Some(false)`: guaranteed disconnected (returned only when no foreign docs exist).
/// - `None`: caller must run the full foreign-document check.
#[inline]
pub(crate) fn main_doc_connected_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) -> Option<bool> {
    let fstate = foreign_doc_state(scope, global)?;
    if fstate > FOREIGN_DOC_DETACHED || !nid.is_number() {
        return None;
    }
    let conn = host_or_op_is_connected(scope, nid)?;
    if conn {
        Some(true)
    } else if fstate == FOREIGN_DOC_NONE {
        Some(false)
    } else {
        None
    }
}

#[inline]
pub(super) fn has_own_prop_bytes(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    let k = istr(scope, name);
    obj.has_own_property(scope, k.into()) == Some(true)
}

#[inline]
fn own_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    k_od: Local<'_, v8::Name>,
) -> Option<Local<'s, v8::Object>> {
    if obj.has_own_property(scope, k_od) != Some(true) {
        return None;
    }
    obj.get(scope, k_od.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[inline]
pub(crate) fn wrap_elem_fast_i32<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
) -> Local<'s, v8::Value> {
    if nid_i < 0 {
        return v8::null(scope).into();
    }
    if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i) {
        return hit.into();
    }
    let nid: Local<'s, v8::Value> = v8::Integer::new(scope, nid_i).into();
    wrap_elem(scope, global, nid)
}

pub(super) fn resolve_foreign_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let fstate = foreign_doc_state(scope, global);
    if fstate == Some(FOREIGN_DOC_NONE) {
        return None;
    }
    let start_i_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(start)
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, start));
    if let Some(start_i) = start_i_opt {
        match crate::dom_wrapper::iframe_fast_resolve_owner_doc(scope, start_i, fstate) {
            crate::dom_wrapper::FastOwnerDocResult::MainDoc => return None,
            crate::dom_wrapper::FastOwnerDocResult::ForeignDoc(doc) => return Some(doc),
            crate::dom_wrapper::FastOwnerDocResult::Slow {
                top_nid,
                saw_doc,
                start_is_doc_root,
                iframe_root_needs_doc,
            } => {
                let k_od: Local<v8::Name> = istr(scope, b"_ownerDoc").into();
                if iframe_root_needs_doc
                    && let Some(root_obj) = crate::dom_wrapper::wrapper_get_fast(scope, top_nid)
                    && let Some(doc) = own_owner_doc(scope, root_obj, k_od).or_else(|| {
                        crate::webidl::core::v8_util::owner_doc_get(scope, root_obj.into())
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    })
                {
                    crate::dom_wrapper::iframe_fast_set_doc_root_nid(scope, doc, top_nid);
                    return Some(doc);
                }
                if let Some(d) = own_owner_doc(scope, start, k_od) {
                    return Some(d);
                }
                if let Some(d) = crate::webidl::core::v8_util::owner_doc_get(scope, start.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    return Some(d);
                }
                if !start_is_doc_root {
                    if top_nid != start_i
                        && let Some(mut pn) =
                            crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(start_i))
                    {
                        for _ in 0..255 {
                            if pn < 0 {
                                break;
                            }
                            if let Some(node_obj) = crate::dom_wrapper::wrapper_get_fast(scope, pn)
                            {
                                if let Some(d) = own_owner_doc(scope, node_obj, k_od) {
                                    return Some(d);
                                }
                                if let Some(d) = crate::webidl::core::v8_util::owner_doc_get(
                                    scope,
                                    node_obj.into(),
                                )
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                {
                                    return Some(d);
                                }
                            }
                            if pn == top_nid {
                                break;
                            }
                            let Some(next_pn) =
                                crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(pn))
                            else {
                                break;
                            };
                            pn = next_pn;
                        }
                    }
                    if !saw_doc {
                        let rid = crate::dom_wrapper::node_creation_realm(scope, top_nid);
                        if rid != 0 {
                            if let Some(doc) =
                                crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid)
                            {
                                return Some(doc);
                            }
                            if let Some((_, Some(win))) =
                                crate::dom_wrapper::lookup_creation_realm(scope, rid)
                                && let Some(doc) = get_prop(scope, win, "document")
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                return Some(doc);
                            }
                        }
                    }
                    return None;
                }
            }
            crate::dom_wrapper::FastOwnerDocResult::Unavailable => {}
        }
    }

    let k_od: Local<v8::Name> = istr(scope, b"_ownerDoc").into();
    if let Some(d) = own_owner_doc(scope, start, k_od) {
        return Some(d);
    }
    if let Some(d) = crate::webidl::core::v8_util::owner_doc_get(scope, start.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(d);
    }

    let mut cur = get_prop(scope, start, "parentNode")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..255 {
        let node = cur?;
        if let Some(d) = own_owner_doc(scope, node, k_od) {
            return Some(d);
        }
        if let Some(d) = crate::webidl::core::v8_util::owner_doc_get(scope, node.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(d);
        }
        cur = get_prop(scope, node, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

/// Tag an installed getter or method on `np` with `diting:nl_tag` so
/// `cb_nodelevel_get` / `cb_nodelevel_method` can dispatch straight into Rust
/// without a second `v8::Function::call`.
fn tag_node_member(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    field: &[u8],
    tag: i32,
) {
    let k: Local<v8::Name> = v8_str(scope, name).into();
    let Some(desc) = np
        .get_own_property_descriptor(scope, k)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let fk = istr(scope, field);
    if let Some(fn_obj) = desc
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pk = nl_tag_priv_key(scope);
        let tv = v8::Integer::new(scope, tag);
        let _ = fn_obj.set_private(scope, pk, tv.into());
    }
}

pub(super) fn tag_node_getter(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    tag: i32,
) {
    tag_node_member(scope, np, name, b"get", tag);
}

pub(super) fn tag_node_setter(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    tag: i32,
) {
    tag_node_member(scope, np, name, b"set", tag);
}

pub(super) fn tag_node_method(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
    name: &str,
    tag: i32,
) {
    tag_node_member(scope, np, name, b"value", tag);
}

#[inline]
pub(super) fn node_type_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(brand) = crate::dom_wrapper::dom_node_brand(scope, this) {
        let nt = crate::dom_wrapper::dom_brand_to_node_type(brand);
        if nt != 0 {
            rv.set_int32(nt);
            return;
        }
    }
    let nt = nid_i32(scope, this)
        .and_then(|nid_i| crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_type(nid_i)))
        .unwrap_or(0);
    rv.set_int32(nt);
}

#[inline]
pub(super) fn node_name_get_impl_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    known_brand: Option<i32>,
    rv: &mut ReturnValue<v8::Value>,
) {
    node_name_get_impl_lazy_nid(scope, this, known_brand, None, rv);
}

#[inline]
fn node_name_get_impl_lazy_nid(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    known_brand: Option<i32>,
    known_nid: Option<i32>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let brand = known_brand.or_else(|| crate::dom_wrapper::dom_node_brand(scope, this));
    if let Some(b) = brand {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            if let Some(tag) = elem_tag_name_v8_fast_with_nid(scope, this, Some(b), known_nid) {
                rv.set(tag.into());
            } else {
                rv.set(v8::String::empty(scope).into());
            }
            return;
        }
        if (b & crate::dom_wrapper::DOM_BRAND_CDATA) != 0 {
            rv.set(istr(scope, b"#cdata-section").into());
            return;
        }
        if (b & crate::dom_wrapper::DOM_BRAND_TEXT) != 0 {
            rv.set(istr(scope, b"#text").into());
            return;
        }
        if (b & crate::dom_wrapper::DOM_BRAND_COMMENT) != 0 {
            rv.set(istr(scope, b"#comment").into());
            return;
        }
        if (b & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
            rv.set(istr(scope, b"#document").into());
            return;
        }
        if (b
            & (crate::dom_wrapper::DOM_BRAND_FRAGMENT | crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT))
            != 0
        {
            rv.set(istr(scope, b"#document-fragment").into());
            return;
        }
    }
    if let Some(nid) = nid_i32(scope, this)
        && let Some(res) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            if h.node_type(nid) == 1 {
                None
            } else {
                Some(h.node_name(nid))
            }
        })
    {
        match res {
            Some(name) => {
                rv.set(if name.is_empty() {
                    v8::String::empty(scope).into()
                } else {
                    v8_str(scope, &name).into()
                });
            }
            None => {
                if let Some(tag) = elem_tag_name_v8_fast(scope, this, brand) {
                    rv.set(tag.into());
                }
            }
        }
        return;
    }
    rv.set(v8::String::empty(scope).into());
}

#[inline]
pub(super) fn node_name_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    node_name_get_impl_lazy(scope, this, None, rv);
}

#[inline]
fn node_owner_doc_get_impl_nid(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    known_nid: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    let fstate = crate::dom_wrapper::cached_realm_doc_flags(scope)
        .filter(|&(fs, _)| fs >= 0)
        .map(|(fs, _)| i32::from(fs));
    if fstate == Some(FOREIGN_DOC_NONE) {
        if let Some(md) = crate::dom_wrapper::cached_main_doc_fast(scope) {
            rv.set(md.into());
            return;
        }
    } else if known_nid >= 0 {
        match crate::dom_wrapper::iframe_fast_resolve_owner_doc(scope, known_nid, fstate) {
            crate::dom_wrapper::FastOwnerDocResult::ForeignDoc(doc) => {
                rv.set(doc.into());
                return;
            }
            crate::dom_wrapper::FastOwnerDocResult::MainDoc => {
                if let Some(md) = crate::dom_wrapper::cached_main_doc_fast(scope) {
                    rv.set(md.into());
                    return;
                }
            }
            _ => {}
        }
    }
    let global = scope.get_current_context().global(scope);
    node_owner_doc_get_impl(scope, global, this, rv);
}

#[inline]
pub(super) fn node_owner_doc_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let hit = resolve_foreign_owner_doc(scope, global, this).map(Local::<v8::Value>::from);
    if let Some(d) = hit
        .or_else(|| crate::webidl::dom::dom_wrap_sel::cached_main_document(scope, global))
        .or_else(|| {
            let dk = istr(scope, b"document");
            global.get(scope, dk.into())
        })
    {
        rv.set(d);
    }
}

#[inline]
pub(super) fn node_is_connected_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, this));
    let Some(nid_i) = nid_opt else {
        rv.set_bool(false);
        return;
    };
    if let Some(conn) = crate::dom_wrapper::iframe_fast_node_is_connected(scope, nid_i) {
        rv.set_bool(conn);
        return;
    }
    rv.set_bool(is_foreign_doc_connected_v2(scope, global, this));
}

#[inline]
pub(crate) fn node_text_content_get_impl_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    known_brand: Option<i32>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(b) = known_brand {
        let nt = crate::dom_wrapper::dom_brand_to_node_type(b);
        if nt == 9 || nt == 10 {
            rv.set_null();
            return;
        }
        if nt != 0
            && let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0)
            && let Some(s) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.text_content(nid))
        {
            rv.set(v8_text_str(scope, &s).into());
            return;
        }
    }
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0)
        && let Some(res) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let nt = h.node_type(nid);
            if nt == 0 {
                None
            } else if nt == 9 || nt == 10 {
                Some(None)
            } else {
                Some(Some(h.text_content(nid)))
            }
        })
        .flatten()
    {
        match res {
            Some(s) => rv.set(v8_text_str(scope, &s).into()),
            None => rv.set_null(),
        }
        return;
    }
    let nt = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 || nt == 10 {
        rv.set_null();
    } else {
        rv.set(v8::String::empty(scope).into());
    }
}

#[inline]
pub(super) fn node_text_content_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    node_text_content_get_impl_lazy(scope, this, None, rv);
}

#[inline]
pub(super) fn node_value_get_impl_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    known_brand: Option<i32>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(b) = known_brand.or_else(|| crate::dom_wrapper::dom_node_brand(scope, this)) {
        let nt = crate::dom_wrapper::dom_brand_to_node_type(b);
        if nt != 0 && !matches!(nt, 3 | 4 | 7 | 8) {
            rv.set_null();
            return;
        }
    }
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0)
        && let Some(res) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let nt = h.node_type(nid);
            if nt == 0 {
                None
            } else if matches!(nt, 3 | 4 | 7 | 8) {
                Some(Some(h.text_content(nid)))
            } else {
                Some(None)
            }
        })
        .flatten()
    {
        match res {
            Some(s) => rv.set(v8_text_str(scope, &s).into()),
            None => rv.set_null(),
        }
        return;
    }
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if matches!(t, 3 | 4 | 7 | 8) {
        rv.set(v8::String::empty(scope).into());
    } else {
        rv.set_null();
    }
}

#[inline]
pub(super) fn node_value_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    node_value_get_impl_lazy(scope, this, None, rv);
}

#[inline]
fn wrap_node_lazy<'s>(scope: &mut v8::PinScope<'s, '_>, nid_i: i32) -> Local<'s, v8::Value> {
    if nid_i < 0 {
        return v8::null(scope).into();
    }
    if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i) {
        return hit.into();
    }
    let global = scope.get_current_context().global(scope);
    crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i)
}

#[inline]
pub(super) fn node_parent_node_get_elem_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid_i: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let realm_ptr = fp.realm_state.get();
        if !realm_ptr.is_null() {
            // SAFETY: `alive == true` guarantees `WebidlRealmState` is live.
            let st = unsafe { &*realm_ptr };
            if fp.foreign_doc_state.get() != 0 && st.dom_wrappers.borrow().is_doc_root_nid(nid_i) {
                node_parent_node_get_impl_lazy(scope, this, rv);
                return;
            }
            let p_opt = st
                .dom_tree
                .borrow()
                .as_ref()
                .map(|d| crate::dom_direct::DirectDom(d).parent_node(nid_i));
            if let Some(p) = p_opt {
                if p >= 0 {
                    if let Some(obj) =
                        crate::dom_wrapper::wrapper_get_from_tbl(scope, &st.dom_wrappers, p)
                    {
                        rv.set(obj.into());
                    } else {
                        rv.set(wrap_node_lazy(scope, p));
                    }
                } else {
                    rv.set_null();
                }
                return;
            }
        }
    }
    let no_foreign = matches!(
        crate::dom_wrapper::cached_realm_doc_flags(scope),
        Some((0, _))
    );
    if !no_foreign && crate::dom_wrapper::is_doc_root_nid(scope, nid_i) {
        node_parent_node_get_impl_lazy(scope, this, rv);
        return;
    }
    let addr = diting_runtime::isolate_identity(scope);
    if let Some(p) = crate::dom_direct::with_dom_tree_by_addr(addr, |h| h.parent_node(nid_i))
        .or_else(|| crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(nid_i)))
    {
        if p >= 0 {
            if let Some(hit) = crate::dom_wrapper::wrapper_get_fast_by_addr(scope, addr, p) {
                rv.set(hit.into());
            } else {
                rv.set(wrap_node_lazy(scope, p));
            }
        } else {
            rv.set_null();
        }
        return;
    }
    rv.set_null();
}

#[inline]
pub(super) fn node_parent_node_get_impl_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let no_foreign = matches!(
        crate::dom_wrapper::cached_realm_doc_flags(scope),
        Some((0, _))
    );
    if !no_foreign {
        let global = scope.get_current_context().global(scope);
        if foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE)
            && has_own_prop_bytes(scope, this, b"_isIframeDocRoot")
        {
            let k_ifr = istr(scope, b"_isIframeDocRoot");
            let is_live_root = this
                .get(scope, k_ifr.into())
                .is_some_and(|v| v.boolean_value(scope));
            let k_od = istr(scope, b"_ownerDoc");
            if let Some(od) = this
                .get(scope, k_od.into())
                .filter(|v| v.is_object() && !v.is_null())
            {
                if is_live_root {
                    rv.set(od);
                    return;
                }
                if let Ok(od_obj) = Local::<v8::Object>::try_from(od)
                    && crate::webidl::core::v8_util::prop_obj(scope, od_obj, "_root")
                        .is_some_and(|r| r.strict_equals(this.into()))
                    && nid_i32(scope, this)
                        .and_then(|nid_i| {
                            crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(nid_i))
                        })
                        .is_none_or(|p| p < 0)
                {
                    rv.set(od);
                    return;
                }
            }
        }
    }
    if let Some(nid_i) = nid_i32(scope, this)
        && let Some(p) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(nid_i))
    {
        if p >= 0 {
            rv.set(wrap_node_lazy(scope, p));
            return;
        }
        // `_IframeDocument` stores its DocumentType in `_doctype` rather than
        // a DomTree Document parent; return that owning iframe Document.
        if !no_foreign
            && host_or_prop_node_type(scope, this) == 10
            && let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            && get_prop(scope, od, "_doctype").is_some_and(|d| d.strict_equals(this.into()))
        {
            rv.set(od.into());
            return;
        }
        rv.set_null();
        return;
    }
    rv.set_null();
}

#[inline]
pub(super) fn node_parent_node_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    node_parent_node_get_impl_lazy(scope, this, rv);
}

#[inline]
fn node_parent_elem_get_impl_nid(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let realm_ptr = fp.realm_state.get();
        if !realm_ptr.is_null() {
            let st = unsafe { &*realm_ptr };
            let maybe_root =
                fp.foreign_doc_state.get() != 0 && st.dom_wrappers.borrow().is_doc_root_nid(nid);
            if !maybe_root {
                let p_opt = st.dom_tree.borrow().as_ref().map(|d| {
                    let h = crate::dom_direct::DirectDom(d);
                    let p = h.parent_node(nid);
                    if p >= 0 && h.node_type(p) == 1 { p } else { -1 }
                });
                if let Some(p) = p_opt {
                    if p >= 0 {
                        if let Some(obj) =
                            crate::dom_wrapper::wrapper_get_from_tbl(scope, &st.dom_wrappers, p)
                        {
                            rv.set(obj.into());
                        } else {
                            rv.set(wrap_node_lazy(scope, p));
                        }
                    } else {
                        rv.set_null();
                    }
                    return;
                }
            }
        }
    }
    let maybe_iframe_root = !matches!(
        crate::dom_wrapper::cached_realm_doc_flags(scope),
        Some((0, _))
    ) && crate::dom_wrapper::is_doc_root_nid(scope, nid);
    if !maybe_iframe_root
        && let Some(p) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let p = h.parent_node(nid);
            if p >= 0 && h.node_type(p) == 1 { p } else { -1 }
        })
    {
        if p >= 0 {
            rv.set(wrap_node_lazy(scope, p));
        } else {
            rv.set_null();
        }
        return;
    }
    if let Some(po) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && host_or_prop_node_type(scope, po) == 1
    {
        rv.set(po.into());
        return;
    }
    rv.set_null();
}

#[inline]
pub(super) fn node_parent_elem_get_impl_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nid) = nid_i32(scope, this) {
        node_parent_elem_get_impl_nid(scope, this, nid, rv);
        return;
    }
    if let Some(po) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && host_or_prop_node_type(scope, po) == 1
    {
        rv.set(po.into());
        return;
    }
    rv.set_null();
}

#[inline]
pub(super) fn node_parent_elem_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    node_parent_elem_get_impl_lazy(scope, this, rv);
}

#[inline]
pub(super) fn node_child_nodes_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nl) =
        crate::webidl::dom::live_collections::get_or_create_child_nodes(scope, global, this)
    {
        rv.set(nl);
    }
}

#[inline]
pub(super) fn node_rel_get_impl_nid(
    scope: &mut v8::PinScope<'_, '_>,
    nid_i: i32,
    mode: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let realm_ptr = fp.realm_state.get();
        if !realm_ptr.is_null() {
            let st = unsafe { &*realm_ptr };
            let rn_opt = st.dom_tree.borrow().as_ref().map(|d| {
                let h = crate::dom_direct::DirectDom(d);
                match mode {
                    0 => h.first_child(nid_i),
                    1 => h.last_child(nid_i),
                    2 => h.next_sibling(nid_i),
                    _ => h.prev_sibling(nid_i),
                }
            });
            if let Some(rn) = rn_opt {
                if rn >= 0 {
                    if let Some(obj) =
                        crate::dom_wrapper::wrapper_get_from_tbl(scope, &st.dom_wrappers, rn)
                    {
                        rv.set(obj.into());
                    } else {
                        rv.set(wrap_node_lazy(scope, rn));
                    }
                } else {
                    rv.set_null();
                }
                return;
            }
        }
    }
    if let Some(rn) = crate::dom_direct::with_dom_tree_ref(scope, |h| match mode {
        0 => h.first_child(nid_i),
        1 => h.last_child(nid_i),
        2 => h.next_sibling(nid_i),
        _ => h.prev_sibling(nid_i),
    }) {
        if rn >= 0 {
            rv.set(wrap_node_lazy(scope, rn));
        } else {
            rv.set_null();
        }
        return;
    }
    rv.set_null();
}

// mode: 0 = firstChild, 1 = lastChild, 2 = nextSibling, 3 = previousSibling
#[inline]
pub(super) fn node_rel_get_impl_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    mode: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nid_i) = nid_i32(scope, this) {
        if let Some(rn) = crate::dom_direct::with_dom_tree_ref(scope, |h| match mode {
            0 => h.first_child(nid_i),
            1 => h.last_child(nid_i),
            2 => h.next_sibling(nid_i),
            _ => h.prev_sibling(nid_i),
        }) {
            if rn >= 0 {
                rv.set(wrap_node_lazy(scope, rn));
                return;
            }
            // `_IframeDocument` links `_doctype` <-> `_root` as sibling children.
            if (mode == 2 || mode == 3)
                && !matches!(
                    crate::dom_wrapper::cached_realm_doc_flags(scope),
                    Some((0, _))
                )
            {
                if mode == 2 && host_or_prop_node_type(scope, this) == 10 {
                    if let Some(od) =
                        crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        && get_prop(scope, od, "_doctype")
                            .is_some_and(|d| d.strict_equals(this.into()))
                        && let Some(root) =
                            get_prop(scope, od, "_root").filter(|v| v.is_object() && !v.is_null())
                    {
                        rv.set(root);
                        return;
                    }
                } else if mode == 3 && has_own_prop_bytes(scope, this, b"_isIframeDocRoot") {
                    let k_od = istr(scope, b"_ownerDoc");
                    if let Some(od) = this
                        .get(scope, k_od.into())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        && get_prop(scope, od, "_root")
                            .is_some_and(|r| r.strict_equals(this.into()))
                        && let Some(dt) = get_prop(scope, od, "_doctype")
                            .filter(|v| v.is_object() && !v.is_null())
                    {
                        rv.set(dt);
                        return;
                    }
                }
            }
            rv.set_null();
            return;
        }
        rv.set_null();
        return;
    }
    rv.set_null();
}

#[inline]
pub(super) fn node_rel_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    mode: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    node_rel_get_impl_lazy(scope, this, mode, rv);
}

#[inline]
pub(super) fn node_has_child_nodes_impl(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0) {
        let ok = crate::dom_direct::with_dom_tree_ref(scope, |h| h.first_child(nid) >= 0)
            .unwrap_or(false);
        rv.set_bool(ok);
        return;
    }
    if get_prop(scope, this, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9)
        && get_prop(scope, this, "_iframeEl").is_some_and(|v| !v.is_undefined())
    {
        let has = get_prop(scope, this, "_root").is_some_and(|v| v.is_object() && !v.is_null())
            || get_prop(scope, this, "_doctype").is_some_and(|v| v.is_object() && !v.is_null());
        rv.set_bool(has);
        return;
    }
    let a1 = nid_val(scope, this);
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
        return;
    }
    rv.set_bool(false);
}

/// Direct Rust dispatch target for `cb_nodelevel_get` when the receiver is
/// already known to carry `DOM_BRAND_ELEMENT` (`known_nid`, `known_brand`),
/// avoiding the `Function::call` trampoline, duplicate IF reads, AND eager
/// `scope.get_current_context().global()`.
#[inline]
pub(crate) fn exec_node_getter_fast_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    known_nid: i32,
    known_brand: i32,
    tag: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    let is_elem = (known_brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0;
    match tag {
        1 => rv.set_int32(crate::dom_wrapper::dom_brand_to_node_type(known_brand)),
        2 => node_name_get_impl_lazy_nid(scope, this, Some(known_brand), Some(known_nid), rv),
        3 => node_owner_doc_get_impl_nid(scope, this, known_nid, rv),
        5 => node_parent_node_get_elem_fast(scope, this, known_nid, rv),
        6 => node_parent_elem_get_impl_nid(scope, this, known_nid, rv),
        7 => {
            if let Some(nl) =
                crate::webidl::dom::live_collections::get_or_create_child_nodes_fast(scope, this)
            {
                rv.set(nl);
            }
        }
        8 | 9 if !is_elem => rv.set_null(),
        8..=11 => node_rel_get_impl_nid(scope, known_nid, tag - 8, rv),
        12 => {
            if known_nid >= 0
                && let Some(s) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.text_content(known_nid))
            {
                rv.set(v8_text_str(scope, &s).into());
            } else {
                node_text_content_get_impl_lazy(scope, this, Some(known_brand), rv);
            }
        }
        13 => {
            if is_elem {
                rv.set_null();
            } else if known_nid >= 0
                && let Some(s) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.text_content(known_nid))
            {
                rv.set(v8_text_str(scope, &s).into());
            } else {
                node_value_get_impl_lazy(scope, this, Some(known_brand), rv);
            }
        }
        _ => {
            let global = scope.get_current_context().global(scope);
            exec_node_getter_fast(scope, global, this, tag, rv);
        }
    }
}

/// Direct Rust dispatch target for `cb_nodelevel_get` when the receiver uses
/// the base `Node.prototype` getter (eliminates the `Function::call` trampoline).
#[inline]
pub(crate) fn exec_node_getter_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    tag: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    match tag {
        1 => node_type_get_impl(scope, this, rv),
        2 => node_name_get_impl(scope, global, this, rv),
        3 => node_owner_doc_get_impl(scope, global, this, rv),
        4 => node_is_connected_get_impl(scope, global, this, rv),
        5 => node_parent_node_get_impl(scope, global, this, rv),
        6 => node_parent_elem_get_impl(scope, global, this, rv),
        7 => node_child_nodes_get_impl(scope, global, this, rv),
        8..=11 => node_rel_get_impl(scope, global, this, tag - 8, rv),
        12 => node_text_content_get_impl(scope, global, this, rv),
        13 => node_value_get_impl(scope, global, this, rv),
        _ => {}
    }
}

/// Direct Rust dispatch target for `cb_nodelevel_method` when the receiver uses
/// a tagged base `Node.prototype` method (e.g. `hasChildNodes`).
#[inline]
pub(crate) fn exec_node_method_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    tag: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    if tag == 14 {
        node_has_child_nodes_impl(scope, global, this, rv);
    }
}
