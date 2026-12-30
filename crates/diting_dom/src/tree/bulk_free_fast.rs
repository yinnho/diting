//! Branch-minimal fast path for [`super::DomTree::free_detached_subtrees_bulk_stats`]
//! when no shadow roots, template hosts, sparse realm overrides, side tables,
//! or `within_match_cache` per-node checks are active (the 99% common case for
//! `innerHTML` replacement and detached GC reclamation).

use super::{
    BulkFreeState, DomFastAux, DomTreeInner, IdIndexFilter, NodeData, NodeId, free_slot_in_place,
    free_taken_node_cold_id, free_taken_node_cold_purge, free_taken_node_cold_state,
    free_taken_node_cold_subdoc, free_taken_node_cold_within_roots,
};

impl DomFastAux {
    #[inline]
    pub(in super::super) fn reserve_root_realms(&mut self, extra: usize) {
        self.root_default_realms.reserve(extra);
    }

    #[inline]
    pub(in super::super) fn set_root_realm_no_ref(&mut self, root: NodeId, rid: u32) -> bool {
        let prev = self.root_default_realms.insert(root, rid);
        if prev == Some(rid) {
            return false;
        }
        if let Some(old) = prev {
            self.dec_realm_ref_by(old, 1);
        }
        true
    }

    #[inline]
    pub(in super::super) fn finish_root_realm_adds(&mut self, rid: u32, added: u32) {
        if added == 0 {
            return;
        }
        self.inc_realm_ref_by(rid, added);
        self.refresh_single_root();
        self.realm_gen = self.realm_gen.wrapping_add(1);
    }

    #[inline]
    pub(super) fn remove_root_realm_no_ref(&mut self, root: NodeId) -> u32 {
        if self.root_default_realms.is_empty() {
            return 0;
        }
        self.root_default_realms.remove(&root).unwrap_or(0)
    }

    #[inline]
    pub(super) fn finish_root_realm_removals(&mut self) {
        self.refresh_single_root();
        self.realm_gen = self.realm_gen.wrapping_add(1);
    }
}

