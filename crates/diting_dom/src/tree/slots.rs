//! Slot assignment and flat-tree walks over shadow boundaries: which
//! `<slot>` a light child renders through (`assigned_slot`/
//! `assigned_nodes`) and the shadow-including successor/predecessor walks
//! the frame pump iterates with (`next_in_subtree` family). Split out of
//! `tree.rs` in batch 202 to ride under the layering audit's god-file
//! cap — read-only queries; the structural mutations stay in the parent.

use super::{DomTree, DomTreeInner, Node, NodeId, ShadowRootMode};
use diting_html5ever::{local_name, ns};

#[inline]
pub(super) fn is_html_slot_node(node: &Node) -> bool {
    node.as_element()
        .is_some_and(|name| name.local == local_name!("slot") && name.ns == ns!(html))
}

#[inline]
fn live_node(inner: &DomTreeInner, id: NodeId) -> Option<&Node> {
    if inner.generations.get(id.index()).copied() != Some(id.generation()) {
        return None;
    }
    inner.nodes.get(id.index())?.as_ref()
}

fn push_children_rev(inner: &DomTreeInner, parent: NodeId, stack: &mut Vec<NodeId>) {
    let mut cur = live_node(inner, parent).and_then(|n| n.last_child);
    let mut steps = 0usize;
    let cap = inner.nodes.len();
    while let Some(cid) = cur {
        steps += 1;
        if steps > cap {
            break;
        }
        stack.push(cid);
        cur = live_node(inner, cid).and_then(|n| n.prev_sibling);
    }
}

pub(super) fn assigned_slot_inner(inner: &DomTreeInner, node: NodeId) -> Option<NodeId> {
    if inner.shadow_roots_by_host.is_empty() {
        return None;
    }
    let node_ref = live_node(inner, node)?;
    let parent = node_ref.parent?;
    let &root = inner.shadow_roots_by_host.get(&parent)?;
    let name: &str = if node_ref.is_element() {
        node_ref.get_attribute_ns("", "slot").unwrap_or("")
    } else if node_ref.text_content_of_text_node().is_some() {
        ""
    } else {
        return None;
    };
    let manual = inner
        .shadow_root_flags
        .get(&root)
        .is_some_and(|f| f.manual_slots);
    let mut stack = Vec::with_capacity(16);
    push_children_rev(inner, root, &mut stack);
    let cap = inner.nodes.len();
    let mut steps = 0usize;
    while let Some(cand) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        let Some(cn) = live_node(inner, cand) else {
            continue;
        };
        if is_html_slot_node(cn) {
            if manual {
                if inner
                    .manual_slot_assignments
                    .get(&cand)
                    .is_some_and(|list| list.contains(&node))
                {
                    return Some(cand);
                }
            } else if cn.get_attribute_ns("", "name").unwrap_or("") == name {
                return Some(cand);
            }
        }
        if cn.last_child.is_some() {
            push_children_rev(inner, cand, &mut stack);
        }
    }
    None
}

