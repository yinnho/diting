//! Specialized zero-branch direct `DomReadView` walkers, single-borrow hit
//! metadata + template wrapping, and zero-boxing `ParentNode.querySelector*`
//! entry points split out of `domcore_query_fast.rs`.

use diting_dom::diting_html5ever::{LocalName, local_name, ns};
use diting_dom::{DomReadView, DomTree, NodeData, NodeId};
use v8::{FunctionCallbackArguments, Local, ReturnValue};

use super::{
    DirectAtom, has_class_token, static_local_name, step_sibling_or_up, try_matches_selector_fast,
    try_query_selector_all_fast, try_query_selector_fast,
};
use crate::dom_wrapper::{
    DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_HTML,
    DOM_BRAND_SHADOW_ROOT, HTML_TAG_FORM, HTML_TAG_SCRIPT, HTML_TAG_SELECT,
    alloc_dom_node_from_template, dom_brand_with_tag, dom_node_nid_and_brand_fast,
    has_child_iframes, known_html_tag_id, resolve_fast_wrap_template, v8_str_ascii_fast,
    with_fast_dom_tree, wrapper_get_fast, wrapper_insert_strong, wrapper_insert_weak,
};
use crate::webidl::fetch::blob_form::call_method;
use crate::webidl::svg::svg_values::svg_throw_type;

/// Compact match metadata extracted inside the single `with_fast_dom_tree`
/// query borrow so callers can skip `parser_script_filter` on non-`<script>`
/// hits and wrap fresh HTML nodes without a second `DomTree` borrow or
/// `global` / `top_g` lookup.
#[derive(Clone, Copy)]
pub(crate) struct QueryHit {
    pub(crate) nid: i32,
    pub(crate) is_script: bool,
    pub(crate) fast_html_tag_id: u8,
    pub(crate) in_main_doc: bool,
    pub(crate) root_nid: i32,
}

