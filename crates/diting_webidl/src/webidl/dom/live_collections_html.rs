//! Live `HTMLCollection` query helpers (`children`, `getElementsByTagName`,
//! `getElementsByTagNameNS`, `getElementsByClassName`, `document.forms/images/links/scripts`)
//! split out of [`super::live_collections`].

use crate::webidl::core::v8_util::{
    as_obj, priv_call, priv_key, prop_i32, prop_obj, prop_str, prop_str_lossy, set_prop_str,
};
use v8::Local;

use super::dom_wrap_sel::wrap_nid_fast;
use super::domcore_node::{nid_val, wrap_elem};
use super::live_collections::{
    is_html_ns, live_cache_stamp, live_children_of, read_cached_array, store_cached_array,
    vec_to_v8_array,
};
use super::live_collections_native::{owner_is_html_doc_fast, owner_is_quirks_fast};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

/// Resolved `DomTree` root for a live collection or fragment query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DomQueryRoot {
    /// Walk `DomTree` starting at `nid` (testing `nid` itself iff `include_root`
    /// is true, e.g. `_IframeDocument._root` where `<html>` is a descendant of `doc`).
    Direct { nid: i32, include_root: bool },
    /// Verified empty document (`_IframeDocument` with `_root == null`, no `_children`).
    Empty,
    /// Non-DomTree or custom-children owner: fall back to JS DOM traversal.
    Fallback,
}

/// Resolve `owner` (main `Document`, `Element`, `DocumentFragment`, or
/// `_IframeDocument` via `_root`) into a [`DomQueryRoot`] with zero JS getters.
#[inline]
pub(crate) fn resolve_dom_query_root(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> DomQueryRoot {
    // fast-path: non-packed / proxy owners fall back to `dom_node_nid_and_brand(scope, owner)` below.
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(owner) {
        if nid < 0 {
            return DomQueryRoot::Fallback;
        }
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) == 0 {
            return DomQueryRoot::Direct {
                nid,
                include_root: false,
            };
        }
        if crate::dom_wrapper::cached_main_doc_fast(scope).is_some_and(|md| md == owner) {
            return DomQueryRoot::Direct {
                nid,
                include_root: false,
            };
        }
        let rk = crate::webidl::core::v8_util::istr(scope, b"_root");
        if owner.has_own_property(scope, rk.into()) != Some(true) {
            return DomQueryRoot::Direct {
                nid,
                include_root: false,
            };
        }
    }
    if !owner.is_proxy() {
        if let Some(rnid) = crate::dom_wrapper::iframe_fast_doc_root_nid(scope, owner) {
            return DomQueryRoot::Direct {
                nid: rnid,
                include_root: true,
            };
        }
        let rk = crate::webidl::core::v8_util::istr(scope, b"_root");
        if owner.has_own_property(scope, rk.into()) == Some(true) {
            let ck = crate::webidl::core::v8_util::istr(scope, b"_children");
            if owner.has_own_property(scope, ck.into()) == Some(true) {
                return DomQueryRoot::Fallback;
            }
            let Some(rv) = owner.get(scope, rk.into()) else {
                return DomQueryRoot::Fallback;
            };
            if rv.is_null_or_undefined() {
                return DomQueryRoot::Empty;
            }
            let Some(ro) = as_obj(rv) else {
                return DomQueryRoot::Fallback;
            };
            if let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(ro)
                .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, ro))
                && nid >= 0
            {
                return DomQueryRoot::Direct {
                    nid,
                    include_root: true,
                };
            }
            return DomQueryRoot::Fallback;
        }
    }
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, owner)
        && nid >= 0
    {
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0
            && get_prop(scope, owner, "_root").is_some_and(|v| !v.is_undefined())
        {
            return DomQueryRoot::Fallback;
        }
        return DomQueryRoot::Direct {
            nid,
            include_root: false,
        };
    }
    DomQueryRoot::Fallback
}

#[cold]
#[inline(never)]
fn push_walk_sib_cold(v: &mut Vec<diting_dom::NodeId>, sib: diting_dom::NodeId) {
    v.push(sib);
}

