//! Single-borrow bulk arena free for GC-dead detached subtrees, plus O(1)
//! root-inherited creation-realm tracking, orphan-attach epoch, and cached
//! `within_match_cache` slot bitset (`DomFastAux`).

use rustc_hash::FxHashMap;

use super::{DomReadView, DomTree, DomTreeInner, NodeData, NodeId};

/// Auxiliary fast-path state owned by [`DomTreeInner`]:
/// - O(1) root-inherited creation realms (`root_default_realms` + sparse
///   `node_realm_overrides` + exact `realm_ref_counts`) so single-realm iframe
///   `innerHTML` never walks or stamps newly parsed subtrees per node.
/// - `detached_orphan_attach_gen`: bumped when a child/shadow/template attaches
///   inside a non-document, non-subdoc detached tree, making O(wrapped) GC
///   watches in `DomWrapperTable` 100% sound without subtree rescans.
/// - Cached slot bitset for `within_match_cache.cached_nodes`, rebuilt lazily
///   at most once per `set_within_match_cache` call.
#[derive(Default)]
pub(crate) struct DomFastAux {
    pub(crate) root_default_realms: FxHashMap<NodeId, u32>,
    pub(crate) single_root_realm: Option<(NodeId, u32)>,
    pub(crate) node_realm_overrides: FxHashMap<NodeId, u32>,
    pub(crate) realm_ref_counts: FxHashMap<u32, u32>,
    pub(crate) detached_orphan_attach_gen: u64,
    pub(crate) within_cache_gen: u64,
    pub(crate) within_bits_gen: u64,
    pub(crate) within_bits_min_slot: usize,
    pub(crate) within_bits: Vec<u64>,
    pub(crate) realm_gen: u64,
}

impl DomFastAux {
    #[inline]
    fn inc_realm_ref(&mut self, rid: u32) {
        if rid != 0 {
            let c = self.realm_ref_counts.entry(rid).or_insert(0);
            *c = c.saturating_add(1);
        }
    }

    #[inline]
    fn dec_realm_ref(&mut self, rid: u32) {
        if rid != 0
            && let Some(c) = self.realm_ref_counts.get_mut(&rid)
        {
            *c = c.saturating_sub(1);
            if *c == 0 {
                self.realm_ref_counts.remove(&rid);
            }
        }
    }

    #[inline]
    fn refresh_single_root(&mut self) {
        self.single_root_realm = if self.root_default_realms.len() == 1 {
            self.root_default_realms
                .iter()
                .next()
                .map(|(&k, &v)| (k, v))
        } else {
            None
        };
    }

    #[inline]
    pub(super) fn set_root_realm(&mut self, root: NodeId, rid: u32) {
        if rid == 0 {
            self.remove_root_realm(root);
            return;
        }
        if let Some((sr, srid)) = self.single_root_realm
            && sr == root
        {
            if srid == rid {
                return;
            }
            self.dec_realm_ref(srid);
            self.inc_realm_ref(rid);
            self.root_default_realms.insert(root, rid);
            self.single_root_realm = Some((root, rid));
            self.realm_gen = self.realm_gen.wrapping_add(1);
            return;
        }
        let prev = self.root_default_realms.insert(root, rid);
        if prev == Some(rid) {
            return;
        }
        if let Some(old) = prev {
            self.dec_realm_ref(old);
        }
        self.inc_realm_ref(rid);
        self.realm_gen = self.realm_gen.wrapping_add(1);
        if self.root_default_realms.len() == 1 {
            self.single_root_realm = Some((root, rid));
        } else {
            self.single_root_realm = None;
        }
    }

    #[inline]
    pub(super) fn remove_root_realm(&mut self, root: NodeId) -> u32 {
        if self.root_default_realms.is_empty() {
            return 0;
        }
        if let Some((sr, srid)) = self.single_root_realm {
            if sr != root {
                return 0;
            }
            self.root_default_realms.clear();
            self.single_root_realm = None;
            self.dec_realm_ref(srid);
            self.realm_gen = self.realm_gen.wrapping_add(1);
            return srid;
        }
        let Some(old) = self.root_default_realms.remove(&root) else {
            return 0;
        };
        self.dec_realm_ref(old);
        self.refresh_single_root();
        self.realm_gen = self.realm_gen.wrapping_add(1);
        old
    }

