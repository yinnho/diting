//! Shadow roots and host-including walks.
//!
//! These stay methods on `DomTree`. The shadow-root record lives here.

use std::fmt;

use super::{DomTree, DomTreeInner, Node, NodeData, NodeId};

#[path = "shadow_anc.rs"]
mod anc;
pub(crate) use anc::{
    ShadowAncestorsCache, sac_contains_if_valid, sac_direct_sr_delta,
    sac_note_detached_shadow_root_removed, sac_remove_freed_detached_node,
    sac_subtree_has_shadow_roots,
};

/// O(1) conservative predicate: true iff `id` is a shadow host or its subtree
/// may contain at least one shadow host (exact via `ShadowAncestorsCache` once
/// valid; O(1) false on shadow-free leaves even before cache warmup).
#[inline]
fn node_may_have_shadow_roots(inner: &DomTreeInner, id: NodeId) -> bool {
    if inner.shadow_roots.is_empty() {
        return false;
    }
    if inner.shadow_roots_by_host.contains_key(&id) {
        return true;
    }
    let has_child = inner
        .nodes
        .get(id.index())
        .and_then(Option::as_ref)
        .is_some_and(|n| n.first_child.is_some());
    if !has_child {
        return false;
    }
    let sac = inner.fast_aux.shadow_anc.borrow();
    if sac.valid && sac.shadow_count == inner.shadow_roots.len() {
        sac.ancestors.contains_key(&id)
    } else {
        true
    }
}

#[inline]
pub(crate) fn bump_shadow_topo(inner: &mut DomTreeInner) {
    inner.fast_aux.bump_shadow_topology_epoch();
    anc::bump_shadow_topo(inner);
}

#[allow(dead_code)]
#[inline]
pub(crate) fn invalidate_shadow_anc_all(inner: &mut DomTreeInner) {
    inner.fast_aux.bump_shadow_topology_epoch();
    anc::invalidate_shadow_anc_all(inner);
}

#[inline]
pub(crate) fn on_shadow_root_added(inner: &mut DomTreeInner, host: NodeId, root: NodeId) {
    inner.fast_aux.bump_shadow_topology_epoch();
    anc::on_shadow_root_added(inner, host, root);
}

#[inline]
pub(crate) fn on_shadow_anc_node_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    child_id: NodeId,
) {
    if !inner.shadow_roots.is_empty()
        && !inner.shadow_roots.contains_key(&child_id)
        && (inner.template_hosts_by_contents.is_empty()
            || !inner.template_hosts_by_contents.contains_key(&child_id))
        && node_may_have_shadow_roots(inner, child_id)
    {
        inner.fast_aux.bump_shadow_topology_epoch();
    }
    anc::on_shadow_anc_node_attached(inner, parent_id, child_id);
}

#[inline]
pub(crate) fn on_shadow_anc_nodes_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    children: &[NodeId],
) {
    if !children.is_empty() && !inner.shadow_roots.is_empty() {
        let has_tmpl = !inner.template_hosts_by_contents.is_empty();
        if children.iter().any(|&cid| {
            !inner.shadow_roots.contains_key(&cid)
                && (!has_tmpl || !inner.template_hosts_by_contents.contains_key(&cid))
                && node_may_have_shadow_roots(inner, cid)
        }) {
            inner.fast_aux.bump_shadow_topology_epoch();
        }
    }
    anc::on_shadow_anc_nodes_attached(inner, parent_id, children);
}

#[inline]
pub(crate) fn on_shadow_anc_node_detached(
    inner: &mut DomTreeInner,
    old_parent_id: NodeId,
    node_id: NodeId,
) {
    if !inner.shadow_roots.is_empty()
        && !inner.shadow_roots.contains_key(&node_id)
        && node_may_have_shadow_roots(inner, node_id)
    {
        inner.fast_aux.bump_shadow_topology_epoch();
    }
    anc::on_shadow_anc_node_detached(inner, old_parent_id, node_id);
}

#[inline]
pub(crate) fn on_shadow_anc_nodes_detached(
    inner: &mut DomTreeInner,
    old_parent_id: NodeId,
    nodes: &[NodeId],
) {
    if !nodes.is_empty()
        && !inner.shadow_roots.is_empty()
        && nodes.iter().any(|&id| {
            !inner.shadow_roots.contains_key(&id) && node_may_have_shadow_roots(inner, id)
        })
    {
        inner.fast_aux.bump_shadow_topology_epoch();
    }
    anc::on_shadow_anc_nodes_detached(inner, old_parent_id, nodes);
}

#[inline]
pub(crate) fn on_shadow_anc_fragment_spliced(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    frag_id: NodeId,
) {
    if !inner.shadow_roots.is_empty() {
        let may_have = {
            let sac = inner.fast_aux.shadow_anc.borrow();
            if sac.valid && sac.shadow_count == inner.shadow_roots.len() {
                sac.ancestors.contains_key(&frag_id)
            } else {
                true
            }
        };
        if may_have {
            inner.fast_aux.bump_shadow_topology_epoch();
        }
    }
    anc::on_shadow_anc_fragment_spliced(inner, parent_id, frag_id);
}

#[inline]
pub(crate) fn on_shadow_anc_all_children_detached(inner: &mut DomTreeInner, target: NodeId) {
    if !inner.shadow_roots.is_empty() {
        let may_have = {
            let sac = inner.fast_aux.shadow_anc.borrow();
            if sac.valid && sac.shadow_count == inner.shadow_roots.len() {
                sac.ancestors.contains_key(&target)
            } else {
                true
            }
        };
        if may_have {
            inner.fast_aux.bump_shadow_topology_epoch();
        }
    }
    anc::on_shadow_anc_all_children_detached(inner, target);
}

pub(crate) fn on_shadow_anc_detached_nodes_freed(
    inner: &mut DomTreeInner,
    root_node: NodeId,
    nodes_to_remove: &[NodeId],
    direct_sr_host: Option<(NodeId, u32)>,
    removed_shadow_count: usize,
) {
    if removed_shadow_count > 0 || direct_sr_host.is_some() {
        inner.fast_aux.bump_shadow_topology_epoch();
    }
    anc::on_shadow_anc_detached_nodes_freed(
        inner,
        root_node,
        nodes_to_remove,
        direct_sr_host,
        removed_shadow_count,
    );
}

#[inline]
pub(crate) fn on_shadow_anc_node_moved(inner: &mut DomTreeInner, id: NodeId) {
    if !inner.shadow_roots.is_empty() && node_may_have_shadow_roots(inner, id) {
        inner.fast_aux.bump_shadow_topology_epoch();
    }
    anc::on_shadow_anc_node_moved(inner, id);
}

type SlotEntry = (NodeId, Vec<NodeId>);
type ShadowSlotSnapshot = Vec<(NodeId, Vec<SlotEntry>)>;

#[inline]
fn is_html_slot_node(node: &Node) -> bool {
    node.as_element().is_some_and(|name| {
        name.ns == diting_html5ever::ns!(html)
            && name.local == diting_html5ever::local_name!("slot")
    })
}

/// Single parent-chain walk returning `(in_doc_order, connected, containing_shadow_root)`.
/// Follows ordinary parent links to the local tree-scope root first; only
/// crosses `ShadowRoot -> host` if the local root is a `ShadowRoot`.
#[inline]
fn scope_walk_inner(inner: &DomTreeInner, node: NodeId) -> (bool, bool, Option<NodeId>) {
    if inner.shadow_roots.is_empty() {
        let connected = super::alloc_pool::is_connected_cached(inner, node);
        return (connected, connected, None);
    }
    let doc = inner.document;
    let max_steps = inner.nodes.len();
    let mut cur = node;
    for _ in 0..=max_steps {
        if cur == doc {
            return (true, true, None);
        }
        let Some(cn) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
            return (false, false, None);
        };
        if let Some(p) = cn.parent {
            cur = p;
        } else {
            let Some(sr_info) = inner.shadow_roots.get(&cur) else {
                return (false, false, None);
            };
            let connected = DomTree::is_connected_inner(inner, sr_info.host);
            return (false, connected, Some(cur));
        }
    }
    (false, false, None)
}

/// True iff `root` or any same-tree descendant (without crossing shadow roots)
/// is an HTML `<slot>` element. O(1) for leaves and Text/Comment nodes.
fn subtree_has_html_slot_inner(inner: &DomTreeInner, root: NodeId) -> bool {
    let Some(root_node) = inner.nodes.get(root.index()).and_then(Option::as_ref) else {
        return false;
    };
    if is_html_slot_node(root_node) {
        return true;
    }
    let Some(mut cur) = root_node.first_child else {
        return false;
    };
    let cap = inner.nodes.len().saturating_mul(2).saturating_add(4);
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > cap {
            return false;
        }
        let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
            return false;
        };
        if is_html_slot_node(node) {
            return true;
        }
        if let Some(child) = node.first_child {
            cur = child;
            continue;
        }
        loop {
            steps += 1;
            if steps > cap || cur == root {
                return false;
            }
            let Some(cn) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
                return false;
            };
            if let Some(sib) = cn.next_sibling {
                cur = sib;
                break;
            }
            let Some(p) = cn.parent else {
                return false;
            };
            cur = p;
        }
    }
}