/// Stack-buffered preorder traversal over a `DomReadView` subtree (testing
/// `root_nid` itself iff `include_root` is true), calling `visit` for every
/// matching `Element` with zero parent re-fetches.
#[inline]
fn walk_elements_opt_root_in_view(
    rv: &diting_dom::tree::DomReadView<'_>,
    root_nid: i32,
    include_root: bool,
    mut visit: impl FnMut(
        diting_dom::NodeId,
        &diting_dom::tree::Node,
        &diting_dom::diting_html5ever::QualName,
    ) -> bool,
) -> Option<()> {
    if root_nid < 0 {
        return None;
    }
    let root = diting_dom::NodeId::new(root_nid as u32);
    let root_node = rv.get(root)?;
    if include_root
        && let diting_dom::NodeData::Element { name, .. } = &root_node.data
        && !visit(root, root_node, name)
    {
        return Some(());
    }
    let Some(mut cur) = root_node.first_child.filter(|&c| c != root) else {
        return Some(());
    };
    let nodes = rv.raw_nodes_slice();
    let nodes_ptr = nodes.as_ptr();
    let nodes_len = nodes.len();
    let mut sib_inline = [std::mem::MaybeUninit::<diting_dom::NodeId>::uninit(); 64];
    let mut sib_len = 0usize;
    let mut sib_overflow: Vec<diting_dom::NodeId> = Vec::new();
    loop {
        let idx = cur.index();
        if idx >= nodes_len {
            break;
        }
        // SAFETY: `idx < nodes_len == nodes.len()`.
        let Some(node) = (unsafe { &*nodes_ptr.add(idx) }).as_ref() else {
            break;
        };
        if let diting_dom::NodeData::Element { name, .. } = &node.data {
            if !visit(cur, node, name) {
                return Some(());
            }
            if let Some(child) = node.first_child
                && child != cur
            {
                if let Some(sib) = node.next_sibling
                    && sib != cur
                {
                    if sib_len < sib_inline.len() {
                        // SAFETY: `sib_len < sib_inline.len()`.
                        unsafe { sib_inline.get_unchecked_mut(sib_len) }.write(sib);
                        sib_len += 1;
                    } else {
                        push_walk_sib_cold(&mut sib_overflow, sib);
                    }
                }
                cur = child;
                continue;
            }
        } else if let Some(child) = node.first_child
            && child != cur
        {
            if let Some(sib) = node.next_sibling
                && sib != cur
            {
                if sib_len < sib_inline.len() {
                    // SAFETY: `sib_len < sib_inline.len()`.
                    unsafe { sib_inline.get_unchecked_mut(sib_len) }.write(sib);
                    sib_len += 1;
                } else {
                    push_walk_sib_cold(&mut sib_overflow, sib);
                }
            }
            cur = child;
            continue;
        }
        if let Some(next) = node.next_sibling
            && next != cur
        {
            cur = next;
            continue;
        }
        if sib_len == sib_inline.len() && !sib_overflow.is_empty() {
            cur = sib_overflow.pop().unwrap();
        } else if sib_len > 0 {
            sib_len -= 1;
            // SAFETY: `sib_len` only increments after `sib_inline[sib_len].write(sib)`.
            cur = unsafe { sib_inline.get_unchecked(sib_len).assume_init() };
        } else {
            break;
        }
    }
    Some(())
}

/// Stackless preorder element NID collector supporting optional root inclusion
/// (`include_root == true` for `_IframeDocument._root`).
#[inline]
pub(super) fn collect_nids_opt_root_stackless(
    scope: &v8::PinScope<'_, '_>,
    root_nid: i32,
    include_root: bool,
    mut pred: impl FnMut(&diting_dom::tree::Node, &diting_dom::diting_html5ever::QualName) -> bool,
) -> Option<Vec<i32>> {
    if root_nid < 0 {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let mut out = Vec::with_capacity(32);
        walk_elements_opt_root_in_view(&rv, root_nid, include_root, |id, node, qn| {
            if pred(node, qn) {
                out.push(id.raw() as i32);
            }
            true
        })?;
        Some(out)
    })
    .flatten()
}

/// Zero-allocation stackless preorder element counter (zero `Vec`, zero V8
/// Array, zero DOM wrappers) for live `NodeList` / `HTMLCollection` `.length`.
#[inline]
pub(super) fn count_nids_opt_root_stackless(
    scope: &v8::PinScope<'_, '_>,
    root_nid: i32,
    include_root: bool,
    mut pred: impl FnMut(&diting_dom::tree::Node, &diting_dom::diting_html5ever::QualName) -> bool,
) -> Option<u32> {
    if root_nid < 0 {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let mut count = 0u32;
        walk_elements_opt_root_in_view(&rv, root_nid, include_root, |_, node, qn| {
            if pred(node, qn) {
                count = count.saturating_add(1);
            }
            true
        })?;
        Some(count)
    })
    .flatten()
}

/// Pure-Rust zero-V8-array counter for `document.getElementsByName(name).length`
/// across both main `Document` and `_IframeDocument` subtrees.
pub(super) fn count_elements_by_name_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    want_name: &str,
) -> Option<u32> {
    if crate::dom_wrapper::has_surrogate_attrs(scope) {
        return None;
    }
    match resolve_dom_query_root(scope, owner) {
        DomQueryRoot::Empty => Some(0),
        DomQueryRoot::Fallback => None,
        DomQueryRoot::Direct { nid, include_root } => {
            let is_main = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_connected(nid))
                == Some(true);
            let filter = if is_main {
                super::domcore_elem_query::parser_script_filter(scope, global)
            } else {
                None
            };
            if let Some((ceil, map_v)) = filter {
                let ids = collect_nids_opt_root_stackless(scope, nid, include_root, |node, el| {
                    el.ns == diting_dom::diting_html5ever::ns!(html)
                        && node.get_attribute("name") == Some(want_name)
                })?;
                let mut count = 0u32;
                for id in ids {
                    let iv: Local<v8::Value> = v8::Integer::new(scope, id).into();
                    if !super::domcore_elem_query::parser_map_idx(scope, map_v, iv)
                        .is_some_and(|idx| idx > ceil)
                    {
                        count += 1;
                    }
                }
                return Some(count);
            }
            count_nids_opt_root_stackless(scope, nid, include_root, |node, el| {
                el.ns == diting_dom::diting_html5ever::ns!(html)
                    && node.get_attribute("name") == Some(want_name)
            })
        }
    }
}

