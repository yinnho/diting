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

#[derive(Clone, Copy, Default)]
pub(crate) enum IdIndexFilter {
    /// Target table is empty — zero checks needed.
    #[default]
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

    pub(super) fn build_id_index_cached(inner: &mut DomTreeInner, roots: &[NodeId]) -> Self {
        let len = inner.id_index.len();
        if len == 0 {
            return Self::Empty;
        }
        let gen_id = inner.fast_aux.id_index_gen.wrapping_add(1);
        if inner.fast_aux.cached_id_filter_gen == gen_id {
            return inner.fast_aux.cached_id_filter;
        }
        let filter = Self::build_id_index(inner, roots);
        if !matches!(filter, Self::ScanAttrs) {
            inner.fast_aux.cached_id_filter = filter;
            inner.fast_aux.cached_id_filter_gen = gen_id;
        }
        filter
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

    /// Flatten all 4 enum variants into a branchless `(min_slot, slot_span, bits)`
    /// triple so hot loops reject `Empty`, `Single` misses, and out-of-range
    /// `Bloom` slots with ONE unsigned compare `(slot.wrapping_sub(min) <= span)`.
    #[inline(always)]
    pub(super) fn flatten(self) -> (u32, u32, [u64; 4]) {
        match self {
            Self::Empty => (u32::MAX, 0, [0; 4]),
            Self::Single(nid) => (nid.index() as u32, 0, [u64::MAX; 4]),
            Self::Bloom {
                min_slot,
                max_slot,
                bits,
            } => (min_slot, max_slot - min_slot, bits),
            Self::ScanAttrs => (0, u32::MAX, [u64::MAX; 4]),
        }
    }

    #[inline(always)]
    pub(super) fn bloom_bits_hit(bits: &[u64; 4], id: NodeId) -> bool {
        let h = id.raw().wrapping_mul(0x9e37_79b1);
        if ((bits[0] >> (h & 63)) & 1) == 0 || ((bits[1] >> ((h >> 10) & 63)) & 1) == 0 {
            return false;
        }
        let h2 = (h ^ (h >> 16)).wrapping_mul(0x85eb_ca6b);
        ((bits[2] >> (h2 & 63)) & 1) != 0 && ((bits[3] >> ((h2 >> 10) & 63)) & 1) != 0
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
                if slot.wrapping_sub(min_slot) > max_slot - min_slot {
                    return false;
                }
                Self::bloom_bits_hit(&bits, id)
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
    #[inline(always)]
    pub(in super::super) fn reserve_root_realms(&mut self, _extra: usize) {
        // `DenseRootRealms` is indexed by dense arena slot and stays warm at
        // steady-state arena watermark with zero per-batch rehashing.
    }

    #[inline(always)]
    pub(in super::super) fn set_root_realm_no_ref(&mut self, root: NodeId, rid: u32) -> bool {
        let (prev, changed) = self.root_default_realms.insert(root, rid);
        if !changed {
            return false;
        }
        if prev == Some(rid) {
            self.realm_gen = self.realm_gen.wrapping_add(1);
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

    #[inline(always)]
    pub(super) fn remove_root_realm_no_ref(&mut self, root: NodeId) -> u32 {
        self.root_default_realms.remove(root)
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
    if (sm & (1 << 13)) != 0 {
        total += inner.manual_slot_assignments.len();
        for assigned in inner.manual_slot_assignments.values() {
            total += assigned.len();
        }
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
    if (sm & (1 << 13)) != 0 {
        for (&slot_id, assigned) in &inner.manual_slot_assignments {
            f(slot_id);
            for &nid in assigned {
                f(nid);
            }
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
    if st.side_mask != 0 {
        for_each_side_table_node(inner, st.side_mask, f);
    }
}

#[inline(always)]
fn is_special_slot(
    id: NodeId,
    idx: usize,
    special_min: usize,
    special_span: usize,
    special_mask: u64,
    special_bits: &[u64],
    special_bloom: Option<&[u64; 4]>,
) -> bool {
    let rel = idx.wrapping_sub(special_min);
    if rel > special_span {
        return false;
    }
    if let Some(bloom) = special_bloom {
        IdIndexFilter::bloom_bits_hit(bloom, id)
    } else if special_bits.is_empty() {
        ((special_mask >> (idx & 63)) & 1) != 0
    } else {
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
    track_sac: &mut bool,
) {
    if kind == FreedNodeKind::Element {
        if st.has_tmpl
            && let Some(tc) = tc_opt
            && inner.template_hosts_by_contents.get(&tc) == Some(&id)
        {
            inner.template_hosts_by_contents.remove(&tc);
            if st.has_shadow && super::super::shadow::sac_contains_if_valid(inner, tc) {
                *track_sac = true;
            }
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
            super::super::shadow::sac_note_detached_shadow_root_removed(inner, id, sr);
            st.sac_dirty = true;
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
    if st.side_mask != 0 {
        free_taken_node_cold_side_tables(inner, st, id, kind);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn free_detached_subtrees_plain_loop<const CHECK_WITHIN: bool, const NO_SPECIAL_OR_ID: bool>(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    doc: NodeId,
    slot_cap: usize,
    has_root_realms: bool,
    special_min: usize,
    special_span: usize,
    special_mask: u64,
    special_bits: &[u64],
    special_bloom: Option<&[u64; 4]>,
    within_min: usize,
    within_gens: &[u8],
    within_bits: &[u64],
) {
    if slot_cap == 0 {
        return;
    }
    // Verify all 5 dense slot tables cover `0..slot_cap` once up front so the
    // inner per-node loop performs zero redundant bounds checks.
    assert!(
        slot_cap <= inner.nodes.len()
            && slot_cap <= inner.generations.len()
            && slot_cap <= inner.dirty_bits.len()
            && slot_cap <= inner.attr_revs.len()
            && ((slot_cap - 1) >> 6) < inner.free_list.words_len()
    );

    let (mut id_min, mut id_span, mut id_bits) = st.id_filter.flatten();
    let mut freed_count = 0usize;
    let mut freed_canvas = st.freed_canvas;
    let mut has_realm_overrides = st.has_realm_overrides;
    let mut has_tmpl = st.has_tmpl;
    let mut check_within = CHECK_WITHIN && st.check_within_match_nodes;
    let took_within_dirty = check_within;
    let mut within_dirty = if took_within_dirty {
        std::mem::take(&mut inner.within_match_dirty)
    } else {
        crate::selector::MatchDirty::default()
    };
    let within_gens_len = within_gens.len();
    let mut min_free_word = usize::MAX;
    let mut cur_free_w = usize::MAX;
    let mut cur_free_mask = 0u64;

    let mut nodes_ptr = inner.nodes.as_mut_ptr();
    let mut gens_ptr = inner.generations.as_mut_ptr();
    let mut dirty_ptr = inner.dirty_bits.as_mut_ptr();
    let mut attr_revs_ptr = inner.attr_revs.as_mut_ptr();
    let mut free_words_ptr = inner.free_list.words_mut_ptr();
    let pool_enabled = inner.fast_aux.parent_root_cache.buf_pool.get_mut().enabled;
    let mut buf_pool = if pool_enabled {
        std::mem::take(inner.fast_aux.parent_root_cache.buf_pool.get_mut())
    } else {
        super::super::alloc_pool::DomNodeBufPool::default()
    };
    let mut recycle_bufs = pool_enabled && !buf_pool.is_all_full();

    let mut stack_buf = [NodeId::new(0); 32];
    let mut sp = 0usize;
    let mut stack_overflow: Vec<NodeId> = Vec::new();
    let mut run_rid = 0u32;
    let mut run_cnt = 0u32;
    let mut removed_any_realm = false;
    let mut ov_run_rid = 0u32;
    let mut ov_run_cnt = 0u32;
    let mut removed_any_override = false;

    for &root in roots {
        if root == doc {
            continue;
        }
        let r_idx = root.index();
        if r_idx >= slot_cap {
            continue;
        }
        // SAFETY: `r_idx < slot_cap <= generations.len().min(nodes.len())`.
        if unsafe { *gens_ptr.add(r_idx) } != root.generation() {
            continue;
        }
        if unsafe { &*nodes_ptr.add(r_idx) }
            .as_ref()
            .is_none_or(|n| n.parent.is_some())
        {
            continue;
        }
        if !NO_SPECIAL_OR_ID
            && (st.has_shadow || has_tmpl)
            && is_special_slot(
                root,
                r_idx,
                special_min,
                special_span,
                special_mask,
                special_bits,
                special_bloom,
            )
            && ((st.has_shadow && inner.shadow_roots.contains_key(&root))
                || (has_tmpl && inner.template_hosts_by_contents.contains_key(&root)))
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
            nodes_ptr = inner.nodes.as_mut_ptr();
            gens_ptr = inner.generations.as_mut_ptr();
            dirty_ptr = inner.dirty_bits.as_mut_ptr();
            attr_revs_ptr = inner.attr_revs.as_mut_ptr();
            free_words_ptr = inner.free_list.words_mut_ptr();
        }
        let mut track_sac = !NO_SPECIAL_OR_ID
            && st.has_shadow
            && super::super::shadow::sac_contains_if_valid(inner, root);
        let mut cur = root;

        loop {
            let idx = cur.index();
            let cur_gen = cur.generation();
            if idx < slot_cap
                // SAFETY: `idx < slot_cap` covers `generations`, `nodes`, `dirty_bits`, `attr_revs`, and `free_list`.
                && unsafe { *gens_ptr.add(idx) } == cur_gen
                && let Some(node) = (unsafe { &mut *nodes_ptr.add(idx) }).as_mut()
            {
                let first_child = node.first_child;
                let next_sibling = node.next_sibling;
                let (kind, tc_opt) = match &mut node.data {
                    NodeData::Text { contents } => {
                        // Single-dispatch direct move + clear: skips `canvas`,
                        // `id_index`, `template_contents`, and `drop_in_place::<Option<Node>>`.
                        // SAFETY: `contents` is read out and `nodes_ptr.add(idx)` is
                        // immediately overwritten with `None` before recycling/dropping `s`.
                        unsafe {
                            let s = std::ptr::read(contents);
                            std::ptr::write(nodes_ptr.add(idx), None);
                            if recycle_bufs && s.capacity() >= 8 {
                                buf_pool.recycle_string(s);
                                if buf_pool.str_32.len() >= super::super::alloc_pool::POOL_STR32_CAP
                                    && buf_pool.is_all_full()
                                {
                                    recycle_bufs = false;
                                }
                            } else {
                                drop(s);
                            }
                        }
                        (FreedNodeKind::Text, None)
                    }
                    NodeData::Element {
                        name,
                        attrs,
                        template_contents,
                        live_value,
                        ..
                    } => {
                        if !freed_canvas && name.local == diting_html5ever::local_name!("canvas") {
                            freed_canvas = true;
                        }
                        let (check_id, tc) = if NO_SPECIAL_OR_ID {
                            (false, None)
                        } else {
                            let may_id = (idx as u32).wrapping_sub(id_min) <= id_span
                                && !attrs.is_empty()
                                && IdIndexFilter::bloom_bits_hit(&id_bits, cur);
                            (may_id, *template_contents)
                        };
                        if !NO_SPECIAL_OR_ID && check_id {
                            // `free_taken_node_cold_id` reads `inner.nodes[idx]` before drop.
                            free_taken_node_cold_id(inner, st, cur, idx);
                            (id_min, id_span, id_bits) = st.id_filter.flatten();
                            nodes_ptr = inner.nodes.as_mut_ptr();
                            gens_ptr = inner.generations.as_mut_ptr();
                            dirty_ptr = inner.dirty_bits.as_mut_ptr();
                            attr_revs_ptr = inner.attr_revs.as_mut_ptr();
                            free_words_ptr = inner.free_list.words_mut_ptr();
                            // SAFETY: `idx < slot_cap` verified above; cold helper never shrinks `nodes`.
                            unsafe {
                                if recycle_bufs
                                    && let Some(node_mut) = (&mut *nodes_ptr.add(idx)).as_mut()
                                {
                                    buf_pool.recycle_node_data(&mut node_mut.data);
                                    if buf_pool.is_all_full() {
                                        recycle_bufs = false;
                                    }
                                }
                                *nodes_ptr.add(idx) = None;
                            }
                        } else {
                            // Recycle `Vec<Attribute>` + `String` buffers in place, then
                            // skip `drop_in_place::<Option<Node>>` when no owned fields remain.
                            if recycle_bufs && attrs.capacity() != 0 {
                                buf_pool.recycle_attrs_mut(attrs);
                                if buf_pool.attrs_2.len()
                                    >= super::super::alloc_pool::POOL_ATTRS2_CAP
                                    && buf_pool.is_all_full()
                                {
                                    recycle_bufs = false;
                                }
                            }
                            if attrs.capacity() == 0 && live_value.is_none() {
                                // SAFETY: `attrs` has 0 capacity/len and `live_value` is `None`;
                                // `name` is the only remaining field with `Drop`, moved out and
                                // dropped after overwriting the slot with `None`.
                                unsafe {
                                    let name_moved = std::ptr::read(name);
                                    std::ptr::write(nodes_ptr.add(idx), None);
                                    drop(name_moved);
                                }
                            } else {
                                // SAFETY: `idx < slot_cap`.
                                unsafe {
                                    *nodes_ptr.add(idx) = None;
                                }
                            }
                        }
                        (FreedNodeKind::Element, tc)
                    }
                    NodeData::DocumentFragment => {
                        // SAFETY: `DocumentFragment` has no `Drop` fields.
                        unsafe {
                            std::ptr::write(nodes_ptr.add(idx), None);
                        }
                        (FreedNodeKind::DocFrag, None)
                    }
                    other => {
                        if recycle_bufs {
                            buf_pool.recycle_node_data(other);
                            if buf_pool.is_all_full() {
                                recycle_bufs = false;
                            }
                        }
                        // SAFETY: `idx < slot_cap`.
                        unsafe {
                            *nodes_ptr.add(idx) = None;
                        }
                        (FreedNodeKind::Other, None)
                    }
                };
                // SAFETY: `idx < slot_cap` verified above; cold helpers never shrink dense tables.
                unsafe {
                    *dirty_ptr.add(idx) = 0;
                    *gens_ptr.add(idx) = cur_gen.wrapping_add(1) & crate::tree::GEN_MASK_U8;
                    let r = attr_revs_ptr.add(idx);
                    *r = (*r).wrapping_add(1);
                }
                // Register-coalesce consecutive 64-slot `free_list` word updates
                // (turns ~14 per-`<li>` RMWs into 1-2 word writes).
                let fw = idx >> 6;
                let fbit = 1u64 << (idx & 63);
                if fw == cur_free_w {
                    cur_free_mask |= fbit;
                } else {
                    if cur_free_w != usize::MAX {
                        // SAFETY: `cur_free_w <= (slot_cap - 1) >> 6 < free_list.words_len()`.
                        unsafe {
                            *free_words_ptr.add(cur_free_w) |= cur_free_mask;
                        }
                        min_free_word = min_free_word.min(cur_free_w);
                    }
                    cur_free_w = fw;
                    cur_free_mask = fbit;
                }
                if CHECK_WITHIN && check_within {
                    let rel = idx.wrapping_sub(within_min);
                    let hit = if within_gens_len != 0 {
                        if rel < within_gens_len {
                            // SAFETY: `rel < within_gens_len == within_gens.len()`.
                            let g = unsafe { *within_gens.get_unchecked(rel) };
                            if g == cur_gen {
                                true
                            } else if g == WITHIN_GEN_MULTI {
                                inner
                                    .within_match_cache
                                    .as_ref()
                                    .is_some_and(|c| c.cached_nodes.contains(&cur))
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        let w = rel >> 6;
                        w < within_bits.len()
                            && ((within_bits[w] >> (rel & 63)) & 1) != 0
                            && inner
                                .within_match_cache
                                .as_ref()
                                .is_some_and(|c| c.cached_nodes.contains(&cur))
                    };
                    if hit {
                        within_dirty.note_purge(cur);
                        if within_dirty.full {
                            check_within = false;
                        }
                    }
                }
                if has_realm_overrides
                    && let Some(old_rid) = inner.fast_aux.remove_node_override_slot_no_ref(idx)
                {
                    removed_any_override = true;
                    if old_rid != 0 {
                        if old_rid == ov_run_rid {
                            ov_run_cnt = ov_run_cnt.saturating_add(1);
                        } else {
                            if ov_run_cnt > 0 {
                                inner.fast_aux.dec_realm_ref_by(ov_run_rid, ov_run_cnt);
                            }
                            ov_run_rid = old_rid;
                            ov_run_cnt = 1;
                        }
                    }
                    if inner.fast_aux.node_realm_override_count == 0 {
                        has_realm_overrides = false;
                    }
                    nodes_ptr = inner.nodes.as_mut_ptr();
                    gens_ptr = inner.generations.as_mut_ptr();
                    dirty_ptr = inner.dirty_bits.as_mut_ptr();
                    attr_revs_ptr = inner.attr_revs.as_mut_ptr();
                    free_words_ptr = inner.free_list.words_mut_ptr();
                }
                if !NO_SPECIAL_OR_ID
                    && (idx.wrapping_sub(special_min) <= special_span
                        || (has_tmpl && tc_opt.is_some())
                        || track_sac)
                {
                    if (has_tmpl && tc_opt.is_some())
                        || is_special_slot(
                            cur,
                            idx,
                            special_min,
                            special_span,
                            special_mask,
                            special_bits,
                            special_bloom,
                        )
                    {
                        st.has_tmpl = has_tmpl;
                        st.check_within_match_nodes = check_within;
                        if took_within_dirty {
                            inner.within_match_dirty = std::mem::take(&mut within_dirty);
                        }
                        free_slot_plain_special_cold(
                            inner,
                            st,
                            cur,
                            kind,
                            tc_opt,
                            &mut stack_buf,
                            &mut sp,
                            &mut stack_overflow,
                            &mut track_sac,
                        );
                        has_tmpl = st.has_tmpl;
                        check_within = CHECK_WITHIN && st.check_within_match_nodes;
                        if took_within_dirty {
                            within_dirty = std::mem::take(&mut inner.within_match_dirty);
                        }
                    }
                    if track_sac && super::super::shadow::sac_remove_freed_detached_node(inner, cur)
                    {
                        st.sac_dirty = true;
                    }
                    nodes_ptr = inner.nodes.as_mut_ptr();
                    gens_ptr = inner.generations.as_mut_ptr();
                    dirty_ptr = inner.dirty_bits.as_mut_ptr();
                    attr_revs_ptr = inner.attr_revs.as_mut_ptr();
                    free_words_ptr = inner.free_list.words_mut_ptr();
                }
                freed_count += 1;

                let next_sib = if cur == root { None } else { next_sibling };
                if let Some(ch) = first_child {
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

    if cur_free_w != usize::MAX {
        // SAFETY: `cur_free_w <= (slot_cap - 1) >> 6 < free_list.words_len()`.
        unsafe {
            *inner.free_list.words_mut_ptr().add(cur_free_w) |= cur_free_mask;
        }
        min_free_word = min_free_word.min(cur_free_w);
    }

    if took_within_dirty {
        inner.within_match_dirty = within_dirty;
    }
    if pool_enabled {
        *inner.fast_aux.parent_root_cache.buf_pool.get_mut() = buf_pool;
    }
    st.freed_count += freed_count;
    st.freed_canvas = freed_canvas;
    st.has_realm_overrides = has_realm_overrides;
    st.has_tmpl = has_tmpl;
    st.check_within_match_nodes = check_within;
    inner
        .free_list
        .finish_batch_push(freed_count, min_free_word);
    if run_cnt > 0 {
        inner.fast_aux.dec_realm_ref_by(run_rid, run_cnt);
    }
    if ov_run_cnt > 0 {
        inner.fast_aux.dec_realm_ref_by(ov_run_rid, ov_run_cnt);
    }
    if removed_any_realm {
        if removed_any_override && inner.fast_aux.node_realm_override_count == 0 {
            inner.fast_aux.node_realm_overrides.clear();
        }
        inner.fast_aux.finish_root_realm_removals();
    } else if removed_any_override {
        inner.fast_aux.finish_node_override_removals();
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
            || roots.iter().any(|r| {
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
    // or span < 64), reusable exact slot bitset (<= 4096 words), or 256-bit
    // zero-false-negative Bloom filter (any slot span) so sparse multi-suite
    // side tables stay on the hoisted `plain_fast` loop without falling back
    // to `free_detached_subtrees_general`.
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
    let mut special_bloom_buf = [0u64; 4];
    let mut use_special_bloom = false;
    if special_total > 16 && special_max.saturating_sub(special_min) >= 64 {
        let words = ((special_max - special_min) >> 6) + 1;
        if words <= 4096 {
            special_bits = std::mem::take(&mut inner.fast_aux.special_bits);
            took_bits = true;
            special_bits.clear();
            special_bits.resize(words, 0);
            for_each_special_node(inner, st, |nid| {
                let rel = nid.index() - special_min;
                special_bits[rel >> 6] |= 1u64 << (rel & 63);
            });
        } else {
            let mut bmin = u32::MAX;
            let mut bmax = 0u32;
            for_each_special_node(inner, st, |nid| {
                IdIndexFilter::bloom_insert(&mut bmin, &mut bmax, &mut special_bloom_buf, nid);
            });
            use_special_bloom = true;
        }
    }
    let special_bloom = use_special_bloom.then_some(&special_bloom_buf);

    if !st.id_filter_built {
        st.id_filter = IdIndexFilter::build_id_index_cached(inner, roots);
        st.id_filter_built = true;
    }

    if inner.dirty_bits.len() < slot_cap {
        inner.dirty_bits.resize(slot_cap, 0);
    }
    if inner.attr_revs.len() < slot_cap {
        inner.attr_revs.resize(slot_cap, 0);
    }

    let (eff_special_min, eff_special_span) = if special_total > 0 {
        (special_min, special_max - special_min)
    } else {
        (slot_cap, 0)
    };
    let no_special_or_id = special_total == 0
        && !st.has_tmpl
        && !st.has_shadow
        && matches!(st.id_filter, IdIndexFilter::Empty);

    if st.check_within_match_nodes {
        let within_min = st.within_min_slot;
        let within_gens = std::mem::take(&mut inner.fast_aux.within_slot_gens);
        let within_bits = std::mem::take(&mut inner.fast_aux.within_bits);
        if no_special_or_id {
            free_detached_subtrees_plain_loop::<true, true>(
                inner,
                st,
                roots,
                doc,
                slot_cap,
                has_root_realms,
                slot_cap,
                0,
                0,
                &[],
                None,
                within_min,
                &within_gens,
                &within_bits,
            );
        } else {
            free_detached_subtrees_plain_loop::<true, false>(
                inner,
                st,
                roots,
                doc,
                slot_cap,
                has_root_realms,
                eff_special_min,
                eff_special_span,
                special_mask,
                &special_bits,
                special_bloom,
                within_min,
                &within_gens,
                &within_bits,
            );
        }
        inner.fast_aux.within_slot_gens = within_gens;
        inner.fast_aux.within_bits = within_bits;
    } else if no_special_or_id {
        free_detached_subtrees_plain_loop::<false, true>(
            inner,
            st,
            roots,
            doc,
            slot_cap,
            has_root_realms,
            slot_cap,
            0,
            0,
            &[],
            None,
            0,
            &[],
            &[],
        );
    } else {
        free_detached_subtrees_plain_loop::<false, false>(
            inner,
            st,
            roots,
            doc,
            slot_cap,
            has_root_realms,
            eff_special_min,
            eff_special_span,
            special_mask,
            &special_bits,
            special_bloom,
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
    if !st.id_filter_built {
        st.id_filter = IdIndexFilter::build_id_index_cached(inner, roots);
        st.id_filter_built = true;
    }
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
        let mut track_sac =
            st.has_shadow && super::super::shadow::sac_contains_if_valid(inner, root);
        let (first_child, _) = free_slot_in_place(
            inner,
            st,
            roots,
            root,
            r_idx,
            &mut min_free_word,
            &mut stack_overflow,
            &mut track_sac,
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
                let (first_ch, next_sib) = free_slot_in_place(
                    inner,
                    st,
                    roots,
                    cur,
                    c_idx,
                    &mut min_free_word,
                    &mut stack_overflow,
                    &mut track_sac,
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

    #[test]
    #[ignore]
    fn bench_wave16d_t2_es5_replace_and_bulk_free() {
        use super::super::super::fragment::{BATCH_NONE, BatchNode, BatchNodeData};
        use diting_html5ever::{LocalName, QualName, local_name, ns};
        use std::time::{Duration, Instant};

        let mk_attr = |ln: LocalName, val: &str| crate::tree::Attribute {
            name: QualName::new(None, ns!(), ln),
            value: val.into(),
        };
        let mk_el_data = |ln: LocalName, attrs: Vec<crate::tree::Attribute>| {
            BatchNodeData::HtmlElement { local: ln, attrs }
        };
        let build_batch = |n_items: usize, nodes: &mut Vec<BatchNode>| {
            nodes.clear();
            let mut prev_li = BATCH_NONE;
            for i in 0..n_items {
                let base = nodes.len() as u32;
                let li = base;
                let div = base + 1;
                let inp = base + 2;
                let lbl = base + 3;
                let txt = base + 4;
                let btn = base + 5;
                if prev_li != BATCH_NONE {
                    nodes[prev_li as usize].next_sibling = li;
                }
                nodes.push(BatchNode {
                    data: mk_el_data(
                        local_name!("li"),
                        vec![mk_attr(LocalName::from("data-id"), &i.to_string())],
                    ),
                    parent: BATCH_NONE,
                    first_child: div,
                    last_child: div,
                    prev_sibling: prev_li,
                    next_sibling: BATCH_NONE,
                    child_count: 1,
                });
                nodes.push(BatchNode {
                    data: mk_el_data(
                        local_name!("div"),
                        vec![mk_attr(local_name!("class"), "view")],
                    ),
                    parent: li,
                    first_child: inp,
                    last_child: btn,
                    prev_sibling: BATCH_NONE,
                    next_sibling: BATCH_NONE,
                    child_count: 3,
                });
                nodes.push(BatchNode {
                    data: mk_el_data(
                        local_name!("input"),
                        vec![
                            mk_attr(local_name!("class"), "toggle"),
                            mk_attr(local_name!("type"), "checkbox"),
                        ],
                    ),
                    parent: div,
                    first_child: BATCH_NONE,
                    last_child: BATCH_NONE,
                    prev_sibling: BATCH_NONE,
                    next_sibling: lbl,
                    child_count: 0,
                });
                nodes.push(BatchNode {
                    data: mk_el_data(local_name!("label"), Vec::new()),
                    parent: div,
                    first_child: txt,
                    last_child: txt,
                    prev_sibling: inp,
                    next_sibling: btn,
                    child_count: 1,
                });
                nodes.push(BatchNode {
                    data: BatchNodeData::Text("Something to do".into()),
                    parent: lbl,
                    first_child: BATCH_NONE,
                    last_child: BATCH_NONE,
                    prev_sibling: BATCH_NONE,
                    next_sibling: BATCH_NONE,
                    child_count: 0,
                });
                nodes.push(BatchNode {
                    data: mk_el_data(
                        local_name!("button"),
                        vec![mk_attr(local_name!("class"), "destroy")],
                    ),
                    parent: div,
                    first_child: BATCH_NONE,
                    last_child: BATCH_NONE,
                    prev_sibling: lbl,
                    next_sibling: BATCH_NONE,
                    child_count: 0,
                });
                prev_li = li;
            }
        };

        let tree = DomTree::new();
        let iframe_html = mk_el(&tree, "html");
        let iframe_body = mk_el(&tree, "body");
        let ul = mk_el(&tree, "ul");
        tree.append_child(iframe_html, iframe_body);
        tree.append_child(iframe_body, ul);
        tree.set_subdoc_root(iframe_html, true);
        tree.stamp_subtree_realm(iframe_html, 3, true);

        // Also seed a prior suite's shadow root (like Speedometer running WebComponents earlier).
        let other_host = mk_el(&tree, "div");
        let _ = tree.attach_shadow_root(other_host, crate::ShadowRootMode::Open);

        let mut replace_dur = Duration::ZERO;
        let mut free_dur = Duration::ZERO;
        let mut parse_attach_dur = Duration::ZERO;
        let mut batch = Vec::with_capacity(600);
        let mut ids = Vec::with_capacity(600);
        let mut top_roots = Vec::with_capacity(100);
        let mut pending_free: Vec<super::NodeId> = Vec::with_capacity(2048);

        for round in 0..5 {
            for n in 1..=100usize {
                // Exact `DOMParser.parseFromString` inside iframe (rid=3):
                let dp_html = mk_el(&tree, "html");
                tree.set_node_realm(dp_html, 3);
                let dp_head = mk_el(&tree, "head");
                let dp_body = mk_el(&tree, "body");
                build_batch(n, &mut batch);
                assert!(tree.materialize_and_replace_children_fast(
                    dp_body,
                    &mut batch,
                    &mut ids,
                    &mut top_roots,
                    0,
                    false,
                    false,
                    false,
                    Some((0, 0, false)),
                ));
                let tp = Instant::now();
                tree.append_child(dp_html, dp_head);
                tree.append_child(dp_html, dp_body);
                parse_attach_dur += tp.elapsed();

                // Exact `ul.replaceChildren(...parsedDocument.body.childNodes)`:
                let tr = Instant::now();
                let (old, _) = tree.replace_children_fast(ul, &top_roots).expect("fast");
                replace_dur += tr.elapsed();
                pending_free.push(dp_html);
                pending_free.extend(old);

                // Periodic GC drain (every 20 parses, matching real V8 nursery GC):
                if n % 20 == 0 {
                    let tf = Instant::now();
                    let _ = tree.free_detached_subtrees_bulk_stats(&pending_free);
                    free_dur += tf.elapsed();
                    pending_free.clear();
                }
            }
            if round < 4 {
                let (old, _) = tree.replace_children_fast(ul, &[]).unwrap();
                pending_free.extend(old);
                let tf = Instant::now();
                let _ = tree.free_detached_subtrees_bulk_stats(&pending_free);
                free_dur += tf.elapsed();
                pending_free.clear();
            }
        }
        let overrides_left = tree.inner.borrow().fast_aux.node_realm_override_count;
        eprintln!(
            "=== WAVE16D T2 ES5 (5x100 items, iframe rid=3) === replace={replace_dur:?} free={free_dur:?} parse_attach={parse_attach_dur:?} overrides_left={overrides_left}"
        );
    }

    #[test]
    fn wave16d_plain_fast_handles_5000_realm_overrides_and_manual_slots_without_fallback() {
        let tree = DomTree::new();
        let iframe_root = mk_el(&tree, "html");
        tree.set_node_realm(iframe_root, 9);
        let host = mk_el(&tree, "div");
        let sr = tree
            .attach_shadow_root(host, crate::ShadowRootMode::Open)
            .unwrap();
        tree.set_shadow_root_flags(
            sr,
            crate::ShadowRootFlags {
                manual_slots: true,
                ..Default::default()
            },
        );
        let slot = mk_el(&tree, "slot");
        tree.append_child(sr, slot);
        let slotted = mk_el(&tree, "span");
        tree.append_child(host, slotted);
        tree.assign_manual_slot(slot, &[slotted]);
        tree.append_child(iframe_root, host);

        // Create > 5,000 nodes with `node_realm_overrides` (exceeding old 4,096 cap!).
        let mut dead_roots = Vec::with_capacity(600);
        for i in 0..600 {
            let dp_html = mk_el(&tree, "html");
            tree.set_node_realm(dp_html, 9);
            let dp_body = mk_el(&tree, "body");
            for _ in 0..9 {
                let li = mk_el(&tree, "li");
                tree.append_child(dp_body, li);
            }
            // Cross-realm attach (`0 -> 9`) puts `dp_body` + 9 `<li>` into `node_realm_overrides`!
            tree.append_child(dp_html, dp_body);
            if i < 550 {
                dead_roots.push(dp_html);
            }
        }
        assert!(
            tree.inner.borrow().fast_aux.node_realm_override_count >= 5500,
            "expected > 5,000 realm overrides"
        );
        // Verify `special_entry_count` excludes `node_realm_overrides` so `plain_fast` stays active!
        {
            let inner = tree.inner.borrow();
            assert!(inner.fast_aux.node_realm_override_count >= 5500);
            let live_slots = inner
                .fast_aux
                .node_realm_overrides
                .iter()
                .filter(|&&v| v != super::super::realms::REALM_OVERRIDE_NONE)
                .count();
            assert_eq!(live_slots, inner.fast_aux.node_realm_override_count);
        }

        // Also include a detached manual-assigned node in `dead_roots`.
        tree.detach(slotted);
        dead_roots.push(slotted);
        assert!(tree.free_detached_subtrees_bulk(&dead_roots));

        // Check exact remaining counts (50 live docs x 10 + `host`, `sr`, `slot` = 503),
        // dense slot table parity, and manual slot cleanup.
        let inner = tree.inner.borrow();
        assert_eq!(inner.fast_aux.node_realm_override_count, 50 * 10 + 3);
        let live_slots = inner
            .fast_aux
            .node_realm_overrides
            .iter()
            .filter(|&&v| v != super::super::realms::REALM_OVERRIDE_NONE)
            .count();
        assert_eq!(live_slots, inner.fast_aux.node_realm_override_count);
        assert!(
            inner
                .manual_slot_assignments
                .get(&slot)
                .is_none_or(|v| !v.contains(&slotted))
        );
    }

    #[test]
    fn wave16d_replace_children_fast_contiguous_cross_realm_and_partial_slice_parity() {
        let tree = DomTree::new();
        let iframe = mk_el(&tree, "html");
        let ul = mk_el(&tree, "ul");
        tree.append_child(iframe, ul);
        tree.stamp_subtree_realm(iframe, 4, true);

        // Source body in SAME realm (4) with 6 children; move middle 4 `[1..5]`.
        let dp1 = mk_el(&tree, "html");
        let body1 = mk_el(&tree, "body");
        tree.append_child(dp1, body1);
        tree.stamp_subtree_realm(dp1, 4, true);
        let kids1: Vec<_> = (0..6)
            .map(|_| {
                let li = mk_el(&tree, "li");
                tree.append_child(body1, li);
                li
            })
            .collect();
        // Stamp all kids1 to realm 4 cleanly.
        tree.stamp_subtree_realm(dp1, 4, true);
        assert!(!tree.read_view().has_node_realm_overrides());

        let (old1, conn1) = tree.replace_children_fast(ul, &kids1[1..5]).unwrap();
        assert!(old1.is_empty());
        assert!(!conn1);
        assert_eq!(tree.children(ul), kids1[1..5]);
        assert_eq!(tree.children(body1), vec![kids1[0], kids1[5]]);
        assert!(!tree.read_view().has_node_realm_overrides());
        for &k in &kids1[1..5] {
            assert_eq!(tree.read_view().effective_node_realm(k), 4);
        }

        // Source body in DIFFERENT realm (7); moving replaces `kids1[1..5]` (which keep realm 4!)
        // and cross-realm-materializes `kids2` (keeping realm 7 under realm-4 `ul`).
        let dp2 = mk_el(&tree, "html");
        let body2 = mk_el(&tree, "body");
        tree.append_child(dp2, body2);
        let kids2: Vec<_> = (0..5)
            .map(|_| {
                let li = mk_el(&tree, "li");
                tree.append_child(body2, li);
                li
            })
            .collect();
        tree.stamp_subtree_realm(dp2, 7, true);
        let (old2, _) = tree.replace_children_fast(ul, &kids2).unwrap();
        assert_eq!(old2, kids1[1..5]);
        assert_eq!(tree.children(ul), kids2);
        assert!(tree.children(body2).is_empty());
        for &o in &old2 {
            assert_eq!(tree.read_view().effective_node_realm(o), 4);
        }
        for &k in &kids2 {
            assert_eq!(tree.read_view().effective_node_realm(k), 7);
        }
        // Replacing a parent containing a shadow host must bail via O(1) SAC check!
        let sh = mk_el(&tree, "div");
        let _ = tree.attach_shadow_root(sh, crate::ShadowRootMode::Open);
        tree.append_child(ul, sh);
        assert!(tree.replace_children_fast(ul, &[]).is_none());
    }

    #[test]
    fn plain_fast_no_special_or_id_frees_nested_subtrees_and_detects_canvas() {
        let tree = DomTree::new();
        let mut dead_roots = Vec::new();
        let mut all_nodes = Vec::new();
        for i in 0..20 {
            let li = mk_el(&tree, "li");
            let div = mk_el(&tree, "div");
            let leaf = mk_el(&tree, if i == 17 { "canvas" } else { "span" });
            let txt = tree.new_node(NodeData::Text {
                contents: "hi".into(),
            });
            tree.append_child(leaf, txt);
            tree.append_child(div, leaf);
            tree.append_child(li, div);
            dead_roots.push(li);
            all_nodes.extend([li, div, leaf, txt]);
        }
        let (freed_any, freed_canvas) = tree.free_detached_subtrees_bulk_stats(&dead_roots);
        assert!(freed_any);
        assert!(freed_canvas);
        for nid in all_nodes {
            assert!(tree.get_node(nid).is_none());
        }
    }

    #[test]
    fn wave19c_dense_root_realms_slot_recycling_and_single_root_transitions_exact() {
        let tree = DomTree::new();
        let iframe = mk_el(&tree, "html");
        let ul = mk_el(&tree, "ul");
        tree.append_child(iframe, ul);
        tree.stamp_subtree_realm(iframe, 11, true);
        assert_eq!(
            tree.inner.borrow().fast_aux.single_root_realm,
            Some((iframe, 11))
        );
        assert_eq!(tree.read_view().realm_ref_count(11), 1);

        // Repeatedly attach, detach (populating 100 detached root realms), and bulk-free
        // across 5 cycles so the exact same arena slots recycle across generations.
        for _ in 0..5 {
            let mut kids = Vec::with_capacity(100);
            for _ in 0..100 {
                let li = mk_el(&tree, "li");
                let div = mk_el(&tree, "div");
                tree.append_child(li, div);
                tree.append_child(ul, li);
                kids.push(li);
            }
            // Match iframe `innerHTML`: newly parsed children inherit iframe realm 11.
            tree.stamp_subtree_realm(ul, 11, false);
            let (old, _) = tree.replace_children_fast(ul, &[]).unwrap();
            assert_eq!(old.len(), 100);
            assert_eq!(tree.inner.borrow().fast_aux.single_root_realm, None);
            assert_eq!(tree.read_view().realm_ref_count(11), 101);
            for &o in &old {
                assert_eq!(tree.read_view().effective_node_realm(o), 11);
            }
            assert!(tree.free_detached_subtrees_bulk(&old));
            // After freeing all 100 detached roots, `single_root_realm` MUST snap back
            // to `Some((iframe, 11))` and `realm_ref_count(11)` MUST return to 1!
            assert_eq!(
                tree.inner.borrow().fast_aux.single_root_realm,
                Some((iframe, 11))
            );
            assert_eq!(tree.read_view().realm_ref_count(11), 1);
            // Stale NodeIds from freed roots must read realm 0, never alias.
            for &o in &old {
                assert_eq!(tree.read_view().root_default_realm(o), 0);
            }
        }
        assert!(tree.free_detached_subtrees_bulk(&[iframe]));
        assert!(tree.inner.borrow().fast_aux.root_default_realms.is_empty());
        assert_eq!(tree.inner.borrow().fast_aux.single_root_realm, None);
        assert_eq!(tree.read_view().realm_ref_count(11), 0);
    }
}