/// Collect all HTML `<slot>` elements inside shadow root `sr` in tree order
/// without allocating a full `descendants(sr)` Vec or re-borrowing `DomTree`.
fn collect_shadow_root_slots_inner(inner: &DomTreeInner, sr: NodeId) -> Vec<NodeId> {
    let mut slots = Vec::new();
    let Some(sr_node) = inner.nodes.get(sr.index()).and_then(Option::as_ref) else {
        return slots;
    };
    let Some(mut cur) = sr_node.first_child else {
        return slots;
    };
    let cap = inner.nodes.len().saturating_mul(2).saturating_add(4);
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > cap {
            break;
        }
        let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
            break;
        };
        if is_html_slot_node(node) {
            slots.push(cur);
        }
        if let Some(child) = node.first_child {
            cur = child;
            continue;
        }
        loop {
            steps += 1;
            if steps > cap || cur == sr {
                return slots;
            }
            let Some(cn) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
                return slots;
            };
            if let Some(sib) = cn.next_sibling {
                cur = sib;
                break;
            }
            let Some(p) = cn.parent else {
                return slots;
            };
            cur = p;
        }
    }
    slots
}

/// Single-borrow O(|sr| + |host_children|) snapshot of every `<slot>` in `sr`
/// and its effective assigned nodes list.
fn snapshot_one_shadow_root_inner(inner: &DomTreeInner, sr: NodeId) -> Vec<SlotEntry> {
    let Some(host) = inner.shadow_roots.get(&sr).map(|info| info.host) else {
        return Vec::new();
    };
    let slots = collect_shadow_root_slots_inner(inner, sr);
    if slots.is_empty() {
        return Vec::new();
    }
    let manual = inner
        .shadow_root_flags
        .get(&sr)
        .is_some_and(|flags| flags.manual_slots);
    let mut host_slottables: Vec<(NodeId, &str)> = Vec::new();
    if let Some(host_node) = inner.nodes.get(host.index()).and_then(Option::as_ref) {
        let mut child = host_node.first_child;
        let cap = inner.nodes.len();
        let mut steps = 0usize;
        while let Some(cid) = child {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(cn) = inner.nodes.get(cid.index()).and_then(Option::as_ref) else {
                break;
            };
            match &cn.data {
                NodeData::Element { .. } => {
                    let sname = cn.get_attribute_ns("", "slot").unwrap_or("");
                    host_slottables.push((cid, sname));
                }
                NodeData::Text { .. } => {
                    host_slottables.push((cid, ""));
                }
                _ => {}
            }
            child = cn.next_sibling;
        }
    }
    if manual {
        return slots
            .into_iter()
            .map(|s| {
                let assigned = inner
                    .manual_slot_assignments
                    .get(&s)
                    .map(|list| {
                        list.iter()
                            .copied()
                            .filter(|c| host_slottables.iter().any(|(hc, _)| hc == c))
                            .collect()
                    })
                    .unwrap_or_default();
                (s, assigned)
            })
            .collect();
    }
    let mut seen_names: Vec<&str> = Vec::with_capacity(slots.len());
    slots
        .into_iter()
        .map(|s| {
            let sname = inner
                .nodes
                .get(s.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.get_attribute_ns("", "name"))
                .unwrap_or("");
            if seen_names.contains(&sname) {
                (s, Vec::new())
            } else {
                seen_names.push(sname);
                let assigned = host_slottables
                    .iter()
                    .filter_map(|&(cid, cname)| (cname == sname).then_some(cid))
                    .collect();
                (s, assigned)
            }
        })
        .collect()
}

#[inline]
fn classify_child_node(inner: &DomTreeInner, child: NodeId, node: &Node) -> (u8, bool, bool, bool) {
    // Returns `(leaf_kind, may_bear_name, is_head_or_frag, is_slottable)`.
    match &node.data {
        NodeData::Text { .. } => {
            let kind = if node.first_child.is_none() {
                DomTree::MUTATION_LEAF_TEXT_OR_COMMENT
            } else {
                DomTree::MUTATION_LEAF_COMPLEX
            };
            (kind, false, false, true)
        }
        NodeData::Comment { .. } => {
            let kind = if node.first_child.is_none() {
                DomTree::MUTATION_LEAF_TEXT_OR_COMMENT
            } else {
                DomTree::MUTATION_LEAF_COMPLEX
            };
            (kind, false, false, false)
        }
        NodeData::DocumentFragment => (
            DomTree::MUTATION_LEAF_COMPLEX,
            true,
            true,
            node.first_child.is_some(),
        ),
        NodeData::Element {
            name,
            attrs,
            template_contents,
            ..
        } => {
            use diting_html5ever::local_name;
            let is_common_plain = matches!(
                name.local,
                local_name!("div")
                    | local_name!("span")
                    | local_name!("li")
                    | local_name!("p")
                    | local_name!("a")
                    | local_name!("path")
                    | local_name!("rect")
                    | local_name!("line")
                    | local_name!("circle")
                    | local_name!("g")
                    | local_name!("text")
                    | local_name!("tspan")
                    | local_name!("td")
                    | local_name!("tr")
                    | local_name!("label")
                    | local_name!("input")
                    | local_name!("button")
                    | local_name!("svg")
            );
            let is_leaf = node.first_child.is_none()
                && template_contents.is_none()
                && (inner.shadow_roots_by_host.is_empty()
                    || !inner.shadow_roots_by_host.contains_key(&child));
            if !is_leaf {
                let is_head = !is_common_plain
                    && (name.local == local_name!("head")
                        || (name.local.len() == 4
                            && name.local.as_str().eq_ignore_ascii_case("head")));
                return (DomTree::MUTATION_LEAF_COMPLEX, true, is_head, true);
            }
            let may_bear_name = !attrs.is_empty()
                && attrs.iter().any(|a| {
                    (a.name.local == local_name!("id") || a.name.local == local_name!("name"))
                        && a.name.ns.is_empty()
                        && !a.value.is_empty()
                });
            if is_common_plain {
                return (
                    DomTree::MUTATION_LEAF_PLAIN_ELEMENT,
                    may_bear_name,
                    false,
                    true,
                );
            }
            let local = name.local.as_str();
            let is_head = local.len() == 4 && local.eq_ignore_ascii_case("head");
            let is_special = local.as_bytes().contains(&b'-')
                || matches!(
                    local,
                    "script"
                        | "link"
                        | "style"
                        | "iframe"
                        | "frame"
                        | "base"
                        | "details"
                        | "selectedcontent"
                        | "option"
                        | "dialog"
                );
            let kind = if is_special {
                DomTree::MUTATION_LEAF_COMPLEX
            } else {
                DomTree::MUTATION_LEAF_PLAIN_ELEMENT
            };
            (kind, may_bear_name, is_head, true)
        }
        _ => (DomTree::MUTATION_LEAF_COMPLEX, true, false, false),
    }
}

#[inline]
fn push_unique_sr(buf: &mut [Option<NodeId>; 4], len: &mut usize, sr: NodeId) {
    if !buf[..*len].contains(&Some(sr)) && *len < buf.len() {
        buf[*len] = Some(sr);
        *len += 1;
    }
}

/// The encapsulation mode recorded by a native shadow root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShadowRootMode {
    Open,
    Closed,
}

/// Stable metadata for a shadow-root node in this tree.
///
/// A shadow root owns an ordinary child list, but is not an ordinary child of
/// its host. The separate host edge keeps `parentNode`-style walks scoped to
/// one tree while still allowing composed-tree operations to cross explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShadowRoot {
    pub id: NodeId,
    pub host: NodeId,
    pub mode: ShadowRootMode,
}

/// Initialization flags recorded on a native shadow root (`attachShadow` /
/// declarative `<template shadowrootmode>`), mirroring Moli's `ShadowRootInit`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ShadowRootFlags {
    pub delegates_focus: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub manual_slots: bool,
}

const RESERVED_CUSTOM_ELEMENT_NAMES: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

/// WHATWG HTML "valid custom element name" (refreshed 2022 production,
/// aligned with Moli's `moli_dom::custom_elements::is_valid_custom_element_name`).
pub fn is_valid_custom_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut has_hyphen = false;
    for ch in chars {
        if ch.is_ascii_uppercase() {
            return false;
        }
        if matches!(ch, '\0' | '\t' | '\n' | '\u{000C}' | '\r' | ' ' | '/' | '>') {
            return false;
        }
        if ch == '-' {
            has_hyphen = true;
        }
    }
    has_hyphen && !RESERVED_CUSTOM_ELEMENT_NAMES.contains(&name)
}

