//! Branch-minimal fast path for [`super::DomTree::free_detached_subtrees_bulk_stats`],
//! shared zero-false-negative slot Bloom filters, and stack-buffered general fallback.
//!
//! Folds small/medium rare tables (focus/hover/active/picker/within roots,
//! `subdoc_roots`, `shadow_roots`, `shadow_roots_by_host`,
//! `template_hosts_by_contents`, `node_realm_overrides`, and non-manual-slot
//! side tables) into a single slot-range + bitmask/exact-bitset check so
//! multi-suite detached subtrees stay on the inline fast path even after
//! earlier suites populate shadow roots, templates, or side tables.

use super::{
    BulkFreeState, DomFastAux, DomReadView, DomTreeInner, FreedNodeKind, NodeData, NodeId,
    WITHIN_GEN_MULTI, free_slot_in_place, free_taken_node_cold_id, free_taken_node_cold_purge,
    free_taken_node_cold_side_tables, free_taken_node_cold_state, free_taken_node_cold_subdoc,
    free_taken_node_cold_within_roots,
};

#[derive(Clone, Copy)]
pub(super) enum IdIndexFilter {
    /// Target table is empty — zero checks needed.
    Empty,
    /// Exactly 1 entry — single `NodeId` compare.
    Single(NodeId),
    /// Fast slot-range + 256-bit Bloom filter (zero false negatives).
    Bloom {
        min_slot: u32,
        max_slot: u32,
        bits: [u64; 4],
    },
    /// Fallback when the table is large relative to a tiny `roots` slice.
    ScanAttrs,
}

impl IdIndexFilter {
    #[inline]
    pub(super) fn bloom_insert(
        min_slot: &mut u32,
        max_slot: &mut u32,
        bits: &mut [u64; 4],
        nid: NodeId,
    ) {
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

    fn build_from_iter<'a>(
        len: usize,
        iter: impl Iterator<Item = &'a NodeId>,
        worth_bloom: bool,
    ) -> Self {
        if len == 0 {
            return Self::Empty;
        }
        let mut it = iter;
        if len == 1 {
            return it.next().copied().map_or(Self::Empty, Self::Single);
        }
        if !worth_bloom {
            return Self::ScanAttrs;
        }
        let mut min_slot = u32::MAX;
        let mut max_slot = 0u32;
        let mut bits = [0u64; 4];
        for &nid in it {
            Self::bloom_insert(&mut min_slot, &mut max_slot, &mut bits, nid);
        }
        Self::Bloom {
            min_slot,
            max_slot,
            bits,
        }
    }

    pub(super) fn build_id_index(inner: &DomTreeInner, roots: &[NodeId]) -> Self {
        let len = inner.id_index.len();
        let worth = if len <= 128 {
            roots.len() >= 2
                || roots.first().is_some_and(|r| {
                    inner
                        .nodes
                        .get(r.index())
                        .and_then(Option::as_ref)
                        .is_some_and(|n| n.first_child.is_some())
                })
        } else {
            len <= 1024 && roots.len() >= 16
        };
        Self::build_from_iter(len, inner.id_index.values(), worth)
    }

    pub(super) fn build_shadow_hosts(inner: &DomTreeInner) -> Self {
        let len = inner.shadow_roots_by_host.len();
        Self::build_from_iter(len, inner.shadow_roots_by_host.keys(), len <= 512)
    }