pub(super) fn assigned_nodes_inner(inner: &DomTreeInner, slot: NodeId) -> Option<Vec<NodeId>> {
    let slot_node = live_node(inner, slot)?;
    if !is_html_slot_node(slot_node) {
        return None;
    }
    let mut cur = slot;
    let mut root = None;
    for _ in 0..=inner.nodes.len() {
        let n = live_node(inner, cur)?;
        match n.parent {
            Some(p) => cur = p,
            None => {
                if inner.shadow_roots.contains_key(&cur) {
                    root = Some(cur);
                }
                break;
            }
        }
    }
    let root = root?;
    let host = inner.shadow_roots.get(&root)?.host;
    let manual = inner
        .shadow_root_flags
        .get(&root)
        .is_some_and(|f| f.manual_slots);
    if manual {
        let Some(list) = inner.manual_slot_assignments.get(&slot) else {
            return Some(Vec::new());
        };
        let mut out = Vec::with_capacity(list.len());
        for &cand in list {
            if let Some(cn) = live_node(inner, cand)
                && cn.parent == Some(host)
                && (cn.is_element() || cn.text_content_of_text_node().is_some())
            {
                out.push(cand);
            }
        }
        return Some(out);
    }
    let name = slot_node.get_attribute_ns("", "name").unwrap_or("");
    let mut stack = Vec::with_capacity(16);
    push_children_rev(inner, root, &mut stack);
    let cap = inner.nodes.len();
    let mut steps = 0usize;
    while let Some(cand) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        if cand == slot {
            break;
        }
        let Some(cn) = live_node(inner, cand) else {
            continue;
        };
        if is_html_slot_node(cn) && cn.get_attribute_ns("", "name").unwrap_or("") == name {
            return Some(Vec::new());
        }
        if cn.last_child.is_some() {
            push_children_rev(inner, cand, &mut stack);
        }
    }
    let mut out = Vec::new();
    let mut c = live_node(inner, host).and_then(|n| n.first_child);
    let mut csteps = 0usize;
    while let Some(cid) = c {
        csteps += 1;
        if csteps > cap {
            break;
        }
        let Some(cn) = live_node(inner, cid) else {
            break;
        };
        let matches = if cn.is_element() {
            cn.get_attribute_ns("", "slot").unwrap_or("") == name
        } else if cn.text_content_of_text_node().is_some() {
            name.is_empty()
        } else {
            false
        };
        if matches {
            out.push(cid);
        }
        c = cn.next_sibling;
    }
    Some(out)
}

impl DomTree {
    /// Whether `node` is an HTML `<slot>` element. Slot assignment is defined
    /// only for HTML slots; same-local-name elements in other namespaces do
    /// not participate in the flattened tree.
    #[inline]
    pub fn is_html_slot_element(&self, node: NodeId) -> bool {
        let inner = self.inner.borrow();
        live_node(&inner, node).is_some_and(is_html_slot_node)
    }