#[inline]
fn resolve_root_meta(rv: &DomReadView<'_>, dom: &DomTree, root: NodeId) -> (bool, i32) {
    let doc_id = dom.document();
    if root == doc_id {
        return (true, doc_id.raw() as i32);
    }
    let has_shadow = rv.has_shadow_roots();
    let has_tmpl = rv.has_template_hosts();
    let mut cur = root;
    for _ in 0..100_000 {
        if cur == doc_id {
            return (true, doc_id.raw() as i32);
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
    (cur == doc_id, cur.raw() as i32)
}

#[inline]
fn build_query_hit(dom: &DomTree, root: NodeId, hit_id: NodeId) -> QueryHit {
    let rv = dom.read_view();
    let mut is_script = false;
    let mut fast_html_tag_id = 0u8;
    if let Some(node) = rv.get(hit_id)
        && let NodeData::Element { name, .. } = &node.data
    {
        is_script = name.local == local_name!("script");
        if name.ns == ns!(html) && name.prefix.is_none() {
            let tid = known_html_tag_id(name.local.as_str());
            if tid != 0 && tid != HTML_TAG_FORM && tid != HTML_TAG_SELECT && tid != HTML_TAG_SCRIPT
            {
                fast_html_tag_id = tid;
            }
        }
    }
    let (in_main_doc, root_nid) = if fast_html_tag_id != 0 {
        resolve_root_meta(&rv, dom, root)
    } else {
        (false, -1)
    };
    QueryHit {
        nid: hit_id.raw() as i32,
        is_script,
        fast_html_tag_id,
        in_main_doc,
        root_nid,
    }
}

#[inline(always)]
fn walk_class_stackless(
    rv: &DomReadView<'_>,
    root: NodeId,
    cls: &str,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut dummy_depth = 0usize;
    loop {
        let Some(node) = rv.get(cur) else { return };
        if let NodeData::Element { attrs, .. } = &node.data
            && !attrs.is_empty()
            && attrs
                .iter()
                .find(|a| a.name.local == local_name!("class") && a.name.ns.is_empty())
                .is_some_and(|a| has_class_token(&a.value, cls))
            && on_match(cur)
        {
            return;
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            continue;
        }
        let Some(next) = step_sibling_or_up(rv, root, node, cur, &mut dummy_depth, |_| {}) else {
            return;
        };
        cur = next;
    }
}

#[inline(always)]
fn walk_tag_atom_stackless(
    rv: &DomReadView<'_>,
    root: NodeId,
    tag_atom: &LocalName,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut dummy_depth = 0usize;
    loop {
        let Some(node) = rv.get(cur) else { return };
        if let NodeData::Element { name, .. } = &node.data
            && name.local == *tag_atom
            && on_match(cur)
        {
            return;
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            continue;
        }
        let Some(next) = step_sibling_or_up(rv, root, node, cur, &mut dummy_depth, |_| {}) else {
            return;
        };
        cur = next;
    }
}

#[inline(always)]
fn walk_tag_str_stackless(
    rv: &DomReadView<'_>,
    root: NodeId,
    tag: &str,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut dummy_depth = 0usize;
    loop {
        let Some(node) = rv.get(cur) else { return };
        if let NodeData::Element { name, .. } = &node.data
            && name.local.as_str() == tag
            && on_match(cur)
        {
            return;
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            continue;
        }
        let Some(next) = step_sibling_or_up(rv, root, node, cur, &mut dummy_depth, |_| {}) else {
            return;
        };
        cur = next;
    }
}

#[inline(always)]
fn walk_tag_class_stackless(
    rv: &DomReadView<'_>,
    root: NodeId,
    tag_atom: Option<LocalName>,
    tag: &str,
    cls: &str,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut dummy_depth = 0usize;
    loop {
        let Some(node) = rv.get(cur) else { return };
        if let NodeData::Element { name, attrs, .. } = &node.data
            && !attrs.is_empty()
            && match &tag_atom {
                Some(a) => name.local == *a,
                None => name.local.as_str() == tag,
            }
            && attrs
                .iter()
                .find(|a| a.name.local == local_name!("class") && a.name.ns.is_empty())
                .is_some_and(|a| has_class_token(&a.value, cls))
            && on_match(cur)
        {
            return;
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            continue;
        }
        let Some(next) = step_sibling_or_up(rv, root, node, cur, &mut dummy_depth, |_| {}) else {
            return;
        };
        cur = next;
    }
}

/// Zero-branch direct preorder walker for `.class`, `tag`, and `tag.class`.
#[inline]
pub(super) fn walk_direct_atom(
    rv: &DomReadView<'_>,
    root: NodeId,
    atom: DirectAtom<'_>,
    on_match: impl FnMut(NodeId) -> bool,
) {
    match atom {
        DirectAtom::Class(cls) => walk_class_stackless(rv, root, cls, on_match),
        DirectAtom::Tag(tag) => match static_local_name(tag) {
            Some(ref a) => walk_tag_atom_stackless(rv, root, a, on_match),
            None => walk_tag_str_stackless(rv, root, tag, on_match),
        },
        DirectAtom::TagClass(tag, cls) => {
            walk_tag_class_stackless(rv, root, static_local_name(tag), tag, cls, on_match)
        }
    }
}

/// Single-borrow `querySelector` returning compact wrap & script-filter
/// metadata. Supports both element/fragment roots (`root_i32 >= 0`) and
/// main-document queries (`root_i32 < 0` -> `dom.document()`).
#[inline]
pub(crate) fn query_selector_hit_in_scope(
    scope: &v8::PinScope<'_, '_>,
    root_i32: i32,
    sel: &str,
) -> Option<Result<Option<QueryHit>, String>> {
    if let Some(res) = with_fast_dom_tree(scope, |h| {
        let root = if root_i32 < 0 {
            h.0.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        if let Some(hit_opt) = try_query_selector_fast(h.0, root, sel) {
            return Ok(hit_opt.map(|id| build_query_hit(h.0, root, id)));
        }
        h.0.query_selector_from(root, sel)
            .map(|opt| opt.map(|id| build_query_hit(h.0, root, id)))
            .map_err(|e| e.to_string())
    }) {
        return Some(res);
    }
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let root = if root_i32 < 0 {
            h.0.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        h.0.query_selector_from(root, sel)
            .map(|opt| opt.map(|id| build_query_hit(h.0, root, id)))
            .map_err(|e| e.to_string())
    })
}

/// Single-borrow `querySelectorAll` returning `(ids, any_script)`. Supports
/// both element/fragment roots (`root_i32 >= 0`) and main-document queries
/// (`root_i32 < 0` -> `dom.document()`).
#[inline]
pub(crate) fn query_selector_all_hits_in_scope(
    scope: &v8::PinScope<'_, '_>,
    root_i32: i32,
    sel: &str,
) -> Option<Result<(Vec<i32>, bool), String>> {
    let finish = |dom: &DomTree, ids: Vec<NodeId>| -> (Vec<i32>, bool) {
        if ids.is_empty() {
            return (Vec::new(), false);
        }
        let rv = dom.read_view();
        let mut any_script = false;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if !any_script
                && rv.get(id).is_some_and(|n| {
                    matches!(&n.data, NodeData::Element { name, .. } if name.local == local_name!("script"))
                })
            {
                any_script = true;
            }
            out.push(id.raw() as i32);
        }
        (out, any_script)
    };
    if let Some(res) = with_fast_dom_tree(scope, |h| {
        let root = if root_i32 < 0 {
            h.0.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        if let Some(ids) = try_query_selector_all_fast(h.0, root, sel) {
            return Ok(finish(h.0, ids));
        }
        h.0.query_selector_all_from(root, sel)
            .map(|ids| finish(h.0, ids))
            .map_err(|e| e.to_string())
    }) {
        return Some(res);
    }
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let root = if root_i32 < 0 {
            h.0.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        h.0.query_selector_all_from(root, sel)
            .map(|ids| finish(h.0, ids))
            .map_err(|e| e.to_string())
    })
}

/// Wrap a matched `QueryHit` without touching `global` / `top_g` or re-borrowing
/// `DomTree` when the node is already cached or matches a warm HTML template.
#[inline]
pub(crate) fn wrap_query_hit_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hit: QueryHit,
) -> Local<'s, v8::Value> {
    if hit.nid < 0 {
        return v8::null(scope).into();
    }
    if let Some(obj) = wrapper_get_fast(scope, hit.nid) {
        return obj.into();
    }
    if hit.fast_html_tag_id != 0
        && let Some((tmpl, is_strong)) = resolve_fast_wrap_template(
            scope,
            hit.nid,
            hit.fast_html_tag_id,
            None,
            hit.in_main_doc,
            hit.root_nid,
        )
    {
        let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, hit.fast_html_tag_id);
        if let Some(el) = alloc_dom_node_from_template(scope, tmpl, hit.nid, brand) {
            if is_strong {
                wrapper_insert_strong(scope, hit.nid, el);
            } else {
                wrapper_insert_weak(scope, hit.nid, el);
            }
            return el.into();
        }
    }
    let global = scope.get_current_context().global(scope);
    let top_g = if has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global)
    } else {
        global
    };
    super::super::dom_wrap_sel::wrap_nid_fast(scope, top_g, hit.nid)
}

