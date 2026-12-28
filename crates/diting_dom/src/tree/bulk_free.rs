//! Single-borrow bulk arena free for GC-dead detached subtrees.
//!
//! Extracted from `fragment.rs` so fragment/template helpers and bulk GC
//! teardown stay cleanly separated.

use super::{DomTree, DomTreeInner, Node, NodeData, NodeId};

#[inline]
fn node_has_shadow_or_tmpl(
    inner: &DomTreeInner,
    id: NodeId,
    node: &Node,
    has_shadow: bool,
    shadow_host_single: Option<NodeId>,
    has_tmpl: bool,
) -> bool {
    match &node.data {
        NodeData::Element {
            template_contents, ..
        } => {
            (has_tmpl && template_contents.is_some())
                || (has_shadow
                    && match shadow_host_single {
                        Some(single) => id == single,
                        None => inner.shadow_roots_by_host.contains_key(&id),
                    })
        }
        NodeData::DocumentFragment | NodeData::Document => {
            (has_shadow && inner.shadow_roots.contains_key(&id))
                || (has_tmpl && inner.template_hosts_by_contents.contains_key(&id))
        }
        _ => false,
    }
}

fn subtree_has_shadow_or_tmpl(
    inner: &DomTreeInner,
    root: NodeId,
    has_shadow: bool,
    shadow_host_single: Option<NodeId>,
    has_tmpl: bool,
    probe_stack: &mut Vec<NodeId>,
) -> bool {
    if !super::dirty_bits::is_live_slot(inner, root) {
        return false;
    }
    let Some(root_node) = inner.nodes.get(root.index()).and_then(Option::as_ref) else {
        return false;
    };
    if node_has_shadow_or_tmpl(
        inner,
        root,
        root_node,
        has_shadow,
        shadow_host_single,
        has_tmpl,
    ) {
        return true;
    }
    let Some(fc) = root_node.first_child else {
        // Leaf root fast path (e.g. whitespace Text): zero `probe_stack` ops.
        return false;
    };
    probe_stack.clear();
    probe_stack.push(fc);
    let cap = inner.nodes.len();
    let mut steps = 0usize;
    while let Some(id) = probe_stack.pop() {
        steps += 1;
        if steps > cap {
            return true;
        }
        if !super::dirty_bits::is_live_slot(inner, id) {
            continue;
        }
        let Some(n) = inner.nodes.get(id.index()).and_then(Option::as_ref) else {
            continue;
        };
        if node_has_shadow_or_tmpl(inner, id, n, has_shadow, shadow_host_single, has_tmpl) {
            return true;
        }
        if let Some(ns) = n.next_sibling {
            probe_stack.push(ns);
        }
        if let Some(child) = n.first_child {
            probe_stack.push(child);
        }
    }
    false
}

struct BulkFreeState {
    has_ids: bool,
    has_any_state: bool,
    has_picker: bool,
    has_match_cache: bool,
    freed_count: usize,
    was_subdoc_root: bool,
    cleared_within_cache: bool,
    had_live_state: bool,
    has_subdoc: bool,
    subdoc_single: Option<NodeId>,
    scroll_single: Option<NodeId>,
    within_id_root: Option<NodeId>,
    within_match_root: Option<NodeId>,
    check_within_match_nodes: bool,
    side_mask: u16,
}