    /// Return the first slot to which `node` is assigned.
    ///
    /// The node must be a direct light child of a shadow host. Element slot
    /// names and slot `name` values compare as exact strings; text nodes use
    /// the empty/default name. The first same-name slot in shadow-tree order
    /// wins, matching the HTML slot assignment algorithm.
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        assigned_slot_inner(&inner, node)
    }

    /// WHATWG DOM §4.2.9 `find a slot` with `open` flag set (`Element.assignedSlot`
    /// and `Text.assignedSlot`): returns `None` when the containing shadow root is
    /// `closed`.
    pub fn assigned_slot_open(&self, node: NodeId) -> Option<NodeId> {
        let slot = self.assigned_slot(node)?;
        let root = self.containing_shadow_root(slot)?;
        (self.shadow_root_info(root)?.mode == ShadowRootMode::Open).then_some(slot)
    }

    /// Nodes directly assigned to an HTML slot. The first same-name slot wins;
    /// later duplicate slots and slots with no matching light children return
    /// an empty list. `None` means `slot` is not a slot in a shadow tree.
    pub fn assigned_nodes(&self, slot: NodeId) -> Option<Vec<NodeId>> {
        let inner = self.inner.borrow();
        assigned_nodes_inner(&inner, slot)
    }

    /// All HTML `<slot>` elements in `root` in tree order.
    pub fn slots_in_shadow_root(&self, root: NodeId) -> Vec<NodeId> {
        let inner = self.inner.borrow();
        let mut out = Vec::new();
        let mut stack = Vec::with_capacity(16);
        push_children_rev(&inner, root, &mut stack);
        let cap = inner.nodes.len();
        let mut steps = 0usize;
        while let Some(cand) = stack.pop() {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(cn) = live_node(&inner, cand) else {
                continue;
            };
            if is_html_slot_node(cn) {
                out.push(cand);
            }
            if cn.last_child.is_some() {
                push_children_rev(&inner, cand, &mut stack);
            }
        }
        out
    }

    /// WHATWG HTML §4.11.4 `HTMLSlotElement.prototype.assign(...nodes)`.
    /// Updates manual slot assignments when `slot` is inside a manual-slot
    /// `ShadowRoot` and returns every `<slot>` in that shadow root whose
    /// effective `assigned_nodes` list changed (in tree order, for `slotchange`).
    pub fn assign_manual_slot(&self, slot: NodeId, nodes: &[NodeId]) -> Vec<NodeId> {
        if !self.is_html_slot_element(slot) {
            return Vec::new();
        }
        let Some(root) = self.containing_shadow_root(slot) else {
            return Vec::new();
        };
        if !self.shadow_root_flags(root).manual_slots {
            return Vec::new();
        }
        let Some(host) = self.shadow_root_info(root).map(|i| i.host) else {
            return Vec::new();
        };
        let all_slots = self.slots_in_shadow_root(root);
        let before: Vec<(NodeId, Vec<NodeId>)> = all_slots
            .iter()
            .map(|&s| (s, self.assigned_nodes(s).unwrap_or_default()))
            .collect();

        let host_children = self.children(host);
        let mut deduped = Vec::new();
        for &n in nodes {
            if host_children.contains(&n)
                && self
                    .get_node(n)
                    .is_some_and(|nd| nd.is_element() || nd.text_content_of_text_node().is_some())
                && !deduped.contains(&n)
            {
                deduped.push(n);
            }
        }
        {
            let mut inner = self.inner.borrow_mut();
            for &other_slot in &all_slots {
                if other_slot != slot
                    && let Some(list) = inner.manual_slot_assignments.get_mut(&other_slot)
                {
                    list.retain(|n| !deduped.contains(n));
                }
            }
            inner.manual_slot_assignments.insert(slot, deduped);
            if Self::is_connected_inner(&inner, host) {
                inner.bump_main_layout_epoch();
                inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            } else {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
        }

        before
            .into_iter()
            .filter_map(|(s, prev)| {
                let now = self.assigned_nodes(s).unwrap_or_default();
                (prev != now).then_some(s)
            })
            .collect()
    }

    /// Returns the node after `current` in document order, without leaving the
    /// subtree rooted at `root`.
    ///
    /// Keeping the ancestor climb inside the DOM avoids one JS/native crossing
    /// per ancestor when a TreeWalker reaches a deep leaf.
    pub fn next_in_subtree(&self, root: NodeId, current: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let current_node = inner.nodes.get(current.index())?.as_ref()?;
        if let Some(child) = current_node.first_child {
            return Some(child);
        }
        Self::climb_to_next_sibling(&inner, root, current)
    }

    /// Returns the node after the whole subtree rooted at `current`, in document
    /// order, without leaving the subtree rooted at `root`.
    ///
    /// This is `next_in_subtree` minus the descend-into-children step, which is
    /// what `NodeFilter.FILTER_REJECT` needs: it rejects a node *and* its
    /// descendants, unlike `FILTER_SKIP`, which only skips the node itself and
    /// is served by `next_in_subtree`.
    pub fn next_after_subtree(&self, root: NodeId, current: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        Self::climb_to_next_sibling(&inner, root, current)
    }

    /// Returns the node before `current` in document order, without leaving the
    /// subtree rooted at `root`. `root` has no predecessor within its own
    /// subtree, but it is itself reachable as one — a NodeIterator can return
    /// its root, unlike a TreeWalker.
    ///
    /// A NodeIterator applies no subtree pruning (DOM 6.2: FILTER_REJECT
    /// behaves as FILTER_SKIP), so unlike the TreeWalker's backward walk the
    /// whole step fits here instead of being interleaved with filter calls.
    pub fn prev_in_subtree(&self, root: NodeId, current: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        if current == root {
            return None;
        }
        let current_node = inner.nodes.get(current.index())?.as_ref()?;

        let Some(prev) = current_node.prev_sibling else {
            // No previous sibling: the parent immediately precedes `current`.
            return current_node.parent;
        };

        // Otherwise it is the previous sibling's deepest last descendant.
        let mut node_id = prev;
        for _ in 0..=inner.nodes.len() {
            let node = inner.nodes.get(node_id.index())?.as_ref()?;
            match node.last_child {
                Some(child) => node_id = child,
                None => return Some(node_id),
            }
        }

        // Same defense in depth as the forward walk: a malformed tree must not
        // spin here.
        None
    }

    /// Follow `current`'s next sibling, climbing ancestors until one has a next
    /// sibling — without stepping outside `root`.
    fn climb_to_next_sibling(
        inner: &DomTreeInner,
        root: NodeId,
        current: NodeId,
    ) -> Option<NodeId> {
        let mut node_id = current;
        for _ in 0..=inner.nodes.len() {
            if node_id == root {
                return None;
            }
            let node = inner.nodes.get(node_id.index())?.as_ref()?;
            if let Some(sibling) = node.next_sibling {
                return Some(sibling);
            }
            node_id = node.parent?;
        }

        // Parent cycles are prevented by the mutation APIs. Keep a hard bound
        // here as defense in depth for a malformed tree.
        None
    }
    /// Every shadow root as (host, root, mode), host order. #95's hit-test
    /// pierce consumes the whole table in one op call — closed roots and
    /// both attach paths (the attachShadow op and declarative parse)
    /// included, unlike the wrapper-side `_shadowRoot` cache which
    /// declarative roots enter lazily.
    pub fn shadow_hosts(&self) -> Vec<(NodeId, NodeId, ShadowRootMode)> {
        let inner = self.inner.borrow();
        let mut hosts: Vec<_> = inner
            .shadow_roots_by_host
            .iter()
            .map(|(host, root)| {
                let mode = inner
                    .shadow_roots
                    .get(root)
                    .map(|info| info.mode)
                    .unwrap_or(ShadowRootMode::Open);
                (*host, *root, mode)
            })
            .collect();
        hosts.sort_by_key(|(host, _, _)| host.index());
        hosts
    }

    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.inner
            .borrow()
            .shadow_roots
            .get(&root)
            .map(|sr| sr.host)
    }
}