#[inline]
pub(crate) fn arg_as_v8_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::String>> {
    Local::<v8::String>::try_from(v)
        .ok()
        .map(|s| Local::new(scope, s))
        .or_else(|| v.to_string(scope))
}

/// Fast path for `Element.prototype.querySelector`,
/// `DocumentFragment.prototype.querySelector`, and
/// `ShadowRoot.prototype.querySelector`. Returns `true` when handled (including
/// throwing on invalid receiver / invalid selector); `false` asks caller to run
/// the slow proxy/custom-receiver path.
#[inline]
pub(crate) fn try_cb_parent_query_selector_fast(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
) -> bool {
    let this = args.this();
    // fast-path: non-packed / proxy receivers return `false` so caller runs slow path.
    let Some((root_i32, brand)) = dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand
        & (DOM_BRAND_ELEMENT | DOM_BRAND_DOCUMENT | DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT))
        == 0
    {
        svg_throw_type(scope, "Illegal invocation");
        return true;
    }
    let Some(sel_s) = arg_as_v8_string(scope, args.get(0)) else {
        return true;
    };
    let mut sel_buf = [0u8; 256];
    let sel_owned: String;
    let sel_trim: &str = match v8_str_ascii_fast(scope, sel_s, &mut sel_buf) {
        Some(a) => a,
        None => {
            sel_owned = sel_s.to_rust_string_lossy(scope);
            &sel_owned
        }
    };
    if sel_trim.as_bytes().contains(&b':') && sel_trim.trim() == ":target" {
        return false;
    }
    let Some(res) = query_selector_hit_in_scope(scope, root_i32, sel_trim) else {
        rv.set_null();
        return true;
    };
    let hit_opt = match res {
        Ok(h) => h,
        Err(msg) => {
            super::super::domcore_node::throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return true;
        }
    };
    let Some(hit) = hit_opt else {
        rv.set_null();
        return true;
    };
    if hit.is_script {
        let global = scope.get_current_context().global(scope);
        if let Some((ceil, map_v)) =
            super::super::domcore_elem_query::parser_script_filter(scope, global)
        {
            let id_v: Local<v8::Value> = v8::Integer::new(scope, hit.nid).into();
            if super::super::domcore_elem_query::parser_map_idx(scope, map_v, id_v)
                .is_some_and(|idx| idx > ceil)
            {
                if let Some(nl) = call_method(scope, this, "querySelectorAll", &[sel_s.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    rv.set(
                        nl.get_index(scope, 0)
                            .filter(|v| v.boolean_value(scope))
                            .unwrap_or_else(|| v8::null(scope).into()),
                    );
                }
                return true;
            }
        }
    }
    rv.set(wrap_query_hit_fast(scope, hit));
    true
}

