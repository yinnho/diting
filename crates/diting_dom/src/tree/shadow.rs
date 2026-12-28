//! Shadow roots and host-including walks.
//!
//! These stay methods on `DomTree`. The shadow-root record lives here.

use std::fmt;

use super::{DomTree, DomTreeInner, Node, NodeData, NodeId};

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
            let host_is_element = inner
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
        let host_is_element = inner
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
        Ok(())
    }

    /// True when at least one shadow root is hosted on an element at or below
    /// `root` (via parent or shadow-root-to-host edges). O(1) when no shadow
    /// roots exist anywhere in the tree or on cache hit for `(structure_epoch_gen,
    /// within_structure_epoch_gen, root)`.
    pub fn subtree_has_shadow_roots(&self, root: NodeId) -> bool {
        let inner = self.inner.borrow();
        if inner.shadow_roots.is_empty() {
            return false;
        }
        let sgen = inner.structure_epoch_gen;
        let wgen = inner.within_structure_epoch_gen;
        let slots = inner.subtree_shadow_cache.get();
        if let Some((sg, wg, r, v)) = slots[0]
            && sg == sgen
            && wg == wgen
            && r == root
        {
            return v;
        }
        if let Some((sg, wg, r, v)) = slots[1]
            && sg == sgen
            && wg == wgen
            && r == root
        {
            return v;
        }
        let val = inner.shadow_roots.values().any(|sr| {
            let mut cur = Some(sr.host);
            for _ in 0..=inner.nodes.len() {
                let Some(c) = cur else { return false };
                if c == root {
                    return true;
                }
                if c == inner.document {
                    return false;
                }
                let next_parent = inner
                    .nodes
                    .get(c.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.parent);
                cur = next_parent.or_else(|| inner.shadow_roots.get(&c).map(|r| r.host));
            }
            false
        });
        inner
            .subtree_shadow_cache
            .set([Some((sgen, wgen, root, val)), slots[0]]);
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
}