/// WHATWG DOM §4.8 `attachShadow` / HTML §13.2.6.4.7 declarative shadow host allowlist.
pub fn is_valid_shadow_host_local_name(local: &str) -> bool {
    matches!(
        local,
        "article"
            | "aside"
            | "blockquote"
            | "body"
            | "div"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "main"
            | "nav"
            | "p"
            | "section"
            | "span"
    ) || is_valid_custom_element_name(local)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachShadowError {
    HostIsNotElement,
    HostAlreadyHasShadowRoot,
    InvalidShadowRoot,
}

impl fmt::Display for AttachShadowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::HostIsNotElement => "shadow host is not an element",
            Self::HostAlreadyHasShadowRoot => "shadow host already has a shadow root",
            Self::InvalidShadowRoot => "shadow root is not a detached fragment node",
        };
        f.write_str(message)
    }
}

impl std::error::Error for AttachShadowError {}

impl DomTree {
    /// Create and attach a native shadow-root node to `host`.
    pub fn attach_shadow_root(
        &self,
        host: NodeId,
        mode: ShadowRootMode,
    ) -> Result<NodeId, AttachShadowError> {
        {
            let inner = self.inner.borrow();
            let host_is_element = super::dirty_bits::is_live_slot(&inner, host)
                && inner
                    .nodes
                    .get(host.index())
                    .and_then(|node| node.as_ref())
                    .is_some_and(Node::is_element);
            if !host_is_element {
                return Err(AttachShadowError::HostIsNotElement);
            }
            if inner.shadow_roots_by_host.contains_key(&host) {
                return Err(AttachShadowError::HostAlreadyHasShadowRoot);
            }
        }

        let root = self.new_node(NodeData::DocumentFragment);
        // A freshly allocated document-fragment backing node satisfies every
        // invariant below. If this ever fails, remove it so the arena does not
        // retain an unreachable allocation.
        if let Err(error) = self.attach_shadow_root_node(host, root, mode) {
            self.remove(root);
            return Err(error);
        }
        Ok(root)
    }

