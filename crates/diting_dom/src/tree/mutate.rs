//! Link and unlink nodes.
//!
//! `append_child` and `insert_before` attach a node. `detach` and
//! `remove_child` take it out of the parent without freeing the slot.
//! `remove` also frees the slot and every shadow tree the subtree owns.
//! A self-cycle is a no-op so a later walk cannot hang.

use rustc_hash::FxHashSet;

use super::bulk_free as bf;
use super::{DomTree, NodeId};

/// Keep `id_index` + `id_index_complete` exact when attaching a node into a
/// connected light-tree parent: update leaf elements in O(1), and mark
/// `id_index_complete = false` for non-leaf subtrees so the next
/// `get_element_by_id` rebuilds lazily.
#[inline]
fn on_connected_id_attached(inner: &mut super::DomTreeInner, node_id: NodeId) {
    if !inner.id_index_complete {
        return;
    }
    let (has_children, id_val) = match inner.nodes.get(node_id.index()).and_then(Option::as_ref) {
        Some(n) => (
            n.first_child.is_some(),
            n.get_attribute_ns("", "id")
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        ),
        None => return,
    };
    if has_children {
        inner.id_index_complete = false;
        return;
    }
    if let Some(id_str) = id_val {
        super::id_index::update_main_id_index_only(inner, node_id, None, Some(&id_str));
    }
}

fn link_child_at_end(
    inner: &mut super::DomTreeInner,
    parent_id: NodeId,
    child_id: NodeId,
    old_last: Option<NodeId>,
) {
    if let Some(Some(child)) = inner.nodes.get_mut(child_id.index()) {
        child.parent = Some(parent_id);
        child.prev_sibling = old_last;
        child.next_sibling = None;
    }
    if let Some(old_last_id) = old_last
        && let Some(Some(old_last_node)) = inner.nodes.get_mut(old_last_id.index())
    {
        old_last_node.next_sibling = Some(child_id);
    }
    if let Some(Some(parent)) = inner.nodes.get_mut(parent_id.index()) {
        if parent.first_child.is_none() {
            parent.first_child = Some(child_id);
        }
        parent.last_child = Some(child_id);
        parent.child_count = parent.child_count.saturating_add(1);
    }
    inner.fast_aux.bump_link_topo();
}

