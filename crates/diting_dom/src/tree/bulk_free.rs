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

#[derive(Clone, Copy)]
enum IdIndexFilter {
    /// `inner.id_index` is empty — zero checks needed.
    Empty,
    /// Exactly 1 entry in `inner.id_index` — single `NodeId` compare.
    Single(NodeId),
    /// Fast slot-range + 256-bit Bloom filter over `inner.id_index.values()`
    /// (zero false negatives because `bulk_free` only removes from `id_index`).
    Bloom {
        min_slot: u32,
        max_slot: u32,
        bits: [u64; 4],
    },
    /// Fallback when `id_index` is very large relative to a tiny `roots` slice.
    ScanAttrs,
}

impl IdIndexFilter {
    #[inline]
    fn bloom_insert(min_slot: &mut u32, max_slot: &mut u32, bits: &mut [u64; 4], nid: NodeId) {
        let slot = nid.index() as u32;
        *min_slot = (*min_slot).min(slot);
        *max_slot = (*max_slot).max(slot);
        let h = nid.raw().wrapping_mul(0x9e37_79b1);
        let h2 = (h ^ (h >> 16)).wrapping_mul(0x85eb_ca6b);
        bits[0] |= 1u64 << (h & 63);
        bits[1] |= 1u64 << ((h >> 10) & 63);
        bits[2] |= 1u64 << (h2 & 63);
        bits[3] |= 1u64 << ((h2 >> 10) & 63);
    }

    fn build(inner: &DomTreeInner, roots: &[NodeId]) -> Self {
        let len = inner.id_index.len();
        if len == 0 {
            return Self::Empty;
        }
        if len == 1 {
            return Self::Single(*inner.id_index.values().next().unwrap());
        }
        let worth_bloom = if len <= 128 {
            roots.len() >= 2
                || roots.first().is_some_and(|r| {
                    inner
                        .nodes
                        .get(r.index())
                        .and_then(Option::as_ref)
                        .is_some_and(|n| n.first_child.is_some())
                })
        } else {
            len <= 512 && roots.len() >= 16
        };
        if !worth_bloom {
            return Self::ScanAttrs;
        }
        let mut min_slot = u32::MAX;
        let mut max_slot = 0u32;
        let mut bits = [0u64; 4];
        for &nid in inner.id_index.values() {
            Self::bloom_insert(&mut min_slot, &mut max_slot, &mut bits, nid);
        }
        Self::Bloom {
            min_slot,
            max_slot,
            bits,
        }
    }

    fn build_from_side_tables(inner: &DomTreeInner, side_mask: u16, roots: &[NodeId]) -> Self {
        if side_mask == 0 {
            return Self::Empty;
        }
        // Bit 13 (`manual_slot_assignments`) also scans value `Vec<NodeId>`s;
        // fall back cleanly when present (rare).
        if (side_mask & (1 << 13)) != 0 {
            return Self::ScanAttrs;
        }
        let total = inner.scroll_offsets.len()
            + inner.node_to_backend.len()
            + inner.open_popovers.len()
            + inner.cdata_nodes.len()
            + inner.tool_forms.len()
            + inner.tool_submits.len()
            + inner.defined_custom_elements.len()
            + inner.custom_states.len()
            + inner.form_associated_elements.len()
            + inner.hidden_nonces.len()
            + inner.parser_form_owners.len()
            + inner.parser_form_by_form.len()
            + inner.custom_invalid_elements.len()
            + inner.shadow_root_flags.len()
            + inner.named_doc_item_nodes.len();
        if total == 0 {
            return Self::Empty;
        }
        let worth_bloom = if total <= 128 {
            total == 1
                || roots.len() >= 2
                || roots.first().is_some_and(|r| {
                    inner
                        .nodes
                        .get(r.index())
                        .and_then(Option::as_ref)
                        .is_some_and(|n| n.first_child.is_some())
                })
        } else {
            total <= 512 && roots.len() >= 16
        };
        if !worth_bloom {
            return Self::ScanAttrs;
        }
        let mut min_slot = u32::MAX;
        let mut max_slot = 0u32;
        let mut bits = [0u64; 4];
        let mut single: Option<NodeId> = None;
        let mut add = |nid: NodeId| {
            if total == 1 {
                single = Some(nid);
            } else {
                Self::bloom_insert(&mut min_slot, &mut max_slot, &mut bits, nid);
            }
        };
        if (side_mask & (1 << 0)) != 0 {
            for &id in inner.scroll_offsets.keys() {
                add(id);
            }
        }
        if (side_mask & (1 << 1)) != 0 {
            for &id in inner.node_to_backend.keys() {
                add(id);
            }
        }
        if (side_mask & (1 << 2)) != 0 {
            for &id in &inner.open_popovers {
                add(id);
            }
        }
        if (side_mask & (1 << 3)) != 0 {
            for &id in &inner.cdata_nodes {
                add(id);
            }
        }
        if (side_mask & (1 << 4)) != 0 {
            for &id in &inner.tool_forms {
                add(id);
            }
        }
        if (side_mask & (1 << 5)) != 0 {
            for &id in &inner.tool_submits {
                add(id);
            }
        }
        if (side_mask & (1 << 6)) != 0 {
            for &id in &inner.defined_custom_elements {
                add(id);
            }
        }
        if (side_mask & (1 << 7)) != 0 {
            for &id in inner.custom_states.keys() {
                add(id);
            }
        }
        if (side_mask & (1 << 8)) != 0 {
            for &id in &inner.form_associated_elements {
                add(id);
            }
        }
        if (side_mask & (1 << 9)) != 0 {
            for &id in inner.hidden_nonces.keys() {
                add(id);
            }
        }
        if (side_mask & (1 << 10)) != 0 {
            for &id in inner.parser_form_owners.keys() {
                add(id);
            }
            for &id in inner.parser_form_by_form.keys() {
                add(id);
            }
        }
        if (side_mask & (1 << 11)) != 0 {
            for &id in &inner.custom_invalid_elements {
                add(id);
            }
        }
        if (side_mask & (1 << 12)) != 0 {
            for &id in inner.shadow_root_flags.keys() {
                add(id);
            }
        }
        if (side_mask & (1 << 14)) != 0 {
            for &id in &inner.named_doc_item_nodes {
                add(id);
            }
        }
        if let Some(nid) = single {
            return Self::Single(nid);
        }
        Self::Bloom {
            min_slot,
            max_slot,
            bits,
        }
    }