/// Fast path for `Element.prototype.querySelectorAll`,
/// `DocumentFragment.prototype.querySelectorAll`, and
/// `ShadowRoot.prototype.querySelectorAll`.
#[inline]
pub(crate) fn try_cb_parent_query_selector_all_fast(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
) -> bool {
    let this = args.this();
    // fast-path: non-packed / proxy receivers return `false` so caller runs slow path.
    let Some((root_i32, brand)) = dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand
        & (DOM_BRAND_ELEMENT | DOM_BRAND_DOCUMENT | DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT))
        == 0
    {
        svg_throw_type(scope, "Illegal invocation");
        return true;
    }
    let Some(sel_s) = arg_as_v8_string(scope, args.get(0)) else {
        return true;
    };
    let mut sel_buf = [0u8; 256];
    let sel_owned: String;
    let sel_trim: &str = match v8_str_ascii_fast(scope, sel_s, &mut sel_buf) {
        Some(a) => a,
        None => {
            sel_owned = sel_s.to_rust_string_lossy(scope);
            &sel_owned
        }
    };
    if sel_trim.as_bytes().contains(&b':') && sel_trim.trim() == ":target" {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    let Some(res) = query_selector_all_hits_in_scope(scope, root_i32, sel_trim) else {
        if let Some(nl) = super::build_static_nodelist_direct(scope, global, this, &[]) {
            rv.set(nl);
        }
        return true;
    };
    let (ids, any_script) = match res {
        Ok(v) => v,
        Err(msg) => {
            super::super::domcore_node::throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return true;
        }
    };
    if ids.is_empty() {
        if let Some(nl) = super::build_static_nodelist_direct(scope, global, this, &[]) {
            rv.set(nl);
        }
        return true;
    }
    let pfilter = if any_script {
        super::super::domcore_elem_query::parser_script_filter(scope, global)
    } else {
        None
    };
    let top_g = if has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global)
    } else {
        global
    };
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
    for id in ids {
        if id < 0 {
            continue;
        }
        if let Some((ceil, map_v)) = pfilter {
            let id_v: Local<v8::Value> = v8::Integer::new(scope, id).into();
            if super::super::domcore_elem_query::parser_map_idx(scope, map_v, id_v)
                .is_some_and(|idx| idx > ceil)
            {
                continue;
            }
        }
        if let Some(hit) = wrapper_get_fast(scope, id) {
            elems.push(hit.into());
            continue;
        }
        let w = super::super::dom_wrap_sel::wrap_nid_fast(scope, top_g, id);
        if w.boolean_value(scope) {
            elems.push(w);
        }
    }
    if let Some(nl) = super::build_static_nodelist_direct(scope, global, this, &elems) {
        rv.set(nl);
    }
    true
}

/// Zero-JS-hop fast path for `frag_query_selector` (used by detached
/// `DOMParser` documents whose root is an `Element`). Returns `Some(val)` on
/// match/miss or `None` to fall back to `call_method` (`matches` + `querySelector`).
#[inline]
pub(crate) fn try_frag_query_selector_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root_el: Local<'s, v8::Object>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    // fast-path: non-packed / proxy root falls back to `frag_query_selector` slow path.
    let (r_nid, brand) = dom_node_nid_and_brand_fast(root_el)?;
    if (brand & DOM_BRAND_ELEMENT) == 0 || r_nid < 0 {
        return None;
    }
    let sel_s = Local::<v8::String>::try_from(sel).ok()?;
    let mut sel_buf = [0u8; 256];
    let sel_trim = v8_str_ascii_fast(scope, sel_s, &mut sel_buf)?;
    if sel_trim.as_bytes().contains(&b':') {
        return None;
    }
    enum FragFast {
        SelfHit,
        DescHit(QueryHit),
        Miss,
    }
    let outcome = with_fast_dom_tree(scope, |h| {
        let r_id = NodeId::new(r_nid as u32);
        if try_matches_selector_fast(h.0, r_id, sel_trim)? {
            return Some(FragFast::SelfHit);
        }
        match try_query_selector_fast(h.0, r_id, sel_trim)? {
            Some(hit_id) => Some(FragFast::DescHit(build_query_hit(h.0, r_id, hit_id))),
            None => Some(FragFast::Miss),
        }
    })
    .flatten()?;
    match outcome {
        FragFast::SelfHit => Some(root_el.into()),
        FragFast::DescHit(hit) => Some(wrap_query_hit_fast(scope, hit)),
        FragFast::Miss => Some(v8::null(scope).into()),
    }
}