#[cfg(test)]
mod read_view_parity_tests {
    use super::*;
    use crate::tree::NodeData;
    use crate::tree_sink::parse_html;
    use diting_html5ever::{LocalName, QualName};

    fn mk_html_el(tree: &DomTree, tag: &str) -> NodeId {
        tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    }

    #[test]
    fn read_view_slots_and_composed_flat_parent_parity() {
        let tree = parse_html(
            r#"<!doctype html><html><body><div id="host"><span id="s1" slot="a">1</span><span id="s2">2</span></div></body></html>"#,
        );
        let host = tree.get_element_by_id("host").unwrap();
        let s1 = tree.get_element_by_id("s1").unwrap();
        let s2 = tree.get_element_by_id("s2").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let box_el = mk_html_el(&tree, "div");
        let slot_a = mk_html_el(&tree, "slot");
        tree.set_attribute_noted(slot_a, "name", "a");
        let slot_dup = mk_html_el(&tree, "slot");
        tree.set_attribute_noted(slot_dup, "name", "a");
        let slot_def = mk_html_el(&tree, "slot");
        tree.append_child(box_el, slot_a);
        tree.append_child(box_el, slot_dup);
        tree.append_child(sr, box_el);
        tree.append_child(sr, slot_def);

        let view = tree.read_view();
        for id in [host, sr, box_el, slot_a, slot_dup, slot_def, s1, s2] {
            assert_eq!(view.dirty_bits(id), tree.dirty_bits(id));
            assert_eq!(view.is_html_slot_element(id), tree.is_html_slot_element(id));
            assert_eq!(view.assigned_slot(id), tree.assigned_slot(id));
            assert_eq!(view.assigned_nodes(id), tree.assigned_nodes(id));
        }
        assert_eq!(view.assigned_nodes(slot_a), Some(vec![s1]));
        assert_eq!(view.assigned_nodes(slot_dup), Some(vec![]));
        assert_eq!(view.assigned_nodes(slot_def), Some(vec![s2]));
        assert_eq!(view.flat_parent(s1), Some(slot_a));
        assert_eq!(view.flat_parent(box_el), Some(host));
        assert_eq!(view.composed_parent(s1), Some(box_el));
        assert_eq!(view.composed_parent(s2), Some(host));
        assert_eq!(view.composed_parent(box_el), Some(host));
    }
}