#[cold]
#[inline(never)]
fn free_slot_plain_special_cold(inner: &mut DomTreeInner, st: &mut BulkFreeState, id: NodeId) {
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
    } else {
        false
    };
    if st.within_id_root == Some(id)
        || st.within_match_root == Some(id)
        || (is_subdoc && st.within_match_root.is_some())
    {
        free_taken_node_cold_within_roots(inner, st, id, is_subdoc);
    }
    if st.has_match_cache && (is_subdoc || is_state) {
        free_taken_node_cold_purge(inner, st, id, is_state);
    }
    if st.open_picker == Some(id) {
        inner.open_picker = None;
        st.open_picker = None;
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn free_slot_plain_inline(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id_filter: &mut IdIndexFilter,
    id: NodeId,
    idx: usize,
    special_min: usize,
    special_max: usize,
    special_mask: u64,
    dirty_len: usize,
    rev_len: usize,
) -> (Option<NodeId>, Option<NodeId>) {
    let (first_child, next_sibling, check_id) = {
        let Some(node) = inner.nodes[idx].as_ref() else {
            return (None, None);
        };
        let check_id = if let NodeData::Element { name, attrs, .. } = &node.data {
            if !st.freed_canvas && name.local == diting_html5ever::local_name!("canvas") {
                st.freed_canvas = true;
            }
            !attrs.is_empty() && id_filter.may_contain(id)
        } else {
            false
        };
        (node.first_child, node.next_sibling, check_id)
    };
    if check_id {
        free_taken_node_cold_id(inner, st, id, idx);
        *id_filter = st.id_filter;
    }
    // Drop `Node` directly in place (avoids copying ~160 bytes onto the stack).
    inner.nodes[idx] = None;
    if idx < dirty_len {
        inner.dirty_bits[idx] = 0;
    }
    if idx >= special_min && idx <= special_max && ((special_mask >> (idx & 63)) & 1) != 0 {
        free_slot_plain_special_cold(inner, st, id);
    }
    inner.free_list.push(idx as u32);
    let g = &mut inner.generations[idx];
    *g = g.wrapping_add(1) & crate::tree::GEN_MASK_U8;
    if idx < rev_len {
        inner.attr_revs[idx] = inner.attr_revs[idx].wrapping_add(1);
    }
    st.freed_count += 1;
    (first_child, next_sibling)
}

#[inline]
pub(super) fn free_detached_subtrees_plain_fast(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    doc: NodeId,
    slot_cap: usize,
    has_root_realms: bool,
) {
    if !st.id_filter_built {
        st.id_filter = IdIndexFilter::build_id_index(inner, roots);
        st.id_filter_built = true;
    }
    let mut id_filter = st.id_filter;
    let dirty_len = st.dirty_len;
    let rev_len = st.rev_len;

    // Collapse all <= 8 rare Option<NodeId> checks (focus/hover/active/picker/
    // subdoc_single/within roots) into a single slot range + 64-bit mask check.
    let mut special_min = usize::MAX;
    let mut special_max = 0usize;
    let mut special_mask = 0u64;
    for nid in [
        st.focused_node,
        st.hovered_node,
        st.active_node,
        st.active_control,
        st.open_picker,
        st.subdoc_single,
        st.within_id_root,
        st.within_match_root,
    ]
    .into_iter()
    .flatten()
    {
        let s = nid.index();
        special_min = special_min.min(s);
        special_max = special_max.max(s);
        special_mask |= 1u64 << (s & 63);
    }

    let mut stack_buf = [NodeId::new(0); 32];
    let mut sp = 0usize;
    let mut stack_overflow: Vec<NodeId> = Vec::new();
    let mut run_rid = 0u32;
    let mut run_cnt = 0u32;
    let mut removed_any_realm = false;

    for &root in roots {
        if root == doc {
            continue;
        }
        let r_idx = root.index();
        if r_idx >= slot_cap || inner.generations[r_idx] != root.generation() {
            continue;
        }
        if inner.nodes[r_idx]
            .as_ref()
            .is_none_or(|n| n.parent.is_some())
        {
            continue;
        }
        if has_root_realms {
            let old_rid = inner.fast_aux.remove_root_realm_no_ref(root);
            if old_rid != 0 {
                removed_any_realm = true;
                if old_rid == run_rid {
                    run_cnt = run_cnt.saturating_add(1);
                } else {
                    if run_cnt > 0 {
                        inner.fast_aux.dec_realm_ref_by(run_rid, run_cnt);
                    }
                    run_rid = old_rid;
                    run_cnt = 1;
                }
            }
        }
        let (first_child, _) = free_slot_plain_inline(
            inner,
            st,
            &mut id_filter,
            root,
            r_idx,
            special_min,
            special_max,
            special_mask,
            dirty_len,
            rev_len,
        );
        let Some(mut cur) = first_child else {
            continue;
        };
        loop {
            let c_idx = cur.index();
            if c_idx < slot_cap
                && inner.generations[c_idx] == cur.generation()
                && inner.nodes[c_idx].is_some()
            {
                let (first_ch, next_sib) = free_slot_plain_inline(
                    inner,
                    st,
                    &mut id_filter,
                    cur,
                    c_idx,
                    special_min,
                    special_max,
                    special_mask,
                    dirty_len,
                    rev_len,
                );
                if let Some(ch) = first_ch {
                    if let Some(ns) = next_sib {
                        if sp < stack_buf.len() {
                            stack_buf[sp] = ns;
                            sp += 1;
                        } else {
                            stack_overflow.push(ns);
                        }
                    }
                    cur = ch;
                    continue;
                }
                if let Some(ns) = next_sib {
                    cur = ns;
                    continue;
                }
            }
            cur = if let Some(next) = stack_overflow.pop() {
                next
            } else if sp > 0 {
                sp -= 1;
                stack_buf[sp]
            } else {
                break;
            };
        }
    }

    if run_cnt > 0 {
        inner.fast_aux.dec_realm_ref_by(run_rid, run_cnt);
    }
    if removed_any_realm {
        inner.fast_aux.finish_root_realm_removals();
    }
}

pub(super) fn free_detached_subtrees_general(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    doc: NodeId,
    slot_cap: usize,
    has_root_realms: bool,
) {
    let mut stack: Vec<NodeId> = Vec::with_capacity(16);
    for &root in roots {
        if root == doc {
            continue;
        }
        let r_idx = root.index();
        if r_idx >= slot_cap || inner.generations[r_idx] != root.generation() {
            continue;
        }
        if inner.nodes[r_idx]
            .as_ref()
            .is_none_or(|n| n.parent.is_some())
        {
            continue;
        }
        if (st.has_shadow && inner.shadow_roots.contains_key(&root))
            || (st.has_tmpl && inner.template_hosts_by_contents.contains_key(&root))
        {
            continue;
        }
        if has_root_realms {
            inner.fast_aux.remove_root_realm(root);
        }
        let (first_child, _) = free_slot_in_place(inner, st, roots, root, r_idx, &mut stack);
        let mut cur = match first_child {
            Some(fc) => fc,
            None => match stack.pop() {
                Some(extra) => extra,
                None => continue,
            },
        };
        loop {
            let c_idx = cur.index();
            if c_idx < slot_cap
                && inner.generations[c_idx] == cur.generation()
                && inner.nodes[c_idx].is_some()
            {
                let (first_ch, next_sib) =
                    free_slot_in_place(inner, st, roots, cur, c_idx, &mut stack);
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
}