/// Pure-Rust stackless element collector for `document.getElementsByName(name)`
/// across both main `Document` and `_IframeDocument` subtrees (wraps ONLY matches).
pub(super) fn collect_elements_by_name_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    want_name: &str,
) -> Option<Vec<Local<'s, v8::Value>>> {
    if crate::dom_wrapper::has_surrogate_attrs(scope) {
        return None;
    }
    match resolve_dom_query_root(scope, owner) {
        DomQueryRoot::Empty => Some(Vec::new()),
        DomQueryRoot::Fallback => None,
        DomQueryRoot::Direct { nid, include_root } => {
            let ids = collect_nids_opt_root_stackless(scope, nid, include_root, |node, el| {
                el.ns == diting_dom::diting_html5ever::ns!(html)
                    && node.get_attribute("name") == Some(want_name)
            })?;
            if ids.is_empty() {
                return Some(Vec::new());
            }
            let is_main = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_connected(nid))
                == Some(true);
            let filter = if is_main {
                super::domcore_elem_query::parser_script_filter(scope, global)
            } else {
                None
            };
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some((ceil, map_v)) = filter {
                    let iv: Local<v8::Value> = v8::Integer::new(scope, id).into();
                    if super::domcore_elem_query::parser_map_idx(scope, map_v, iv)
                        .is_some_and(|idx| idx > ceil)
                    {
                        continue;
                    }
                }
                let w = wrap_nid_fast(scope, global, id);
                if w.is_object() {
                    out.push(w);
                }
            }
            Some(out)
        }
    }
}

#[inline]
fn is_std_labelable_html(
    node: &diting_dom::tree::Node,
    qn: &diting_dom::diting_html5ever::QualName,
) -> Option<bool> {
    if qn.ns != diting_dom::diting_html5ever::ns!(html) {
        return Some(false);
    }
    let local = qn.local.as_str();
    if local.contains('-') {
        return None;
    }
    Some(match local {
        "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
        "input" => node
            .get_attribute("type")
            .is_none_or(|t| !t.eq_ignore_ascii_case("hidden")),
        _ => false,
    })
}

/// Pure-Rust zero-V8-array counter for `control.labels.length` (`NL_KIND_LABELS`)
/// for standard HTML controls when no shadow roots, surrogate attrs, or custom
/// FACE elements are involved.
pub(super) fn count_ctrl_labels_fast(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<u32> {
    if crate::dom_wrapper::has_surrogate_attrs(scope) {
        return None;
    }
    // fast-path: falls back to proxy-unwrapping `dom_node_nid_and_brand(scope, owner)`.
    let (owner_nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(owner)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, owner))?;
    if owner_nid < 0 || (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let dom = h.0;
        let (oid, root_id, doc_id, owner_id_owned, mut count) = {
            let rv = dom.read_view();
            if rv.has_shadow_roots() {
                return None;
            }
            let oid = diting_dom::NodeId::new(owner_nid as u32);
            let owner_node = rv.get(oid)?;
            let diting_dom::NodeData::Element { name: oqn, .. } = &owner_node.data else {
                return Some(0);
            };
            if !is_std_labelable_html(owner_node, oqn)? {
                return Some(0);
            }
            // Walk up to tree root while recording ancestor `<label>` nodes.
            let mut root_id = oid;
            let mut anc_labels: Vec<diting_dom::NodeId> = Vec::new();
            while let Some(p) = rv.get(root_id).and_then(|n| n.parent) {
                if p == root_id {
                    break;
                }
                if let Some(pn) = rv.get(p)
                    && let diting_dom::NodeData::Element { name, .. } = &pn.data
                    && name.ns == diting_dom::diting_html5ever::ns!(html)
                    && name.local.as_str() == "label"
                {
                    anc_labels.push(p);
                }
                root_id = p;
            }
            let mut count = 0u32;
            let mut aborted = false;
            // 1. Check ancestor `<label>`s without a `for` attribute.
            for &lbl_id in &anc_labels {
                let Some(lbl_node) = rv.get(lbl_id) else {
                    continue;
                };
                if lbl_node.get_attribute("for").is_some() {
                    continue;
                }
                let mut first_hit: Option<diting_dom::NodeId> = None;
                walk_elements_opt_root_in_view(&rv, lbl_id.raw() as i32, false, |id, node, qn| {
                    match is_std_labelable_html(node, qn) {
                        Some(true) => {
                            first_hit = Some(id);
                            false
                        }
                        Some(false) => true,
                        None => {
                            aborted = true;
                            false
                        }
                    }
                });
                if aborted {
                    return None;
                }
                if first_hit == Some(oid) {
                    count = count.saturating_add(1);
                }
            }
            let owner_id_owned = owner_node
                .get_attribute("id")
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (oid, root_id, rv.document(), owner_id_owned, count)
        };
        // 2. Drop `rv` before calling `get_element_by_id*` (which may lazily
        //    borrow `DomTreeInner` mutably to rebuild `id_index` / `within_id_cache`).
        //    When `owner` is the first element with `id` in its tree root, count
        //    `<label for="id">` elements in that tree (HTML §4.10.4).
        if let Some(id_str) = owner_id_owned {
            let first_for_id = if root_id == doc_id {
                dom.get_element_by_id(&id_str) == Some(oid)
            } else {
                dom.get_element_by_id_within(root_id, &id_str) == Some(oid)
            };
            if first_for_id {
                let rv = dom.read_view();
                let include_root = root_id != doc_id;
                walk_elements_opt_root_in_view(
                    &rv,
                    root_id.raw() as i32,
                    include_root,
                    |_, node, qn| {
                        if qn.ns == diting_dom::diting_html5ever::ns!(html)
                            && qn.local.as_str() == "label"
                            && node.get_attribute("for") == Some(id_str.as_str())
                        {
                            count = count.saturating_add(1);
                        }
                        true
                    },
                );
            }
        }
        Some(count)
    })
    .flatten()
}

