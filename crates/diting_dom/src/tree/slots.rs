//! Slot assignment and flat-tree walks over shadow boundaries: which
//! `<slot>` a light child renders through (`assigned_slot`/
//! `assigned_nodes`) and the shadow-including successor/predecessor walks
//! the frame pump iterates with (`next_in_subtree` family). Split out of
//! `tree.rs` in batch 202 to ride under the layering audit's god-file
//! cap — read-only queries; the structural mutations stay in the parent.

use super::{DomTree, DomTreeInner, NodeId, ShadowRootMode};

impl DomTree {
    /// Whether `node` is an HTML `<slot>` element. Slot assignment is defined
    /// only for HTML slots; same-local-name elements in other namespaces do
    /// not participate in the flattened tree.
    pub fn is_html_slot_element(&self, node: NodeId) -> bool {
        self.get_node(node).is_some_and(|node| {
            node.as_element().is_some_and(|name| {
                name.ns.as_str() == "http://www.w3.org/1999/xhtml" && name.local.as_str() == "slot"
            })
        })
    }

    /// Return the first slot to which `node` is assigned.
    ///
    /// The node must be a direct light child of a shadow host. Element slot
    /// names and slot `name` values compare as exact strings; text nodes use
    /// the empty/default name. The first same-name slot in shadow-tree order
    /// wins, matching the HTML slot assignment algorithm.
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let node_ref = self.get_node(node)?;
        let parent = node_ref.parent?;
        let is_slottable = node_ref.is_element() || node_ref.text_content_of_text_node().is_some();
        if !is_slottable {
            return None;
        }
        let name = if node_ref.is_element() {
            node_ref
                .get_attribute_ns("", "slot")
                .unwrap_or("")
                .to_owned()
        } else {
            String::new()
        };
        drop(node_ref);

        let root = self.shadow_root(parent)?;
        if self.shadow_root_flags(root).manual_slots {
            return self.descendants(root).into_iter().find(|candidate| {
                self.is_html_slot_element(*candidate)
                    && self
                        .inner
                        .borrow()
                        .manual_slot_assignments
                        .get(candidate)
                        .is_some_and(|list| list.contains(&node))
            });
        }
        self.descendants(root).into_iter().find(|candidate| {
            self.is_html_slot_element(*candidate)
                && self
                    .get_node(*candidate)
                    .and_then(|slot| slot.get_attribute_ns("", "name").map(str::to_owned))
                    .unwrap_or_default()
                    == name
        })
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
        if !self.is_html_slot_element(slot) {
            return None;
        }
        let root = self.containing_shadow_root(slot)?;
        let host = self.shadow_root_info(root)?.host;
        if self.shadow_root_flags(root).manual_slots {
            let manual = self
                .inner
                .borrow()
                .manual_slot_assignments
                .get(&slot)
                .cloned()
                .unwrap_or_default();
            let host_children = self.children(host);
            return Some(
                manual
                    .into_iter()
                    .filter(|candidate| {
                        host_children.contains(candidate)
                            && self.get_node(*candidate).is_some_and(|n| {
                                n.is_element() || n.text_content_of_text_node().is_some()
                            })
                    })
                    .collect(),
            );
        }
        let name = self
            .get_node(slot)
            .and_then(|slot| slot.get_attribute_ns("", "name").map(str::to_owned))
            .unwrap_or_default();
        let is_same_name_slot = |candidate: NodeId| {
            self.is_html_slot_element(candidate)
                && self
                    .get_node(candidate)
                    .and_then(|slot| slot.get_attribute_ns("", "name").map(str::to_owned))
                    .unwrap_or_default()
                    == name
        };
        if self
            .descendants(root)
            .into_iter()
            .take_while(|candidate| *candidate != slot)
            .any(is_same_name_slot)
        {
            return Some(Vec::new());
        }
        Some(
            self.children(host)
                .into_iter()
                .filter(|candidate| {
                    let Some(node) = self.get_node(*candidate) else {
                        return false;
                    };
                    let candidate_name = if node.is_element() {
                        node.get_attribute_ns("", "slot").unwrap_or("")
                    } else if node.text_content_of_text_node().is_some() {
                        ""
                    } else {
                        return false;
                    };
                    candidate_name == name
                })
                .collect(),
        )
    }

    /// All HTML `<slot>` elements in `root` in tree order.
    pub fn slots_in_shadow_root(&self, root: NodeId) -> Vec<NodeId> {
        self.descendants(root)
            .into_iter()
            .filter(|&id| self.is_html_slot_element(id))
            .collect()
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
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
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
