//! Zero-copy read-only view into [`DomTree`](super::DomTree) holding a single
//! `RefCell` borrow for fast tree traversals (Markdown export, simple selector
//! scans, cascade walk, iframe CSS collection).

use super::{DomTree, DomTreeInner, Node, NodeId, state};

/// Zero-copy read-only view into `DomTree` for the duration of a single
/// traversal (such as Markdown export). Holds the `RefCell` borrow so callers
/// can borrow `&Node`, tag names, text contents, and attribute values directly.
pub struct DomReadView<'a>(pub(super) std::cell::Ref<'a, DomTreeInner>);

impl DomReadView<'_> {
    pub fn document(&self) -> NodeId {
        self.0.document
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        if self.0.generations.get(id.index()).copied() != Some(id.generation()) {
            return None;
        }
        self.0.nodes.get(id.index())?.as_ref()
    }

    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.0.shadow_roots_by_host.get(&host).copied()
    }

    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.0.shadow_roots.get(&root).map(|sr| sr.host)
    }

    pub fn has_shadow_roots(&self) -> bool {
        !self.0.shadow_roots_by_host.is_empty()
    }

    pub fn has_template_hosts(&self) -> bool {
        !self.0.template_hosts_by_contents.is_empty()
    }

    pub fn template_host(&self, contents: NodeId) -> Option<NodeId> {
        self.0.template_hosts_by_contents.get(&contents).copied()
    }

    pub fn is_connected(&self, id: NodeId) -> bool {
        DomTree::is_connected_inner(&self.0, id)
    }

    pub fn node_slot_count(&self) -> usize {
        self.0.nodes.len()
    }

    /// Direct immutable slice view of the node arena for verified live-child
    /// walks inside a single `DomReadView` borrow (skips per-child `generations`
    /// lookups after validating the root).
    #[inline(always)]
    pub fn raw_nodes_slice(&self) -> &[Option<Node>] {
        self.0.nodes.as_slice()
    }

    /// Fast O(1)-cached shadow-including root of `id` (returns `id` itself when
    /// it is a detached root).
    #[inline(always)]
    pub fn root_of_fast(&self, id: NodeId) -> NodeId {
        super::alloc_pool::root_of_node_cached(&self.0, id)
    }

    /// Single-borrow metadata snapshot for `set_inner_html_impl`:
    /// `(has_inline_style, has_ss_elem, can_skip_old_id, tree_id, within_ss_ep, main_ss_ep, is_xml)`.
    #[inline]
    pub fn inner_html_scan_meta(&self) -> (bool, bool, bool, u64, u64, u64, bool) {
        let (has_inline, has_ss, can_skip_id) =
            super::id_index::inner_html_old_scan_hints_inner(&self.0);
        (
            has_inline,
            has_ss,
            can_skip_id,
            self.0.tree_id,
            self.0.within_stylesheet_epoch_gen,
            self.0.stylesheet_epoch_gen,
            DomTree::is_xml_document_inner(&self.0),
        )
    }

    /// Zero-borrow subtree shadow-root presence check under the already-held view.
    #[inline]
    pub fn subtree_has_shadow_roots(&self, root: NodeId) -> bool {
        !self.0.shadow_roots.is_empty()
            && super::shadow::sac_subtree_has_shadow_roots(&self.0, root)
    }

    #[inline]
    pub fn attr_rev(&self, id: NodeId) -> u32 {
        if self.0.generations.get(id.index()).copied() != Some(id.generation()) {
            return 0;
        }
        self.0.attr_revs.get(id.index()).copied().unwrap_or(0)
    }

    #[inline]
    pub fn is_focus_visible(&self, id: NodeId) -> bool {
        state::is_focus_visible_inner(&self.0, id)
    }

    /// Read the 1-byte dirty bitmask for `id` (`0` if dead or clean) without
    /// acquiring an additional `RefCell` borrow.
    #[inline]
    pub fn dirty_bits(&self, id: NodeId) -> u8 {
        if self.0.generations.get(id.index()).copied() != Some(id.generation()) {
            return 0;
        }
        self.0.dirty_bits.get(id.index()).copied().unwrap_or(0)
    }

    /// Zero-clone check for whether `id` is an HTML `<slot>` element.
    #[inline]
    pub fn is_html_slot_element(&self, id: NodeId) -> bool {
        self.get(id).is_some_and(super::slots::is_html_slot_node)
    }

    /// Zero-clone slot assignment lookup under the already-held borrow.
    #[inline]
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        super::slots::assigned_slot_inner(&self.0, node)
    }

    /// Zero-clone flat-tree parent matching `hit_test::flat_parent`: returns
    /// assigned `<slot>` for slotted light children, shadow host for direct
    /// children of a `ShadowRoot` (or the `ShadowRoot` itself), else `parent`.
    #[inline]
    pub fn flat_parent(&self, id: NodeId) -> Option<NodeId> {
        if !self.0.shadow_roots_by_host.is_empty()
            && let Some(slot) = super::slots::assigned_slot_inner(&self.0, id)
        {
            return Some(slot);
        }
        match self.get(id).and_then(|n| n.parent) {
            Some(p) => Some(self.shadow_host(p).unwrap_or(p)),
            None => self.shadow_host(id),
        }
    }

    /// Zero-clone composed-tree parent matching `composed::render_children`'s
    /// inverse (skips `<slot>` elements, crosses shadow-root boundaries).
    #[inline]
    pub fn composed_parent(&self, id: NodeId) -> Option<NodeId> {
        let mut child = id;
        let has_shadows = !self.0.shadow_roots_by_host.is_empty();
        if !has_shadows {
            let p = self.get(child)?.parent?;
            if !self.is_html_slot_element(p) {
                return Some(p);
            }
            child = p;
        }
        let cap = self.0.nodes.len().saturating_add(16);
        for _ in 0..cap {
            let p = match self.get(child).and_then(|n| n.parent) {
                Some(p) => p,
                None => return self.shadow_host(child),
            };
            if let Some(host) = self.shadow_host(p) {
                return Some(host);
            }
            if has_shadows && self.shadow_root(p).is_some() {
                if let Some(slot) = super::slots::assigned_slot_inner(&self.0, child) {
                    child = slot;
                    continue;
                }
                return Some(p);
            }
            if self.is_html_slot_element(p) {
                child = p;
                continue;
            }
            return Some(p);
        }
        None
    }

    /// Nodes directly assigned to an HTML `<slot>` element, or `None` if
    /// `slot` is not an HTML `<slot>` in a shadow tree (or `Some(Vec::new())`
    /// for duplicate later same-name slots, matching `DomTree::assigned_nodes`).
    pub fn assigned_nodes(&self, slot: NodeId) -> Option<Vec<NodeId>> {
        super::slots::assigned_nodes_inner(&self.0, slot)
    }
}