/// Pure-Rust fragment target lookup (`#id` or `<a name="...">` / `[name="..."]`)
/// directly on `DomTree` with zero `v8::Object::Get`, zero `NodeList` allocation,
/// and zero DOM wrapper minting on SPA hash-route misses (`#/active`, `#/completed`).
pub(crate) fn find_fragment_target_nid_fast(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    frag: &str,
) -> Option<Result<i32, ()>> {
    if doc.is_proxy() || crate::dom_wrapper::has_surrogate_attrs(scope) {
        return None;
    }
    let gebi = crate::webidl::core::v8_util::istr(scope, b"getElementById");
    let gebn = crate::webidl::core::v8_util::istr(scope, b"getElementsByName");
    if doc.has_own_property(scope, gebi.into()) == Some(true)
        || doc.has_own_property(scope, gebn.into()) == Some(true)
    {
        return None;
    }
    let (root_nid, include_root) = match resolve_dom_query_root(scope, doc) {
        DomQueryRoot::Empty => return Some(Err(())),
        DomQueryRoot::Fallback => return None,
        DomQueryRoot::Direct { nid, include_root } => (nid, include_root),
    };
    let found = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let dom = h.0;
        let rid = diting_dom::NodeId::new(root_nid as u32);
        let by_id = if !include_root && rid == dom.document() {
            dom.get_element_by_id(frag)
        } else {
            let root_hit = include_root
                && dom
                    .with_node(rid, |n| n.get_attribute("id") == Some(frag))
                    .unwrap_or(false);
            if root_hit {
                Some(rid)
            } else {
                dom.get_descendant_by_id_within(rid, frag)
            }
        };
        if let Some(id) = by_id {
            return Some(id.raw() as i32);
        }
        let rv = dom.read_view();
        let mut first_a: Option<i32> = None;
        let mut first_any: Option<i32> = None;
        walk_elements_opt_root_in_view(&rv, root_nid, include_root, |id, node, qn| {
            if qn.ns == diting_dom::diting_html5ever::ns!(html)
                && node.get_attribute("name") == Some(frag)
            {
                let raw = id.raw() as i32;
                if qn.local.as_str() == "a" {
                    first_a = Some(raw);
                    return false;
                }
                if first_any.is_none() {
                    first_any = Some(raw);
                }
            }
            true
        });
        first_a.or(first_any)
    })?;
    Some(match found {
        Some(nid) => Ok(nid),
        None => Err(()),
    })
}

/// Returns `Some(root_nid)` when `root` is directly backed by the main `DomTree`
/// (not a JS-fabricated `_IframeDocument` / `DOMParser` document carrying `_root`).
#[inline]
pub(super) fn direct_dom_root_nid(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
) -> Option<i32> {
    let root_nid = if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(root)
    {
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0
            && !crate::dom_wrapper::cached_main_doc_fast(scope).is_some_and(|md| md == root)
            && get_prop(scope, root, "_root").is_some_and(|v| !v.is_undefined())
        {
            return None;
        }
        nid
    } else if !root.is_proxy()
        && crate::dom_wrapper::iframe_fast_doc_root_nid(scope, root).is_some()
    {
        return None;
    } else {
        let nid = nid_val(scope, root);
        let root_nid = nid.is_number().then(|| nid.int32_value(scope)).flatten()?;
        if prop_i32(scope, root, "nodeType") == Some(9)
            && get_prop(scope, root, "_root").is_some_and(|v| !v.is_undefined())
        {
            return None;
        }
        root_nid
    };
    (root_nid >= 0).then_some(root_nid)
}