    #[inline]
    fn set_node_override(&mut self, id: NodeId, rid: u32) {
        let prev = self.node_realm_overrides.insert(id, rid);
        if prev == Some(rid) {
            return;
        }
        if let Some(old) = prev {
            self.dec_realm_ref(old);
        }
        self.inc_realm_ref(rid);
        self.realm_gen = self.realm_gen.wrapping_add(1);
    }

    #[inline]
    fn remove_node_override(&mut self, id: NodeId) {
        if !self.node_realm_overrides.is_empty()
            && let Some(old) = self.node_realm_overrides.remove(&id)
        {
            self.dec_realm_ref(old);
            self.realm_gen = self.realm_gen.wrapping_add(1);
        }
    }

    #[inline(always)]
    pub(super) fn root_default_realm_fast(&self, root: NodeId) -> u32 {
        if self.root_default_realms.is_empty() {
            return 0;
        }
        if let Some((sr, rid)) = self.single_root_realm {
            return if sr == root { rid } else { 0 };
        }
        self.root_default_realms.get(&root).copied().unwrap_or(0)
    }
}

#[inline]
fn aux_root_of(inner: &DomTreeInner, id: NodeId) -> NodeId {
    let has_shadow = !inner.shadow_roots.is_empty();
    let has_tmpl = !inner.template_hosts_by_contents.is_empty();
    let cap = inner.nodes.len();
    let mut cur = id;
    for _ in 0..=cap {
        if let Some(p) = inner
            .nodes
            .get(cur.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.parent)
        {
            cur = p;
            continue;
        }
        if has_shadow && let Some(sr) = inner.shadow_roots.get(&cur) {
            cur = sr.host;
            continue;
        }
        if has_tmpl && let Some(&th) = inner.template_hosts_by_contents.get(&cur) {
            cur = th;
            continue;
        }
        break;
    }
    cur
}

#[inline]
pub(super) fn root_default_realm_of(inner: &DomTreeInner, id: NodeId) -> u32 {
    if inner.fast_aux.root_default_realms.is_empty() {
        return 0;
    }
    let root = aux_root_of(inner, id);
    inner.fast_aux.root_default_realm_fast(root)
}

fn collect_owned_subtree_ids(
    inner: &DomTreeInner,
    root: NodeId,
    include_root: bool,
) -> Vec<NodeId> {
    let has_shadow = !inner.shadow_roots_by_host.is_empty();
    let has_tmpl = !inner.template_hosts_by_contents.is_empty();
    let cap = inner.nodes.len().saturating_add(16);
    let mut out = Vec::with_capacity(8);
    let mut stack = vec![root];
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        if !super::dirty_bits::is_live_slot(inner, cur) {
            continue;
        }
        let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
            continue;
        };
        if include_root || cur != root {
            out.push(cur);
        }
        if has_shadow && let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
            stack.push(sr);
        }
        if has_tmpl
            && let NodeData::Element {
                template_contents: Some(tc),
                ..
            } = &node.data
        {
            stack.push(*tc);
        }
        let mut child = node.first_child;
        while let Some(cid) = child {
            stack.push(cid);
            child = inner
                .nodes
                .get(cid.index())
                .and_then(Option::as_ref)
                .and_then(|c| c.next_sibling);
        }
    }
    out
}

#[cold]
#[inline(never)]
fn materialize_cross_realm_subtree(
    inner: &mut DomTreeInner,
    root: NodeId,
    src_rid: u32,
    dst_rid: u32,
) {
    let ids = collect_owned_subtree_ids(inner, root, true);
    for id in ids {
        match inner.fast_aux.node_realm_overrides.get(&id).copied() {
            Some(existing) if existing == dst_rid => {
                inner.fast_aux.remove_node_override(id);
            }
            Some(_) => {}
            None => {
                inner.fast_aux.set_node_override(id, src_rid);
            }
        }
    }
}