    #[inline]
    fn may_contain(self, id: NodeId) -> bool {
        match self {
            Self::Empty => false,
            Self::Single(single) => id == single,
            Self::Bloom {
                min_slot,
                max_slot,
                bits,
            } => {
                let slot = id.index() as u32;
                if slot < min_slot || slot > max_slot {
                    return false;
                }
                let h = id.raw().wrapping_mul(0x9e37_79b1);
                let h2 = (h ^ (h >> 16)).wrapping_mul(0x85eb_ca6b);
                ((bits[0] >> (h & 63)) & 1) != 0
                    && ((bits[1] >> ((h >> 10) & 63)) & 1) != 0
                    && ((bits[2] >> (h2 & 63)) & 1) != 0
                    && ((bits[3] >> ((h2 >> 10) & 63)) & 1) != 0
            }
            Self::ScanAttrs => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FreedNodeKind {
    Element,
    Text,
    DocFrag,
    Other,
}

struct BulkFreeState {
    id_filter: IdIndexFilter,
    has_any_state: bool,
    focused_node: Option<NodeId>,
    hovered_node: Option<NodeId>,
    active_node: Option<NodeId>,
    active_control: Option<NodeId>,
    open_picker: Option<NodeId>,
    has_match_cache: bool,
    freed_count: usize,
    was_subdoc_root: bool,
    cleared_within_cache: bool,
    had_live_state: bool,
    has_subdoc: bool,
    subdoc_single: Option<NodeId>,
    within_id_root: Option<NodeId>,
    within_match_root: Option<NodeId>,
    check_within_match_nodes: bool,
    side_mask: u16,
    side_filter: IdIndexFilter,
    dirty_len: usize,
    rev_len: usize,
}

#[cold]
#[inline(never)]
fn free_taken_node_cold_id(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    attrs: &[super::Attribute],
) {
    if let Some(a) = attrs
        .iter()
        .find(|a| a.name.local == diting_html5ever::local_name!("id") && a.name.ns.is_empty())
        && !a.value.is_empty()
        && inner.id_index.get(a.value.as_str()) == Some(&id)
    {
        inner.id_index.remove(a.value.as_str());
        if inner.id_index.is_empty() {
            st.id_filter = IdIndexFilter::Empty;
        } else if inner.id_index.len() == 1 {
            st.id_filter = IdIndexFilter::Single(*inner.id_index.values().next().unwrap());
        }
    }
}

#[cold]
#[inline(never)]
fn free_taken_node_cold_state(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
) -> bool {
    let mut is_state = false;
    if st.focused_node == Some(id) {
        inner.focused_node = None;
        st.focused_node = None;
        is_state = true;
    }
    if st.hovered_node == Some(id) {
        inner.hovered_node = None;
        st.hovered_node = None;
        is_state = true;
    }
    if st.active_node == Some(id) {
        inner.active_node = None;
        inner.active_control = None;
        inner.active_self_only = false;
        st.active_node = None;
        st.active_control = None;
        is_state = true;
    } else if st.active_control == Some(id) {
        inner.active_control = None;
        st.active_control = None;
    }
    st.has_any_state = st.focused_node.is_some()
        || st.hovered_node.is_some()
        || st.active_node.is_some()
        || st.active_control.is_some();
    st.had_live_state |= is_state;
    is_state
}

#[cold]
#[inline(never)]
fn free_taken_node_cold_subdoc(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
) -> bool {
    let hit = if let Some(single) = st.subdoc_single {
        if id == single {
            inner.subdoc_roots.remove(&id);
            st.subdoc_single = None;
            st.has_subdoc = false;
            true
        } else {
            false
        }
    } else if inner.subdoc_roots.remove(&id) {
        st.has_subdoc = !inner.subdoc_roots.is_empty();
        st.subdoc_single =
            (inner.subdoc_roots.len() == 1).then(|| *inner.subdoc_roots.iter().next().unwrap());
        true
    } else {
        false
    };
    st.was_subdoc_root |= hit;
    hit
}

#[cold]
#[inline(never)]
fn free_taken_node_cold_within_roots(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    is_subdoc: bool,
) {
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
}

#[cold]
#[inline(never)]
fn free_taken_node_cold_purge(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    is_state: bool,
) {
    super::dirty_bits::stamp_match_dirty_scoped(inner, false, |d| {
        d.note_purge(id);
        if is_state {
            d.state = true;
        }
    });
    if inner.within_match_dirty.full {
        st.check_within_match_nodes = false;
    }
}

#[cold]
#[inline(never)]
fn free_taken_node_cold_side_tables(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    kind: FreedNodeKind,
) {
    let is_elem = kind == FreedNodeKind::Element;
    let sm = st.side_mask;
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
    // 10=parser_form, 11=custom_invalid, 12=shadow_flags, 13=manual_slots, 14=named_doc_item.
    rm_tbl!(1 << 0, is_elem, scroll_offsets, map);
    if (sm & (1 << 1)) != 0
        && let Some(bid) = inner.node_to_backend.remove(&id)
    {
        inner.backend_to_node.remove(&bid);
        if inner.node_to_backend.is_empty() {
            st.side_mask &= !(1 << 1);
        }
    }
    rm_tbl!(1 << 2, is_elem, open_popovers, set);
    rm_tbl!(1 << 3, kind == FreedNodeKind::Text, cdata_nodes, set);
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
    rm_tbl!(
        1 << 12,
        kind == FreedNodeKind::DocFrag,
        shadow_root_flags,
        map
    );
    if (sm & (1 << 13)) != 0 {
        inner.manual_slot_assignments.remove(&id);
        for assigned in inner.manual_slot_assignments.values_mut() {
            assigned.retain(|&n| n != id);
        }
        if inner.manual_slot_assignments.is_empty() {
            st.side_mask &= !(1 << 13);
        }
    }
    rm_tbl!(1 << 14, is_elem, named_doc_item_nodes, set);
}

#[inline(always)]
fn free_taken_node(inner: &mut DomTreeInner, st: &mut BulkFreeState, id: NodeId, node: &Node) {
    let idx = id.index();
    let kind = match &node.data {
        NodeData::Element { attrs, .. } => {
            if !attrs.is_empty() && st.id_filter.may_contain(id) {
                free_taken_node_cold_id(inner, st, id, attrs);
            }
            FreedNodeKind::Element
        }
        NodeData::Text { .. } => FreedNodeKind::Text,
        NodeData::DocumentFragment => FreedNodeKind::DocFrag,
        _ => FreedNodeKind::Other,
    };
    let is_state = if st.has_any_state
        && (st.focused_node == Some(id)
            || st.hovered_node == Some(id)
            || st.active_node == Some(id)
            || st.active_control == Some(id))
    {
        free_taken_node_cold_state(inner, st, id)
    } else {
        false
    };
    let is_subdoc = if let Some(single) = st.subdoc_single {
        if id == single {
            free_taken_node_cold_subdoc(inner, st, id)
        } else {
            false
        }
    } else if st.has_subdoc {
        free_taken_node_cold_subdoc(inner, st, id)
    } else {
        false
    };
    if st.within_id_root == Some(id)
        || st.within_match_root == Some(id)
        || (is_subdoc && st.within_match_root.is_some())
    {
        free_taken_node_cold_within_roots(inner, st, id, is_subdoc);
    }
    let was_cached_within = st.check_within_match_nodes
        && inner
            .within_match_cache
            .as_ref()
            .is_some_and(|c| c.cached_nodes.contains(&id));
    if idx < st.dirty_len {
        inner.dirty_bits[idx] = 0;
    }
    if st.has_match_cache && (is_subdoc || is_state || was_cached_within) {
        free_taken_node_cold_purge(inner, st, id, is_state);
    }
    inner.free_list.push(idx as u32);
    let g = &mut inner.generations[idx];
    *g = g.wrapping_add(1) & crate::tree::GEN_MASK_U8;
    if idx < st.rev_len {
        inner.attr_revs[idx] = inner.attr_revs[idx].wrapping_add(1);
    }
    if st.open_picker == Some(id) {
        inner.open_picker = None;
        st.open_picker = None;
    }
    if st.side_mask != 0 && st.side_filter.may_contain(id) {
        free_taken_node_cold_side_tables(inner, st, id, kind);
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
                !inner.named_doc_item_nodes.is_empty(),
            ]
            .into_iter()
            .enumerate()
            .fold(0u16, |m, (i, b)| m | ((b as u16) << i));
            let side_filter = IdIndexFilter::build_from_side_tables(&inner, side_mask, roots);
            let mut st = BulkFreeState {
                id_filter: IdIndexFilter::build(&inner, roots),
                has_any_state: inner.hovered_node.is_some()
                    || inner.focused_node.is_some()
                    || inner.active_node.is_some()
                    || inner.active_control.is_some(),
                focused_node: inner.focused_node,
                hovered_node: inner.hovered_node,
                active_node: inner.active_node,
                active_control: inner.active_control,
                open_picker: inner.open_picker,
                has_match_cache: inner.has_any_match_cache(),
                freed_count: 0,
                was_subdoc_root: false,
                cleared_within_cache: false,
                had_live_state: false,
                has_subdoc: !inner.subdoc_roots.is_empty(),
                subdoc_single: (inner.subdoc_roots.len() == 1)
                    .then(|| *inner.subdoc_roots.iter().next().unwrap()),
                within_id_root: inner.within_id_cache.as_ref().map(|c| c.root),
                within_match_root: inner.within_match_cache.as_ref().map(|c| c.root),
                // Soundness invariant: every detach/unlink/reparent stamps
                // `within_match_dirty.structure = true` (and/or `purge_roots` / `full`),
                // and `rule_match_sets_within_incremental` removes all detached/freed
                // nodes from `cached_nodes` when draining `within_match_dirty`.
                // Therefore when `!structure && purge_roots.is_empty() && !full`, no
                // already-detached subtree root (other than `within_match_root` itself,
                // handled above) can contain any node in `cached_nodes`.
                check_within_match_nodes: !inner.within_match_dirty.full
                    && (inner.within_match_dirty.structure
                        || !inner.within_match_dirty.purge_roots.is_empty())
                    && inner
                        .within_match_cache
                        .as_ref()
                        .is_some_and(|c| !c.cached_nodes.is_empty()),
                side_mask,
                side_filter,
                dirty_len: inner.dirty_bits.len(),
                rev_len: inner.attr_revs.len(),
            };
            inner.free_list.reserve(roots.len());
            let mut stack: Vec<NodeId> = Vec::with_capacity(16);
            let mut probe_stack: Vec<NodeId> = Vec::new();

            for &root in roots {
                if root == doc {
                    continue;
                }
                let r_idx = root.index();
                if inner.generations.get(r_idx).copied() != Some(root.generation()) {
                    continue;
                }
                if inner
                    .nodes
                    .get(r_idx)
                    .and_then(Option::as_ref)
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
                free_taken_node(&mut inner, &mut st, root, &root_node);
                drop(root_node);
                let Some(fc) = first_child else {
                    // Leaf detached root (e.g. whitespace Text): zero stack ops!
                    continue;
                };
                // Direct `cur`-register DFS walk: follows `first_child` and
                // `next_sibling` in-register, only pushing deferred `next_sibling`
                // onto `stack` when descending into a non-leaf child.
                let mut cur = fc;
                loop {
                    let c_idx = cur.index();
                    if inner.generations.get(c_idx).copied() == Some(cur.generation())
                        && let Some(node) = inner.nodes.get_mut(c_idx).and_then(Option::take)
                    {
                        let next_sib = node.next_sibling;
                        let first_ch = node.first_child;
                        free_taken_node(&mut inner, &mut st, cur, &node);
                        drop(node);
                        if let Some(ch) = first_ch {
                            if let Some(ns) = next_sib {
                                stack.push(ns);
                            }
                            cur = ch;
                            continue;
                        }
                        if let Some(ns) = next_sib {
                            cur = ns;
                            continue;
                        }
                    }
                    let Some(next) = stack.pop() else {
                        break;
                    };
                    cur = next;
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