    pub(super) fn build_from_side_tables(
        inner: &DomTreeInner,
        side_mask: u16,
        roots: &[NodeId],
    ) -> Self {
        if side_mask == 0 {
            return Self::Empty;
        }
        if (side_mask & (1 << 13)) != 0 {
            return Self::ScanAttrs;
        }
        let total = side_table_entry_count(inner, side_mask);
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
            total <= 1024 && roots.len() >= 16
        };
        if !worth_bloom {
            return Self::ScanAttrs;
        }
        let mut min_slot = u32::MAX;
        let mut max_slot = 0u32;
        let mut bits = [0u64; 4];
        let mut single: Option<NodeId> = None;
        for_each_side_table_node(inner, side_mask, |nid| {
            if total == 1 {
                single = Some(nid);
            } else {
                Self::bloom_insert(&mut min_slot, &mut max_slot, &mut bits, nid);
            }
        });
        if let Some(nid) = single {
            return Self::Single(nid);
        }
        Self::Bloom {
            min_slot,
            max_slot,
            bits,
        }
    }

    #[inline(always)]
    pub(super) fn may_contain(self, id: NodeId) -> bool {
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

impl DomReadView<'_> {
    /// Fast slot-range + 256-bit Bloom summary of `shadow_roots_by_host`
    /// (zero false negatives) so external subtree walks reject non-shadow
    /// elements in O(1) without hashing `shadow_roots_by_host`.
    ///
    /// Returns `Some((min_slot, max_slot, bits))` when `1 <= len <= 512` and
    /// `len <= 64 || worth_bloom`; returns `None` otherwise.
    #[inline]
    pub fn shadow_host_bloom(&self, worth_bloom: bool) -> Option<(u32, u32, [u64; 4])> {
        let len = self.0.shadow_roots_by_host.len();
        if len == 0 || len > 512 || (len > 64 && !worth_bloom) {
            return None;
        }
        let mut min_slot = u32::MAX;
        let mut max_slot = 0u32;
        let mut bits = [0u64; 4];
        for &nid in self.0.shadow_roots_by_host.keys() {
            IdIndexFilter::bloom_insert(&mut min_slot, &mut max_slot, &mut bits, nid);
        }
        Some((min_slot, max_slot, bits))
    }
}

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

#[inline]
fn side_table_entry_count(inner: &DomTreeInner, sm: u16) -> usize {
    let mut total = 0usize;
    if (sm & (1 << 0)) != 0 {
        total += inner.scroll_offsets.len();
    }
    if (sm & (1 << 1)) != 0 {
        total += inner.node_to_backend.len();
    }
    if (sm & (1 << 2)) != 0 {
        total += inner.open_popovers.len();
    }
    if (sm & (1 << 3)) != 0 {
        total += inner.cdata_nodes.len();
    }
    if (sm & (1 << 4)) != 0 {
        total += inner.tool_forms.len();
    }
    if (sm & (1 << 5)) != 0 {
        total += inner.tool_submits.len();
    }
    if (sm & (1 << 6)) != 0 {
        total += inner.defined_custom_elements.len();
    }
    if (sm & (1 << 7)) != 0 {
        total += inner.custom_states.len();
    }
    if (sm & (1 << 8)) != 0 {
        total += inner.form_associated_elements.len();
    }
    if (sm & (1 << 9)) != 0 {
        total += inner.hidden_nonces.len();
    }
    if (sm & (1 << 10)) != 0 {
        total += inner.parser_form_owners.len() + inner.parser_form_by_form.len();
    }
    if (sm & (1 << 11)) != 0 {
        total += inner.custom_invalid_elements.len();
    }
    if (sm & (1 << 12)) != 0 {
        total += inner.shadow_root_flags.len();
    }
    if (sm & (1 << 14)) != 0 {
        total += inner.named_doc_item_nodes.len();
    }
    total
}