#[inline]
fn free_taken_node(inner: &mut DomTreeInner, st: &mut BulkFreeState, id: NodeId, node: Node) {
    let idx = id.index();
    let is_elem = matches!(node.data, NodeData::Element { .. });
    if st.has_ids
        && let NodeData::Element { ref attrs, .. } = node.data
        && let Some(a) = attrs
            .iter()
            .find(|a| a.name.local == diting_html5ever::local_name!("id") && a.name.ns.is_empty())
        && !a.value.is_empty()
        && inner.id_index.get(a.value.as_str()) == Some(&id)
    {
        inner.id_index.remove(a.value.as_str());
    }
    let mut is_state = false;
    if st.has_any_state {
        if inner.focused_node == Some(id) {
            inner.focused_node = None;
            is_state = true;
        }
        if inner.hovered_node == Some(id) {
            inner.hovered_node = None;
            is_state = true;
        }
        if inner.active_node == Some(id) {
            inner.active_node = None;
            inner.active_control = None;
            inner.active_self_only = false;
            is_state = true;
        } else if inner.active_control == Some(id) {
            inner.active_control = None;
        }
        st.had_live_state |= is_state;
    }
    let is_subdoc = if let Some(single) = st.subdoc_single {
        let hit = id == single;
        if hit {
            inner.subdoc_roots.remove(&id);
            st.subdoc_single = None;
            st.has_subdoc = false;
        }
        hit
    } else if st.has_subdoc && inner.subdoc_roots.remove(&id) {
        st.has_subdoc = !inner.subdoc_roots.is_empty();
        st.subdoc_single =
            (inner.subdoc_roots.len() == 1).then(|| *inner.subdoc_roots.iter().next().unwrap());
        true
    } else {
        false
    };
    st.was_subdoc_root |= is_subdoc;
    if st.within_id_root == Some(id) {
        inner.within_id_cache = None;
        st.within_id_root = None;
        st.cleared_within_cache = true;
    }
    if st.within_match_root == Some(id) {
        inner.within_match_cache = None;
        inner.within_match_dirty.clear();
        st.within_match_root = None;
        st.check_within_match_nodes = false;
        st.cleared_within_cache = true;
    } else if is_subdoc && st.within_match_root.is_some() {
        inner.within_match_dirty.set_full();
        st.check_within_match_nodes = false;
    }
    let was_cached_within = st.check_within_match_nodes
        && inner
            .within_match_cache
            .as_ref()
            .is_some_and(|c| c.cached_nodes.contains(&id));
    if let Some(b) = inner.dirty_bits.get_mut(idx) {
        *b = 0;
    }
    if st.has_match_cache && (is_subdoc || is_state || was_cached_within) {
        super::dirty_bits::stamp_match_dirty_scoped(inner, false, |d| {
            d.note_purge(id);
            if is_state {
                d.state = true;
            }
        });
    }
    inner.free_list.push(idx as u32);
    let g = &mut inner.generations[idx];
    *g = g.wrapping_add(1) & crate::tree::GEN_MASK_U8;
    if let Some(rev) = inner.attr_revs.get_mut(idx) {
        *rev = rev.wrapping_add(1);
    }
    if st.has_picker && inner.open_picker == Some(id) {
        inner.open_picker = None;
    }
    let sm = st.side_mask;
    if sm != 0 {
        macro_rules! rm_tbl {
            ($bit:expr, $cond:expr, $tbl:ident, set) => {
                if (sm & $bit) != 0 && $cond && inner.$tbl.remove(&id) && inner.$tbl.is_empty() {
                    st.side_mask &= !$bit;
                }
            };
            ($bit:expr, $cond:expr, $tbl:ident, map) => {
                if (sm & $bit) != 0
                    && $cond
                    && inner.$tbl.remove(&id).is_some()
                    && inner.$tbl.is_empty()
                {
                    st.side_mask &= !$bit;
                }
            };
        }
        // Bit layout matches `side_mask` below: 0=scroll, 1=backend, 2..9=elem/cdata tables,
        // 10=parser_form, 11=custom_invalid, 12=shadow_flags, 13=manual_slots.
        if (sm & (1 << 0)) != 0 && is_elem {
            if let Some(single) = st.scroll_single {
                if id == single {
                    inner.scroll_offsets.remove(&id);
                    st.scroll_single = None;
                    st.side_mask &= !(1 << 0);
                }
            } else if inner.scroll_offsets.remove(&id).is_some() && inner.scroll_offsets.is_empty()
            {
                st.side_mask &= !(1 << 0);
            }
        }
        if (sm & (1 << 1)) != 0
            && let Some(bid) = inner.node_to_backend.remove(&id)
        {
            inner.backend_to_node.remove(&bid);
            if inner.node_to_backend.is_empty() {
                st.side_mask &= !(1 << 1);
            }
        }
        rm_tbl!(1 << 2, is_elem, open_popovers, set);
        rm_tbl!(1 << 3, !is_elem, cdata_nodes, set);
        rm_tbl!(1 << 4, is_elem, tool_forms, set);
        rm_tbl!(1 << 5, is_elem, tool_submits, set);
        rm_tbl!(1 << 6, is_elem, defined_custom_elements, set);
        rm_tbl!(1 << 7, is_elem, custom_states, map);
        rm_tbl!(1 << 8, is_elem, form_associated_elements, set);
        rm_tbl!(1 << 9, is_elem, hidden_nonces, map);
        if (sm & (1 << 10)) != 0 && is_elem {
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
            if inner.parser_form_owners.is_empty() && inner.parser_form_by_form.is_empty() {
                st.side_mask &= !(1 << 10);
            }
        }
        rm_tbl!(1 << 11, is_elem, custom_invalid_elements, set);
        rm_tbl!(1 << 12, true, shadow_root_flags, map);
        if (sm & (1 << 13)) != 0 {
            inner.manual_slot_assignments.remove(&id);
            for assigned in inner.manual_slot_assignments.values_mut() {
                assigned.retain(|&n| n != id);
            }
            if inner.manual_slot_assignments.is_empty() {
                st.side_mask &= !(1 << 13);
            }
        }
    }
    st.freed_count += 1;
}