/// Walk strict element descendants of `root_nid` inside a single `DomReadView`
/// borrow, pushing matching raw node IDs with zero V8 re-entry.
pub(super) fn filter_descendant_elements_direct(
    scope: &mut v8::PinScope<'_, '_>,
    root_nid: i32,
    mut pred: impl FnMut(&diting_dom::tree::Node, &diting_dom::diting_html5ever::QualName) -> bool,
) -> Option<Vec<i32>> {
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let tree = h.tree();
        let view = tree.read_view();
        let max_nodes = view.node_slot_count();
        let root = diting_dom::NodeId::new(root_nid as u32);
        let mut results = Vec::new();
        let Some(root_node) = view.get(root) else {
            return results;
        };
        let mut stack = Vec::with_capacity(64);
        let mut child = root_node.last_child;
        let mut ksteps = 0usize;
        while let Some(cid) = child {
            ksteps += 1;
            if ksteps > max_nodes {
                break;
            }
            stack.push(cid);
            child = view.get(cid).and_then(|c| c.prev_sibling);
        }
        let mut steps = 0usize;
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > max_nodes {
                break;
            }
            let Some(node) = view.get(cur) else {
                continue;
            };
            if let Some(el) = node.as_element()
                && pred(node, el)
            {
                results.push(cur.raw() as i32);
            }
            let mut c = node.last_child;
            let mut csteps = 0usize;
            while let Some(cid) = c {
                csteps += 1;
                if csteps > max_nodes {
                    break;
                }
                stack.push(cid);
                c = view.get(cid).and_then(|cn| cn.prev_sibling);
            }
        }
        results
    })
}

/// Wrap matched node IDs into a V8 Array while honouring `__parserScriptCeiling`.
pub(super) fn wrap_nids_to_v8_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ids: Vec<i32>,
) -> Option<Local<'s, v8::Array>> {
    if ids.is_empty() {
        return Some(v8::Array::new(scope, 0));
    }
    let filter = super::domcore_elem_query::parser_script_filter(scope, global);
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
    for id in ids {
        if scope.is_execution_terminating() {
            return None;
        }
        if let Some((ceil, map_v)) = filter {
            let iv: Local<v8::Value> = v8::Integer::new(scope, id).into();
            if super::domcore_elem_query::parser_map_idx(scope, map_v, iv)
                .is_some_and(|idx| idx > ceil)
            {
                continue;
            }
        }
        let w = wrap_nid_fast(scope, global, id);
        if w.is_object() {
            elems.push(w);
        }
    }
    Some(v8::Array::new_with_elements(scope, &elems))
}

#[inline]
pub(super) fn qualname_eq_str(name: &diting_dom::diting_html5ever::QualName, target: &str) -> bool {
    match name.prefix.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => {
            target.len() == p.len() + 1 + name.local.len()
                && target.as_bytes().get(p.len()) == Some(&b':')
                && &target[..p.len()] == p
                && &target[p.len() + 1..] == name.local.as_str()
        }
        None => name.local.as_str() == target,
    }
}

pub(crate) fn collect_descendant_elements_sel<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    selector: &str,
) -> Vec<Local<'s, v8::Object>> {
    let nid = nid_val(scope, root);
    let mut out = Vec::new();
    let has_js_root = prop_i32(scope, root, "nodeType") == Some(9)
        && get_prop(scope, root, "_root").is_some_and(|v| !v.is_undefined());
    if let Some(root_nid) = nid.is_number().then(|| nid.int32_value(scope)).flatten()
        && !has_js_root
        && let Some(Ok(ids)) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            h.query_selector_all(root_nid, selector)
        })
    {
        let filter = super::domcore_elem_query::parser_script_filter(scope, global);
        for id in ids {
            if scope.is_execution_terminating() {
                return Vec::new();
            }
            let iv: Local<v8::Value> = v8::Integer::new(scope, id).into();
            if let Some((ceil, map_v)) = filter
                && super::domcore_elem_query::parser_map_idx(scope, map_v, iv)
                    .is_some_and(|idx| idx > ceil)
            {
                continue;
            }
            let w = wrap_elem(scope, global, iv);
            if let Some(eo) = as_obj(w) {
                out.push(eo);
            }
        }
        return out;
    }
    // Fallback tree walk for detached/non-DomTree roots (e.g. DOMParser doc)
    let mut stack: Vec<Local<'s, v8::Object>> = Vec::new();
    let kids = live_children_of(scope, global, root);
    for v in kids.into_iter().rev() {
        if let Some(o) = as_obj(v) {
            stack.push(o);
        }
    }
    while let Some(cur) = stack.pop() {
        if scope.is_execution_terminating() {
            return Vec::new();
        }
        let raw_cur =
            crate::webidl::core::dispatch::unwrap_platform_proxy(scope, cur).unwrap_or(cur);
        if prop_i32(scope, raw_cur, "nodeType") == Some(1) {
            out.push(cur);
            let sub = live_children_of(scope, global, raw_cur);
            for v in sub.into_iter().rev() {
                if let Some(o) = as_obj(v) {
                    stack.push(o);
                }
            }
        }
    }
    out
}

