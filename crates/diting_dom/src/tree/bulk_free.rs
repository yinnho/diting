//! Single-borrow bulk arena free for GC-dead detached subtrees, plus O(1)
//! root-inherited creation-realm tracking, orphan-attach epoch, and cached
//! `within_match_cache` slot bitset (`DomFastAux`).

#[path = "bulk_free_fast.rs"]
mod fast;
#[path = "realms.rs"]
mod realms;

use fast::IdIndexFilter;
pub(crate) use realms::DomFastAux;
pub(super) use realms::{
    aux_root_of_pub, materialize_cross_realm_subtree_pub, note_orphan_attach_inner,
    note_orphan_attach_with_root, on_detached_fast_reparent, on_fragment_spliced, on_node_attached,
    on_node_attached_with_root, on_node_detached, on_node_freed_realm, on_nodes_attached,
    on_nodes_detached, on_template_detached, on_text_replaced, root_default_realm_of,
};

use super::{DomReadView, DomTree, DomTreeInner, NodeData, NodeId};

#[derive(Clone, Copy, PartialEq, Eq)]
enum FreedNodeKind {
    Element,
    Text,
    DocFrag,
    Other,
}

struct BulkFreeState {
    id_filter: IdIndexFilter,
    id_filter_built: bool,
    shadow_filter: IdIndexFilter,
    shadow_filter_built: bool,
    has_shadow: bool,
    has_tmpl: bool,
    has_realm_overrides: bool,
    has_any_state: bool,
    focused_node: Option<NodeId>,
    hovered_node: Option<NodeId>,
    active_node: Option<NodeId>,
    active_control: Option<NodeId>,
    open_picker: Option<NodeId>,
    has_match_cache: bool,
    freed_count: usize,
    freed_canvas: bool,
    was_subdoc_root: bool,
    cleared_within_cache: bool,
    had_live_state: bool,
    has_subdoc: bool,
    subdoc_single: Option<NodeId>,
    within_id_root: Option<NodeId>,
    within_match_root: Option<NodeId>,
    check_within_match_nodes: bool,
    within_min_slot: usize,
    side_mask: u16,
    side_filter: IdIndexFilter,
    side_filter_built: bool,
    dirty_len: usize,
    rev_len: usize,
    sac_dirty: bool,
}

pub(super) const WITHIN_GEN_ABSENT: u8 = 0xFF;
pub(super) const WITHIN_GEN_MULTI: u8 = 0xFE;
const WITHIN_GENS_MAX_SPAN: usize = 262_144;

#[cold]
#[inline(never)]
fn rebuild_within_bits_cold(inner: &mut DomTreeInner) {
    let Some(cache) = inner.within_match_cache.as_ref() else {
        inner.fast_aux.within_bits.clear();
        inner.fast_aux.within_slot_gens.clear();
        inner.fast_aux.within_bits_min_slot = 0;
        inner.fast_aux.within_bits_gen = inner.fast_aux.within_cache_gen;
        return;
    };
    if cache.cached_nodes.is_empty() {
        inner.fast_aux.within_bits.clear();
        inner.fast_aux.within_slot_gens.clear();
        inner.fast_aux.within_bits_min_slot = 0;
        inner.fast_aux.within_bits_gen = inner.fast_aux.within_cache_gen;
        return;
    }
    let mut min_slot = usize::MAX;
    let mut max_slot = 0usize;
    for &nid in &cache.cached_nodes {
        let s = nid.index();
        min_slot = min_slot.min(s);
        max_slot = max_slot.max(s);
    }
    let span = (max_slot - min_slot) + 1;
    if span <= WITHIN_GENS_MAX_SPAN {
        let gens = &mut inner.fast_aux.within_slot_gens;
        gens.clear();
        gens.resize(span, WITHIN_GEN_ABSENT);
        for &nid in &cache.cached_nodes {
            let rel = nid.index() - min_slot;
            let g = nid.generation();
            let slot = &mut gens[rel];
            if *slot == WITHIN_GEN_ABSENT {
                *slot = g;
            } else if *slot != g {
                *slot = WITHIN_GEN_MULTI;
            }
        }
        inner.fast_aux.within_bits.clear();
    } else {
        inner.fast_aux.within_slot_gens.clear();
        let words = ((max_slot - min_slot) >> 6) + 1;
        let bits = &mut inner.fast_aux.within_bits;
        bits.clear();
        bits.resize(words, 0);
        for &nid in &cache.cached_nodes {
            let rel = nid.index() - min_slot;
            bits[rel >> 6] |= 1u64 << (rel & 63);
        }
    }
    inner.fast_aux.within_bits_min_slot = min_slot;
    inner.fast_aux.within_bits_gen = inner.fast_aux.within_cache_gen;
}