    /// Attach an existing detached fragment node as a shadow root. The node
    /// must be an unregistered Document-data node with no ordinary links.
    pub(crate) fn attach_shadow_root_node(
        &self,
        host: NodeId,
        root: NodeId,
        mode: ShadowRootMode,
    ) -> Result<(), AttachShadowError> {
        let mut inner = self.inner.borrow_mut();
        let host_is_element = super::dirty_bits::is_live_slot(&inner, host)
            && inner
                .nodes
                .get(host.index())
                .and_then(|node| node.as_ref())
                .is_some_and(Node::is_element);
        if !host_is_element {
            return Err(AttachShadowError::HostIsNotElement);
        }
        if inner.shadow_roots_by_host.contains_key(&host) {
            return Err(AttachShadowError::HostAlreadyHasShadowRoot);
        }

        let valid_root = root != inner.document
            && super::dirty_bits::is_live_slot(&inner, root)
            && !inner.shadow_roots.contains_key(&root)
            && inner
                .nodes
                .get(root.index())
                .and_then(|node| node.as_ref())
                .is_some_and(|node| {
                    matches!(node.data, NodeData::Document | NodeData::DocumentFragment)
                        && node.parent.is_none()
                        && node.prev_sibling.is_none()
                        && node.next_sibling.is_none()
                });
        if !valid_root {
            return Err(AttachShadowError::InvalidShadowRoot);
        }

        let info = ShadowRoot {
            id: root,
            host,
            mode,
        };
        inner.shadow_roots.insert(root, info);
        inner.shadow_roots_by_host.insert(host, root);
        on_shadow_root_added(&mut inner, host, root);
        let anc = super::style_epoch::ancestor_info_inner(&inner, host);
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            root,
            super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
        );
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            host,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        if inner.has_any_match_cache() {
            super::dirty_bits::stamp_match_dirty_scoped(&mut inner, anc.connected, |d| {
                d.parent_zone(host);
                d.inserted(root);
            });
        }
        if anc.connected {
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            super::style_epoch::on_connected_subtree_attached(&mut inner, root, anc.inside_style);
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            inner.within_stylesheet_epoch_gen = inner.within_stylesheet_epoch_gen.wrapping_add(1);
        }
        super::bulk_free::on_node_attached(&mut inner, host, root, anc.connected);
        Ok(())
    }

    /// True when at least one shadow root is hosted on an element at or below
    /// `root` (via parent or shadow-root-to-host edges). O(1) when no shadow
    /// roots exist anywhere in the tree, for leaf nodes, for shadow hosts, or
    /// on cache hit in `ShadowAncestorsCache`.
    pub fn subtree_has_shadow_roots(&self, root: NodeId) -> bool {
        let inner = self.inner.borrow();
        if inner.shadow_roots.is_empty() {
            return false;
        }
        let tgen = inner.fast_aux.shadow_topo_gen;
        let slots = inner.subtree_shadow_cache.get();
        if let Some((tg, r, v)) = slots[0]
            && tg == tgen
            && r == root
        {
            return v;
        }
        if let Some((tg, r, v)) = slots[1]
            && tg == tgen
            && r == root
        {
            return v;
        }
        if inner.shadow_roots_by_host.contains_key(&root) {
            return true;
        }
        if inner.generations.get(root.index()).copied() != Some(root.generation()) {
            return false;
        }
        let Some(root_node) = inner.nodes.get(root.index()).and_then(Option::as_ref) else {
            return false;
        };
        if root_node.first_child.is_none() {
            return false;
        }
        let val = sac_subtree_has_shadow_roots(&inner, root);
        inner
            .subtree_shadow_cache
            .set([Some((tgen, root, val)), slots[0]]);
        val
    }

    /// Return the native root hosted by `host`, including closed roots. Web API
    /// visibility is intentionally left to the caller.
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.inner.borrow().shadow_roots_by_host.get(&host).copied()
    }

    /// Every registered shadow-root node, in no particular order. The
    /// rendering passes (styles, layout, image prefetch) walk these in
    /// addition to the ordinary tree so shadow content paints; ordinary DOM
    /// traversal must stay tree-scoped.
    pub fn shadow_roots(&self) -> Vec<NodeId> {
        self.inner.borrow().shadow_roots.keys().copied().collect()
    }

    pub fn shadow_root_info(&self, root: NodeId) -> Option<ShadowRoot> {
        self.inner.borrow().shadow_roots.get(&root).copied()
    }

    pub fn shadow_root_flags(&self, root: NodeId) -> ShadowRootFlags {
        self.inner
            .borrow()
            .shadow_root_flags
            .get(&root)
            .copied()
            .unwrap_or_default()
    }

    pub fn set_shadow_root_flags(&self, root: NodeId, flags: ShadowRootFlags) {
        let mut inner = self.inner.borrow_mut();
        if inner.shadow_roots.contains_key(&root) {
            inner.shadow_root_flags.insert(root, flags);
        }
    }

    pub fn is_scripting_enabled(&self) -> bool {
        self.inner.borrow().scripting_enabled
    }

    pub fn set_scripting_enabled(&self, enabled: bool) {
        self.inner.borrow_mut().scripting_enabled = enabled;
    }

    pub fn is_valid_shadow_host_element(&self, host: NodeId) -> bool {
        self.with_node(host, |n| {
            n.as_element().is_some_and(|name| {
                name.ns.as_str() == "http://www.w3.org/1999/xhtml"
                    && is_valid_shadow_host_local_name(name.local.as_str())
            })
        })
        .unwrap_or(false)
    }

    pub fn is_shadow_root(&self, node: NodeId) -> bool {
        self.inner.borrow().shadow_roots.contains_key(&node)
    }

    /// Return the root of `node`'s local tree scope. This follows ordinary
    /// parent links only, so a shadow descendant resolves to its ShadowRoot and
    /// a light descendant resolves to its document or detached subtree root.
    pub fn tree_scope_root(&self, node: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let mut current = node;
        for _ in 0..=inner.nodes.len() {
            let current_node = inner.nodes.get(current.index())?.as_ref()?;
            match current_node.parent {
                Some(parent) => current = parent,
                None => return Some(current),
            }
        }
        None
    }

    pub fn containing_shadow_root(&self, node: NodeId) -> Option<NodeId> {
        let root = self.tree_scope_root(node)?;
        self.is_shadow_root(root).then_some(root)
    }

    /// Return the topmost root after crossing ShadowRoot-to-host edges. This is
    /// the native counterpart of `getRootNode({ composed: true })`.
    pub fn shadow_including_root(&self, node: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let mut current = node;
        for _ in 0..=inner.nodes.len() {
            let current_node = inner.nodes.get(current.index())?.as_ref()?;
            if let Some(parent) = current_node.parent {
                current = parent;
            } else if let Some(root) = inner.shadow_roots.get(&current) {
                current = root.host;
            } else {
                return Some(current);
            }
        }
        None
    }

    fn host_including_parent(inner: &DomTreeInner, node: NodeId) -> Option<NodeId> {
        inner
            .nodes
            .get(node.index())
            .and_then(|entry| entry.as_ref())
            .and_then(|entry| entry.parent)
            .or_else(|| inner.shadow_roots.get(&node).map(|root| root.host))
            .or_else(|| inner.template_hosts_by_contents.get(&node).copied())
    }

    /// Returns `true` if `node` is an inclusive ancestor of `parent` along
    /// `parent` and `ShadowRoot.host` links (matching JS `parentNode` / `host`
    /// traversal in `check_pre_insert_valid`).
    pub fn is_host_including_inclusive_ancestor(&self, parent: NodeId, node: NodeId) -> bool {
        if parent == node {
            return true;
        }
        let inner = self.inner.borrow();
        let node_can_be_ancestor = inner
            .nodes
            .get(node.index())
            .and_then(|entry| entry.as_ref())
            .is_some_and(|entry| {
                entry.first_child.is_some()
                    || matches!(
                        entry.data,
                        NodeData::Element {
                            template_contents: Some(_),
                            ..
                        }
                    )
            })
            || inner.shadow_roots_by_host.contains_key(&node);
        if !node_can_be_ancestor {
            return false;
        }
        let mut current = Some(parent);
        for _ in 0..=inner.nodes.len() {
            let Some(cur) = current else {
                return false;
            };
            if cur == node {
                return true;
            }
            current = Self::host_including_parent(&inner, cur);
        }
        true
    }

    /// DOM insertion rejects a node when it is a host-including inclusive
    /// ancestor of the destination parent. Ordinary parent links are not enough
    /// for this check because a ShadowRoot's or `<template>` content fragment's
    /// parent is intentionally null.
    pub(crate) fn would_create_host_including_cycle(
        inner: &DomTreeInner,
        parent: NodeId,
        child: NodeId,
    ) -> bool {
        if parent == child {
            return true;
        }
        let child_can_be_ancestor = inner
            .nodes
            .get(child.index())
            .and_then(|entry| entry.as_ref())
            .is_some_and(|entry| {
                entry.first_child.is_some()
                    || matches!(
                        entry.data,
                        super::NodeData::Element {
                            template_contents: Some(_),
                            ..
                        }
                    )
            })
            || inner.shadow_roots_by_host.contains_key(&child);
        if !child_can_be_ancestor {
            return false;
        }

        let mut current = Some(parent);
        for _ in 0..=inner.nodes.len() {
            let node = match current {
                Some(node) => node,
                None => return false,
            };
            if node == child {
                return true;
            }
            current = Self::host_including_parent(inner, node);
        }

        // A valid host-including chain cannot be longer than the arena. Refuse
        // mutation if pre-existing corruption ever violates that invariant.
        true
    }

    pub const MUTATION_LEAF_COMPLEX: u8 = 0;
    pub const MUTATION_LEAF_TEXT_OR_COMMENT: u8 = 1;
    pub const MUTATION_LEAF_PLAIN_ELEMENT: u8 = 2;

    pub const MUT_FLAG_PARENT_CONN: u16 = 1 << 0;
    pub const MUT_FLAG_MOVED_CONN: u16 = 1 << 1;
    pub const MUT_FLAG_PARENT_IN_DOC_ORDER: u16 = 1 << 2;
    pub const MUT_FLAG_OLD_IN_DOC_ORDER: u16 = 1 << 3;
    pub const MUT_FLAG_PARENT_IS_STYLE: u16 = 1 << 4;
    pub const MUT_FLAG_PARENT_IS_HEAD: u16 = 1 << 5;
    pub const MUT_FLAG_SELECT_PARENT: u16 = 1 << 6;
    pub const MUT_FLAG_CHILD_IS_HEAD_OR_FRAG: u16 = 1 << 7;
    pub const MUT_FLAG_CHILD_MAY_BEAR_NAME: u16 = 1 << 8;

    /// Single-borrow pre-mutation probe for `scan_append` / `scan_insert_before`.
    ///
    /// Computes connectivity, document-order reachability, parent tag flags,
    /// child leaf classification, and — ONLY when `child` can actually affect a
    /// shadow root's slot assignments — the pre-mutation slot snapshot.
    ///
    /// Returns `(resolved_parent, mv, flags, leaf_kind, slot_before)`.
    #[allow(clippy::type_complexity)]
    pub fn probe_child_insert(
        &self,
        parent_or_ref: NodeId,
        child: NodeId,
        resolve_ref_parent: bool,
    ) -> (
        NodeId,
        Option<(NodeId, Option<NodeId>, Option<NodeId>)>,
        u16,
        u8,
        ShadowSlotSnapshot,
    ) {
        let inner = self.inner.borrow();
        let parent = if resolve_ref_parent {
            inner
                .nodes
                .get(parent_or_ref.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.parent)
                .unwrap_or(parent_or_ref)
        } else {
            parent_or_ref
        };
        let (parent_in_doc, parent_conn, parent_sr) = scope_walk_inner(&inner, parent);
        let child_node = inner.nodes.get(child.index()).and_then(Option::as_ref);
        let mv = child_node.and_then(|cn| {
            cn.parent
                .map(|old_p| (old_p, cn.prev_sibling, cn.next_sibling))
        });
        let (old_in_doc, moved_conn, old_sr) = match mv {
            Some((old_p, _, _)) if old_p == parent => (parent_in_doc, parent_conn, parent_sr),
            Some((old_p, _, _)) => scope_walk_inner(&inner, old_p),
            None => {
                if child == inner.document {
                    (true, true, None)
                } else if let Some(sr_info) = inner.shadow_roots.get(&child) {
                    (
                        false,
                        Self::is_connected_inner(&inner, sr_info.host),
                        Some(child),
                    )
                } else {
                    (false, false, None)
                }
            }
        };
        let (parent_is_style, parent_is_head, select_parent) = inner
            .nodes
            .get(parent.index())
            .and_then(Option::as_ref)
            .and_then(Node::as_element)
            .map_or((false, false, false), |el| {
                let l = el.local.as_str();
                (
                    l.eq_ignore_ascii_case("style"),
                    l.eq_ignore_ascii_case("head"),
                    matches!(l, "select" | "optgroup"),
                )
            });
        let (leaf_kind, may_bear_name, child_is_head_or_frag, child_is_slottable) = match child_node
        {
            Some(cn) => classify_child_node(&inner, child, cn),
            None => (Self::MUTATION_LEAF_COMPLEX, false, false, false),
        };
        let mut flags = 0u16;
        if parent_conn {
            flags |= Self::MUT_FLAG_PARENT_CONN;
        }
        if moved_conn {
            flags |= Self::MUT_FLAG_MOVED_CONN;
        }
        if parent_in_doc {
            flags |= Self::MUT_FLAG_PARENT_IN_DOC_ORDER;
        }
        if old_in_doc {
            flags |= Self::MUT_FLAG_OLD_IN_DOC_ORDER;
        }
        if parent_is_style {
            flags |= Self::MUT_FLAG_PARENT_IS_STYLE;
        }
        if parent_is_head {
            flags |= Self::MUT_FLAG_PARENT_IS_HEAD;
        }
        if select_parent {
            flags |= Self::MUT_FLAG_SELECT_PARENT;
        }
        if child_is_head_or_frag {
            flags |= Self::MUT_FLAG_CHILD_IS_HEAD_OR_FRAG;
        }
        if may_bear_name {
            flags |= Self::MUT_FLAG_CHILD_MAY_BEAR_NAME;
        }

        let mut slot_before = Vec::new();
        if !inner.shadow_roots.is_empty() {
            let mut affected = [None; 4];
            let mut n_affected = 0usize;
            if child_is_slottable {
                if let Some(&sr) = inner.shadow_roots_by_host.get(&parent) {
                    push_unique_sr(&mut affected, &mut n_affected, sr);
                }
                if let Some((old_p, _, _)) = mv
                    && let Some(&sr) = inner.shadow_roots_by_host.get(&old_p)
                {
                    push_unique_sr(&mut affected, &mut n_affected, sr);
                }
            }
            if parent_sr.is_some() || old_sr.is_some() {
                let child_has_slot = match leaf_kind {
                    Self::MUTATION_LEAF_TEXT_OR_COMMENT => false,
                    Self::MUTATION_LEAF_PLAIN_ELEMENT => child_node.is_some_and(is_html_slot_node),
                    _ => subtree_has_html_slot_inner(&inner, child),
                };
                if child_has_slot {
                    if let Some(sr) = parent_sr {
                        push_unique_sr(&mut affected, &mut n_affected, sr);
                    }
                    if let Some(sr) = old_sr {
                        push_unique_sr(&mut affected, &mut n_affected, sr);
                    }
                }
            }
            if n_affected > 0 {
                slot_before.reserve(n_affected);
                for sr in affected[..n_affected].iter().flatten().copied() {
                    slot_before.push((sr, snapshot_one_shadow_root_inner(&inner, sr)));
                }
            }
        }
        (parent, mv, flags, leaf_kind, slot_before)
    }

    /// Single-borrow pre-mutation probe for `scan_remove`.
    ///
    /// Returns `None` when `expected_parent` mismatches `child.parent`.
    #[allow(clippy::type_complexity)]
    pub fn probe_child_remove(
        &self,
        child: NodeId,
        expected_parent: Option<NodeId>,
    ) -> Option<(
        Option<NodeId>,
        Option<NodeId>,
        Option<NodeId>,
        u16,
        u8,
        ShadowSlotSnapshot,
    )> {
        let inner = self.inner.borrow();
        let child_node = inner.nodes.get(child.index()).and_then(Option::as_ref);
        let (parent_before, rm_prev, rm_next) = child_node.map_or((None, None, None), |cn| {
            (cn.parent, cn.prev_sibling, cn.next_sibling)
        });
        if let Some(exp) = expected_parent
            && parent_before != Some(exp)
        {
            return None;
        }
        let (child_in_doc, child_conn, parent_sr) = match parent_before {
            Some(p) => scope_walk_inner(&inner, p),
            None => {
                if child == inner.document {
                    (true, true, None)
                } else if let Some(sr_info) = inner.shadow_roots.get(&child) {
                    (
                        false,
                        Self::is_connected_inner(&inner, sr_info.host),
                        Some(child),
                    )
                } else {
                    (false, false, None)
                }
            }
        };
        let (parent_is_style, select_parent) = parent_before
            .and_then(|p| inner.nodes.get(p.index()).and_then(Option::as_ref))
            .and_then(Node::as_element)
            .map_or((false, false), |el| {
                let l = el.local.as_str();
                (
                    l.eq_ignore_ascii_case("style"),
                    matches!(l, "select" | "optgroup"),
                )
            });
        let (leaf_kind, may_bear_name, _, child_is_slottable) = match child_node {
            Some(cn) => classify_child_node(&inner, child, cn),
            None => (Self::MUTATION_LEAF_COMPLEX, false, false, false),
        };
        let mut flags = 0u16;
        if child_conn {
            flags |= Self::MUT_FLAG_MOVED_CONN;
        }
        if child_in_doc {
            flags |= Self::MUT_FLAG_OLD_IN_DOC_ORDER;
        }
        if parent_is_style {
            flags |= Self::MUT_FLAG_PARENT_IS_STYLE;
        }
        if select_parent {
            flags |= Self::MUT_FLAG_SELECT_PARENT;
        }
        if may_bear_name {
            flags |= Self::MUT_FLAG_CHILD_MAY_BEAR_NAME;
        }

        let mut slot_before = Vec::new();
        if !inner.shadow_roots.is_empty()
            && let Some(p) = parent_before
        {
            let mut affected = [None; 4];
            let mut n_affected = 0usize;
            if child_is_slottable && let Some(&sr) = inner.shadow_roots_by_host.get(&p) {
                push_unique_sr(&mut affected, &mut n_affected, sr);
            }
            if let Some(sr) = parent_sr {
                let child_has_slot = match leaf_kind {
                    Self::MUTATION_LEAF_TEXT_OR_COMMENT => false,
                    Self::MUTATION_LEAF_PLAIN_ELEMENT => child_node.is_some_and(is_html_slot_node),
                    _ => subtree_has_html_slot_inner(&inner, child),
                };
                if child_has_slot {
                    push_unique_sr(&mut affected, &mut n_affected, sr);
                }
            }
            if n_affected > 0 {
                slot_before.reserve(n_affected);
                for sr in affected[..n_affected].iter().flatten().copied() {
                    slot_before.push((sr, snapshot_one_shadow_root_inner(&inner, sr)));
                }
            }
        }
        Some((
            parent_before,
            rm_prev,
            rm_next,
            flags,
            leaf_kind,
            slot_before,
        ))
    }

    /// Single-borrow pre-mutation shadow slot snapshot for `slot` / `name`
    /// attribute writes or removals. Returns an empty Vec unless `node` can
    /// actually affect a shadow root's slot assignments:
    /// - `attr_name == "slot"` -> only when `node` is an Element whose parent hosts a ShadowRoot.
    /// - `attr_name == "name"` -> only when `node` is an HTML `<slot>` inside a ShadowRoot.
    #[allow(clippy::type_complexity)]
    pub fn snapshot_shadow_slots_for_attr(
        &self,
        node: NodeId,
        attr_name: &str,
    ) -> ShadowSlotSnapshot {
        let inner = self.inner.borrow();
        if inner.shadow_roots.is_empty() {
            return Vec::new();
        }
        let Some(nd) = inner.nodes.get(node.index()).and_then(Option::as_ref) else {
            return Vec::new();
        };
        let sr_opt = if attr_name == "slot" {
            if nd.is_element() {
                nd.parent
                    .and_then(|p| inner.shadow_roots_by_host.get(&p).copied())
            } else {
                None
            }
        } else if attr_name == "name" {
            if is_html_slot_node(nd) {
                scope_walk_inner(&inner, node).2
            } else {
                None
            }
        } else {
            None
        };
        match sr_opt {
            Some(sr) => vec![(sr, snapshot_one_shadow_root_inner(&inner, sr))],
            None => Vec::new(),
        }
    }

    /// Single-borrow post-mutation diff against a `slot_before` snapshot,
    /// returning every `<slot>` raw `NodeId` that must fire `slotchange`
    /// (preserving the exact lost -> changed -> removed signaling order).
    pub fn diff_shadow_root_slots(&self, before: ShadowSlotSnapshot) -> Vec<i32> {
        if before.is_empty() {
            return Vec::new();
        }
        let inner = self.inner.borrow();
        let mut signaled: Vec<i32> = Vec::new();
        for (sr, prev_slots) in before {
            let cur_with_nodes = snapshot_one_shadow_root_inner(&inner, sr);
            for (s, now) in &cur_with_nodes {
                let lost = prev_slots
                    .iter()
                    .find(|(ps, _)| *ps == *s)
                    .is_some_and(|(_, prev)| prev.iter().any(|n| !now.contains(n)));
                let raw = s.raw() as i32;
                if lost && !signaled.contains(&raw) {
                    signaled.push(raw);
                }
            }
            for (s, now) in &cur_with_nodes {
                let changed = match prev_slots.iter().find(|(ps, _)| *ps == *s) {
                    Some((_, prev)) => prev != now,
                    None => !now.is_empty(),
                };
                let raw = s.raw() as i32;
                if changed && !signaled.contains(&raw) {
                    signaled.push(raw);
                }
            }
            for (ps, prev) in prev_slots {
                if !cur_with_nodes.iter().any(|(cs, _)| *cs == ps) && !prev.is_empty() {
                    let raw = ps.raw() as i32;
                    if !signaled.contains(&raw) {
                        signaled.push(raw);
                    }
                }
            }
        }
        signaled
    }
}