pub(super) fn collect_descendant_elements<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    collect_descendant_elements_sel(scope, global, root, "*")
}

/// True for a simple all-lowercase ASCII tag name safe to pre-filter with a
/// CSS type selector (matches HTML elements and lowercase foreign elements
/// identically; uppercase/mixed-case queries like `createElementNS(..., "FOO")`
/// keep the exact full scan while still benefiting from the DOM-epoch cache).
pub(super) fn is_simple_html_tag_selector(qn: &str) -> bool {
    let b = qn.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// True for a simple ASCII CSS class identifier safe to pre-filter as `.tok`.
pub(super) fn is_simple_css_class_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.is_empty() || b[0].is_ascii_digit() {
        return false;
    }
    if b[0] == b'-' && b.get(1).is_none_or(|c| c.is_ascii_digit() || *c == b'-') {
        return false;
    }
    b.iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
}

pub(super) fn elem_qualified_name(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> String {
    let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let ln = get_prop(scope, raw, "localName")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let pfx = prop_str(scope, raw, "prefix").filter(|s| !s.is_empty());
    match pfx {
        Some(p) => format!("{p}:{ln}"),
        None => ln,
    }
}

pub(super) fn split_ascii_ws(s: &str) -> Vec<&str> {
    s.split(['\t', '\n', '\x0C', '\r', ' '])
        .filter(|t| !t.is_empty())
        .collect()
}

pub(crate) fn eval_live_spec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Object>,
    spec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let owner = prop_obj(scope, st, "owner")?;
    let global = scope.get_current_context().global(scope);
    let kind = get_prop(scope, spec, "kind")?.to_rust_string_lossy(scope);
    let cacheable = matches!(
        kind.as_str(),
        "children"
            | "tagName"
            | "tagNameNS"
            | "className"
            | "formElements"
            | "docForms"
            | "docImages"
            | "docLinks"
            | "docScripts"
    ) && nid_val(scope, owner).is_number();
    let stamp = cacheable.then(|| live_cache_stamp(scope, global)).flatten();
    if let Some(cached) = stamp.and_then(|s| read_cached_array(scope, st, s)) {
        return Some(cached);
    }
    let res = eval_live_spec_uncached(scope, global, owner, spec, &kind)?;
    if let Some(s) = stamp
        && !scope.is_execution_terminating()
    {
        store_cached_array(scope, st, s, res);
    }
    Some(res)
}