#[inline]
fn for_each_side_table_node(inner: &DomTreeInner, sm: u16, mut f: impl FnMut(NodeId)) {
    if (sm & (1 << 0)) != 0 {
        for &id in inner.scroll_offsets.keys() {
            f(id);
        }
    }
    if (sm & (1 << 1)) != 0 {
        for &id in inner.node_to_backend.keys() {
            f(id);
        }
    }
    if (sm & (1 << 2)) != 0 {
        for &id in &inner.open_popovers {
            f(id);
        }
    }
    if (sm & (1 << 3)) != 0 {
        for &id in &inner.cdata_nodes {
            f(id);
        }
    }
    if (sm & (1 << 4)) != 0 {
        for &id in &inner.tool_forms {
            f(id);
        }
    }
    if (sm & (1 << 5)) != 0 {
        for &id in &inner.tool_submits {
            f(id);
        }
    }
    if (sm & (1 << 6)) != 0 {
        for &id in &inner.defined_custom_elements {
            f(id);
        }
    }
    if (sm & (1 << 7)) != 0 {
        for &id in inner.custom_states.keys() {
            f(id);
        }
    }
    if (sm & (1 << 8)) != 0 {
        for &id in &inner.form_associated_elements {
            f(id);
        }
    }
    if (sm & (1 << 9)) != 0 {
        for &id in inner.hidden_nonces.keys() {
            f(id);
        }
    }
    if (sm & (1 << 10)) != 0 {
        for &id in inner.parser_form_owners.keys() {
            f(id);
        }
        for &id in inner.parser_form_by_form.keys() {
            f(id);
        }
    }
    if (sm & (1 << 11)) != 0 {
        for &id in &inner.custom_invalid_elements {
            f(id);
        }
    }
    if (sm & (1 << 12)) != 0 {
        for &id in inner.shadow_root_flags.keys() {
            f(id);
        }
    }
    if (sm & (1 << 14)) != 0 {
        for &id in &inner.named_doc_item_nodes {
            f(id);
        }
    }
}

#[inline]
fn special_entry_count(inner: &DomTreeInner, st: &BulkFreeState) -> usize {
    let mut n = usize::from(st.focused_node.is_some())
        + usize::from(st.hovered_node.is_some())
        + usize::from(st.active_node.is_some())
        + usize::from(st.active_control.is_some())
        + usize::from(st.open_picker.is_some())
        + usize::from(st.within_id_root.is_some())
        + usize::from(st.within_match_root.is_some())
        + inner.subdoc_roots.len();
    if st.has_shadow {
        n += inner.shadow_roots.len() + inner.shadow_roots_by_host.len();
    }
    if st.has_tmpl {
        n += inner.template_hosts_by_contents.len();
    }
    if st.has_realm_overrides {
        n += inner.fast_aux.node_realm_overrides.len();
    }
    if st.side_mask != 0 {
        n += side_table_entry_count(inner, st.side_mask);
    }
    n
}

#[inline]
fn for_each_special_node(inner: &DomTreeInner, st: &BulkFreeState, mut f: impl FnMut(NodeId)) {
    for nid in [
        st.focused_node,
        st.hovered_node,
        st.active_node,
        st.active_control,
        st.open_picker,
        st.within_id_root,
        st.within_match_root,
    ]
    .into_iter()
    .flatten()
    {
        f(nid);
    }
    if st.has_subdoc {
        for &id in &inner.subdoc_roots {
            f(id);
        }
    }
    if st.has_shadow {
        for &id in inner.shadow_roots.keys() {
            f(id);
        }
        for &id in inner.shadow_roots_by_host.keys() {
            f(id);
        }
    }
    if st.has_tmpl {
        for &id in inner.template_hosts_by_contents.keys() {
            f(id);
        }
    }
    if st.has_realm_overrides {
        for &id in inner.fast_aux.node_realm_overrides.keys() {
            f(id);
        }
    }
    if st.side_mask != 0 {
        for_each_side_table_node(inner, st.side_mask, f);
    }
}

#[inline(always)]
fn is_special_slot(
    idx: usize,
    special_min: usize,
    special_max: usize,
    special_mask: u64,
    special_bits: &[u64],
) -> bool {
    if idx < special_min || idx > special_max {
        return false;
    }
    if special_bits.is_empty() {
        ((special_mask >> (idx & 63)) & 1) != 0
    } else {
        let rel = idx - special_min;
        ((special_bits[rel >> 6] >> (rel & 63)) & 1) != 0
    }
}

#[inline(always)]
fn push_dfs_node(
    nid: NodeId,
    stack_buf: &mut [NodeId; 32],
    sp: &mut usize,
    stack_overflow: &mut Vec<NodeId>,
) {
    if *sp < stack_buf.len() {
        stack_buf[*sp] = nid;
        *sp += 1;
    } else {
        stack_overflow.push(nid);
    }
}