impl<'a> super::read_view::DomReadView<'a> {
    /// Return the live generation-tagged [`NodeId`] occupying arena `slot` under
    /// an already-held [`DomReadView`] borrow (zero extra `RefCell::borrow`).
    #[inline]
    pub fn live_node_id_at_slot(&self, slot: usize) -> Option<NodeId> {
        if self.0.nodes.get(slot).and_then(Option::as_ref).is_some() {
            let gen_u8 = self.0.generations.get(slot).copied().unwrap_or(0);
            Some(NodeId::from_slot(slot as u32, gen_u8))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod template_hierarchy_tests {
    #[test]
    fn template_host_including_ancestor_crosses_nested_templates() {
        let tree = crate::parse_html(
            r#"<template id="outer"><template id="inner"><div id="d"></div></template></template>"#,
        );
        let outer = tree.get_element_by_id("outer").expect("outer");
        let outer_content = tree.template_contents(outer).expect("outer content");
        let inner = tree.children(outer_content)[0];
        let inner_content = tree.template_contents(inner).expect("inner content");
        let div = tree.children(inner_content)[0];

        assert!(tree.read_view().has_template_hosts());
        assert!(tree.is_host_including_inclusive_ancestor(inner_content, outer));
        assert!(tree.is_host_including_inclusive_ancestor(div, outer));
        assert!(tree.is_host_including_inclusive_ancestor(div, inner));
        assert!(!tree.is_host_including_inclusive_ancestor(outer, div));
    }

    #[test]
    fn probe_child_insert_skips_slots_for_non_slot_nodes_inside_shadow_root() {
        use super::{DomTree, ShadowRootMode};
        use diting_html5ever::LocalName;

        let tree = crate::parse_html(
            "<html><body><div id='host'><span id='l'>hi</span></div></body></html>",
        );
        let host = tree.get_element_by_id("host").unwrap();
        let light = tree.get_element_by_id("l").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let wrap = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.append_child(sr, wrap);

        // Appending a plain non-slot element inside the shadow root must NOT
        // snapshot any shadow root.
        let td = tree.new_plain_html_element(LocalName::from("td"), false);
        let (_, _, flags, leaf, before) = tree.probe_child_insert(wrap, td, false);
        assert!(
            before.is_empty(),
            "non-slot element inside shadow root must skip slot snapshot"
        );
        assert_eq!(leaf, DomTree::MUTATION_LEAF_PLAIN_ELEMENT);
        assert_ne!(flags & DomTree::MUT_FLAG_PARENT_CONN, 0);
        assert_eq!(flags & DomTree::MUT_FLAG_PARENT_IN_DOC_ORDER, 0);

        // Appending a `<slot>` element inside the shadow root MUST snapshot `sr`
        // and fire `slotchange` because `host` has a light child `<span>`.
        let slot = tree.new_plain_html_element(LocalName::from("slot"), false);
        let (_, _, _, _, before_slot) = tree.probe_child_insert(wrap, slot, false);
        assert_eq!(before_slot.len(), 1);
        tree.append_child(wrap, slot);
        let sc = tree.diff_shadow_root_slots(before_slot);
        assert_eq!(sc, vec![slot.raw() as i32]);

        // Appending a light Comment to `host` is not slottable -> skips slot snapshot.
        let comment = tree.new_node(super::NodeData::Comment {
            contents: "c".into(),
        });
        let (_, _, _, _, before_comment) = tree.probe_child_insert(host, comment, false);
        assert!(before_comment.is_empty());

        // Appending a light Text child to `host` IS slottable -> snapshots & fires `slotchange`.
        let text = tree.new_node(super::NodeData::Text {
            contents: "t".into(),
        });
        let (_, _, _, _, before_text) = tree.probe_child_insert(host, text, false);
        assert_eq!(before_text.len(), 1);
        tree.append_child(host, text);
        assert_eq!(
            tree.diff_shadow_root_slots(before_text),
            vec![slot.raw() as i32]
        );

        // Removing a non-slot element inside `sr` skips slot snapshot; removing `light` fires `slotchange`.
        tree.append_child(wrap, td);
        let (_, _, _, _, _, rm_td_before) = tree.probe_child_remove(td, Some(wrap)).unwrap();
        assert!(rm_td_before.is_empty());
        let (_, _, _, _, _, rm_light_before) = tree.probe_child_remove(light, Some(host)).unwrap();
        assert_eq!(rm_light_before.len(), 1);
        tree.remove_child(light);
        assert_eq!(
            tree.diff_shadow_root_slots(rm_light_before),
            vec![slot.raw() as i32]
        );

        // `name` attr on a non-`<slot>` skips snapshot; `name` attr on `<slot>` fires `slotchange`.
        assert!(tree.snapshot_shadow_slots_for_attr(td, "name").is_empty());
        let attr_before = tree.snapshot_shadow_slots_for_attr(slot, "name");
        assert_eq!(attr_before.len(), 1);
        let _ = tree.set_attribute_fast(slot, "name", "x", false, false);
        assert_eq!(
            tree.diff_shadow_root_slots(attr_before),
            vec![slot.raw() as i32]
        );
    }

    #[test]
    fn p1_33_attach_shadow_root_validates_live_generation_and_tracks_orphan_attach() {
        use super::{AttachShadowError, NodeData, ShadowRootMode};
        use diting_html5ever::LocalName;

        let tree = crate::parse_html("<html><body></body></html>");

        // 1) Stale host NodeId after slot reuse must be rejected (no ABA corruption).
        let old_host = tree.new_plain_html_element(LocalName::from("div"), false);
        let (freed, _) = tree.free_detached_subtrees_bulk_stats(&[old_host]);
        assert!(freed);
        let new_host = tree.new_plain_html_element(LocalName::from("div"), false);
        assert_eq!(old_host.index(), new_host.index());
        assert_ne!(old_host, new_host);

        assert_eq!(
            tree.attach_shadow_root(old_host, ShadowRootMode::Open),
            Err(AttachShadowError::HostIsNotElement)
        );
        assert_eq!(tree.shadow_root(new_host), None);
        assert_eq!(tree.shadow_root_count(), 0);

        // Stale root NodeId after slot reuse must also be rejected by attach_shadow_root_node.
        let old_frag = tree.new_node(NodeData::DocumentFragment);
        let (freed_f, _) = tree.free_detached_subtrees_bulk_stats(&[old_frag]);
        assert!(freed_f);
        let new_frag = tree.new_node(NodeData::DocumentFragment);
        assert_eq!(old_frag.index(), new_frag.index());
        assert_ne!(old_frag, new_frag);
        assert_eq!(
            tree.attach_shadow_root_node(new_host, old_frag, ShadowRootMode::Open),
            Err(AttachShadowError::InvalidShadowRoot)
        );
        assert_eq!(tree.shadow_root(new_host), None);

        // 2) Orphan host shadow attachment bumps `detached_orphan_attach_gen` and
        //    updates `root_default_realms` / cross-realm overrides cleanly.
        tree.stamp_subtree_realm(new_host, 9, true);
        let gen0 = tree.read_view().detached_orphan_attach_gen();
        let sr = tree
            .attach_shadow_root(new_host, ShadowRootMode::Open)
            .expect("live orphan host accepts shadow root");
        {
            let rv = tree.read_view();
            assert!(
                rv.detached_orphan_attach_gen() > gen0,
                "attaching shadow root to orphan host must bump detached_orphan_attach_gen"
            );
            assert_eq!(rv.effective_node_realm(new_host), 9);
            assert_eq!(
                rv.effective_node_realm(sr),
                0,
                "shadow root created in realm 0 must preserve realm 0 under realm-9 orphan host"
            );
        }

        // Same-realm fragment attached via attach_shadow_root_node drops redundant root_default_realm.
        let host2 = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.stamp_subtree_realm(host2, 9, true);
        tree.stamp_subtree_realm(new_frag, 9, true);
        assert_eq!(tree.read_view().root_default_realm(new_frag), 9);
        let gen1 = tree.read_view().detached_orphan_attach_gen();
        tree.attach_shadow_root_node(host2, new_frag, ShadowRootMode::Closed)
            .expect("live same-realm fragment attaches");
        {
            let rv = tree.read_view();
            assert!(rv.detached_orphan_attach_gen() > gen1);
            assert_eq!(rv.root_default_realm(new_frag), 0);
            assert_eq!(rv.effective_node_realm(new_frag), 9);
        }
    }

    #[test]
    fn p2_11_cycle_leaf_self_loop_fragment_slottable_and_splice_invariants() {
        use super::{DomTree, NodeData, ShadowRootMode};
        use diting_html5ever::LocalName;

        let tree = crate::parse_html("<html><body><div id='host'></div></body></html>");
        let host = tree.get_element_by_id("host").unwrap();

        // 1) Leaf self-loop must be detected directly by `would_create_host_including_cycle`.
        let leaf = tree.new_plain_html_element(LocalName::from("span"), false);
        assert!(
            DomTree::would_create_host_including_cycle(&tree.inner.borrow(), leaf, leaf),
            "leaf self-loop must return true"
        );

        // 2) Non-empty DocumentFragment inserted into a shadow host must snapshot the host's
        //    shadow root slots; empty DocumentFragment skips the snapshot.
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let slot = tree.new_plain_html_element(LocalName::from("slot"), false);
        tree.append_child(sr, slot);

        let empty_frag = tree.new_node(NodeData::DocumentFragment);
        let (_, _, _, _, before_empty) = tree.probe_child_insert(host, empty_frag, false);
        assert!(before_empty.is_empty());

        let filled_frag = tree.new_node(NodeData::DocumentFragment);
        let frag_span = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.append_child(filled_frag, frag_span);
        let (_, _, _, _, before_filled) = tree.probe_child_insert(host, filled_frag, false);
        assert_eq!(
            before_filled.len(),
            1,
            "non-empty DocumentFragment targeting shadow host must snapshot shadow slots"
        );

        // 3) Direct `splice_fragment_children` rejects descendant cycles (including across
        //    shadow-root and `<template>` boundaries) and dead parents even for empty fragments.
        let cyc_frag = tree.new_node(NodeData::DocumentFragment);
        let a = tree.new_plain_html_element(LocalName::from("div"), false);
        let b = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.append_child(cyc_frag, a);
        tree.append_child(a, b);
        assert!(
            !tree.splice_fragment_children(b, cyc_frag),
            "splicing fragment into its own descendant must be rejected"
        );
        assert_eq!(tree.children(cyc_frag), vec![a]);
        assert_eq!(tree.children(b), Vec::<super::NodeId>::new());

        let sh_frag = tree.new_node(NodeData::DocumentFragment);
        let sh_host = tree.new_plain_html_element(LocalName::from("div"), false);
        tree.append_child(sh_frag, sh_host);
        let sh_sr = tree
            .attach_shadow_root(sh_host, ShadowRootMode::Open)
            .unwrap();
        let sh_inner = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.append_child(sh_sr, sh_inner);
        assert!(
            !tree.splice_fragment_children(sh_inner, sh_frag),
            "splicing fragment across shadow host into shadow descendant must be rejected"
        );
        assert_eq!(tree.children(sh_frag), vec![sh_host]);

        let tmpl_tree = crate::parse_html("<template id='t'><div id='inside'></div></template>");
        let tmpl = tmpl_tree.get_element_by_id("t").unwrap();
        let tmpl_content = tmpl_tree.template_contents(tmpl).unwrap();
        let tmpl_inside = tmpl_tree.children(tmpl_content)[0];
        let tmpl_frag = tmpl_tree.new_node(NodeData::DocumentFragment);
        tmpl_tree.append_child(tmpl_frag, tmpl);
        assert!(
            !tmpl_tree.splice_fragment_children(tmpl_inside, tmpl_frag),
            "splicing fragment across template host into template descendant must be rejected"
        );

        // Dead parent must be rejected even when fragment is empty.
        let dead = tree.new_plain_html_element(LocalName::from("div"), false);
        assert!(tree.free_detached_subtrees_bulk_stats(&[dead]).0);
        assert!(!tree.splice_fragment_children(dead, empty_frag));
    }

    #[test]
    fn wave10b_shadow_ancestors_cache_stays_o1_across_non_shadow_churn_and_invalidates_exact() {
        use super::{DomTree, NodeData, ShadowRootFlags, ShadowRootMode};
        use diting_html5ever::LocalName;

        let tree = DomTree::new();
        let mk = |tag: &str| tree.new_plain_html_element(LocalName::from(tag), false);

        // Two detached iframe-like subdocs: `sub_a` has nested shadow roots; `sub_b` has none.
        let sub_a = mk("html");
        let body_a = mk("body");
        let pane = mk("div");
        let host1 = mk("x-chart");
        let plain_branch = mk("section");
        let plain_leaf = mk("span");
        tree.append_child(sub_a, body_a);
        tree.append_child(body_a, pane);
        tree.append_child(pane, host1);
        tree.append_child(body_a, plain_branch);
        tree.append_child(plain_branch, plain_leaf);

        let sub_b = mk("html");
        let body_b = mk("body");
        let b_div = mk("div");
        tree.append_child(sub_b, body_b);
        tree.append_child(body_b, b_div);

        let sr1 = tree
            .attach_shadow_root(host1, ShadowRootMode::Closed)
            .unwrap();
        let inner_box = mk("div");
        let host2 = mk("x-axis");
        tree.append_child(sr1, inner_box);
        tree.append_child(inner_box, host2);
        let sr2 = tree
            .attach_shadow_root(host2, ShadowRootMode::Open)
            .unwrap();
        let sr2_leaf = mk("canvas");
        tree.append_child(sr2, sr2_leaf);

        // Verify exact answers for every kind of root: subdoc, intermediate, host, shadow root,
        // nested shadow root, leaf, unrelated subdoc, and main document.
        assert!(!tree.subtree_has_shadow_roots(tree.document()));
        assert!(tree.subtree_has_shadow_roots(sub_a));
        assert!(tree.subtree_has_shadow_roots(body_a));
        assert!(tree.subtree_has_shadow_roots(pane));
        assert!(tree.subtree_has_shadow_roots(host1));
        assert!(tree.subtree_has_shadow_roots(sr1));
        assert!(tree.subtree_has_shadow_roots(inner_box));
        assert!(tree.subtree_has_shadow_roots(host2));
        assert!(!tree.subtree_has_shadow_roots(sr2));
        assert!(!tree.subtree_has_shadow_roots(sr2_leaf));
        assert!(!tree.subtree_has_shadow_roots(plain_branch));
        assert!(!tree.subtree_has_shadow_roots(plain_leaf));
        assert!(!tree.subtree_has_shadow_roots(sub_b));
        assert!(!tree.subtree_has_shadow_roots(body_b));
        assert!(!tree.subtree_has_shadow_roots(b_div));

        // Non-shadow churn (append_child, insert_before, detach, remove_child,
        // remove, reparent, set_attribute_fast, append_child_detached_fast,
        // splice_fragment_children, set_element_text_single_borrow,
        // materialize_and_replace_children_fast on non-shadow container,
        // with_node_mut text edits, and bulk free) must keep
        // `ShadowAncestorsCache` valid with ZERO rebuilds.
        let initial_rebuilds = tree
            .inner
            .borrow()
            .fast_aux
            .shadow_anc
            .borrow()
            .rebuild_count;
        assert_eq!(initial_rebuilds, 1);
        let mut detached_out = Vec::new();
        for i in 0..20 {
            let item = mk("div");
            tree.append_child(plain_branch, item);
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }

            let sib = mk("span");
            tree.insert_before(item, sib);
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }

            // Detach + reattach + remove_child + intrinsic-geometry attr write
            // (all used to thrash `ShadowAncestorsCache::rebuild` in Perf-Dashboard!).
            tree.detach(sib);
            tree.append_child(b_div, sib);
            tree.set_attribute_fast(sib, "width", "120", false, false);
            tree.remove_child(sib);
            tree.remove(sib);
            assert!(!tree.subtree_has_shadow_roots(sub_b));
            assert!(tree.subtree_has_shadow_roots(sub_a));
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }

            let fast_child = mk("em");
            assert!(tree.append_child_detached_fast(plain_branch, fast_child, true));
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }

            let txt_el = mk("p");
            let tnode = tree.new_node(NodeData::Text {
                contents: "init".into(),
            });
            tree.append_child(txt_el, tnode);
            tree.append_child(b_div, txt_el);
            let _ = tree.set_element_text_single_borrow(
                txt_el,
                if i % 2 == 0 { "a" } else { "b" },
                &|_| true,
                true,
                &mut detached_out,
            );
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }
            let cur_tnode = tree.children(txt_el)[0];
            tree.with_node_mut(cur_tnode, |n| {
                if let NodeData::Text { contents } = &mut n.data {
                    *contents = format!("v{i}");
                }
            });
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }

            let frag = tree.new_node(NodeData::DocumentFragment);
            let fk = mk("b");
            tree.append_child(frag, fk);
            assert!(tree.splice_fragment_children(b_div, frag));
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }

            // Non-shadow `materialize_and_replace_children_fast` on sibling `sub_b`
            // must also keep `ShadowAncestorsCache` valid with 0 rebuilds!
            let mut m_nodes = Vec::new();
            let mut m_ids = Vec::new();
            let mut m_tops = Vec::new();
            assert!(tree.materialize_and_replace_children_fast(
                b_div,
                &mut m_nodes,
                &mut m_ids,
                &mut m_tops,
                0,
                false,
                false,
                true,
                Some((0, 0, false)),
            ));
            assert!(!tree.subtree_has_shadow_roots(sub_b));
            {
                let inner = tree.inner.borrow();
                let sac = inner.fast_aux.shadow_anc.borrow();
                assert!(sac.valid);
                assert_eq!(sac.rebuild_count, initial_rebuilds);
            }
        }
        assert!(tree.subtree_has_shadow_roots(sub_a));
        assert!(!tree.subtree_has_shadow_roots(plain_branch));
        assert!(!tree.subtree_has_shadow_roots(sub_b));
        assert_eq!(
            tree.inner
                .borrow()
                .fast_aux
                .shadow_anc
                .borrow()
                .rebuild_count,
            initial_rebuilds,
            "zero rebuilds allowed across non-shadow churn in sibling subtrees"
        );

        // Unhooked `materialize_and_replace_children_fast` detaching a shadow host
        // followed immediately by a plain `append_child` must NOT falsely advance cache.
        let mut mat_nodes = Vec::new();
        let mut mat_ids = Vec::new();
        let mut mat_tops = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            pane,
            &mut mat_nodes,
            &mut mat_ids,
            &mut mat_tops,
            0,
            false,
            false,
            true,
            None,
        ));
        let decoy = mk("div");
        tree.append_child(plain_branch, decoy);
        assert!(
            !tree.subtree_has_shadow_roots(sub_a),
            "unhooked materialize_and_replace detaching host1 must invalidate shadow cache"
        );
        assert!(!tree.subtree_has_shadow_roots(pane));
        assert!(tree.subtree_has_shadow_roots(host1));
        tree.append_child(pane, host1);
        assert!(tree.subtree_has_shadow_roots(sub_a));
        assert!(tree.subtree_has_shadow_roots(pane));

        // Moving `pane` (which contains `host1`) into `sub_b` must immediately flip both!
        tree.detach(pane);
        assert!(!tree.subtree_has_shadow_roots(sub_a));
        assert!(tree.subtree_has_shadow_roots(pane));
        tree.append_child(body_b, pane);
        assert!(!tree.subtree_has_shadow_roots(sub_a));
        assert!(tree.subtree_has_shadow_roots(sub_b));
        assert!(tree.subtree_has_shadow_roots(body_b));

        // Cloning a clonable shadow host creates a detached shadow root and invalidates via shadow_count.
        tree.set_shadow_root_flags(
            sr1,
            ShadowRootFlags {
                clonable: true,
                ..Default::default()
            },
        );
        let cloned_host1 = tree.clone_node(host1, true).unwrap();
        assert!(tree.subtree_has_shadow_roots(cloned_host1));

        // Removing `cloned_host1` via `remove` invalidates cache cleanly.
        tree.remove(cloned_host1);
        assert!(!tree.subtree_has_shadow_roots(cloned_host1));
        assert!(tree.subtree_has_shadow_roots(sub_b));

        // Detaching `pane` and bulk-freeing it removes both nested shadow roots (`sr1`, `sr2`).
        tree.detach(pane);
        assert!(!tree.subtree_has_shadow_roots(sub_b));
        assert!(tree.subtree_has_shadow_roots(pane));
        assert!(tree.free_detached_subtrees_bulk(&[pane]));
        assert_eq!(tree.shadow_root_count(), 0);
        assert!(!tree.subtree_has_shadow_roots(pane));
        assert!(!tree.subtree_has_shadow_roots(sub_b));
    }

    #[test]
    #[ignore = "Wave 14D Target 1 microbench: Perf-Dashboard non-shadow churn with 50 sibling shadow roots"]
    fn bench_wave14d_shadow_anc_zero_rebuilds() {
        use super::{DomTree, ShadowRootMode};
        use diting_html5ever::LocalName;
        let tree = DomTree::new();
        let mk = |tag: &str| tree.new_plain_html_element(LocalName::from(tag), false);
        let sub_a = mk("html");
        let body_a = mk("body");
        tree.append_child(sub_a, body_a);
        for _ in 0..50 {
            let wrap = mk("div");
            let host = mk("x-widget");
            tree.append_child(body_a, wrap);
            tree.append_child(wrap, host);
            let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
            let leaf = mk("span");
            tree.append_child(sr, leaf);
        }
        let sub_b = mk("html");
        let body_b = mk("body");
        let container = mk("div");
        tree.append_child(sub_b, body_b);
        tree.append_child(body_b, container);

        assert!(tree.subtree_has_shadow_roots(sub_a));
        assert!(!tree.subtree_has_shadow_roots(sub_b));
        let start_rebuilds = tree
            .inner
            .borrow()
            .fast_aux
            .shadow_anc
            .borrow()
            .rebuild_count;

        let t0 = std::time::Instant::now();
        for i in 0..2000 {
            let el = mk("div");
            tree.append_child(container, el);
            tree.set_attribute_fast(el, "width", "100", false, false);
            assert!(!tree.subtree_has_shadow_roots(sub_b));
            assert!(tree.subtree_has_shadow_roots(sub_a));
            tree.detach(el);
            assert!(!tree.subtree_has_shadow_roots(sub_b));
            if i % 2 == 0 {
                tree.remove(el);
            } else {
                tree.free_detached_subtrees_bulk(&[el]);
            }
        }
        let dt = t0.elapsed();
        let end_rebuilds = tree
            .inner
            .borrow()
            .fast_aux
            .shadow_anc
            .borrow()
            .rebuild_count;
        assert_eq!(end_rebuilds, start_rebuilds);
        eprintln!(
            "=== WAVE14D T1 SHADOW_ANC (2000x non-shadow churn, 50 sibling shadow roots) === rebuilds={} elapsed={:?}",
            end_rebuilds - start_rebuilds,
            dt
        );
    }

    #[test]
    fn shadow_topology_epoch_skips_plain_dom_churn_and_bumps_on_all_shadow_moves() {
        use super::{DomTree, ShadowRootMode};
        use diting_html5ever::LocalName;

        let tree = DomTree::new();
        let mk = |tag: &str| tree.new_plain_html_element(LocalName::from(tag), false);

        let iframe_root = mk("html");
        let body = mk("body");
        let pane = mk("div");
        tree.append_child(iframe_root, body);
        tree.append_child(body, pane);

        // Attach an initial shadow host and prime ShadowAncestorsCache.
        let host0 = mk("x-chart");
        let sr0 = tree
            .attach_shadow_root(host0, ShadowRootMode::Closed)
            .unwrap();
        let inner_box = mk("div");
        tree.append_child(sr0, inner_box);
        tree.append_child(pane, host0);
        assert!(tree.subtree_has_shadow_roots(iframe_root));

        let topo0 = tree.shadow_topology_epoch();
        let wss0 = tree.within_stylesheet_epoch();

        // 1. Plain appendChild/removeChild/detach/text edits (both in light DOM
        //    and inside a ShadowRoot, including non-leaf wrappers!) must NOT bump
        //    shadow_topology_epoch.
        let tooltip = mk("div");
        let sp = mk("span");
        tree.append_text(sp, "42.3 ms");
        tree.append_child(tooltip, sp);
        tree.append_child(inner_box, tooltip);
        assert_eq!(
            tree.shadow_topology_epoch(),
            topo0,
            "appending shadow-free wrapper inside ShadowRoot must not bump shadow_topology_epoch"
        );
        let light_leaf = mk("span");
        tree.append_text(light_leaf, "status");
        tree.append_child(body, light_leaf);
        tree.remove_child(light_leaf);
        tree.remove_child(tooltip);
        tree.remove(light_leaf);
        assert_eq!(
            tree.shadow_topology_epoch(),
            topo0,
            "plain shadow-free append/remove/free must not bump shadow_topology_epoch"
        );
        assert_eq!(tree.within_stylesheet_epoch(), wss0);

        // 2. attach_shadow_root MUST bump shadow_topology_epoch.
        let host1 = mk("x-badge");
        let sr1 = tree
            .attach_shadow_root(host1, ShadowRootMode::Open)
            .unwrap();
        let topo1 = tree.shadow_topology_epoch();
        assert!(
            topo1 > topo0,
            "attach_shadow_root must bump shadow_topology_epoch"
        );

        // 3. Inserting a shadow host into a parent that ALREADY has shadow roots
        //    MUST bump shadow_topology_epoch.
        tree.append_child(pane, host1);
        let topo2 = tree.shadow_topology_epoch();
        assert!(
            topo2 > topo1,
            "inserting shadow host must bump shadow_topology_epoch"
        );

        // 4. Removing a shadow host MUST bump shadow_topology_epoch.
        tree.remove_child(host1);
        let topo3 = tree.shadow_topology_epoch();
        assert!(
            topo3 > topo2,
            "removing shadow host must bump shadow_topology_epoch"
        );

        // 5. Inserting and removing a wrapper containing a shadow host MUST bump.
        let wrapper = mk("section");
        tree.append_child(wrapper, host1);
        let topo4 = tree.shadow_topology_epoch();
        assert!(topo4 > topo3);
        tree.append_child(body, wrapper);
        let topo5 = tree.shadow_topology_epoch();
        assert!(
            topo5 > topo4,
            "inserting wrapper with shadow host must bump"
        );
        tree.remove_child(wrapper);
        let topo6 = tree.shadow_topology_epoch();
        assert!(topo6 > topo5, "removing wrapper with shadow host must bump");

        // 6. Bulk-freeing a detached shadow host MUST bump shadow_topology_epoch.
        assert!(tree.free_detached_subtrees_bulk(&[wrapper]));
        let topo7 = tree.shadow_topology_epoch();
        assert!(topo7 > topo6, "bulk-freeing shadow host must bump");
        assert!(!tree.is_shadow_root(sr1));

        // 7. Adding/removing <style> inside an existing ShadowRoot bumps
        //    within_stylesheet_epoch (so IframeShadowGroupsKey still invalidates!).
        let st = mk("style");
        tree.append_text(st, "div { color: red; }");
        tree.append_child(sr0, st);
        let wss1 = tree.within_stylesheet_epoch();
        assert!(
            wss1 > wss0,
            "adding <style> in ShadowRoot must bump within_stylesheet_epoch"
        );
        tree.remove_child(st);
        let wss2 = tree.within_stylesheet_epoch();
        assert!(
            wss2 > wss1,
            "removing <style> in ShadowRoot must bump within_stylesheet_epoch"
        );
    }
}