#[inline]
pub(super) fn note_orphan_attach_inner(inner: &mut DomTreeInner, parent_id: NodeId) {
    let dst_root = aux_root_of(inner, parent_id);
    if dst_root != inner.document && !inner.subdoc_roots.contains(&dst_root) {
        inner.fast_aux.detached_orphan_attach_gen =
            inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
    }
}

#[inline]
pub(super) fn on_node_detached(inner: &mut DomTreeInner, node_id: NodeId, parent_id: NodeId) {
    if inner.fast_aux.root_default_realms.is_empty() {
        return;
    }
    let src_rid = root_default_realm_of(inner, parent_id);
    if src_rid != 0 {
        inner.fast_aux.set_root_realm(node_id, src_rid);
    }
}

#[inline]
pub(super) fn on_nodes_detached(inner: &mut DomTreeInner, nodes: &[NodeId], parent_id: NodeId) {
    if nodes.is_empty() || inner.fast_aux.root_default_realms.is_empty() {
        return;
    }
    let src_rid = root_default_realm_of(inner, parent_id);
    if src_rid != 0 {
        for &id in nodes {
            inner.fast_aux.set_root_realm(id, src_rid);
        }
    }
}

#[inline]
pub(super) fn on_node_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    child_id: NodeId,
    connected: bool,
) {
    let has_realms = !inner.fast_aux.root_default_realms.is_empty();
    if connected && !has_realms {
        return;
    }
    let dst_root = if !connected || has_realms {
        aux_root_of(inner, parent_id)
    } else {
        inner.document
    };
    if !connected && dst_root != inner.document && !inner.subdoc_roots.contains(&dst_root) {
        inner.fast_aux.detached_orphan_attach_gen =
            inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
    }
    if has_realms {
        let src_rid = inner.fast_aux.remove_root_realm(child_id);
        let dst_rid = inner.fast_aux.root_default_realm_fast(dst_root);
        if src_rid != dst_rid {
            materialize_cross_realm_subtree(inner, child_id, src_rid, dst_rid);
        }
    }
}

#[inline]
pub(super) fn on_nodes_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    children: &[NodeId],
    connected: bool,
) {
    if children.is_empty() {
        return;
    }
    let has_realms = !inner.fast_aux.root_default_realms.is_empty();
    if connected && !has_realms {
        return;
    }
    let dst_root = aux_root_of(inner, parent_id);
    if !connected && dst_root != inner.document && !inner.subdoc_roots.contains(&dst_root) {
        inner.fast_aux.detached_orphan_attach_gen =
            inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
    }
    if has_realms {
        let dst_rid = inner.fast_aux.root_default_realm_fast(dst_root);
        for &cid in children {
            let src_rid = inner.fast_aux.remove_root_realm(cid);
            if src_rid != dst_rid {
                materialize_cross_realm_subtree(inner, cid, src_rid, dst_rid);
            }
        }
    }
}

#[inline]
pub(super) fn on_detached_fast_reparent(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    child_id: NodeId,
    old_parent: Option<NodeId>,
) {
    if let Some(op) = old_parent {
        on_node_detached(inner, child_id, op);
    }
    on_node_attached(inner, parent_id, child_id, false);
}

#[inline]
pub(super) fn on_fragment_spliced(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    frag_id: NodeId,
    first_k: NodeId,
    connected: bool,
) {
    let has_realms = !inner.fast_aux.root_default_realms.is_empty();
    if connected && !has_realms {
        return;
    }
    let dst_root = aux_root_of(inner, parent_id);
    if !connected && dst_root != inner.document && !inner.subdoc_roots.contains(&dst_root) {
        inner.fast_aux.detached_orphan_attach_gen =
            inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
    }
    if has_realms {
        let src_rid = root_default_realm_of(inner, frag_id);
        let dst_rid = inner.fast_aux.root_default_realm_fast(dst_root);
        if src_rid != dst_rid {
            let mut kids = Vec::new();
            let mut cur = Some(first_k);
            let cap = inner.nodes.len();
            while let Some(k) = cur {
                if kids.len() >= cap {
                    break;
                }
                kids.push(k);
                cur = inner
                    .nodes
                    .get(k.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.next_sibling);
            }
            for k in kids {
                materialize_cross_realm_subtree(inner, k, src_rid, dst_rid);
            }
        }
    }
}