fn eval_live_spec_uncached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'s, v8::Object>,
    spec: Local<'_, v8::Object>,
    kind: &str,
) -> Option<Local<'s, v8::Array>> {
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    match kind {
        "selectOptions" => Some(vec_to_v8_array(
            crate::webidl::html::html_controls_sel::eval_select_options(scope, owner),
            scope,
        )),
        "selectedOptions" => Some(vec_to_v8_array(
            crate::webidl::html::html_controls_sel::eval_select_selected_options(scope, owner),
            scope,
        )),
        "formElements" => {
            let nl = crate::webidl::html::htmlelem_form_iframe::collect_form_associated_controls(
                scope,
                global,
                owner,
                "input, select, textarea, button, fieldset, output, object",
            );
            Some(nl)
        }
        "radioNodeList" => {
            let name = prop_str_lossy(scope, spec, "a0").unwrap_or_default();
            let nl = crate::webidl::html::htmlelem_form_iframe::collect_form_associated_controls(
                scope,
                global,
                owner,
                "input, select, textarea, button, fieldset, output, object",
            );
            let idk = v8_str(scope, "id");
            let nk = v8_str(scope, "name");
            for i in 0..nl.length() {
                let Some(el_v) = nl.get_index(scope, i) else {
                    continue;
                };
                let Some(el) = as_obj(el_v) else {
                    continue;
                };
                let id_match = el
                    .get(scope, idk.into())
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == name);
                let name_match = call_method(scope, el, "getAttribute", &[nk.into()])
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == name);
                if id_match || name_match {
                    out.set_index(scope, oi, el_v);
                    oi += 1;
                }
            }
            Some(out)
        }
        "children" => {
            let nid = nid_val(scope, owner);
            if let Some(nid_i) = nid.is_number().then(|| nid.int32_value(scope)).flatten()
                && let Some(ids) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.element_children(nid_i))
            {
                let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
                for id in ids {
                    let w = wrap_nid_fast(scope, global, id);
                    if w.boolean_value(scope) {
                        elems.push(w);
                    }
                }
                return Some(v8::Array::new_with_elements(scope, &elems));
            }
            for child in live_children_of(scope, global, owner) {
                if let Some(co) = as_obj(child)
                    && prop_i32(scope, co, "nodeType") == Some(1)
                {
                    out.set_index(scope, oi, co.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "tagName" => {
            let qn = prop_str_lossy(scope, spec, "a0").unwrap_or_default();
            if qn == "*" {
                if let Some(root_nid) = direct_dom_root_nid(scope, owner)
                    && let Some(ids) =
                        filter_descendant_elements_direct(scope, root_nid, |_, _| true)
                {
                    return wrap_nids_to_v8_array(scope, global, ids);
                }
                return Some(vec_to_v8_array(
                    collect_descendant_elements(scope, global, owner),
                    scope,
                ));
            }
            let is_html_doc = get_prop(scope, spec, "htmlDoc")
                .filter(|v| v.is_boolean())
                .map(|v| v.boolean_value(scope))
                .unwrap_or_else(|| owner_is_html_doc_fast(scope, global, owner));
            let qn_ascii_lower = qn.to_ascii_lowercase();
            if let Some(root_nid) = direct_dom_root_nid(scope, owner)
                && let Some(ids) = filter_descendant_elements_direct(scope, root_nid, |_, el| {
                    if is_html_doc && el.ns == diting_dom::diting_html5ever::ns!(html) {
                        qualname_eq_str(el, &qn_ascii_lower)
                    } else {
                        qualname_eq_str(el, &qn)
                    }
                })
            {
                return wrap_nids_to_v8_array(scope, global, ids);
            }
            let elems = if is_html_doc && is_simple_html_tag_selector(&qn) {
                collect_descendant_elements_sel(scope, global, owner, &qn_ascii_lower)
            } else {
                collect_descendant_elements(scope, global, owner)
            };
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let raw_el =
                    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
                let ns = prop_str(scope, raw_el, "namespaceURI");
                let el_qn = elem_qualified_name(scope, raw_el);
                let matched =
                    if is_html_doc && ns.as_deref() == Some("http://www.w3.org/1999/xhtml") {
                        el_qn == qn_ascii_lower
                    } else {
                        el_qn == qn
                    };
                if matched {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "tagNameNS" => {
            let ns_raw = get_prop(scope, spec, "a0");
            let want_ns: Option<String> = match ns_raw {
                Some(v) if !v.is_null_or_undefined() => {
                    let s = v.to_rust_string_lossy(scope);
                    if s.is_empty() { None } else { Some(s) }
                }
                _ => None,
            };
            let want_ln = prop_str_lossy(scope, spec, "a1").unwrap_or_default();
            let ns_wild = want_ns.as_deref() == Some("*");
            let ln_wild = want_ln == "*";
            if let Some(root_nid) = direct_dom_root_nid(scope, owner)
                && let Some(ids) = filter_descendant_elements_direct(scope, root_nid, |_, el| {
                    let el_ns = el.ns.as_str();
                    let ns_ok = ns_wild
                        || match want_ns.as_deref() {
                            None => el_ns.is_empty(),
                            Some(w) => el_ns == w,
                        };
                    ns_ok && (ln_wild || el.local.as_str() == want_ln.as_str())
                })
            {
                return wrap_nids_to_v8_array(scope, global, ids);
            }
            let elems = collect_descendant_elements(scope, global, owner);
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let el_ns = prop_str(scope, el, "namespaceURI").filter(|s| !s.is_empty());
                let ns_ok = ns_wild || el_ns == want_ns;
                if !ns_ok {
                    continue;
                }
                let ln_ok = ln_wild
                    || get_prop(scope, el, "localName")
                        .filter(|v| v.is_string())
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == want_ln);
                if ln_ok {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "className" => {
            let raw = prop_str_lossy(scope, spec, "a0").unwrap_or_default();
            let tokens = split_ascii_ws(&raw);
            if tokens.is_empty() {
                return Some(out);
            }
            let quirks = owner_is_quirks_fast(scope, global, owner);
            if let Some(root_nid) = direct_dom_root_nid(scope, owner)
                && let Some(ids) = filter_descendant_elements_direct(scope, root_nid, |node, _| {
                    let Some(cls_str) = node.get_attribute("class") else {
                        return false;
                    };
                    if tokens.len() == 1 {
                        let want = tokens[0];
                        return cls_str.split(['\t', '\n', '\x0C', '\r', ' ']).any(|et| {
                            !et.is_empty()
                                && if quirks {
                                    et.eq_ignore_ascii_case(want)
                                } else {
                                    et == want
                                }
                        });
                    }
                    tokens.iter().all(|&want| {
                        cls_str.split(['\t', '\n', '\x0C', '\r', ' ']).any(|et| {
                            !et.is_empty()
                                && if quirks {
                                    et.eq_ignore_ascii_case(want)
                                } else {
                                    et == want
                                }
                        })
                    })
                })
            {
                return wrap_nids_to_v8_array(scope, global, ids);
            }
            let elems = if !quirks && tokens.iter().all(|t| is_simple_css_class_token(t)) {
                let mut sel = String::new();
                for t in &tokens {
                    sel.push('.');
                    sel.push_str(t);
                }
                collect_descendant_elements_sel(scope, global, owner, &sel)
            } else {
                collect_descendant_elements(scope, global, owner)
            };
            let class_k = v8_str(scope, "class");
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let cls_str = call_method(scope, el, "getAttribute", &[class_k.into()])
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let el_tokens = split_ascii_ws(&cls_str);
                let matched = if quirks {
                    tokens
                        .iter()
                        .all(|t| el_tokens.iter().any(|et| et.eq_ignore_ascii_case(t)))
                } else {
                    tokens.iter().all(|t| el_tokens.contains(t))
                };
                if matched {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "docForms" | "docImages" | "docScripts" => {
            let tag = match kind {
                "docForms" => "form",
                "docImages" => "img",
                _ => "script",
            };
            if let Some(root_nid) = direct_dom_root_nid(scope, owner)
                && let Some(ids) = filter_descendant_elements_direct(scope, root_nid, |_, el| {
                    el.ns == diting_dom::diting_html5ever::ns!(html) && el.local.as_str() == tag
                })
            {
                return wrap_nids_to_v8_array(scope, global, ids);
            }
            let elems = collect_descendant_elements_sel(scope, global, owner, tag);
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let raw =
                    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
                let ln = prop_str(scope, raw, "localName");
                if is_html_ns(scope, el) && ln.as_deref() == Some(tag) {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "docLinks" => {
            if let Some(root_nid) = direct_dom_root_nid(scope, owner)
                && let Some(ids) = filter_descendant_elements_direct(scope, root_nid, |node, el| {
                    el.ns == diting_dom::diting_html5ever::ns!(html)
                        && matches!(el.local.as_str(), "a" | "area")
                        && node.get_attribute("href").is_some()
                })
            {
                return wrap_nids_to_v8_array(scope, global, ids);
            }
            let elems =
                collect_descendant_elements_sel(scope, global, owner, "a[href], area[href]");
            let hk = v8_str(scope, "href");
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let raw =
                    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
                let ln = prop_str(scope, raw, "localName");
                let has_href = call_method(scope, el, "hasAttribute", &[hk.into()])
                    .is_some_and(|v| v.boolean_value(scope));
                if is_html_ns(scope, el) && matches!(ln.as_deref(), Some("a" | "area")) && has_href
                {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        _ => None,
    }
}

pub(crate) fn make_live_html_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: &str,
    a0: Option<Local<'_, v8::Value>>,
    a1: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(native) = super::live_collections_native::try_make_native_html_collection(
        scope, global, owner, kind, a0, a1,
    ) {
        return Some(native);
    }
    let spec = v8::Object::new(scope);
    set_prop_str(scope, spec, "kind", kind);
    if let Some(v0) = a0 {
        set_prop(scope, spec, "a0", v0);
    }
    if let Some(v1) = a1 {
        set_prop(scope, spec, "a1", v1);
    }
    if kind == "tagName" {
        let html_doc = owner_is_html_doc_fast(scope, global, owner);
        let hv = v8::Boolean::new(scope, html_doc);
        set_prop(scope, spec, "htmlDoc", hv.into());
    }
    let empty = v8::Array::new(scope, 0);
    let hk = v8_str(scope, "html");
    priv_call(
        scope,
        global,
        b"diting#g:mkCollection",
        &[empty.into(), hk.into(), owner.into(), spec.into()],
    )
}

pub(crate) fn get_or_create_live_children<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let cache_k = priv_key(scope, "diting#children");
    if let Some(cached) = owner.get_private(scope, cache_k).filter(|v| v.is_object()) {
        return Some(cached);
    }
    let col = make_live_html_collection(scope, global, owner, "children", None, None)?;
    owner.set_private(scope, cache_k, col);
    Some(col)
}

pub(crate) fn get_or_create_doc_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    kind: &str,
) -> Option<Local<'s, v8::Value>> {
    let key_name = match kind {
        "docForms" => "diting#doc-forms",
        "docImages" => "diting#doc-images",
        "docLinks" => "diting#doc-links",
        "docScripts" => "diting#doc-scripts",
        _ => return None,
    };
    let cache_k = priv_key(scope, key_name);
    if let Some(cached) = doc.get_private(scope, cache_k).filter(|v| v.is_object()) {
        return Some(cached);
    }
    let col = make_live_html_collection(scope, global, doc, kind, None, None)?;
    doc.set_private(scope, cache_k, col);
    Some(col)
}