impl DomTree {
    pub fn append_child(&self, parent_id: NodeId, child_id: NodeId) {
        // Per DOM spec, appending a node to itself is a HierarchyRequestError;
        // here we treat it as a no-op rather than panic. Without this the
        // sibling-pointer fixup below sets the node's prev_sibling to itself
        // and every later child-walk loops forever (same failure mode that
        // insert_before's self-cycle guard was added to prevent).
        if parent_id == child_id {
            return;
        }
        // Appending a node to itself is a HierarchyRequestError treated as a
        // no-op (self-cycle guard). Appending an inclusive ancestor of the
        // parent — including across root→host edges, which is why this is not
        // the plain parent walk it replaced — makes the graph cyclic, and every
        // later descendants()/children()/textContent walk would loop forever,
        // pinning the thread in native Rust where neither tokio nor the V8
        // watchdog can interrupt it. A ShadowRoot is also never itself an
        // ordinary child. Leaf appends (the common case) skip the ancestor
        // walk inside the helper, keeping the hot path O(1).
        {
            let inner = self.inner.borrow();
            let parent_exists = super::dirty_bits::is_live_slot(&inner, parent_id);
            let child_exists = super::dirty_bits::is_live_slot(&inner, child_id);
            if !parent_exists
                || !child_exists
                || inner.shadow_roots.contains_key(&child_id)
                || inner.template_hosts_by_contents.contains_key(&child_id)
                || Self::would_create_host_including_cycle(&inner, parent_id, child_id)
            {
                return;
            }
        }
        self.detach(child_id);

        let mut inner = self.inner.borrow_mut();

        let old_last = inner
            .nodes
            .get(parent_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.last_child);

        link_child_at_end(&mut inner, parent_id, child_id, old_last);

        let anc = super::style_epoch::ancestor_info_inner(&inner, parent_id);
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            child_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
        );
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            parent_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        // Incremental match stamp (#111): the moved subtree re-probes and
        // structural rules re-match. The detach above already stamped the
        // removal side. A parked state anchor returning with the subtree
        // flips `:hover`/`:focus` compounds on its new ancestors — state
        // rules re-match (the detach stamp may be one mutation ago).
        if inner.has_any_match_cache() {
            let has_state = super::state::state_anchor_within(&inner, child_id);
            super::dirty_bits::stamp_match_dirty_scoped(&mut inner, anc.connected, |d| {
                if has_state {
                    d.state = true;
                }
                d.parent_zone(parent_id);
                d.inserted(child_id);
            });
        }
        if anc.connected {
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            super::style_epoch::on_connected_subtree_attached(
                &mut inner,
                child_id,
                anc.inside_style,
            );
            if anc.crossed_shadow {
                super::id_index::note_within_id_subtree_mutation(&mut inner, child_id);
            } else {
                super::id_index::invalidate_detached_cache_if_connected_light(&mut inner);
                on_connected_id_attached(&mut inner, child_id);
            }
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            super::id_index::note_within_id_subtree_mutation(&mut inner, child_id);
            if anc.inside_style || super::style_epoch::subtree_has_stylesheet_elem(&inner, child_id)
            {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        bf::on_node_attached(&mut inner, parent_id, child_id, anc.connected);
        super::id_index::maybe_invalidate_exact_attr_on_insert(&mut inner, child_id);
    }

    pub fn insert_before(&self, existing_id: NodeId, new_sibling_id: NodeId) {
        // Per DOM spec: if the node being inserted IS the reference node,
        // the operation is a no-op (the node is already in its target
        // position). Without this, the linked-list fixup below sets the
        // node's prev_sibling and next_sibling to itself, creating a cycle
        // -- every later traversal (childNodes, querySelectorAll, etc) then
        // loops forever and the test page hangs while the engine burns RAM.
        if existing_id == new_sibling_id {
            return;
        }
        let parent_id = {
            let inner = self.inner.borrow();
            if !super::dirty_bits::is_live_slot(&inner, existing_id) {
                return;
            }
            match inner
                .nodes
                .get(existing_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.parent)
            {
                Some(p) => p,
                None => return,
            }
        };

        // Inserting the parent itself, or any ancestor of the parent, as a child
        // of that parent would create a cycle (same non-terminating-walk hang as
        // append_child). Reject it, matching the self-insert guard above —
        // across root→host edges too, because a ShadowRoot's null parent must
        // not hide the host below it. Leaf inserts skip the walk inside the
        // helper, so the common case stays O(1). A registered shadow root can
        // never become an ordinary child either.
        {
            let inner = self.inner.borrow();
            let new_exists = super::dirty_bits::is_live_slot(&inner, new_sibling_id);
            if !new_exists
                || inner.shadow_roots.contains_key(&new_sibling_id)
                || inner
                    .template_hosts_by_contents
                    .contains_key(&new_sibling_id)
                || Self::would_create_host_including_cycle(&inner, parent_id, new_sibling_id)
            {
                return;
            }
        }

        self.detach(new_sibling_id);

        // Read existing's prev AFTER detaching new. If new was existing's
        // immediate previous sibling, detach moved that pointer; using the
        // pre-detach value would splice new.next_sibling = new (a self-cycle)
        // and hang every later sibling walk. This is what hung ebay.com.
        let prev_id = {
            let inner = self.inner.borrow();
            inner
                .nodes
                .get(existing_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.prev_sibling)
        };

        let mut inner = self.inner.borrow_mut();

        if let Some(Some(node)) = inner.nodes.get_mut(new_sibling_id.index()) {
            node.parent = Some(parent_id);
            node.prev_sibling = prev_id;
            node.next_sibling = Some(existing_id);
        }

        if let Some(Some(node)) = inner.nodes.get_mut(existing_id.index()) {
            node.prev_sibling = Some(new_sibling_id);
        }

        if let Some(prev) = prev_id
            && let Some(Some(node)) = inner.nodes.get_mut(prev.index())
        {
            node.next_sibling = Some(new_sibling_id);
        }
        if let Some(Some(parent)) = inner.nodes.get_mut(parent_id.index()) {
            if prev_id.is_none() {
                parent.first_child = Some(new_sibling_id);
            }
            parent.child_count = parent.child_count.saturating_add(1);
        }
        inner.fast_aux.bump_link_topo();

        let anc = super::style_epoch::ancestor_info_inner(&inner, parent_id);
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            new_sibling_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
        );
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            parent_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        // Incremental match stamp, mirroring append_child's (state anchor
        // re-entering the document included).
        if inner.has_any_match_cache() {
            let has_state = super::state::state_anchor_within(&inner, new_sibling_id);
            super::dirty_bits::stamp_match_dirty_scoped(&mut inner, anc.connected, |d| {
                if has_state {
                    d.state = true;
                }
                d.parent_zone(parent_id);
                d.inserted(new_sibling_id);
            });
        }
        if anc.connected {
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            super::style_epoch::on_connected_subtree_attached(
                &mut inner,
                new_sibling_id,
                anc.inside_style,
            );
            if anc.crossed_shadow {
                super::id_index::note_within_id_subtree_mutation(&mut inner, new_sibling_id);
            } else {
                super::id_index::invalidate_detached_cache_if_connected_light(&mut inner);
                on_connected_id_attached(&mut inner, new_sibling_id);
            }
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            super::id_index::note_within_id_subtree_mutation(&mut inner, new_sibling_id);
            if anc.inside_style
                || super::style_epoch::subtree_has_stylesheet_elem(&inner, new_sibling_id)
            {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        bf::on_node_attached(&mut inner, parent_id, new_sibling_id, anc.connected);
        super::id_index::maybe_invalidate_exact_attr_on_insert(&mut inner, new_sibling_id);
    }

    pub fn detach(&self, node_id: NodeId) {
        let mut inner = self.inner.borrow_mut();

        // The document, registered shadow roots, and template contents
        // fragments have no ordinary parent and cannot be detached through
        // light-tree mutation APIs.
        if node_id == inner.document
            || inner.shadow_roots.contains_key(&node_id)
            || inner.template_hosts_by_contents.contains_key(&node_id)
        {
            return;
        }

        if !super::dirty_bits::is_live_slot(&inner, node_id) {
            return;
        }
        let (parent_id, prev_id, next_id) =
            match inner.nodes.get(node_id.index()).and_then(|n| n.as_ref()) {
                Some(node) => (node.parent, node.prev_sibling, node.next_sibling),
                None => return,
            };
        let detach_anc = parent_id.map(|pid| super::style_epoch::ancestor_info_inner(&inner, pid));

        if let Some(prev) = prev_id
            && let Some(Some(node)) = inner.nodes.get_mut(prev.index())
        {
            node.next_sibling = next_id;
        }

        if let Some(next) = next_id
            && let Some(Some(node)) = inner.nodes.get_mut(next.index())
        {
            node.prev_sibling = prev_id;
        }

        if let Some(parent_id) = parent_id
            && let Some(Some(parent)) = inner.nodes.get_mut(parent_id.index())
        {
            if prev_id.is_none() {
                parent.first_child = next_id;
            }
            if next_id.is_none() {
                parent.last_child = prev_id;
            }
            parent.child_count = parent.child_count.saturating_sub(1);
        }

        if let Some(Some(node)) = inner.nodes.get_mut(node_id.index()) {
            node.parent = None;
            node.prev_sibling = None;
            node.next_sibling = None;
        }
        inner.fast_aux.bump_link_topo();

        // Incremental match stamp: the detached subtree's hits must purge
        // (it may be re-inserted later, which carries its own insert
        // stamp), and structural rules re-match (sibling combinators close
        // the gap). A state anchor (hover/focus/active) inside the subtree
        // leaves the document with it: `:hover` compounds on ancestors
        // OUTSIDE the subtree flip with no structure change of their own,
        // so the state rules re-match too.
        if let Some(parent_id) = parent_id {
            bf::on_node_detached(&mut inner, node_id, parent_id);
            if inner.parser_reparent_depth == 0 && !inner.parser_form_owners.is_empty() {
                // HTML §4.10.18.3: once a form or control is detached from its
                // home subtree, reset any parser-assigned form owner whose root
                // no longer matches the control's root. Since every node inside
                // the detached subtree now has root `node_id`, a `(ctrl, form)`
                // pair diverged iff exactly one endpoint lies inside `node_id`.
                let mut dead: Vec<(NodeId, NodeId)> = Vec::new();
                let mut stack = vec![node_id];
                while let Some(cur) = stack.pop() {
                    if let Some(&form) = inner.parser_form_owners.get(&cur)
                        && Self::root_of_inner(&inner, form) != node_id
                    {
                        dead.push((cur, form));
                    }
                    if let Some(ctrls) = inner.parser_form_by_form.get(&cur) {
                        for &ctrl in ctrls {
                            if Self::root_of_inner(&inner, ctrl) != node_id {
                                dead.push((ctrl, cur));
                            }
                        }
                    }
                    let mut child = inner
                        .nodes
                        .get(cur.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.first_child);
                    while let Some(c) = child {
                        stack.push(c);
                        child = inner
                            .nodes
                            .get(c.index())
                            .and_then(Option::as_ref)
                            .and_then(|n| n.next_sibling);
                    }
                }
                for (ctrl, form) in dead {
                    inner.parser_form_owners.remove(&ctrl);
                    if let Some(vec) = inner.parser_form_by_form.get_mut(&form) {
                        vec.retain(|&c| c != ctrl);
                        if vec.is_empty() {
                            inner.parser_form_by_form.remove(&form);
                        }
                    }
                }
            }
            if let Some(anc) = detach_anc {
                if anc.connected {
                    inner.bump_main_layout_epoch();
                    inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
                    super::style_epoch::on_connected_subtree_detached(
                        &mut inner,
                        node_id,
                        anc.inside_style,
                    );
                    if anc.crossed_shadow {
                        super::id_index::note_within_id_subtree_mutation(&mut inner, node_id);
                    }
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                    inner.within_structure_epoch_gen =
                        inner.within_structure_epoch_gen.wrapping_add(1);
                    super::id_index::note_within_id_subtree_mutation(&mut inner, node_id);
                    if anc.inside_style
                        || super::style_epoch::subtree_has_stylesheet_elem(&inner, node_id)
                    {
                        inner.within_stylesheet_epoch_gen =
                            inner.within_stylesheet_epoch_gen.wrapping_add(1);
                    }
                }
            }
            let detach_connected = detach_anc.is_some_and(|a| a.connected);
            super::dirty_bits::mark_dirty_inner(
                &mut inner,
                parent_id,
                super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
            );
            super::dirty_bits::mark_dirty_inner(
                &mut inner,
                node_id,
                super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
            );
            if inner.has_any_match_cache() {
                let has_state = super::state::state_anchor_within(&inner, node_id);
                super::dirty_bits::stamp_match_dirty_scoped(&mut inner, detach_connected, |d| {
                    if has_state {
                        d.state = true;
                    }
                    d.parent_zone(parent_id);
                    d.detached(node_id);
                });
            }
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
    }

    /// Detach a node from its parent AND remove it (and all descendants)
    /// from the id-index so that `getElementById` no longer returns them.
    /// Unlike `remove()`, this does NOT free the nodes — the JS side may
    /// still hold references to the wrappers.
    pub fn remove_child(&self, node_id: NodeId) {
        // Collect all `(NodeId, id)` pairs in the subtree. We snapshot them
        // before detaching so `get_attribute` can still see the tree.
        let ids_to_remove: Vec<(NodeId, String)> = {
            let descendants = self.descendants(node_id);
            let inner = self.inner.borrow();
            let mut ids: Vec<(NodeId, String)> = Vec::new();
            if let Some(Some(node)) = inner.nodes.get(node_id.index())
                && let Some(id_val) = node.get_attribute_ns("", "id")
            {
                ids.push((node_id, id_val.to_string()));
            }
            for desc_id in &descendants {
                if let Some(Some(node)) = inner.nodes.get(desc_id.index())
                    && let Some(id_val) = node.get_attribute_ns("", "id")
                {
                    ids.push((*desc_id, id_val.to_string()));
                }
            }
            ids
        };

        self.detach(node_id);

        let mut inner = self.inner.borrow_mut();
        for (nid, id_str) in &ids_to_remove {
            if inner.id_index.get(id_str.as_str()) == Some(nid) {
                inner.id_index.remove(id_str.as_str());
                inner.fast_aux.bump_id_index_gen();
            }
        }
    }

    /// Collect an ordinary subtree plus every shadow tree owned by a host in
    /// that subtree, along with pre-detach root attachment metadata. Used only
    /// by the arena-freeing path; normal DOM traversal remains tree-scoped.
    fn inclusive_owned_subtrees_meta(&self, node_id: NodeId) -> (Vec<NodeId>, bool, bool, bool) {
        let inner = self.inner.borrow();
        if !super::dirty_bits::is_live_slot(&inner, node_id) {
            return (Vec::new(), false, false, false);
        }
        let Some(root_node) = inner
            .nodes
            .get(node_id.index())
            .and_then(|entry| entry.as_ref())
        else {
            return (Vec::new(), false, false, false);
        };
        let had_parent = root_node.parent.is_some();
        let was_connected = Self::is_connected_inner(&inner, node_id);
        let was_shadow_root_direct = inner.shadow_roots.contains_key(&node_id);

        let has_shadow = !inner.shadow_roots_by_host.is_empty();
        let has_tmpl = !inner.template_hosts_by_contents.is_empty();

        // Fast path: leaf node with no children, no shadow root, and no owned
        // template contents — zero FxHashSet or DFS stack allocation.
        let has_owned_tc = has_tmpl
            && matches!(
                &root_node.data,
                super::NodeData::Element {
                    template_contents: Some(tc),
                    ..
                } if !inner.shadow_roots.contains_key(tc)
                    && inner.template_hosts_by_contents.get(tc) == Some(&node_id)
            );
        if root_node.first_child.is_none()
            && (!has_shadow || !inner.shadow_roots_by_host.contains_key(&node_id))
            && !has_owned_tc
        {
            return (
                vec![node_id],
                had_parent,
                was_connected,
                was_shadow_root_direct,
            );
        }

        if !has_shadow && !has_tmpl {
            let cap = inner.nodes.len().saturating_add(16);
            let mut result = Vec::with_capacity(16);
            let mut stack = Vec::with_capacity(16);
            stack.push(node_id);
            while let Some(current) = stack.pop() {
                if result.len() >= cap || !super::dirty_bits::is_live_slot(&inner, current) {
                    continue;
                }
                let Some(node) = inner
                    .nodes
                    .get(current.index())
                    .and_then(|entry| entry.as_ref())
                else {
                    continue;
                };
                result.push(current);
                let mut child = node.last_child;
                let mut steps = 0usize;
                while let Some(child_id) = child {
                    steps += 1;
                    if steps > inner.nodes.len() {
                        break;
                    }
                    stack.push(child_id);
                    child = inner
                        .nodes
                        .get(child_id.index())
                        .and_then(|entry| entry.as_ref())
                        .and_then(|entry| entry.prev_sibling);
                }
            }
            return (result, had_parent, was_connected, was_shadow_root_direct);
        }

        let mut result = Vec::new();
        let mut seen: FxHashSet<NodeId> = FxHashSet::default();
        let mut stack = vec![node_id];
        while let Some(current) = stack.pop() {
            if !seen.insert(current) || !super::dirty_bits::is_live_slot(&inner, current) {
                continue;
            }
            let Some(node) = inner
                .nodes
                .get(current.index())
                .and_then(|entry| entry.as_ref())
            else {
                continue;
            };
            result.push(current);

            if let Some(root) = inner.shadow_roots_by_host.get(&current) {
                stack.push(*root);
            }
            if let super::NodeData::Element {
                template_contents: Some(tc),
                ..
            } = &node.data
                && !inner.shadow_roots.contains_key(tc)
                && inner.template_hosts_by_contents.get(tc) == Some(&current)
            {
                stack.push(*tc);
            }

            let mut child = node.last_child;
            let mut steps = 0usize;
            while let Some(child_id) = child {
                steps += 1;
                if steps > inner.nodes.len() {
                    break;
                }
                stack.push(child_id);
                child = inner
                    .nodes
                    .get(child_id.index())
                    .and_then(|entry| entry.as_ref())
                    .and_then(|entry| entry.prev_sibling);
            }
        }
        (result, had_parent, was_connected, was_shadow_root_direct)
    }

    pub fn remove(&self, node_id: NodeId) {
        let (nodes_to_remove, had_parent, was_connected, was_shadow_root_direct) =
            self.inclusive_owned_subtrees_meta(node_id);
        if nodes_to_remove.is_empty() {
            return;
        }
        if had_parent {
            self.detach(node_id);
        }
        let mut inner = self.inner.borrow_mut();
        // If `node_id` remained connected after `detach` (e.g., direct removal
        // of a connected ShadowRoot), update style counters before clearing
        // shadow links and freeing its arena slots.
        if Self::is_connected_inner(&inner, node_id) {
            let anc = super::style_epoch::ancestor_info_inner(&inner, node_id);
            super::style_epoch::on_connected_subtree_detached(
                &mut inner,
                node_id,
                anc.inside_style,
            );
        }

        if !inner.id_index.is_empty() {
            let mut ids_to_remove: Vec<(NodeId, String)> = Vec::new();
            for &id in &nodes_to_remove {
                if let Some(Some(node)) = inner.nodes.get(id.index())
                    && let Some(id_val) = node.get_attribute_ns("", "id")
                {
                    ids_to_remove.push((id, id_val.to_string()));
                }
            }
            for (nid, id_str) in ids_to_remove {
                if inner.id_index.get(id_str.as_str()) == Some(&nid) {
                    inner.id_index.remove(id_str.as_str());
                    inner.fast_aux.bump_id_index_gen();
                }
            }
        }

        // Remove both shadow-registry and template-host directions before
        // freeing any arena slot. Otherwise a reused NodeId could inherit an
        // old host/root relationship.
        if !inner.shadow_roots.is_empty()
            || !inner.shadow_roots_by_host.is_empty()
            || !inner.template_hosts_by_contents.is_empty()
        {
            let direct_sr_host = if was_shadow_root_direct {
                inner
                    .shadow_roots
                    .get(&node_id)
                    .map(|r| (r.host, super::shadow::sac_direct_sr_delta(&inner, node_id)))
            } else {
                None
            };
            let mut removed_shadow_count = 0usize;
            for &id in &nodes_to_remove {
                if let Some(root) = inner.shadow_roots.remove(&id) {
                    removed_shadow_count += 1;
                    inner.shadow_root_flags.remove(&id);
                    if inner.shadow_roots_by_host.get(&root.host) == Some(&id) {
                        inner.shadow_roots_by_host.remove(&root.host);
                    }
                    super::dirty_bits::mark_dirty_inner(
                        &mut inner,
                        root.host,
                        super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
                    );
                }
                if let Some(root_id) = inner.shadow_roots_by_host.remove(&id) {
                    if inner.shadow_roots.remove(&root_id).is_some() {
                        removed_shadow_count += 1;
                    }
                    inner.shadow_root_flags.remove(&root_id);
                }
                inner.template_hosts_by_contents.remove(&id);
                let owned_contents = inner
                    .nodes
                    .get(id.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|node| match &node.data {
                        super::NodeData::Element {
                            template_contents, ..
                        } => *template_contents,
                        _ => None,
                    });
                if let Some(contents_id) = owned_contents
                    && inner.template_hosts_by_contents.get(&contents_id) == Some(&id)
                {
                    inner.template_hosts_by_contents.remove(&contents_id);
                }
            }
            if removed_shadow_count > 0 || !inner.shadow_roots.is_empty() {
                super::shadow::on_shadow_anc_detached_nodes_freed(
                    &mut inner,
                    node_id,
                    &nodes_to_remove,
                    direct_sr_host,
                    removed_shadow_count,
                );
            }
        }

        // Only free slots that are currently live. Freeing an out-of-range id
        // panics on direct indexing, and freeing an already-freed slot pushes it
        // onto the free list a second time — later handing the same NodeId to
        // two live nodes (aliasing). Double-remove and remove-after-remove are
        // reachable from the JS DOM API, so treat them as no-ops here.
        // Record every actually-freed node's slot in `match_dirty.purge_roots`
        // so Pass 1 of incremental matching purges stale hits for the whole
        // freed subtree (including owned shadow trees) without forcing a full
        // stylesheet rebuild. Generation-checked probing in `match_index.rs`
        // keeps same-window slot recycling exact.
        let mut was_subdoc_root = false;
        let mut cleared_within_cache = false;
        let mut had_live_state = false;
        let has_subdoc = !inner.subdoc_roots.is_empty();
        let has_within_id = inner.within_id_cache.is_some();
        let mut has_within_match = inner.within_match_cache.is_some();
        let has_any_state = inner.hovered_node.is_some()
            || inner.focused_node.is_some()
            || inner.active_node.is_some()
            || inner.active_control.is_some();
        let has_picker = inner.open_picker.is_some();
        let has_side_tables = !inner.scroll_offsets.is_empty()
            || !inner.node_to_backend.is_empty()
            || !inner.open_popovers.is_empty()
            || !inner.cdata_nodes.is_empty()
            || !inner.tool_forms.is_empty()
            || !inner.tool_submits.is_empty()
            || !inner.defined_custom_elements.is_empty()
            || !inner.custom_states.is_empty()
            || !inner.form_associated_elements.is_empty()
            || !inner.hidden_nonces.is_empty()
            || !inner.parser_form_owners.is_empty()
            || !inner.custom_invalid_elements.is_empty()
            || !inner.shadow_root_flags.is_empty()
            || !inner.manual_slot_assignments.is_empty()
            || !inner.named_doc_item_nodes.is_empty();
        let has_match_cache = inner.has_any_match_cache();
        for id in nodes_to_remove {
            if super::dirty_bits::is_live_slot(&inner, id) {
                let is_state = has_any_state
                    && (inner.hovered_node == Some(id)
                        || inner.focused_node == Some(id)
                        || inner.active_node == Some(id));
                had_live_state |= is_state;
                let was_cached_within = !was_connected
                    && has_within_match
                    && !inner.within_match_dirty.full
                    && inner
                        .within_match_cache
                        .as_ref()
                        .is_some_and(|c| c.cached_nodes.contains(&id));
                let idx = id.index();
                inner.nodes[idx] = None;
                inner.fast_aux.bump_link_topo();
                super::dirty_bits::clear_slot(&mut inner, idx);
                inner.live_nodes -= 1;
                if has_subdoc {
                    was_subdoc_root |= inner.subdoc_roots.remove(&id);
                }
                if has_within_id && inner.within_id_cache.as_ref().is_some_and(|c| c.root == id) {
                    inner.within_id_cache = None;
                    cleared_within_cache = true;
                }
                if has_within_match
                    && inner
                        .within_match_cache
                        .as_ref()
                        .is_some_and(|c| c.root == id)
                {
                    inner.within_match_cache = None;
                    inner.within_match_dirty.clear();
                    cleared_within_cache = true;
                    has_within_match = false;
                }
                if has_any_state {
                    if inner.focused_node == Some(id) {
                        inner.focused_node = None;
                    }
                    if inner.hovered_node == Some(id) {
                        inner.hovered_node = None;
                    }
                    if inner.active_node == Some(id) {
                        inner.active_node = None;
                        inner.active_control = None;
                        inner.active_self_only = false;
                    } else if inner.active_control == Some(id) {
                        inner.active_control = None;
                    }
                }
                if has_match_cache
                    && (was_connected
                        || had_parent
                        || was_subdoc_root
                        || was_shadow_root_direct
                        || is_state
                        || was_cached_within)
                {
                    super::dirty_bits::stamp_match_dirty_scoped(&mut inner, was_connected, |d| {
                        d.note_purge(id);
                        if is_state {
                            d.state = true;
                        }
                    });
                }
                // free_list carries raw slots; the generation advance is what
                // retires every outstanding reference to the freed node.
                inner.free_list.push(idx as u32);
                let g = &mut inner.generations[idx];
                *g = g.wrapping_add(1) & crate::tree::GEN_MASK_U8;
                if let Some(rev) = inner.attr_revs.get_mut(idx) {
                    *rev = rev.wrapping_add(1);
                }
                if has_picker && inner.open_picker == Some(id) {
                    inner.open_picker = None;
                }
                bf::on_node_freed_realm(&mut inner, id);
                if has_side_tables {
                    // Slot recycle safety: the freed NodeId can come back as a
                    // different node — its scroll offset must not follow it.
                    inner.scroll_offsets.remove(&id);
                    if let Some(bid) = inner.node_to_backend.remove(&id) {
                        inner.backend_to_node.remove(&bid);
                    }
                    inner.open_popovers.remove(&id);
                    inner.cdata_nodes.remove(&id);
                    inner.tool_forms.remove(&id);
                    inner.tool_submits.remove(&id);
                    inner.defined_custom_elements.remove(&id);
                    inner.custom_states.remove(&id);
                    inner.form_associated_elements.remove(&id);
                    inner.hidden_nonces.remove(&id);
                    if !inner.parser_form_owners.is_empty() {
                        if let Some(form) = inner.parser_form_owners.remove(&id)
                            && let Some(vec) = inner.parser_form_by_form.get_mut(&form)
                        {
                            vec.retain(|&c| c != id);
                            if vec.is_empty() {
                                inner.parser_form_by_form.remove(&form);
                            }
                        }
                        if let Some(ctrls) = inner.parser_form_by_form.remove(&id) {
                            for c in ctrls {
                                inner.parser_form_owners.remove(&c);
                            }
                        }
                    }
                    inner.custom_invalid_elements.remove(&id);
                    inner.shadow_root_flags.remove(&id);
                    inner.manual_slot_assignments.remove(&id);
                    for assigned in inner.manual_slot_assignments.values_mut() {
                        assigned.retain(|&n| n != id);
                    }
                    inner.named_doc_item_nodes.remove(&id);
                }
            }
        }

        // Every removal frees at least the root's slot (the guard above
        // returned for dead nodes), so the arena epoch always moves (#124).
        // Already-detached dead subtrees freed by GC (`!was_connected &&
        // !had_parent && !was_subdoc_root && !was_shadow_root_direct &&
        // !cleared_within_cache && !had_live_state`) must NOT bump live
        // iframe `within_*` epochs or bust `IFRAME_SHEET_FAST_CACHE`.
        inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
        if !had_parent {
            inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        }
        if was_connected {
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
        } else if had_parent {
            // `self.detach(node_id)` already bumped `within_epoch_gen`,
            // `within_structure_epoch_gen`, `within_id_struct_gen`, and
            // conditionally `within_stylesheet_epoch_gen` if stylesheets were
            // affected; only bump stylesheet epoch additionally for subdoc or
            // shadow-root teardown.
            if was_subdoc_root || was_shadow_root_direct {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
        } else if was_subdoc_root
            || was_shadow_root_direct
            || cleared_within_cache
            || had_live_state
        {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
            if was_subdoc_root || was_shadow_root_direct {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
        }
    }

    /// Single-borrow fast path for appending a plain detached child (with 0
    /// element descendants) into a detached `DocumentFragment` or plain `Element`.
    /// Returns `false` WITHOUT mutating on any edge case.
    pub fn append_child_detached_fast(
        &self,
        parent_id: NodeId,
        child_id: NodeId,
        allow_reparent: bool,
    ) -> bool {
        if parent_id == child_id {
            return false;
        }
        let mut inner = self.inner.borrow_mut();
        if inner.generations.get(parent_id.index()).copied() != Some(parent_id.generation())
            || inner.generations.get(child_id.index()).copied() != Some(child_id.generation())
            || inner.shadow_roots.contains_key(&parent_id)
            || inner.shadow_roots.contains_key(&child_id)
            || inner.shadow_roots_by_host.contains_key(&parent_id)
            || inner.shadow_roots_by_host.contains_key(&child_id)
            || inner.template_hosts_by_contents.contains_key(&parent_id)
            || inner.template_hosts_by_contents.contains_key(&child_id)
        {
            return false;
        }
        let old_last = {
            let Some(Some(pnode)) = inner.nodes.get(parent_id.index()) else {
                return false;
            };
            if !inner.shadow_roots_by_host.is_empty()
                && pnode
                    .parent
                    .is_some_and(|gp| inner.shadow_roots_by_host.contains_key(&gp))
            {
                return false;
            }
            match &pnode.data {
                super::NodeData::DocumentFragment => {}
                super::NodeData::Element { name, .. } => {
                    if matches!(
                        name.local.as_str(),
                        "select" | "optgroup" | "script" | "style" | "slot"
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
            pnode.last_child
        };
        if Self::is_connected_inner(&inner, parent_id) {
            return false;
        }
        let (old_parent, old_prev, old_next, child_first, child_is_ss, child_has_id) = {
            let Some(Some(cnode)) = inner.nodes.get(child_id.index()) else {
                return false;
            };
            let (is_ss, has_id) = match &cnode.data {
                super::NodeData::Element { .. } => (
                    super::style_epoch::is_stylesheet_element(cnode),
                    super::id_index::node_has_non_empty_id(cnode),
                ),
                super::NodeData::Text { .. } | super::NodeData::Comment { .. } => (false, false),
                _ => return false,
            };
            (
                cnode.parent,
                cnode.prev_sibling,
                cnode.next_sibling,
                cnode.first_child,
                is_ss,
                has_id,
            )
        };
        if let Some(op) = old_parent {
            if !allow_reparent
                || inner.shadow_roots.contains_key(&op)
                || inner.shadow_roots_by_host.contains_key(&op)
                || inner.template_hosts_by_contents.contains_key(&op)
                || Self::is_connected_inner(&inner, op)
            {
                return false;
            }
            let Some(Some(op_node)) = inner.nodes.get(op.index()) else {
                return false;
            };
            match &op_node.data {
                super::NodeData::DocumentFragment => {}
                super::NodeData::Element { name, .. } => {
                    if matches!(
                        name.local.as_str(),
                        "select" | "optgroup" | "script" | "style" | "slot"
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        // Verify child has 0 Element/Fragment descendants (O(1) acyclicity & no reactions).
        if let Some(first_c) = child_first {
            let mut cur = Some(first_c);
            let mut hops = 0usize;
            while let Some(cid) = cur {
                hops += 1;
                if hops > 64 {
                    return false;
                }
                let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
                    return false;
                };
                if !matches!(
                    cn.data,
                    super::NodeData::Text { .. } | super::NodeData::Comment { .. }
                ) {
                    return false;
                }
                cur = cn.next_sibling;
            }
        }

        // Unlink from old detached parent if reparenting.
        if let Some(op) = old_parent {
            if let Some(prev) = old_prev
                && let Some(Some(n)) = inner.nodes.get_mut(prev.index())
            {
                n.next_sibling = old_next;
            }
            if let Some(next) = old_next
                && let Some(Some(n)) = inner.nodes.get_mut(next.index())
            {
                n.prev_sibling = old_prev;
            }
            if let Some(Some(opn)) = inner.nodes.get_mut(op.index()) {
                if old_prev.is_none() {
                    opn.first_child = old_next;
                }
                if old_next.is_none() {
                    opn.last_child = old_prev;
                }
                opn.child_count = opn.child_count.saturating_sub(1);
            }
        }

        let target_last = if old_parent == Some(parent_id) {
            inner
                .nodes
                .get(parent_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.last_child)
        } else {
            old_last
        };

        link_child_at_end(&mut inner, parent_id, child_id, target_last);
        if let Some(op) = old_parent {
            super::dirty_bits::mark_dirty_inner(
                &mut inner,
                op,
                super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
            );
        }
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            child_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
        );
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            parent_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        if inner.has_any_match_cache() {
            let has_state = super::state::state_anchor_within(&inner, child_id);
            super::dirty_bits::stamp_match_dirty_scoped(&mut inner, false, |d| {
                if let Some(op) = old_parent {
                    d.parent_zone(op);
                    d.detached(child_id);
                }
                if has_state {
                    d.state = true;
                }
                d.parent_zone(parent_id);
                d.inserted(child_id);
            });
        }
        inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
        if child_has_id {
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        }
        if child_is_ss {
            inner.within_stylesheet_epoch_gen = inner.within_stylesheet_epoch_gen.wrapping_add(1);
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        bf::on_detached_fast_reparent(&mut inner, parent_id, child_id, old_parent);
        super::id_index::maybe_invalidate_exact_attr_on_insert(&mut inner, child_id);
        true
    }

    /// Single-borrow O(k) splice of all direct children of a `DocumentFragment`
    /// (`frag_id`) onto the end of `parent_id`, avoiding k separate `detach` +
    /// `append_child` borrows and redundant ancestor walks.
    pub fn splice_fragment_children(&self, parent_id: NodeId, frag_id: NodeId) -> bool {
        if parent_id == frag_id {
            return false;
        }
        let mut inner = self.inner.borrow_mut();
        if !super::dirty_bits::is_live_slot(&inner, parent_id)
            || !super::dirty_bits::is_live_slot(&inner, frag_id)
            || (!inner.shadow_roots.is_empty()
                && (inner.shadow_roots_by_host.contains_key(&parent_id)
                    || inner.shadow_roots.contains_key(&parent_id)
                    || inner.shadow_roots.contains_key(&frag_id)))
            || (!inner.template_hosts_by_contents.is_empty()
                && inner.template_hosts_by_contents.contains_key(&frag_id))
            || Self::would_create_host_including_cycle(&inner, parent_id, frag_id)
        {
            return false;
        }
        let (first_kid, last_kid, moved_count) =
            match inner.nodes.get(frag_id.index()).and_then(|n| n.as_ref()) {
                Some(f)
                    if matches!(f.data, super::NodeData::DocumentFragment)
                        && f.parent.is_none() =>
                {
                    (f.first_child, f.last_child, f.child_count)
                }
                _ => return false,
            };
        let (Some(first_k), Some(last_k)) = (first_kid, last_kid) else {
            return true;
        };
        let old_last = match inner.nodes.get(parent_id.index()).and_then(|n| n.as_ref()) {
            Some(p) => p.last_child,
            None => return false,
        };
        let has_match_cache = inner.has_any_match_cache();
        let anc = super::style_epoch::ancestor_info_inner(&inner, parent_id);

        // Detach the entire chain from `frag_id` in O(1).
        if let Some(Some(f)) = inner.nodes.get_mut(frag_id.index()) {
            f.first_child = None;
            f.last_child = None;
            f.child_count = 0;
        }

        // Link `old_last <-> first_k` and update `parent_id` endpoints + count.
        if let Some(ol) = old_last
            && let Some(Some(ol_node)) = inner.nodes.get_mut(ol.index())
        {
            ol_node.next_sibling = Some(first_k);
        }
        if let Some(Some(fk_node)) = inner.nodes.get_mut(first_k.index()) {
            fk_node.prev_sibling = old_last;
        }
        if let Some(Some(p)) = inner.nodes.get_mut(parent_id.index()) {
            if p.first_child.is_none() {
                p.first_child = Some(first_k);
            }
            p.last_child = Some(last_k);
            p.child_count = p.child_count.saturating_add(moved_count);
        }

        // Retarget `parent` on every spliced top-level child and stamp caches.
        let mut any_may_have_id = false;
        let mut cur = Some(first_k);
        while let Some(kid) = cur {
            if !any_may_have_id && super::id_index::subtree_may_have_id(&inner, kid) {
                any_may_have_id = true;
            }
            super::id_index::maybe_invalidate_exact_attr_on_insert(&mut inner, kid);
            let next = if let Some(Some(kn)) = inner.nodes.get_mut(kid.index()) {
                kn.parent = Some(parent_id);
                kn.next_sibling
            } else {
                None
            };
            super::dirty_bits::mark_dirty_inner(
                &mut inner,
                kid,
                super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
            );
            if has_match_cache {
                let has_state = super::state::state_anchor_within(&inner, kid);
                super::dirty_bits::stamp_match_dirty_scoped(&mut inner, anc.connected, |d| {
                    if has_state {
                        d.state = true;
                    }
                    d.inserted(kid);
                });
            }
            if anc.connected {
                super::style_epoch::on_connected_subtree_attached(
                    &mut inner,
                    kid,
                    anc.inside_style,
                );
                if !anc.crossed_shadow {
                    on_connected_id_attached(&mut inner, kid);
                }
            }
            cur = next;
        }
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            parent_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        if has_match_cache {
            super::dirty_bits::stamp_match_dirty_scoped(&mut inner, anc.connected, |d| {
                d.parent_zone(frag_id);
                d.parent_zone(parent_id);
            });
        }
        if any_may_have_id {
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        }
        if anc.connected {
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            if !anc.crossed_shadow {
                super::id_index::invalidate_detached_cache_if_connected_light(&mut inner);
            }
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            inner.within_stylesheet_epoch_gen = inner.within_stylesheet_epoch_gen.wrapping_add(1);
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        inner.fast_aux.bump_link_topo();
        bf::on_fragment_spliced(&mut inner, parent_id, frag_id, first_k, anc.connected);
        true
    }

    /// Single-borrow fast path for `Element.prototype.textContent = text`.
    /// Handles 0 children (allocate + attach Text in 1 borrow), 1 unreferenced
    /// Text child (mutate `contents` in place in 1 borrow), and 1+ Text-only
    /// children (detach + optional attach in 1 borrow).
    /// Returns `None` without mutating if shadow roots exist, `parent_id` is
    /// not a simple non-`<script>`/non-`<style>` element, or any child is not
    /// a `Text` node; returns `Some(is_connected)` on success.
    pub fn set_element_text_single_borrow(
        &self,
        parent_id: NodeId,
        text: &str,
        is_live: &dyn Fn(i32) -> bool,
        can_detach_live: bool,
        detached_out: &mut Vec<i32>,
    ) -> Option<bool> {
        let mut inner = self.inner.borrow_mut();
        if inner.generations.get(parent_id.index()).copied() != Some(parent_id.generation())
            || inner.shadow_roots.contains_key(&parent_id)
            || inner.shadow_roots_by_host.contains_key(&parent_id)
        {
            return None;
        }
        let p = inner
            .nodes
            .get(parent_id.index())
            .and_then(|n| n.as_ref())?;
        if !inner.shadow_roots_by_host.is_empty()
            && p.parent
                .is_some_and(|gp| inner.shadow_roots_by_host.contains_key(&gp))
        {
            return None;
        }
        let (first_child, last_child) = match &p.data {
            super::NodeData::Element { name, .. } => {
                let local = name.local.as_str();
                if local == "style" || local == "script" || local == "slot" {
                    return None;
                }
                (p.first_child, p.last_child)
            }
            _ => return None,
        };

        let alloc_text = |inner: &mut super::DomTreeInner, parent: NodeId, s: &str| -> NodeId {
            let slot = if let Some(slot) = inner.free_list.pop() {
                super::dirty_bits::clear_slot(inner, slot as usize);
                slot
            } else {
                let idx = inner.nodes.len() as u32;
                inner.nodes.push(None);
                if inner.generations.len() <= idx as usize {
                    inner.generations.resize(idx as usize + 1, 0);
                }
                inner.attr_revs.push(0);
                super::dirty_bits::ensure_slot(inner, idx as usize);
                idx
            };
            let id = NodeId::from_slot(slot, inner.generations[slot as usize]);
            inner.nodes[id.index()] = Some(super::Node {
                parent: Some(parent),
                first_child: None,
                last_child: None,
                prev_sibling: None,
                next_sibling: None,
                child_count: 0,
                data: super::NodeData::Text {
                    contents: s.to_string(),
                },
            });
            inner.live_nodes += 1;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            id
        };

        let connected = Self::is_connected_inner(&inner, parent_id);
        let has_match_cache = inner.has_any_match_cache();
        let mark_text_dirty = |inner: &mut super::DomTreeInner| {
            if connected {
                inner.bump_main_layout_epoch();
                inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            } else {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
            super::dirty_bits::mark_dirty_inner(
                inner,
                parent_id,
                super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
            );
            inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
            inner.fast_aux.bump_link_topo();
        };

        // Case 0: no existing children (most common during fresh DOM construction).
        let Some(first_cid) = first_child else {
            if !text.is_empty() {
                let tn = alloc_text(&mut inner, parent_id, text);
                if let Some(Some(p)) = inner.nodes.get_mut(parent_id.index()) {
                    p.first_child = Some(tn);
                    p.last_child = Some(tn);
                    p.child_count = 1;
                }
                mark_text_dirty(&mut inner);
                if has_match_cache {
                    super::dirty_bits::stamp_match_dirty_scoped(&mut inner, connected, |d| {
                        d.parent_zone(parent_id);
                        d.inserted(tn);
                    });
                }
                if !connected {
                    bf::note_orphan_attach_inner(&mut inner, parent_id);
                }
            }
            return Some(connected);
        };

        // Case 1: single existing child.
        if last_child == Some(first_cid) {
            let is_text = inner
                .nodes
                .get(first_cid.index())
                .and_then(|n| n.as_ref())
                .is_some_and(|n| matches!(n.data, super::NodeData::Text { .. }));
            if !is_text {
                return None;
            }
            if !text.is_empty() && !is_live(first_cid.raw() as i32) {
                if let Some(Some(n)) = inner.nodes.get_mut(first_cid.index())
                    && let super::NodeData::Text { contents } = &mut n.data
                {
                    contents.clear();
                    contents.push_str(text);
                }
                mark_text_dirty(&mut inner);
                if has_match_cache {
                    super::dirty_bits::stamp_match_dirty_scoped(&mut inner, connected, |d| {
                        d.parent_zone(parent_id);
                        d.structure = true;
                    });
                }
                return Some(connected);
            }
            if !can_detach_live && is_live(first_cid.raw() as i32) {
                return None;
            }
            // Live Text wrapper or clearing to empty: detach old Text node.
            if let Some(Some(n)) = inner.nodes.get_mut(first_cid.index()) {
                n.parent = None;
                n.prev_sibling = None;
                n.next_sibling = None;
            }
            detached_out.push(first_cid.raw() as i32);
            let new_tn = (!text.is_empty()).then(|| alloc_text(&mut inner, parent_id, text));
            if let Some(Some(p)) = inner.nodes.get_mut(parent_id.index()) {
                p.first_child = new_tn;
                p.last_child = new_tn;
                p.child_count = u32::from(new_tn.is_some());
            }
            mark_text_dirty(&mut inner);
            if has_match_cache {
                super::dirty_bits::stamp_match_dirty_scoped(&mut inner, connected, |d| {
                    d.parent_zone(parent_id);
                    d.detached(first_cid);
                    if let Some(tn) = new_tn {
                        d.inserted(tn);
                    }
                });
            }
            bf::on_text_replaced(
                &mut inner,
                parent_id,
                &[first_cid],
                new_tn.is_some(),
                connected,
            );
            return Some(connected);
        }

        // Case 2: multiple existing children — validate all are Text before mutating.
        let mut old_children = Vec::new();
        let mut cur = Some(first_cid);
        let cap = inner.nodes.len();
        while let Some(cid) = cur {
            if old_children.len() >= cap {
                return None;
            }
            let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
                return None;
            };
            if !matches!(cn.data, super::NodeData::Text { .. }) {
                return None;
            }
            old_children.push(cid);
            cur = cn.next_sibling;
        }
        if !can_detach_live && old_children.iter().any(|&cid| is_live(cid.raw() as i32)) {
            return None;
        }
        for &cid in &old_children {
            if let Some(Some(cn)) = inner.nodes.get_mut(cid.index()) {
                cn.parent = None;
                cn.prev_sibling = None;
                cn.next_sibling = None;
            }
            detached_out.push(cid.raw() as i32);
        }
        let new_tn = (!text.is_empty()).then(|| alloc_text(&mut inner, parent_id, text));
        if let Some(Some(p)) = inner.nodes.get_mut(parent_id.index()) {
            p.first_child = new_tn;
            p.last_child = new_tn;
            p.child_count = u32::from(new_tn.is_some());
        }
        mark_text_dirty(&mut inner);
        if has_match_cache {
            super::dirty_bits::stamp_match_dirty_scoped(&mut inner, connected, |d| {
                d.parent_zone(parent_id);
                for &cid in &old_children {
                    d.detached(cid);
                }
                if let Some(tn) = new_tn {
                    d.inserted(tn);
                }
            });
        }
        bf::on_text_replaced(
            &mut inner,
            parent_id,
            &old_children,
            new_tn.is_some(),
            connected,
        );
        Some(connected)
    }
}