#[inline]
pub(super) fn on_text_replaced(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    detached: &[NodeId],
    inserted: bool,
    connected: bool,
) {
    if !detached.is_empty() && !inner.fast_aux.root_default_realms.is_empty() {
        on_nodes_detached(inner, detached, parent_id);
    }
    if inserted && !connected {
        note_orphan_attach_inner(inner, parent_id);
    }
}

#[inline]
pub(super) fn on_node_freed_realm(inner: &mut DomTreeInner, id: NodeId) {
    if !inner.fast_aux.root_default_realms.is_empty() {
        inner.fast_aux.remove_root_realm(id);
    }
    if !inner.fast_aux.node_realm_overrides.is_empty() {
        inner.fast_aux.remove_node_override(id);
    }
}

impl DomReadView<'_> {
    #[inline(always)]
    pub fn detached_orphan_attach_gen(&self) -> u64 {
        self.0.fast_aux.detached_orphan_attach_gen
    }

    #[inline(always)]
    pub fn shadow_host_single(&self) -> Option<NodeId> {
        (self.0.shadow_roots_by_host.len() == 1)
            .then(|| *self.0.shadow_roots_by_host.keys().next().unwrap())
    }

    #[inline(always)]
    pub fn has_any_dom_realms(&self) -> bool {
        !self.0.fast_aux.root_default_realms.is_empty()
            || !self.0.fast_aux.node_realm_overrides.is_empty()
    }

    #[inline(always)]
    pub fn has_node_realm_overrides(&self) -> bool {
        !self.0.fast_aux.node_realm_overrides.is_empty()
    }

    #[inline(always)]
    pub fn realm_ref_count(&self, rid: u32) -> u32 {
        self.0
            .fast_aux
            .realm_ref_counts
            .get(&rid)
            .copied()
            .unwrap_or(0)
    }

    #[inline(always)]
    pub fn root_default_realm(&self, root: NodeId) -> u32 {
        self.0.fast_aux.root_default_realm_fast(root)
    }

    #[inline]
    pub fn effective_node_realm_with_root(&self, id: NodeId, root: NodeId) -> u32 {
        if !self.0.fast_aux.node_realm_overrides.is_empty()
            && let Some(&rid) = self.0.fast_aux.node_realm_overrides.get(&id)
        {
            return rid;
        }
        self.0.fast_aux.root_default_realm_fast(root)
    }

    #[inline]
    pub fn effective_node_realm(&self, id: NodeId) -> u32 {
        if !self.has_any_dom_realms() {
            return 0;
        }
        if !self.0.fast_aux.node_realm_overrides.is_empty()
            && let Some(&rid) = self.0.fast_aux.node_realm_overrides.get(&id)
        {
            return rid;
        }
        if self.0.fast_aux.root_default_realms.is_empty() || self.get(id).is_none() {
            return 0;
        }
        let root = aux_root_of(&self.0, id);
        self.0.fast_aux.root_default_realm_fast(root)
    }

    #[inline]
    pub fn has_parent_or_host(&self, id: NodeId) -> bool {
        let Some(node) = self.get(id) else {
            return false;
        };
        node.parent.is_some()
            || (!self.0.shadow_roots.is_empty() && self.0.shadow_roots.contains_key(&id))
            || (!self.0.template_hosts_by_contents.is_empty()
                && self.0.template_hosts_by_contents.contains_key(&id))
    }
}

#[derive(Clone, Copy)]
enum IdIndexFilter {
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