#[inline(always)]
fn pop_dfs_node(
    stack_buf: &[NodeId; 32],
    sp: &mut usize,
    stack_overflow: &mut Vec<NodeId>,
) -> Option<NodeId> {
    if let Some(next) = stack_overflow.pop() {
        Some(next)
    } else if *sp > 0 {
        *sp -= 1;
        Some(stack_buf[*sp])
    } else {
        None
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn free_slot_plain_special_cold(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    kind: FreedNodeKind,
    tc_opt: Option<NodeId>,
    stack_buf: &mut [NodeId; 32],
    sp: &mut usize,
    stack_overflow: &mut Vec<NodeId>,
) {
    if kind == FreedNodeKind::Element {
        if st.has_tmpl
            && let Some(tc) = tc_opt
            && inner.template_hosts_by_contents.get(&tc) == Some(&id)
        {
            inner.template_hosts_by_contents.remove(&tc);
            push_dfs_node(tc, stack_buf, sp, stack_overflow);
            if inner.template_hosts_by_contents.is_empty() {
                st.has_tmpl = false;
            }
        }
        if st.has_shadow
            && let Some(sr) = inner.shadow_roots_by_host.remove(&id)
        {
            inner.shadow_roots.remove(&sr);
            inner.shadow_root_flags.remove(&sr);
            super::super::shadow::invalidate_shadow_anc_all(inner);
            push_dfs_node(sr, stack_buf, sp, stack_overflow);
            if inner.shadow_roots.is_empty() && inner.shadow_roots_by_host.is_empty() {
                st.has_shadow = false;
                st.shadow_filter = IdIndexFilter::Empty;
            }
        }
    }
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
    if st.has_match_cache && (is_subdoc || is_state) {
        free_taken_node_cold_purge(inner, st, id, is_state);
    }
    if st.open_picker == Some(id) {
        inner.open_picker = None;
        st.open_picker = None;
    }
    if st.has_realm_overrides {
        inner.fast_aux.remove_node_override(id);
        if inner.fast_aux.node_realm_overrides.is_empty() {
            st.has_realm_overrides = false;
        }
    }
    if st.side_mask != 0 {
        free_taken_node_cold_side_tables(inner, st, id, kind);
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn free_slot_plain_inline<const CHECK_WITHIN: bool>(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id_filter: &mut IdIndexFilter,
    id: NodeId,
    idx: usize,
    special_min: usize,
    special_max: usize,
    special_mask: u64,
    special_bits: &[u64],
    within_min: usize,
    within_gens: &[u8],
    within_bits: &[u64],
    dirty_len: usize,
    rev_len: usize,
    min_free_word: &mut usize,
    stack_buf: &mut [NodeId; 32],
    sp: &mut usize,
    stack_overflow: &mut Vec<NodeId>,
) -> (Option<NodeId>, Option<NodeId>) {
    let (first_child, next_sibling, kind, check_id, tc_opt) = {
        let Some(node) = inner.nodes[idx].as_ref() else {
            return (None, None);
        };
        let (kind, check_id, tc_opt) = match &node.data {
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
                    !attrs.is_empty() && id_filter.may_contain(id),
                    *template_contents,
                )
            }
            NodeData::Text { .. } => (FreedNodeKind::Text, false, None),
            NodeData::DocumentFragment => (FreedNodeKind::DocFrag, false, None),
            _ => (FreedNodeKind::Other, false, None),
        };
        (node.first_child, node.next_sibling, kind, check_id, tc_opt)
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
    if CHECK_WITHIN && st.check_within_match_nodes {
        let rel = idx.wrapping_sub(within_min);
        let hit = if !within_gens.is_empty() {
            match within_gens.get(rel).copied() {
                Some(g) if g == id.generation() => true,
                Some(WITHIN_GEN_MULTI) => inner
                    .within_match_cache
                    .as_ref()
                    .is_some_and(|c| c.cached_nodes.contains(&id)),
                _ => false,
            }
        } else {
            let w = rel >> 6;
            w < within_bits.len()
                && ((within_bits[w] >> (rel & 63)) & 1) != 0
                && inner
                    .within_match_cache
                    .as_ref()
                    .is_some_and(|c| c.cached_nodes.contains(&id))
        };
        if hit {
            inner.within_match_dirty.note_purge(id);
            if inner.within_match_dirty.full {
                st.check_within_match_nodes = false;
            }
        }
    }
    if (st.has_tmpl && tc_opt.is_some())
        || is_special_slot(idx, special_min, special_max, special_mask, special_bits)
    {
        free_slot_plain_special_cold(inner, st, id, kind, tc_opt, stack_buf, sp, stack_overflow);
    }
    inner
        .free_list
        .push_reserved_unique(idx as u32, min_free_word);
    let g = &mut inner.generations[idx];
    *g = g.wrapping_add(1) & crate::tree::GEN_MASK_U8;
    if idx < rev_len {
        inner.attr_revs[idx] = inner.attr_revs[idx].wrapping_add(1);
    }
    st.freed_count += 1;
    (first_child, next_sibling)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn free_detached_subtrees_plain_loop<const CHECK_WITHIN: bool>(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    doc: NodeId,
    slot_cap: usize,
    has_root_realms: bool,
    special_min: usize,
    special_max: usize,
    special_mask: u64,
    special_bits: &[u64],
    within_min: usize,
    within_gens: &[u8],
    within_bits: &[u64],
) {
    let mut id_filter = st.id_filter;
    let dirty_len = st.dirty_len;
    let rev_len = st.rev_len;
    let start_freed = st.freed_count;
    let mut min_free_word = usize::MAX;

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
        if (st.has_shadow || st.has_tmpl)
            && is_special_slot(r_idx, special_min, special_max, special_mask, special_bits)
            && ((st.has_shadow && inner.shadow_roots.contains_key(&root))
                || (st.has_tmpl && inner.template_hosts_by_contents.contains_key(&root)))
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
        let (first_child, _) = free_slot_plain_inline::<CHECK_WITHIN>(
            inner,
            st,
            &mut id_filter,
            root,
            r_idx,
            special_min,
            special_max,
            special_mask,
            special_bits,
            within_min,
            within_gens,
            within_bits,
            dirty_len,
            rev_len,
            &mut min_free_word,
            &mut stack_buf,
            &mut sp,
            &mut stack_overflow,
        );
        let mut cur = match first_child {
            Some(fc) => fc,
            None => match pop_dfs_node(&stack_buf, &mut sp, &mut stack_overflow) {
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
                let (first_ch, next_sib) = free_slot_plain_inline::<CHECK_WITHIN>(
                    inner,
                    st,
                    &mut id_filter,
                    cur,
                    c_idx,
                    special_min,
                    special_max,
                    special_mask,
                    special_bits,
                    within_min,
                    within_gens,
                    within_bits,
                    dirty_len,
                    rev_len,
                    &mut min_free_word,
                    &mut stack_buf,
                    &mut sp,
                    &mut stack_overflow,
                );
                if let Some(ch) = first_ch {
                    if let Some(ns) = next_sib {
                        push_dfs_node(ns, &mut stack_buf, &mut sp, &mut stack_overflow);
                    }
                    cur = ch;
                    continue;
                }
                if let Some(ns) = next_sib {
                    cur = ns;
                    continue;
                }
            }
            let Some(next) = pop_dfs_node(&stack_buf, &mut sp, &mut stack_overflow) else {
                break;
            };
            cur = next;
        }
    }

    inner
        .free_list
        .finish_batch_push(st.freed_count - start_freed, min_free_word);
    if run_cnt > 0 {
        inner.fast_aux.dec_realm_ref_by(run_rid, run_cnt);
    }
    if removed_any_realm {
        inner.fast_aux.finish_root_realm_removals();
    }
}

#[inline]
pub(super) fn try_free_detached_subtrees_plain_fast(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    doc: NodeId,
    slot_cap: usize,
    has_root_realms: bool,
) -> bool {
    let special_total = special_entry_count(inner, st);
    if special_total > 32 {
        let non_trivial = roots.len() >= 4
            || roots.first().is_some_and(|r| {
                inner
                    .nodes
                    .get(r.index())
                    .and_then(Option::as_ref)
                    .is_some_and(|n| n.first_child.is_some())
            });
        if special_total > 4096 || !non_trivial {
            return false;
        }
    }

    // Collapse all rare tables into a slot range + register mask (<= 16 entries
    // or span < 64) or reusable exact slot bitset (0% false positives).
    let mut special_min = usize::MAX;
    let mut special_max = 0usize;
    let mut special_mask = 0u64;
    if special_total > 0 {
        for_each_special_node(inner, st, |nid| {
            let s = nid.index();
            special_min = special_min.min(s);
            special_max = special_max.max(s);
            special_mask |= 1u64 << (s & 63);
        });
    }
    let mut special_bits: Vec<u64> = Vec::new();
    let mut took_bits = false;
    if special_total > 16 && special_max.saturating_sub(special_min) >= 64 {
        let words = ((special_max - special_min) >> 6) + 1;
        if words > 4096 {
            return false;
        }
        special_bits = std::mem::take(&mut inner.fast_aux.special_bits);
        took_bits = true;
        special_bits.clear();
        special_bits.resize(words, 0);
        for_each_special_node(inner, st, |nid| {
            let rel = nid.index() - special_min;
            special_bits[rel >> 6] |= 1u64 << (rel & 63);
        });
    }

    if !st.id_filter_built {
        st.id_filter = IdIndexFilter::build_id_index(inner, roots);
        st.id_filter_built = true;
    }

    if st.check_within_match_nodes {
        let within_min = st.within_min_slot;
        let within_gens = std::mem::take(&mut inner.fast_aux.within_slot_gens);
        let within_bits = std::mem::take(&mut inner.fast_aux.within_bits);
        free_detached_subtrees_plain_loop::<true>(
            inner,
            st,
            roots,
            doc,
            slot_cap,
            has_root_realms,
            special_min,
            special_max,
            special_mask,
            &special_bits,
            within_min,
            &within_gens,
            &within_bits,
        );
        inner.fast_aux.within_slot_gens = within_gens;
        inner.fast_aux.within_bits = within_bits;
    } else {
        free_detached_subtrees_plain_loop::<false>(
            inner,
            st,
            roots,
            doc,
            slot_cap,
            has_root_realms,
            special_min,
            special_max,
            special_mask,
            &special_bits,
            0,
            &[],
            &[],
        );
    }

    if took_bits {
        inner.fast_aux.special_bits = special_bits;
    }
    true
}

pub(super) fn free_detached_subtrees_general(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    doc: NodeId,
    slot_cap: usize,
    has_root_realms: bool,
) {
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
        if (st.has_shadow && inner.shadow_roots.contains_key(&root))
            || (st.has_tmpl && inner.template_hosts_by_contents.contains_key(&root))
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
        let (first_child, _) =
            free_slot_in_place(inner, st, roots, root, r_idx, &mut stack_overflow);
        let mut cur = match first_child {
            Some(fc) => fc,
            None => match pop_dfs_node(&stack_buf, &mut sp, &mut stack_overflow) {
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
                    free_slot_in_place(inner, st, roots, cur, c_idx, &mut stack_overflow);
                if let Some(ch) = first_ch {
                    if let Some(ns) = next_sib {
                        push_dfs_node(ns, &mut stack_buf, &mut sp, &mut stack_overflow);
                    }
                    cur = ch;
                    continue;
                }
                if let Some(ns) = next_sib {
                    cur = ns;
                    continue;
                }
            }
            let Some(next) = pop_dfs_node(&stack_buf, &mut sp, &mut stack_overflow) else {
                break;
            };
            cur = next;
        }
    }

    if run_cnt > 0 {
        inner.fast_aux.dec_realm_ref_by(run_rid, run_cnt);
    }
    if removed_any_realm {
        inner.fast_aux.finish_root_realm_removals();
    }
}

#[cfg(test)]
mod wave10b_bulk_free_tests {
    use super::super::super::{Attribute, DomTree, NodeData, ShadowRootMode};
    use diting_html5ever::{LocalName, Namespace, QualName, ns};

    fn mk_el(tree: &DomTree, tag: &str) -> super::NodeId {
        tree.new_plain_html_element(LocalName::from(tag), false)
    }

    #[test]
    fn plain_fast_stays_active_with_multi_suite_side_tables_shadows_templates_and_exact_bitset() {
        let tree = DomTree::new();
        let doc = tree.document();
        let body = mk_el(&tree, "body");
        tree.append_child(doc, body);

        // Simulate multi-suite residue: > 24 special entries spread across > 64 slots
        // (exercises exact `special_bits` bitset + side tables + shadow + template + realm overrides).
        let mut live_anchors = Vec::new();
        for i in 0..24 {
            let spacer_a = mk_el(&tree, "span");
            let spacer_b = mk_el(&tree, "span");
            let spacer_c = mk_el(&tree, "span");
            let ce = mk_el(&tree, "x-widget");
            tree.append_child(body, spacer_a);
            tree.append_child(body, spacer_b);
            tree.append_child(body, spacer_c);
            tree.append_child(body, ce);
            tree.set_custom_element_defined(ce, true);
            if i % 3 == 0 {
                tree.set_node_scroll(ce, 1.0, 2.0);
            }
            if i == 0 {
                let sr = tree.attach_shadow_root(ce, ShadowRootMode::Open).unwrap();
                let inner_span = mk_el(&tree, "span");
                tree.append_child(sr, inner_span);
                live_anchors.push((ce, Some(sr)));
            } else {
                live_anchors.push((ce, None));
            }
        }
        // Named doc item (`<iframe name="runner">`) + live `<template>` on main doc.
        let named_iframe = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("iframe")),
            attrs: vec![Attribute {
                name: QualName::new(None, Namespace::default(), LocalName::from("name")),
                value: "runner".into(),
            }],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        tree.append_child(body, named_iframe);
        let live_tmpl = mk_el(&tree, "template");
        tree.append_child(body, live_tmpl);
        let live_tc = tree.template_contents(live_tmpl).unwrap();
        let live_tc_child = mk_el(&tree, "div");
        tree.append_child(live_tc, live_tc_child);

        // Build detached batch containing:
        // 1) Plain detached `<li>` subtrees (like TodoMVC-jQuery)
        // 2) A leaf shadow host (NO light children!) with a shadow root containing a `<canvas>`
        // 3) A detached `<template>` host whose content holds children
        // 4) Passing a live ShadowRoot and live template contents directly in `roots` (MUST be skipped!)
        // 5) Detached node with a sparse realm override & scroll offset
        let mut detach_roots = Vec::new();
        for _ in 0..32 {
            let li = mk_el(&tree, "li");
            let div = mk_el(&tree, "div");
            let txt = tree.new_node(NodeData::Text {
                contents: "todo".into(),
            });
            tree.append_child(div, txt);
            tree.append_child(li, div);
            detach_roots.push(li);
        }

        let leaf_shadow_host = mk_el(&tree, "div");
        let leaf_sr = tree
            .attach_shadow_root(leaf_shadow_host, ShadowRootMode::Open)
            .unwrap();
        let sr_canvas = mk_el(&tree, "canvas");
        tree.append_child(leaf_sr, sr_canvas);

        let dead_tmpl = mk_el(&tree, "template");
        let dead_tc = tree.template_contents(dead_tmpl).unwrap();
        let dead_tc_child = mk_el(&tree, "p");
        tree.append_child(dead_tc, dead_tc_child);

        let overridden = mk_el(&tree, "div");
        tree.set_node_scroll(overridden, 9.0, 9.0);
        tree.set_custom_element_defined(overridden, true);
        tree.stamp_subtree_realm(overridden, 5, true);
        let ov_child = mk_el(&tree, "span");
        tree.append_child(overridden, ov_child);
        tree.set_node_realm(ov_child, 7);

        let live_sr = live_anchors[0].1.unwrap();
        detach_roots.push(live_sr);
        detach_roots.push(live_tc);
        detach_roots.push(leaf_shadow_host);
        detach_roots.push(dead_tmpl);
        detach_roots.push(overridden);

        let (freed_any, freed_canvas) = tree.free_detached_subtrees_bulk_stats(&detach_roots);
        assert!(freed_any);
        assert!(
            freed_canvas,
            "canvas inside leaf shadow host's shadow root must be freed and reported"
        );
        // Detached hosts and their owned shadow/template subtrees must be freed.
        assert!(tree.get_node(leaf_shadow_host).is_none());
        assert!(tree.get_node(leaf_sr).is_none());
        assert!(tree.get_node(sr_canvas).is_none());
        assert!(tree.get_node(dead_tmpl).is_none());
        assert!(tree.get_node(dead_tc).is_none());
        assert!(tree.get_node(dead_tc_child).is_none());
        assert!(tree.get_node(overridden).is_none());
        assert!(tree.get_node(ov_child).is_none());
        // Live owned ShadowRoot and live template contents passed in `roots` must NOT be freed!
        assert!(tree.get_node(live_sr).is_some());
        assert!(tree.get_node(live_tc).is_some());
        assert!(tree.get_node(live_tc_child).is_some());
        // Side tables and realm overrides for freed nodes must be purged.
        assert_eq!(tree.node_scroll(overridden), [0.0, 0.0]);
        assert!(!tree.is_custom_element_defined(overridden));
        assert!(!tree.read_view().has_node_realm_overrides());
        assert_eq!(tree.shadow_root_count(), 1);
    }

    #[test]
    fn plain_fast_with_active_within_match_cache_purges_exact_and_skips_recycled_gens() {
        let tree = DomTree::new();
        let iframe_html = mk_el(&tree, "html");
        let body = mk_el(&tree, "body");
        let ul = mk_el(&tree, "ul");
        tree.append_child(iframe_html, body);
        tree.append_child(body, ul);
        tree.set_subdoc_root(iframe_html, true);

        // Step 1: populate 30 `<li><span>todo</span></li>` items and prime `within_match_cache`.
        let mut first_lis = Vec::new();
        let mut first_spans = Vec::new();
        for _ in 0..30 {
            let li = mk_el(&tree, "li");
            let sp = mk_el(&tree, "span");
            tree.append_child(li, sp);
            tree.append_child(ul, li);
            first_lis.push(li);
            first_spans.push(sp);
        }
        let rules = ["li", "li span", "ul > li"];
        let s1 = tree.rule_match_sets_within_incremental(&rules, iframe_html, 77);
        assert_eq!(s1.hits.get(&0).map(Vec::len), Some(30));
        assert_eq!(s1.hits.get(&1).map(Vec::len), Some(30));

        // Step 2: detach the 30 `<li>` items and immediately free them BEFORE next sync.
        for &li in &first_lis {
            tree.detach(li);
        }
        let (freed, _) = tree.free_detached_subtrees_bulk_stats(&first_lis);
        assert!(freed);
        // `within_slot_gens` must have been populated and kept exact.
        assert!(!tree.inner.borrow().fast_aux.within_slot_gens.is_empty());

        // Step 3: create + detach + free 30 NEW `<li>` items recycling the SAME slots
        // (higher generation!) BEFORE sync — they were never in `cached_nodes` and must
        // not corrupt the pending purge of the first 30.
        let mut second_lis = Vec::new();
        for _ in 0..30 {
            let li = mk_el(&tree, "li");
            let sp = mk_el(&tree, "span");
            tree.append_child(li, sp);
            tree.append_child(ul, li);
            second_lis.push(li);
        }
        for &li in &second_lis {
            tree.detach(li);
        }
        assert!(tree.free_detached_subtrees_bulk_stats(&second_lis).0);

        // Step 4: attach 5 final `<li>` items and sync incrementally — hits must be exact (5)!
        for _ in 0..5 {
            let li = mk_el(&tree, "li");
            let sp = mk_el(&tree, "span");
            tree.append_child(li, sp);
            tree.append_child(ul, li);
        }
        let s2 = tree.rule_match_sets_within_incremental(&rules, iframe_html, 77);
        assert_eq!(s2.hits.get(&0).map(Vec::len), Some(5));
        assert_eq!(s2.hits.get(&1).map(Vec::len), Some(5));
        assert_eq!(s2.hits.get(&2).map(Vec::len), Some(5));
    }
}