#[cold]
#[inline(never)]
fn free_taken_node_cold_id(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    idx: usize,
) {
    if let Some(NodeData::Element { attrs, .. }) = inner.nodes[idx].as_ref().map(|n| &n.data)
        && let Some(a) = attrs
            .iter()
            .find(|a| a.name.local == diting_html5ever::local_name!("id") && a.name.ns.is_empty())
        && !a.value.is_empty()
        && inner.id_index.get(a.value.as_str()) == Some(&id)
    {
        inner.id_index.remove(a.value.as_str());
        inner.fast_aux.bump_id_index_gen();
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
            inner.doc_adopted_sheets.remove(&id);
            st.subdoc_single = None;
            st.has_subdoc = false;
            true
        } else {
            false
        }
    } else if inner.subdoc_roots.remove(&id) {
        inner.doc_adopted_sheets.remove(&id);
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
        // Freeing an unrelated detached iframe subdoc_root (e.g. a prior
        // benchmark iteration's GC-dead iframe) cannot alter `:root` or any
        // match inside the active detached `within_match_cache`.
        let affects_within = inner
            .within_match_cache
            .as_ref()
            .is_none_or(|c| !c.root_is_detached || c.cached_nodes.contains(&id));
        if affects_within {
            inner.within_match_dirty.set_full();
            st.check_within_match_nodes = false;
        }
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
    if (sm & (1 << 12)) != 0 && kind == FreedNodeKind::DocFrag {
        inner.shadow_root_flags.remove(&id);
        inner.shadow_adopted_sheets.remove(&id);
        if inner.shadow_root_flags.is_empty() && inner.shadow_adopted_sheets.is_empty() {
            st.side_mask &= !(1 << 12);
        }
    }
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

#[cold]
#[inline(never)]
fn detach_owned_shadow_or_tmpl_cold(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    tc_opt: Option<NodeId>,
    stack: &mut Vec<NodeId>,
    track_sac: &mut bool,
) {
    if let Some(tc) = tc_opt
        && inner.template_hosts_by_contents.get(&tc) == Some(&id)
    {
        inner.template_hosts_by_contents.remove(&tc);
        if st.has_shadow && super::shadow::sac_contains_if_valid(inner, tc) {
            *track_sac = true;
        }
        stack.push(tc);
        if inner.template_hosts_by_contents.is_empty() {
            st.has_tmpl = false;
        }
    }
    if st.has_shadow
        && st.shadow_filter.may_contain(id)
        && let Some(sr) = inner.shadow_roots_by_host.remove(&id)
    {
        inner.shadow_roots.remove(&sr);
        inner.shadow_root_flags.remove(&sr);
        inner.shadow_adopted_sheets.remove(&sr);
        super::shadow::sac_note_detached_shadow_root_removed(inner, id, sr);
        st.sac_dirty = true;
        stack.push(sr);
        if inner.shadow_roots.is_empty() && inner.shadow_roots_by_host.is_empty() {
            st.has_shadow = false;
            st.shadow_filter = IdIndexFilter::Empty;
        } else if inner.shadow_roots_by_host.is_empty() {
            st.shadow_filter = IdIndexFilter::Empty;
        } else if inner.shadow_roots_by_host.len() == 1 {
            st.shadow_filter =
                IdIndexFilter::Single(*inner.shadow_roots_by_host.keys().next().unwrap());
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn free_slot_in_place(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    id: NodeId,
    idx: usize,
    min_free_word: &mut usize,
    stack: &mut Vec<NodeId>,
    track_sac: &mut bool,
) -> (Option<NodeId>, Option<NodeId>) {
    let (first_child, next_sibling, kind, has_attrs, tc_opt) = {
        let Some(node) = inner.nodes[idx].as_ref() else {
            return (None, None);
        };
        let (kind, has_attrs, tc_opt) = match &node.data {
            NodeData::Element {
                name,
                attrs,
                template_contents,
                ..
            } => {
                if !st.freed_canvas && name.local == diting_html5ever::local_name!("canvas") {
                    st.freed_canvas = true;
                }
                (
                    FreedNodeKind::Element,
                    !attrs.is_empty(),
                    *template_contents,
                )
            }
            NodeData::Text { .. } => (FreedNodeKind::Text, false, None),
            NodeData::DocumentFragment => (FreedNodeKind::DocFrag, false, None),
            _ => (FreedNodeKind::Other, false, None),
        };
        (node.first_child, node.next_sibling, kind, has_attrs, tc_opt)
    };
    if has_attrs {
        if !st.id_filter_built {
            st.id_filter = IdIndexFilter::build_id_index(inner, roots);
            st.id_filter_built = true;
        }
        if st.id_filter.may_contain(id) {
            free_taken_node_cold_id(inner, st, id, idx);
        }
    }
    if kind == FreedNodeKind::Element {
        if st.has_shadow && !st.shadow_filter_built {
            st.shadow_filter = IdIndexFilter::build_shadow_hosts(inner);
            st.shadow_filter_built = true;
        }
        if (st.has_tmpl && tc_opt.is_some()) || (st.has_shadow && st.shadow_filter.may_contain(id))
        {
            detach_owned_shadow_or_tmpl_cold(inner, st, id, tc_opt, stack, track_sac);
        }
    }
    if *track_sac && super::shadow::sac_remove_freed_detached_node(inner, id) {
        st.sac_dirty = true;
    }
    // Recycle `String` / `Vec<Attribute>` buffers into this tree's bounded pool
    // before dropping `Node` directly in place.
    {
        let pool = inner.fast_aux.parent_root_cache.buf_pool.get_mut();
        if pool.enabled
            && !pool.is_all_full()
            && let Some(node_mut) = inner.nodes[idx].as_mut()
        {
            pool.recycle_node_data(&mut node_mut.data);
        }
    }
    inner.nodes[idx] = None;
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
    let was_cached_within = if st.check_within_match_nodes {
        let rel = idx.wrapping_sub(st.within_min_slot);
        if !inner.fast_aux.within_slot_gens.is_empty() {
            match inner.fast_aux.within_slot_gens.get(rel).copied() {
                Some(g) if g == id.generation() => true,
                Some(WITHIN_GEN_MULTI) => inner
                    .within_match_cache
                    .as_ref()
                    .is_some_and(|c| c.cached_nodes.contains(&id)),
                _ => false,
            }
        } else {
            let w = rel >> 6;
            w < inner.fast_aux.within_bits.len()
                && ((inner.fast_aux.within_bits[w] >> (rel & 63)) & 1) != 0
                && inner
                    .within_match_cache
                    .as_ref()
                    .is_some_and(|c| c.cached_nodes.contains(&id))
        }
    } else {
        false
    };
    if idx < st.dirty_len {
        inner.dirty_bits[idx] = 0;
    }
    if st.has_match_cache && (is_subdoc || is_state || was_cached_within) {
        free_taken_node_cold_purge(inner, st, id, is_state);
    }
    inner
        .free_list
        .push_reserved_unique(idx as u32, min_free_word);
    let g = &mut inner.generations[idx];
    *g = g.wrapping_add(1) & crate::tree::GEN_MASK_U8;
    if idx < st.rev_len {
        inner.attr_revs[idx] = inner.attr_revs[idx].wrapping_add(1);
    }
    if st.open_picker == Some(id) {
        inner.open_picker = None;
        st.open_picker = None;
    }
    if st.has_realm_overrides {
        inner.fast_aux.remove_node_override(id);
        if inner.fast_aux.node_realm_override_count == 0 {
            st.has_realm_overrides = false;
        }
    }
    if st.side_mask != 0 {
        let relevant = match kind {
            FreedNodeKind::Text => (st.side_mask & ((1 << 1) | (1 << 3) | (1 << 13))) != 0,
            FreedNodeKind::DocFrag => (st.side_mask & ((1 << 1) | (1 << 12) | (1 << 13))) != 0,
            FreedNodeKind::Other => (st.side_mask & ((1 << 1) | (1 << 13))) != 0,
            FreedNodeKind::Element => true,
        };
        if relevant {
            if !st.side_filter_built {
                st.side_filter = IdIndexFilter::build_from_side_tables(inner, st.side_mask, roots);
                st.side_filter_built = true;
            }
            if st.side_filter.may_contain(id) {
                free_taken_node_cold_side_tables(inner, st, id, kind);
            }
        }
    }
    st.freed_count += 1;
    (first_child, next_sibling)
}

impl DomTree {
    /// Single-borrow bulk arena free for already-detached GC-dead subtree roots.
    ///
    /// Returns `(freed_any, freed_canvas)` so callers can skip dead-canvas
    /// registry purges whenever no `<canvas>` element was freed. Handles owned
    /// shadow roots and `<template>` contents inline in the single DFS pass
    /// (zero pre-probe double walk), uses a lazily cached slot bitset for
    /// `within_match_cache.cached_nodes`, and compacts fragmented `free_list`
    /// tails so repeated benchmark iterations remain in L1/L2-hot low slots.
    pub fn free_detached_subtrees_bulk_stats(&self, roots: &[NodeId]) -> (bool, bool) {
        if roots.is_empty() {
            return (false, false);
        }
        let mut inner = self.inner.borrow_mut();
        let has_shadow = !inner.shadow_roots.is_empty() || !inner.shadow_roots_by_host.is_empty();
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
            !inner.shadow_root_flags.is_empty() || !inner.shadow_adopted_sheets.is_empty(),
            !inner.manual_slot_assignments.is_empty(),
            !inner.named_doc_item_nodes.is_empty(),
        ]
        .into_iter()
        .enumerate()
        .fold(0u16, |m, (i, b)| m | ((b as u16) << i));
        let check_within_match_nodes = !inner.within_match_dirty.full
            && (inner.within_match_dirty.structure
                || !inner.within_match_dirty.purge_roots.is_empty())
            && inner
                .within_match_cache
                .as_ref()
                .is_some_and(|c| !c.cached_nodes.is_empty());
        if check_within_match_nodes
            && inner.fast_aux.within_bits_gen != inner.fast_aux.within_cache_gen
        {
            rebuild_within_bits_cold(&mut inner);
        }
        let has_root_realms = !inner.fast_aux.root_default_realms.is_empty();
        let mut st = BulkFreeState {
            id_filter: IdIndexFilter::Empty,
            id_filter_built: inner.id_index.is_empty(),
            shadow_filter: IdIndexFilter::Empty,
            shadow_filter_built: !has_shadow,
            has_shadow,
            has_tmpl,
            has_realm_overrides: inner.fast_aux.node_realm_override_count != 0,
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
            freed_canvas: false,
            was_subdoc_root: false,
            cleared_within_cache: false,
            had_live_state: false,
            has_subdoc: !inner.subdoc_roots.is_empty(),
            subdoc_single: (inner.subdoc_roots.len() == 1)
                .then(|| *inner.subdoc_roots.iter().next().unwrap()),
            within_id_root: inner.within_id_cache.as_ref().map(|c| c.root),
            within_match_root: inner.within_match_cache.as_ref().map(|c| c.root),
            check_within_match_nodes,
            within_min_slot: inner.fast_aux.within_bits_min_slot,
            side_mask,
            side_filter: IdIndexFilter::Empty,
            side_filter_built: side_mask == 0,
            dirty_len: inner.dirty_bits.len(),
            rev_len: inner.attr_revs.len(),
            sac_dirty: false,
        };
        let slot_cap = inner.nodes.len().min(inner.generations.len());
        inner.free_list.reserve_slots(slot_cap);
        let ran_plain = fast::try_free_detached_subtrees_plain_fast(
            &mut inner,
            &mut st,
            roots,
            doc,
            slot_cap,
            has_root_realms,
        );
        if !ran_plain {
            fast::free_detached_subtrees_general(
                &mut inner,
                &mut st,
                roots,
                doc,
                slot_cap,
                has_root_realms,
            );
        }

        if st.sac_dirty {
            super::shadow::bump_shadow_topo(&mut inner);
            if !inner.shadow_adopted_sheets.is_empty() {
                if inner.shadow_roots.is_empty() {
                    inner.shadow_adopted_sheets.clear();
                } else {
                    let DomTreeInner {
                        shadow_roots,
                        shadow_adopted_sheets,
                        ..
                    } = &mut *inner;
                    shadow_adopted_sheets.retain(|sr, _| shadow_roots.contains_key(sr));
                }
            }
        }
        if st.was_subdoc_root && !inner.doc_adopted_sheets.is_empty() {
            let DomTreeInner {
                document,
                subdoc_roots,
                doc_adopted_sheets,
                ..
            } = &mut *inner;
            let doc = *document;
            doc_adopted_sheets.retain(|&k, _| k == doc || subdoc_roots.contains(&k));
        }
        if st.freed_count > 0 {
            inner.live_nodes -= st.freed_count;
            super::alloc_pool::on_detached_subtrees_freed(&mut inner, st.sac_dirty);
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
            if st.was_subdoc_root || st.cleared_within_cache || st.had_live_state {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
                if st.was_subdoc_root {
                    inner.within_stylesheet_epoch_gen =
                        inner.within_stylesheet_epoch_gen.wrapping_add(1);
                }
            }
            if inner.nodes.len() > 256 && inner.nodes.last().is_some_and(Option::is_none) {
                Self::compact_trailing_none_slots(&mut inner, false);
            }
            return (true, st.freed_canvas);
        }
        (false, false)
    }

    /// Single-borrow bulk arena free for already-detached GC-dead subtree roots.
    pub fn free_detached_subtrees_bulk(&self, roots: &[NodeId]) -> bool {
        self.free_detached_subtrees_bulk_stats(roots).0
    }

    /// Truncate trailing freed (`None`) slots from `nodes`, `dirty_bits`,
    /// `attr_revs`, and `free_list` while keeping `generations` intact so
    /// regrown slots always inherit their bumped monotonic generation counter
    /// (preserving 100% generational ABA safety).
    pub(crate) fn compact_trailing_none_slots(inner: &mut DomTreeInner, shrink_cap: bool) {
        let mut new_len = inner.nodes.len();
        while new_len > 1 && inner.nodes[new_len - 1].is_none() {
            new_len -= 1;
        }
        if new_len < inner.nodes.len() {
            inner.nodes.truncate(new_len);
            if inner.dirty_bits.len() > new_len {
                inner.dirty_bits.truncate(new_len);
            }
            if inner.attr_revs.len() > new_len {
                inner.attr_revs.truncate(new_len);
            }
            inner.free_list.truncate_from(new_len);
            if inner.fast_aux.node_realm_overrides.len() > new_len {
                inner.fast_aux.node_realm_overrides.truncate(new_len);
            }
        }
        if shrink_cap && inner.nodes.capacity() > new_len.saturating_mul(2).max(256) {
            let cap = new_len.max(64);
            inner.nodes.shrink_to(cap);
            inner.dirty_bits.shrink_to(cap);
            inner.attr_revs.shrink_to(cap);
        }
        if shrink_cap {
            if inner.fast_aux.node_realm_override_count == 0 {
                inner.fast_aux.node_realm_overrides.clear();
                inner.fast_aux.node_realm_overrides.shrink_to_fit();
            }
            inner.fast_aux.within_slot_gens.clear();
            inner.fast_aux.within_slot_gens.shrink_to_fit();
            inner.fast_aux.within_bits.clear();
            inner.fast_aux.within_bits.shrink_to_fit();
            inner.fast_aux.scratch_old_children.clear();
            inner.fast_aux.scratch_old_children.shrink_to_fit();
            inner
                .fast_aux
                .parent_root_cache
                .buf_pool
                .get_mut()
                .clear_and_shrink();
        }
    }
}

/// Compact inline storage for constructed `CSSStyleSheet` IDs adopted by a
/// `ShadowRoot` or `Document` root (zero heap allocation for 0–2 sheets).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AdoptedSheetIds {
    #[default]
    Empty,
    One(u32),
    Two([u32; 2]),
    Many(Box<[u32]>),
}

impl AdoptedSheetIds {
    #[inline]
    pub fn from_slice(ids: &[u32]) -> Self {
        match ids {
            [] => Self::Empty,
            [a] => Self::One(*a),
            [a, b] => Self::Two([*a, *b]),
            many => Self::Many(many.into()),
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u32] {
        match self {
            Self::Empty => &[],
            Self::One(a) => std::slice::from_ref(a),
            Self::Two(pair) => pair.as_slice(),
            Self::Many(b) => b,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    #[inline]
    pub fn contains(&self, id: u32) -> bool {
        self.as_slice().contains(&id)
    }
}

impl DomTree {
    /// Bind constructed stylesheet IDs to `sr_id` (`ShadowRoot`), marking only
    /// `sr_id` and its `host_id` dirty and bumping strictly the owning
    /// document's epoch (never main-doc epochs for iframe/detached shadow roots).
    /// Returns `(changed, host_is_connected_to_main_doc)`.
    pub fn set_shadow_adopted_sheets(&self, sr_id: NodeId, sheet_ids: &[u32]) -> (bool, bool) {
        let mut inner = self.inner.borrow_mut();
        let Some(host_id) = inner.shadow_roots.get(&sr_id).map(|sr| sr.host) else {
            return (false, false);
        };
        let connected = Self::is_connected_inner(&inner, host_id);
        let unchanged = inner
            .shadow_adopted_sheets
            .get(&sr_id)
            .map_or(sheet_ids.is_empty(), |cur| cur.as_slice() == sheet_ids);
        if unchanged {
            return (false, connected);
        }
        if sheet_ids.is_empty() {
            inner.shadow_adopted_sheets.remove(&sr_id);
        } else {
            inner
                .shadow_adopted_sheets
                .insert(sr_id, AdoptedSheetIds::from_slice(sheet_ids));
        }
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            sr_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
        );
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            host_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        inner.fast_aux.shadow_adopted_epoch_gen =
            inner.fast_aux.shadow_adopted_epoch_gen.wrapping_add(1);
        if connected {
            inner.bump_main_layout_epoch();
            inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        }
        (true, connected)
    }

    /// Monotonic generation bumped whenever any `ShadowRoot`'s adopted sheets change.
    #[inline]
    pub fn shadow_adopted_epoch(&self) -> u64 {
        self.inner.borrow().fast_aux.shadow_adopted_epoch_gen
    }

    /// Return the constructed stylesheet IDs bound to `sr_id`.
    #[inline]
    pub fn shadow_adopted_sheet_ids(&self, sr_id: NodeId) -> AdoptedSheetIds {
        let inner = self.inner.borrow();
        inner
            .shadow_adopted_sheets
            .get(&sr_id)
            .cloned()
            .unwrap_or_default()
    }

    /// True iff at least one `ShadowRoot` has adopted constructed stylesheets.
    #[inline]
    pub fn has_any_shadow_adopted_sheets(&self) -> bool {
        !self.inner.borrow().shadow_adopted_sheets.is_empty()
    }

    /// Number of `ShadowRoot`s currently holding non-empty `adoptedStyleSheets`.
    #[inline]
    pub fn shadow_adopted_count(&self) -> usize {
        self.inner.borrow().shadow_adopted_sheets.len()
    }

    /// Mark every live `ShadowRoot` (and its host) adopting `sheet_id` dirty
    /// after that constructed stylesheet's content or `disabled` state mutated.
    /// Returns `(any_main_doc_connected, any_detached_or_iframe)`.
    pub fn mark_shadow_adopted_sheet_mutated(&self, sheet_id: u32) -> (bool, bool) {
        let mut inner = self.inner.borrow_mut();
        if inner.shadow_adopted_sheets.is_empty() {
            return (false, false);
        }
        let mut affected: Vec<(NodeId, NodeId)> = Vec::new();
        let mut stale: Vec<NodeId> = Vec::new();
        for (&sr_id, ids) in &inner.shadow_adopted_sheets {
            let Some(sr) = inner.shadow_roots.get(&sr_id) else {
                stale.push(sr_id);
                continue;
            };
            if ids.contains(sheet_id) {
                affected.push((sr_id, sr.host));
            }
        }
        for sr_id in stale {
            inner.shadow_adopted_sheets.remove(&sr_id);
        }
        if affected.is_empty() {
            return (false, false);
        }
        let mut any_connected = false;
        let mut any_detached = false;
        for (sr_id, host_id) in affected {
            let conn = Self::is_connected_inner(&inner, host_id);
            any_connected |= conn;
            any_detached |= !conn;
            super::dirty_bits::mark_dirty_inner(
                &mut inner,
                sr_id,
                super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
            );
            super::dirty_bits::mark_dirty_inner(
                &mut inner,
                host_id,
                super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
            );
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        if any_connected {
            inner.bump_main_layout_epoch();
            inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
        }
        if any_detached {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        }
        (any_connected, any_detached)
    }

    /// Bind constructed stylesheet IDs to a document root (`self.document()`
    /// for the main document, or an iframe subdoc root `NodeId`).
    pub fn set_doc_adopted_sheets(&self, doc_root: NodeId, sheet_ids: &[u32]) -> bool {
        let mut inner = self.inner.borrow_mut();
        let unchanged = inner
            .doc_adopted_sheets
            .get(&doc_root)
            .map_or(sheet_ids.is_empty(), |cur| cur.as_slice() == sheet_ids);
        if unchanged {
            return false;
        }
        if sheet_ids.is_empty() {
            inner.doc_adopted_sheets.remove(&doc_root);
        } else {
            inner
                .doc_adopted_sheets
                .insert(doc_root, AdoptedSheetIds::from_slice(sheet_ids));
        }
        if doc_root == inner.document {
            inner.bump_main_layout_epoch();
            inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        true
    }

    /// Return the constructed stylesheet IDs bound to `doc_root`.
    #[inline]
    pub fn doc_adopted_sheet_ids(&self, doc_root: NodeId) -> AdoptedSheetIds {
        let inner = self.inner.borrow();
        inner
            .doc_adopted_sheets
            .get(&doc_root)
            .cloned()
            .unwrap_or_default()
    }

    /// True iff `doc_root` currently has at least one adopted constructed sheet.
    #[inline]
    pub fn has_doc_adopted_sheets(&self, doc_root: NodeId) -> bool {
        self.inner
            .borrow()
            .doc_adopted_sheets
            .contains_key(&doc_root)
    }

    /// Return every live document root (`document` or `subdoc_roots`) currently
    /// adopting `sheet_id`, lazily pruning dead subdoc entries.
    pub fn doc_roots_with_adopted_sheet(&self, sheet_id: u32) -> Vec<NodeId> {
        let mut inner = self.inner.borrow_mut();
        if inner.doc_adopted_sheets.is_empty() {
            return Vec::new();
        }
        let doc = inner.document;
        let mut out = Vec::new();
        let mut stale = Vec::new();
        for (&root_id, ids) in &inner.doc_adopted_sheets {
            if root_id != doc && !inner.subdoc_roots.contains(&root_id) {
                stale.push(root_id);
                continue;
            }
            if ids.contains(sheet_id) {
                out.push(root_id);
            }
        }
        for root_id in stale {
            inner.doc_adopted_sheets.remove(&root_id);
        }
        out
    }

    /// Collect the set of all constructed `sheet_id`s currently referenced by
    /// any live `ShadowRoot` or document root (used to bound `ConstructedSheetStore`).
    pub fn collect_referenced_constructed_sheets(&self) -> rustc_hash::FxHashSet<u32> {
        let inner = self.inner.borrow();
        let mut out = rustc_hash::FxHashSet::default();
        for ids in inner.shadow_adopted_sheets.values() {
            for &id in ids.as_slice() {
                out.insert(id);
            }
        }
        for ids in inner.doc_adopted_sheets.values() {
            for &id in ids.as_slice() {
                out.insert(id);
            }
        }
        out
    }

    /// Single-borrow composed-tree walk under `root_anchor` returning, for each
    /// reachable `ShadowRoot` in document order, `(sr_id, inline_style_nids,
    /// adopted_sheet_ids)`. Skips shadow-free light subtrees in O(1) via
    /// `ShadowAncestorsCache`.
    pub fn collect_shadow_root_sheets(
        &self,
        root_anchor: NodeId,
    ) -> Vec<(NodeId, Vec<NodeId>, AdoptedSheetIds)> {
        let inner = self.inner.borrow();
        if inner.shadow_roots.is_empty()
            || !super::shadow::sac_subtree_has_shadow_roots(&inner, root_anchor)
        {
            return Vec::new();
        }
        const MAX_DEPTH: usize = 256;
        let max_nodes = inner.nodes.len().saturating_add(16);
        let mut out: Vec<(NodeId, Vec<NodeId>, AdoptedSheetIds)> = Vec::new();
        // Stack entries: `(node_id, depth, inside_shadow_root_scan)`
        // We recurse cleanly via an explicit stack keeping exact document order.
        fn walk_host_tree(
            inner: &DomTreeInner,
            id: NodeId,
            out: &mut Vec<(NodeId, Vec<NodeId>, AdoptedSheetIds)>,
            depth: usize,
            max_nodes: usize,
        ) {
            if depth >= MAX_DEPTH {
                return;
            }
            if let Some(&sr) = inner.shadow_roots_by_host.get(&id) {
                let mut styles: Vec<NodeId> = Vec::new();
                let mut nested_hosts: Vec<NodeId> = Vec::new();
                let mut sr_stack: Vec<NodeId> = Vec::new();
                if let Some(sr_node) = inner.nodes.get(sr.index()).and_then(Option::as_ref) {
                    let mut c = sr_node.last_child;
                    let mut sibs = 0usize;
                    while let Some(cid) = c {
                        sibs += 1;
                        if sibs > max_nodes {
                            break;
                        }
                        sr_stack.push(cid);
                        c = inner
                            .nodes
                            .get(cid.index())
                            .and_then(Option::as_ref)
                            .and_then(|n| n.prev_sibling);
                    }
                }
                let mut steps = 0usize;
                while let Some(desc) = sr_stack.pop() {
                    steps += 1;
                    if steps > max_nodes {
                        break;
                    }
                    let Some(dn) = inner.nodes.get(desc.index()).and_then(Option::as_ref) else {
                        continue;
                    };
                    if let Some(el) = dn.as_element()
                        && el.local.as_str() == "style"
                    {
                        styles.push(desc);
                    }
                    if inner.shadow_roots_by_host.contains_key(&desc) {
                        nested_hosts.push(desc);
                    }
                    let mut kc = dn.last_child;
                    let mut ksibs = 0usize;
                    while let Some(kcid) = kc {
                        ksibs += 1;
                        if ksibs > max_nodes {
                            break;
                        }
                        sr_stack.push(kcid);
                        kc = inner
                            .nodes
                            .get(kcid.index())
                            .and_then(Option::as_ref)
                            .and_then(|n| n.prev_sibling);
                    }
                }
                let adopted = inner
                    .shadow_adopted_sheets
                    .get(&sr)
                    .cloned()
                    .unwrap_or_default();
                if !styles.is_empty() || !adopted.is_empty() {
                    out.push((sr, styles, adopted));
                }
                for nh in nested_hosts {
                    walk_host_tree(inner, nh, out, depth + 1, max_nodes);
                }
            }
            let Some(node) = inner.nodes.get(id.index()).and_then(Option::as_ref) else {
                return;
            };
            let mut child = node.first_child;
            let mut steps = 0usize;
            while let Some(cid) = child {
                steps += 1;
                if steps > max_nodes {
                    break;
                }
                if super::shadow::sac_subtree_has_shadow_roots(inner, cid) {
                    walk_host_tree(inner, cid, out, depth + 1, max_nodes);
                }
                child = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.next_sibling);
            }
        }
        walk_host_tree(&inner, root_anchor, &mut out, 0, max_nodes);
        out
    }
}

#[cfg(test)]
mod adopted_sheets_tree_tests {
    use crate::{ShadowRootMode, parse_html};
    use diting_html5ever::LocalName;

    #[test]
    fn shadow_adopted_sheets_isolate_epochs_and_auto_prune_on_remove_and_bulk_free() {
        let tree = parse_html("<html><body><div id='main-host'></div></body></html>");
        let main_host = tree.get_element_by_id("main-host").unwrap();
        let main_sr = tree
            .attach_shadow_root(main_host, ShadowRootMode::Open)
            .unwrap();

        // Build an orphan iframe subdocument with 100 shadow hosts sharing sheet_id=7.
        let iframe_root = tree.new_plain_html_element(LocalName::from("html"), false);
        tree.set_subdoc_root(iframe_root, true);
        let iframe_body = tree.new_plain_html_element(LocalName::from("body"), false);
        tree.append_child(iframe_root, iframe_body);

        let main_ep0 = tree.main_doc_layout_epoch();
        let main_ss0 = tree.stylesheet_epoch();

        let mut iframe_hosts = Vec::new();
        for _ in 0..100 {
            let h = tree.new_plain_html_element(LocalName::from("todo-item"), false);
            let sr = tree.attach_shadow_root(h, ShadowRootMode::Open).unwrap();
            tree.append_child(iframe_body, h);
            let within_ss_before = tree.within_stylesheet_epoch();
            let (changed, conn) = tree.set_shadow_adopted_sheets(sr, &[7]);
            assert!(changed);
            assert!(!conn);
            assert_eq!(tree.within_stylesheet_epoch(), within_ss_before);
            iframe_hosts.push(h);
        }
        // Iframe shadow adoption MUST NOT bump main_doc_layout_epoch or main stylesheet_epoch!
        assert_eq!(tree.main_doc_layout_epoch(), main_ep0);
        assert_eq!(tree.stylesheet_epoch(), main_ss0);
        assert_eq!(tree.shadow_adopted_count(), 100);

        // Main-doc shadow adoption DOES bump main epochs and marks host + sr dirty.
        let (changed, conn) = tree.set_shadow_adopted_sheets(main_sr, &[7, 9]);
        assert!(changed);
        assert!(conn);
        assert!(tree.main_doc_layout_epoch() > main_ep0);
        assert!(tree.stylesheet_epoch() > main_ss0);
        assert_eq!(tree.shadow_adopted_sheet_ids(main_sr).as_slice(), &[7, 9]);
        assert_eq!(tree.shadow_adopted_count(), 101);

        // Removing via `remove()` auto-prunes main_sr.
        tree.remove(main_host);
        assert_eq!(tree.shadow_adopted_count(), 100);
        assert!(tree.shadow_adopted_sheet_ids(main_sr).is_empty());

        // Document adopted sheets + iframe teardown via bulk_free auto-prunes everything!
        assert!(tree.set_doc_adopted_sheets(iframe_root, &[11]));
        assert_eq!(tree.doc_roots_with_adopted_sheet(11), vec![iframe_root]);
        assert!(tree.free_detached_subtrees_bulk(&[iframe_root]));
        assert_eq!(tree.shadow_adopted_count(), 0);
        assert!(tree.doc_roots_with_adopted_sheet(11).is_empty());
        assert!(tree.collect_referenced_constructed_sheets().is_empty());
    }
}