    fn build_id_index(inner: &DomTreeInner, roots: &[NodeId]) -> Self {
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

    fn build_shadow_hosts(inner: &DomTreeInner) -> Self {
        let len = inner.shadow_roots_by_host.len();
        Self::build_from_iter(len, inner.shadow_roots_by_host.keys(), len <= 512)
    }

    fn build_from_side_tables(inner: &DomTreeInner, side_mask: u16, roots: &[NodeId]) -> Self {
        if side_mask == 0 {
            return Self::Empty;
        }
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
            total <= 1024 && roots.len() >= 16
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

    #[inline(always)]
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
    id_filter_built: bool,
    shadow_filter: IdIndexFilter,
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
}

#[cold]
#[inline(never)]
fn rebuild_within_bits_cold(inner: &mut DomTreeInner) {
    let Some(cache) = inner.within_match_cache.as_ref() else {
        inner.fast_aux.within_bits.clear();
        inner.fast_aux.within_bits_min_slot = 0;
        inner.fast_aux.within_bits_gen = inner.fast_aux.within_cache_gen;
        return;
    };
    if cache.cached_nodes.is_empty() {
        inner.fast_aux.within_bits.clear();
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
    let words = ((max_slot - min_slot) >> 6) + 1;
    let bits = &mut inner.fast_aux.within_bits;
    bits.clear();
    bits.resize(words, 0);
    for &nid in &cache.cached_nodes {
        let rel = nid.index() - min_slot;
        bits[rel >> 6] |= 1u64 << (rel & 63);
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

#[cold]
#[inline(never)]
fn detach_owned_shadow_or_tmpl_cold(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    id: NodeId,
    tc_opt: Option<NodeId>,
    stack: &mut Vec<NodeId>,
) {
    if let Some(tc) = tc_opt
        && inner.template_hosts_by_contents.get(&tc) == Some(&id)
    {
        inner.template_hosts_by_contents.remove(&tc);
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
        inner.connected_shadow_cache.set(None);
        inner.subtree_shadow_cache.set([None, None]);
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
fn free_slot_in_place(
    inner: &mut DomTreeInner,
    st: &mut BulkFreeState,
    roots: &[NodeId],
    id: NodeId,
    idx: usize,
    stack: &mut Vec<NodeId>,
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
    if kind == FreedNodeKind::Element
        && ((st.has_tmpl && tc_opt.is_some())
            || (st.has_shadow && st.shadow_filter.may_contain(id)))
    {
        detach_owned_shadow_or_tmpl_cold(inner, st, id, tc_opt, stack);
    }
    // Drop `Node` directly in place (avoids copying ~160 bytes onto the stack).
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
        let w = rel >> 6;
        w < inner.fast_aux.within_bits.len()
            && ((inner.fast_aux.within_bits[w] >> (rel & 63)) & 1) != 0
            && inner
                .within_match_cache
                .as_ref()
                .is_some_and(|c| c.cached_nodes.contains(&id))
    } else {
        false
    };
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
    if st.has_realm_overrides {
        inner.fast_aux.remove_node_override(id);
        if inner.fast_aux.node_realm_overrides.is_empty() {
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
    /// Single-borrow stamp `(mutate_gen, realm_gen, has_node_realm_overrides)`
    /// for live `HTMLCollection` Rust fast-cache validation.
    #[inline]
    pub fn hc_fast_stamp(&self) -> (u64, u64, bool) {
        let inner = self.inner.borrow();
        (
            inner.mutate_gen,
            inner.fast_aux.realm_gen,
            !inner.fast_aux.node_realm_overrides.is_empty(),
        )
    }

    /// Stamp creation realm `rid` onto `root_id`'s owned subtree in O(1) when
    /// `root_id` is a tree root (with `include_root`) or sits under a tree root
    /// whose default realm already equals `rid` and no sparse overrides exist.
    pub fn stamp_subtree_realm(&self, root_id: NodeId, rid: u32, include_root: bool) {
        if rid == 0 {
            return;
        }
        let mut inner = self.inner.borrow_mut();
        if !super::dirty_bits::is_live_slot(&inner, root_id) {
            return;
        }
        let tree_root = aux_root_of(&inner, root_id);
        if include_root && root_id == tree_root {
            inner.fast_aux.set_root_realm(root_id, rid);
            if !inner.fast_aux.node_realm_overrides.is_empty() {
                let ids = collect_owned_subtree_ids(&inner, root_id, true);
                for id in ids {
                    inner.fast_aux.remove_node_override(id);
                }
            }
            return;
        }
        let root_rid = inner.fast_aux.root_default_realm_fast(tree_root);
        if !include_root && root_rid == rid {
            if inner.fast_aux.node_realm_overrides.is_empty() {
                return;
            }
            let ids = collect_owned_subtree_ids(&inner, root_id, false);
            for id in ids {
                inner.fast_aux.remove_node_override(id);
            }
            return;
        }
        let ids = collect_owned_subtree_ids(&inner, root_id, include_root);
        for id in ids {
            if rid == root_rid {
                inner.fast_aux.remove_node_override(id);
            } else {
                inner.fast_aux.set_node_override(id, rid);
            }
        }
    }

    /// Record creation realm `rid` for a single node `id` in `DomFastAux`.
    pub fn set_node_realm(&self, id: NodeId, rid: u32) {
        if rid == 0 {
            return;
        }
        let mut inner = self.inner.borrow_mut();
        if !super::dirty_bits::is_live_slot(&inner, id) {
            return;
        }
        let tree_root = aux_root_of(&inner, id);
        if id == tree_root {
            let is_leaf = inner
                .nodes
                .get(id.index())
                .and_then(Option::as_ref)
                .is_some_and(|n| {
                    n.first_child.is_none()
                        && !matches!(
                            n.data,
                            NodeData::Element {
                                template_contents: Some(_),
                                ..
                            }
                        )
                })
                && !inner.shadow_roots_by_host.contains_key(&id);
            if is_leaf {
                inner.fast_aux.set_root_realm(id, rid);
                inner.fast_aux.remove_node_override(id);
                return;
            }
        }
        let root_rid = inner.fast_aux.root_default_realm_fast(tree_root);
        if rid == root_rid {
            inner.fast_aux.remove_node_override(id);
        } else {
            inner.fast_aux.set_node_override(id, rid);
        }
    }

    /// Bump `detached_orphan_attach_gen` when `parent_id` sits in an orphan
    /// detached tree (neither main `document` nor an active `subdoc_roots` root).
    pub fn note_orphan_attach_if_needed(&self, parent_id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        if !Self::is_connected_inner(&inner, parent_id) {
            note_orphan_attach_inner(&mut inner, parent_id);
        }
    }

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
            !inner.shadow_root_flags.is_empty(),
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
        let shadow_filter = if has_shadow {
            IdIndexFilter::build_shadow_hosts(&inner)
        } else {
            IdIndexFilter::Empty
        };
        let has_root_realms = !inner.fast_aux.root_default_realms.is_empty();
        let mut st = BulkFreeState {
            id_filter: IdIndexFilter::Empty,
            id_filter_built: inner.id_index.is_empty(),
            shadow_filter,
            has_shadow,
            has_tmpl,
            has_realm_overrides: !inner.fast_aux.node_realm_overrides.is_empty(),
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
        };
        let slot_cap = inner.nodes.len().min(inner.generations.len());
        inner.free_list.reserve_slots(slot_cap);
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
            let (first_child, _) =
                free_slot_in_place(&mut inner, &mut st, roots, root, r_idx, &mut stack);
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
                        free_slot_in_place(&mut inner, &mut st, roots, cur, c_idx, &mut stack);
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
            inner.live_nodes -= st.freed_count;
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
            return (true, st.freed_canvas);
        }
        (false, false)
    }

    /// Single-borrow bulk arena free for already-detached GC-dead subtree roots.
    pub fn free_detached_subtrees_bulk(&self, roots: &[NodeId]) -> bool {
        self.free_detached_subtrees_bulk_stats(roots).0
    }
}