impl DomTree {
    /// Single-borrow bulk arena free for already-detached GC-dead subtree roots.
    ///
    /// Preserves 100% of [`Self::remove`] + `set_subdoc_root(root, false)`
    /// invariants (generational slot advance, `id_index`, `subdoc_roots`,
    /// `within_match_cache` purge stamps, state anchors, side tables, and exact
    /// epoch isolation so freeing dead detached subtrees never busts live
    /// iframe layout/sheet caches). Even when unrelated shadow roots or
    /// `<template>` elements exist elsewhere in the tree, plain detached roots
    /// stay on the single-borrow fast path and only roots touching shadow/template
    /// structures delegate to [`Self::remove`].
    pub fn free_detached_subtrees_bulk(&self, roots: &[NodeId]) -> bool {
        if roots.is_empty() {
            return false;
        }
        let mut fallback_roots: Vec<NodeId> = Vec::new();
        let mut freed_any = false;
        {
            let mut inner = self.inner.borrow_mut();
            let has_shadow =
                !inner.shadow_roots.is_empty() || !inner.shadow_roots_by_host.is_empty();
            let shadow_host_single = (inner.shadow_roots_by_host.len() == 1)
                .then(|| *inner.shadow_roots_by_host.keys().next().unwrap());
            let has_tmpl = !inner.template_hosts_by_contents.is_empty();
            let doc = inner.document;
            let side_mask: u16 = [
                !inner.scroll_offsets.is_empty(),
                !inner.node_to_backend.is_empty(),
                !inner.open_popovers.is_empty(),
                !inner.cdata_nodes.is_empty(),
                !inner.tool_forms.is_empty(),
                !inner.tool_submits.is_empty(),
                !inner.defined_custom_elements.is_empty(),
                !inner.custom_states.is_empty(),
                !inner.form_associated_elements.is_empty(),
                !inner.hidden_nonces.is_empty(),
                !inner.parser_form_owners.is_empty() || !inner.parser_form_by_form.is_empty(),
                !inner.custom_invalid_elements.is_empty(),
                !inner.shadow_root_flags.is_empty(),
                !inner.manual_slot_assignments.is_empty(),
            ]
            .into_iter()
            .enumerate()
            .fold(0u16, |m, (i, b)| m | ((b as u16) << i));
            let mut st = BulkFreeState {
                has_ids: !inner.id_index.is_empty(),
                has_any_state: inner.hovered_node.is_some()
                    || inner.focused_node.is_some()
                    || inner.active_node.is_some()
                    || inner.active_control.is_some(),
                has_picker: inner.open_picker.is_some(),
                has_match_cache: inner.has_any_match_cache(),
                freed_count: 0,
                was_subdoc_root: false,
                cleared_within_cache: false,
                had_live_state: false,
                has_subdoc: !inner.subdoc_roots.is_empty(),
                subdoc_single: (inner.subdoc_roots.len() == 1)
                    .then(|| *inner.subdoc_roots.iter().next().unwrap()),
                scroll_single: (inner.scroll_offsets.len() == 1)
                    .then(|| *inner.scroll_offsets.keys().next().unwrap()),
                within_id_root: inner.within_id_cache.as_ref().map(|c| c.root),
                within_match_root: inner.within_match_cache.as_ref().map(|c| c.root),
                check_within_match_nodes: !inner.within_match_dirty.full
                    && inner
                        .within_match_cache
                        .as_ref()
                        .is_some_and(|c| !c.cached_nodes.is_empty()),
                side_mask,
            };
            let mut stack: Vec<NodeId> = Vec::with_capacity(16);
            let mut probe_stack: Vec<NodeId> = Vec::new();

            for &root in roots {
                if root == doc || !super::dirty_bits::is_live_slot(&inner, root) {
                    continue;
                }
                let r_idx = root.index();
                if inner.nodes[r_idx]
                    .as_ref()
                    .is_none_or(|n| n.parent.is_some())
                {
                    continue;
                }
                if (has_shadow || has_tmpl)
                    && subtree_has_shadow_or_tmpl(
                        &inner,
                        root,
                        has_shadow,
                        shadow_host_single,
                        has_tmpl,
                        &mut probe_stack,
                    )
                {
                    if !(has_shadow && inner.shadow_roots.contains_key(&root))
                        && !(has_tmpl && inner.template_hosts_by_contents.contains_key(&root))
                    {
                        fallback_roots.push(root);
                    }
                    continue;
                }
                let Some(root_node) = inner.nodes[r_idx].take() else {
                    continue;
                };
                let first_child = root_node.first_child;
                free_taken_node(&mut inner, &mut st, root, root_node);
                let Some(fc) = first_child else {
                    // Leaf detached root (e.g. whitespace Text): zero stack ops!
                    continue;
                };
                stack.push(fc);
                while let Some(id) = stack.pop() {
                    if !super::dirty_bits::is_live_slot(&inner, id) {
                        continue;
                    }
                    let Some(node) = inner.nodes[id.index()].take() else {
                        continue;
                    };
                    if let Some(ns) = node.next_sibling {
                        stack.push(ns);
                    }
                    if let Some(child) = node.first_child {
                        stack.push(child);
                    }
                    free_taken_node(&mut inner, &mut st, id, node);
                }
            }

            if st.freed_count > 0 {
                freed_any = true;
                inner.live_nodes -= st.freed_count;
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
                if st.was_subdoc_root || st.cleared_within_cache || st.had_live_state {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                    inner.within_structure_epoch_gen =
                        inner.within_structure_epoch_gen.wrapping_add(1);
                    inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
                    if st.was_subdoc_root {
                        inner.within_stylesheet_epoch_gen =
                            inner.within_stylesheet_epoch_gen.wrapping_add(1);
                    }
                }
            }
        }
        for root in fallback_roots {
            self.set_subdoc_root(root, false);
            self.remove(root);
            freed_any = true;
        }
        freed_any
    }
}
