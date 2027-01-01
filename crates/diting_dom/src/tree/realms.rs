//! O(1) root-inherited creation-realm tracking, dense slot-indexed
//! `node_realm_overrides`, orphan-attach epoch, and auxiliary fast-path state
//! ([`DomFastAux`]).
//!
//! Extracted from `bulk_free.rs` so both modules stay focused and well below
//! the 1,500-line god-file cap.

use std::cell::{Cell, OnceCell, RefCell};

use rustc_hash::FxHashMap;

use super::super::{DomReadView, DomTree, DomTreeInner, NodeData, NodeId, dirty_bits, shadow};
use super::fast::IdIndexFilter;

/// Direct-mapped 32,768-bit (`4 KiB`) zero-false-negative slot bitset matching
/// `DomWrapperTable`'s `WatchRootBloom` so orphan attachments inside unwatched
/// detached fragments (`jQuery.buildFragment`, `DOMParser`) do not invalidate
/// live `UnarmedRootWatch` epochs.
pub const WATCHED_ROOTS_WORDS: usize = 512;
const WATCHED_ROOTS_MASK: usize = (WATCHED_ROOTS_WORDS * 64) - 1;

fn alloc_zero_watched_words() -> Box<[Cell<u64>; WATCHED_ROOTS_WORDS]> {
    let v: Vec<Cell<u64>> = (0..WATCHED_ROOTS_WORDS).map(|_| Cell::new(0)).collect();
    v.into_boxed_slice().try_into().ok().unwrap()
}

/// Sentinel value in [`DomFastAux::node_realm_overrides`] indicating that a
/// slot inherits its root's default creation realm (no per-node override).
pub(crate) const REALM_OVERRIDE_NONE: u32 = u32::MAX;

/// Dense slot-indexed map from detached/subdoc root `NodeId` -> nonzero
/// creation `realm_id: u32`, replacing `FxHashMap<NodeId, u32>` to eliminate
/// all hashing and table growth on iframe `innerHTML` / `replaceChildren`
/// detaches and bulk frees.
///
/// Each slot packs `0` (empty) or `((generation as u64) << 32) | (rid as u64)`:
/// because `rid` is strictly nonzero, `0` unambiguously denotes absence and
/// generation tags prevent stale-`NodeId` aliasing.
#[derive(Default)]
pub(crate) struct DenseRootRealms {
    slots: Vec<u64>,
    occupied_bits: Vec<u64>,
    len: usize,
}

impl DenseRootRealms {
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[cold]
    #[inline(never)]
    fn grow_to(&mut self, idx: usize) {
        let new_len = idx + 1;
        self.slots.resize(new_len, 0);
        let need_words = (new_len + 63) >> 6;
        if self.occupied_bits.len() < need_words {
            self.occupied_bits.resize(need_words, 0);
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self, root: NodeId) -> u32 {
        let idx = root.index();
        if idx >= self.slots.len() {
            return 0;
        }
        // SAFETY: `idx < self.slots.len()`.
        let v = unsafe { *self.slots.get_unchecked(idx) };
        if v != 0 && ((v >> 32) as u8) == root.generation() {
            v as u32
        } else {
            0
        }
    }

    /// Insert nonzero `rid` for `root`. Returns `(prev_rid, changed)` where
    /// `prev_rid` is `Some(old_rid)` if the slot previously held an entry
    /// (so callers keep `realm_ref_counts` exact even across recycled slots)
    /// and `changed` is true whenever the packed `(gen, rid)` value changed.
    #[inline(always)]
    pub(crate) fn insert(&mut self, root: NodeId, rid: u32) -> (Option<u32>, bool) {
        debug_assert_ne!(rid, 0);
        let idx = root.index();
        if idx >= self.slots.len() {
            self.grow_to(idx);
        }
        let packed = (u64::from(root.generation()) << 32) | u64::from(rid);
        // SAFETY: `idx < self.slots.len()` and `(idx >> 6) < self.occupied_bits.len()`.
        unsafe {
            let slot = self.slots.get_unchecked_mut(idx);
            let prev = *slot;
            if prev == packed {
                return (Some(rid), false);
            }
            *slot = packed;
            if prev == 0 {
                *self.occupied_bits.get_unchecked_mut(idx >> 6) |= 1u64 << (idx & 63);
                self.len += 1;
                (None, true)
            } else {
                (Some(prev as u32), true)
            }
        }
    }

    #[inline(always)]
    pub(crate) fn remove(&mut self, root: NodeId) -> u32 {
        if self.len == 0 {
            return 0;
        }
        let idx = root.index();
        if idx >= self.slots.len() {
            return 0;
        }
        // SAFETY: `idx < self.slots.len()` and `(idx >> 6) < self.occupied_bits.len()`.
        unsafe {
            let slot = self.slots.get_unchecked_mut(idx);
            let prev = *slot;
            if prev == 0 || ((prev >> 32) as u8) != root.generation() {
                return 0;
            }
            *slot = 0;
            *self.occupied_bits.get_unchecked_mut(idx >> 6) &= !(1u64 << (idx & 63));
            self.len -= 1;
            if self.len == 0 {
                self.clear_empty_cold();
            }
            prev as u32
        }
    }

    #[cold]
    #[inline(never)]
    fn clear_empty_cold(&mut self) {
        self.slots.clear();
        self.occupied_bits.clear();
        if self.slots.capacity() > 16_384 {
            self.slots.shrink_to(2048);
            self.occupied_bits.shrink_to(32);
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.slots.clear();
        self.occupied_bits.clear();
    }

    #[inline]
    pub(crate) fn only_entry(&self) -> Option<(NodeId, u32)> {
        if self.len != 1 {
            return None;
        }
        for (wi, &word) in self.occupied_bits.iter().enumerate() {
            if word != 0 {
                let idx = (wi << 6) + (word.trailing_zeros() as usize);
                if let Some(&v) = self.slots.get(idx)
                    && v != 0
                {
                    return Some((NodeId::from_slot(idx as u32, (v >> 32) as u8), v as u32));
                }
            }
        }
        None
    }
}

/// Auxiliary fast-path state owned by [`DomTreeInner`]:
/// - O(1) root-inherited creation realms (`root_default_realms` + dense
///   slot-indexed `node_realm_overrides` + exact `realm_ref_counts`) so
///   single-realm iframe `innerHTML` never walks or stamps newly parsed
///   subtrees per node, and cross-realm `DOMParser` subtrees materialize &
///   free in O(1) array loads/stores with zero hashing.
/// - `detached_orphan_attach_gen`: bumped when a child/shadow/template attaches
///   inside a non-document, non-subdoc detached tree, making O(wrapped) GC
///   watches in `DomWrapperTable` 100% sound without subtree rescans.
/// - Cached slot bitset for `within_match_cache.cached_nodes`, rebuilt lazily
///   at most once per `set_within_match_cache` call.
#[derive(Default)]
pub(crate) struct DomFastAux {
    pub(crate) root_default_realms: DenseRootRealms,
    pub(crate) single_root_realm: Option<(NodeId, u32)>,
    /// Dense slot-indexed per-node creation realm override (`REALM_OVERRIDE_NONE`
    /// when absent). Kept empty whenever `node_realm_override_count == 0`,
    /// cleared per freed slot on removal/bulk-free, and truncated alongside
    /// `nodes` during trailing slot compaction.
    pub(crate) node_realm_overrides: Vec<u32>,
    pub(crate) node_realm_override_count: usize,
    pub(crate) realm_ref_counts: FxHashMap<u32, u32>,
    pub(crate) detached_orphan_attach_gen: u64,
    pub(crate) watched_roots_filter_active: Cell<bool>,
    pub(crate) watched_roots_any: Cell<bool>,
    pub(crate) watched_roots: OnceCell<Box<[Cell<u64>; WATCHED_ROOTS_WORDS]>>,
    pub(crate) within_cache_gen: u64,
    pub(crate) within_bits_gen: u64,
    pub(crate) within_bits_min_slot: usize,
    pub(crate) within_bits: Vec<u64>,
    pub(crate) within_slot_gens: Vec<u8>,
    pub(crate) realm_gen: u64,
    pub(crate) shadow_topo_gen: u64,
    pub(crate) shadow_anc: RefCell<shadow::ShadowAncestorsCache>,
    pub(crate) special_bits: Vec<u64>,
    pub(crate) scratch_old_children: Vec<NodeId>,
    /// Monotonic generation bumped on every `DomTreeInner::id_index` mutation
    /// so `bulk_free_fast` reuses its cached 256-bit `IdIndexFilter` in O(1).
    pub(crate) id_index_gen: u64,
    pub(crate) cached_id_filter_gen: u64,
    pub(crate) cached_id_filter: IdIndexFilter,
    pub(crate) link_topo_gen: super::super::alloc_pool::LinkTopoGen,
    pub(crate) parent_root_cache: super::super::alloc_pool::ParentRootCache,
    /// Monotonic generation bumped when any `ShadowRoot::adoptedStyleSheets`
    /// changes without touching `within_stylesheet_epoch_gen`.
    pub(crate) shadow_adopted_epoch_gen: u64,
    /// Monotonic generation bumped ONLY when shadow-root topology changes:
    /// `attach_shadow_root`, cloning a shadow root, inserting/removing/moving/
    /// freeing a shadow host or a subtree containing shadow hosts. Ordinary
    /// shadow-free `appendChild` / `removeChild` / text edits leave it unchanged.
    pub(crate) shadow_topology_epoch_gen: u64,
    /// Monotonic generation bumped ONLY on tree parent/child/sibling structural
    /// link mutations (attach, detach, replace, splice, import, remove) — NEVER
    /// by attribute, text, live-control, style, or dead-subtree GC-sweep writes,
    /// keeping live `.children` / `getElementsByTagName` Rust caches hot across
    /// attribute/style/GC churn.
    pub(crate) elem_tree_gen: u64,
}

impl DomFastAux {
    #[inline(always)]
    pub(crate) fn bump_elem_tree(&mut self) {
        self.elem_tree_gen = self.elem_tree_gen.wrapping_add(1);
    }

    #[inline(always)]
    pub(crate) fn bump_shadow_topology_epoch(&mut self) {
        self.shadow_topology_epoch_gen = self.shadow_topology_epoch_gen.wrapping_add(1);
    }

    #[inline(always)]
    pub(crate) fn bump_link_topo(&mut self) {
        self.elem_tree_gen = self.elem_tree_gen.wrapping_add(1);
        self.link_topo_gen.bump(&self.parent_root_cache);
    }

    #[inline(always)]
    pub(crate) fn bump_id_index_gen(&mut self) {
        self.id_index_gen = self.id_index_gen.wrapping_add(1);
    }

    #[inline(always)]
    pub(crate) fn note_watched_root(&self, root: NodeId) {
        self.watched_roots_filter_active.set(true);
        self.watched_roots_any.set(true);
        let words = self.watched_roots.get_or_init(alloc_zero_watched_words);
        let idx = root.index() & WATCHED_ROOTS_MASK;
        let c = &words[idx >> 6];
        c.set(c.get() | (1u64 << (idx & 63)));
    }

    #[inline]
    pub(crate) fn clear_watched_roots(&self) {
        self.watched_roots_filter_active.set(true);
        if self.watched_roots_any.replace(false)
            && let Some(words) = self.watched_roots.get()
        {
            for c in words.iter() {
                if c.get() != 0 {
                    c.set(0);
                }
            }
        }
    }

    #[inline]
    pub(crate) fn sync_watched_roots(&self, src: &[u64; WATCHED_ROOTS_WORDS]) {
        self.watched_roots_filter_active.set(true);
        let mut any = 0u64;
        for &w in src {
            any |= w;
        }
        if any == 0 {
            self.clear_watched_roots();
            return;
        }
        let words = self.watched_roots.get_or_init(alloc_zero_watched_words);
        for (dst, &s) in words.iter().zip(src.iter()) {
            if dst.get() != s {
                dst.set(s);
            }
        }
        self.watched_roots_any.set(true);
    }

    #[inline(always)]
    pub(in super::super) fn should_bump_orphan_attach(&self, dst_root: NodeId) -> bool {
        if !self.watched_roots_filter_active.get() {
            return true;
        }
        if !self.watched_roots_any.get() {
            return false;
        }
        let Some(words) = self.watched_roots.get() else {
            return false;
        };
        let idx = dst_root.index() & WATCHED_ROOTS_MASK;
        (words[idx >> 6].get() & (1u64 << (idx & 63))) != 0
    }

    #[inline(always)]
    pub(in super::super) fn may_be_watched_root_only(&self, node: NodeId) -> bool {
        if !self.watched_roots_any.get() {
            return false;
        }
        let Some(words) = self.watched_roots.get() else {
            return false;
        };
        let idx = node.index() & WATCHED_ROOTS_MASK;
        (words[idx >> 6].get() & (1u64 << (idx & 63))) != 0
    }
    #[inline]
    pub(crate) fn invalidate_shadow_anc(&self) {
        self.shadow_anc.borrow_mut().invalidate();
    }

    #[inline]
    pub(super) fn inc_realm_ref_by(&mut self, rid: u32, delta: u32) {
        if rid != 0 && delta != 0 {
            let c = self.realm_ref_counts.entry(rid).or_insert(0);
            *c = c.saturating_add(delta);
        }
    }

    #[inline]
    fn inc_realm_ref(&mut self, rid: u32) {
        self.inc_realm_ref_by(rid, 1);
    }

    #[inline]
    pub(super) fn dec_realm_ref_by(&mut self, rid: u32, delta: u32) {
        if rid != 0
            && delta != 0
            && let Some(c) = self.realm_ref_counts.get_mut(&rid)
        {
            *c = c.saturating_sub(delta);
            if *c == 0 {
                self.realm_ref_counts.remove(&rid);
            }
        }
    }

    #[inline]
    fn dec_realm_ref(&mut self, rid: u32) {
        self.dec_realm_ref_by(rid, 1);
    }

    #[inline]
    pub(super) fn refresh_single_root(&mut self) {
        self.single_root_realm = self.root_default_realms.only_entry();
    }

    #[inline]
    pub(in super::super) fn set_root_realm(&mut self, root: NodeId, rid: u32) {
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
            let _ = self.root_default_realms.insert(root, rid);
            self.single_root_realm = Some((root, rid));
            self.realm_gen = self.realm_gen.wrapping_add(1);
            return;
        }
        let (prev, changed) = self.root_default_realms.insert(root, rid);
        if !changed {
            return;
        }
        if prev != Some(rid) {
            if let Some(old) = prev {
                self.dec_realm_ref(old);
            }
            self.inc_realm_ref(rid);
        }
        self.realm_gen = self.realm_gen.wrapping_add(1);
        if self.root_default_realms.len() == 1 {
            self.single_root_realm = Some((root, rid));
        } else {
            self.single_root_realm = None;
        }
    }

    #[inline]
    pub(in super::super) fn remove_root_realm(&mut self, root: NodeId) -> u32 {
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
        let old = self.root_default_realms.remove(root);
        if old == 0 {
            return 0;
        }
        self.dec_realm_ref(old);
        self.refresh_single_root();
        self.realm_gen = self.realm_gen.wrapping_add(1);
        old
    }

    #[inline(always)]
    pub(in super::super) fn get_node_override_slot(&self, idx: usize) -> Option<u32> {
        if self.node_realm_override_count == 0 {
            return None;
        }
        let v = *self.node_realm_overrides.get(idx)?;
        (v != REALM_OVERRIDE_NONE).then_some(v)
    }

    #[inline]
    pub(super) fn set_node_override(&mut self, id: NodeId, rid: u32) {
        debug_assert_ne!(rid, REALM_OVERRIDE_NONE);
        let idx = id.index();
        if idx >= self.node_realm_overrides.len() {
            self.node_realm_overrides
                .resize(idx + 1, REALM_OVERRIDE_NONE);
        }
        let slot = &mut self.node_realm_overrides[idx];
        let prev = *slot;
        if prev == rid {
            return;
        }
        *slot = rid;
        if prev == REALM_OVERRIDE_NONE {
            self.node_realm_override_count += 1;
        } else {
            self.dec_realm_ref(prev);
        }
        self.inc_realm_ref(rid);
        self.realm_gen = self.realm_gen.wrapping_add(1);
    }

    #[inline]
    pub(super) fn remove_node_override(&mut self, id: NodeId) {
        if self.node_realm_override_count == 0 {
            return;
        }
        let idx = id.index();
        if let Some(slot) = self.node_realm_overrides.get_mut(idx) {
            let old = *slot;
            if old != REALM_OVERRIDE_NONE {
                *slot = REALM_OVERRIDE_NONE;
                self.node_realm_override_count -= 1;
                self.dec_realm_ref(old);
                self.realm_gen = self.realm_gen.wrapping_add(1);
                if self.node_realm_override_count == 0 {
                    self.node_realm_overrides.clear();
                }
            }
        }
    }

    #[inline(always)]
    pub(super) fn remove_node_override_slot_no_ref(&mut self, idx: usize) -> Option<u32> {
        let slot = self.node_realm_overrides.get_mut(idx)?;
        let old = *slot;
        if old == REALM_OVERRIDE_NONE {
            return None;
        }
        *slot = REALM_OVERRIDE_NONE;
        self.node_realm_override_count -= 1;
        Some(old)
    }

    #[inline]
    pub(super) fn finish_node_override_removals(&mut self) {
        if self.node_realm_override_count == 0 {
            self.node_realm_overrides.clear();
        }
        self.realm_gen = self.realm_gen.wrapping_add(1);
    }

    #[inline(always)]
    pub(in super::super) fn root_default_realm_fast(&self, root: NodeId) -> u32 {
        if self.root_default_realms.is_empty() {
            return 0;
        }
        if let Some((sr, rid)) = self.single_root_realm {
            return if sr == root { rid } else { 0 };
        }
        self.root_default_realms.get(root)
    }
}

#[inline]
pub(super) fn aux_root_of(inner: &DomTreeInner, id: NodeId) -> NodeId {
    if inner.template_hosts_by_contents.is_empty() {
        return super::super::alloc_pool::root_of_node_cached(inner, id);
    }
    let has_shadow = !inner.shadow_roots.is_empty();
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
        if let Some(&th) = inner.template_hosts_by_contents.get(&cur) {
            cur = th;
            continue;
        }
        break;
    }
    cur
}

#[inline]
pub(in super::super) fn aux_root_of_pub(inner: &DomTreeInner, id: NodeId) -> NodeId {
    aux_root_of(inner, id)
}

#[inline]
pub(in super::super) fn root_default_realm_of(inner: &DomTreeInner, id: NodeId) -> u32 {
    if inner.fast_aux.root_default_realms.is_empty() {
        return 0;
    }
    let root = aux_root_of(inner, id);
    inner.fast_aux.root_default_realm_fast(root)
}

pub(super) fn collect_owned_subtree_ids(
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
        if !dirty_bits::is_live_slot(inner, cur) {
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

#[inline]
pub(in super::super) fn materialize_cross_realm_subtree_pub(
    inner: &mut DomTreeInner,
    root: NodeId,
    src_rid: u32,
    dst_rid: u32,
) {
    materialize_cross_realm_subtree(inner, root, src_rid, dst_rid);
}

#[cold]
#[inline(never)]
pub(super) fn materialize_cross_realm_subtree(
    inner: &mut DomTreeInner,
    root: NodeId,
    src_rid: u32,
    dst_rid: u32,
) {
    let has_shadow = !inner.shadow_roots_by_host.is_empty();
    let has_tmpl = !inner.template_hosts_by_contents.is_empty();
    let slot_cap = inner.nodes.len().min(inner.generations.len());
    if inner.fast_aux.node_realm_overrides.len() < slot_cap {
        inner
            .fast_aux
            .node_realm_overrides
            .resize(slot_cap, REALM_OVERRIDE_NONE);
    }
    let cap = inner.nodes.len().saturating_add(16);
    let mut stack_buf = [NodeId::new(0); 64];
    let mut sp = 1usize;
    stack_buf[0] = root;
    let mut overflow: Vec<NodeId> = Vec::new();
    let mut steps = 0usize;
    let mut added_src = 0u32;
    let mut removed_dst = 0u32;
    let mut any_changed = false;

    while let Some(cur) = if let Some(n) = overflow.pop() {
        Some(n)
    } else if sp > 0 {
        sp -= 1;
        Some(stack_buf[sp])
    } else {
        None
    } {
        steps += 1;
        if steps > cap {
            break;
        }
        let idx = cur.index();
        if idx >= slot_cap || inner.generations[idx] != cur.generation() {
            continue;
        }
        let (first_child, next_sib_push, tc_opt) = {
            let Some(node) = inner.nodes[idx].as_ref() else {
                continue;
            };
            let tc = if has_tmpl {
                match &node.data {
                    NodeData::Element {
                        template_contents, ..
                    } => *template_contents,
                    _ => None,
                }
            } else {
                None
            };
            (
                node.first_child,
                if cur == root { None } else { node.next_sibling },
                tc,
            )
        };

        let slot = &mut inner.fast_aux.node_realm_overrides[idx];
        let existing = *slot;
        if existing == REALM_OVERRIDE_NONE {
            *slot = src_rid;
            inner.fast_aux.node_realm_override_count += 1;
            added_src = added_src.saturating_add(1);
            any_changed = true;
        } else if existing == dst_rid {
            *slot = REALM_OVERRIDE_NONE;
            inner.fast_aux.node_realm_override_count -= 1;
            removed_dst = removed_dst.saturating_add(1);
            any_changed = true;
        }

        if let Some(ns) = next_sib_push {
            if sp < stack_buf.len() {
                stack_buf[sp] = ns;
                sp += 1;
            } else {
                overflow.push(ns);
            }
        }
        if has_shadow && let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
            if sp < stack_buf.len() {
                stack_buf[sp] = sr;
                sp += 1;
            } else {
                overflow.push(sr);
            }
        }
        if let Some(tc) = tc_opt {
            if sp < stack_buf.len() {
                stack_buf[sp] = tc;
                sp += 1;
            } else {
                overflow.push(tc);
            }
        }
        if let Some(fc) = first_child {
            if sp < stack_buf.len() {
                stack_buf[sp] = fc;
                sp += 1;
            } else {
                overflow.push(fc);
            }
        }
    }

    if added_src > 0 {
        inner.fast_aux.inc_realm_ref_by(src_rid, added_src);
    }
    if removed_dst > 0 {
        inner.fast_aux.dec_realm_ref_by(dst_rid, removed_dst);
    }
    if inner.fast_aux.node_realm_override_count == 0 {
        inner.fast_aux.node_realm_overrides.clear();
    }
    if any_changed {
        inner.fast_aux.realm_gen = inner.fast_aux.realm_gen.wrapping_add(1);
    }
}

#[inline]
pub(in super::super) fn note_orphan_attach_with_root(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    known_root: Option<NodeId>,
) {
    if inner.fast_aux.watched_roots_filter_active.get() && !inner.fast_aux.watched_roots_any.get() {
        return;
    }
    let dst_root = match known_root {
        Some(r) if inner.template_hosts_by_contents.is_empty() => r,
        _ => aux_root_of(inner, parent_id),
    };
    if dst_root != inner.document
        && inner.fast_aux.should_bump_orphan_attach(dst_root)
        && !inner.subdoc_roots.contains(&dst_root)
    {
        inner.fast_aux.detached_orphan_attach_gen =
            inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
    }
}

#[inline]
pub(in super::super) fn note_orphan_attach_inner(inner: &mut DomTreeInner, parent_id: NodeId) {
    note_orphan_attach_with_root(inner, parent_id, None);
}

#[inline]
pub(in super::super) fn on_node_detached(
    inner: &mut DomTreeInner,
    node_id: NodeId,
    parent_id: NodeId,
) {
    shadow::on_shadow_anc_node_detached(inner, parent_id, node_id);
    if inner.fast_aux.root_default_realms.is_empty() {
        return;
    }
    let src_rid = root_default_realm_of(inner, parent_id);
    if src_rid != 0 {
        inner.fast_aux.set_root_realm(node_id, src_rid);
    }
}

#[inline]
pub(in super::super) fn on_template_detached(
    inner: &mut DomTreeInner,
    contents_id: NodeId,
    host_id: NodeId,
) {
    if inner.fast_aux.root_default_realms.is_empty() {
        return;
    }
    let src_rid = root_default_realm_of(inner, host_id);
    if src_rid != 0 {
        inner.fast_aux.set_root_realm(contents_id, src_rid);
    }
}

#[inline]
pub(in super::super) fn on_nodes_detached(
    inner: &mut DomTreeInner,
    nodes: &[NodeId],
    parent_id: NodeId,
) {
    shadow::on_shadow_anc_nodes_detached(inner, parent_id, nodes);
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
pub(in super::super) fn on_node_attached_with_root(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    child_id: NodeId,
    connected: bool,
    known_dst_root: Option<NodeId>,
) {
    inner.fast_aux.bump_elem_tree();
    shadow::on_shadow_anc_node_attached(inner, parent_id, child_id);
    let has_realms = !inner.fast_aux.root_default_realms.is_empty();
    let watched_any = inner.fast_aux.watched_roots_any.get();
    if connected && !has_realms && !watched_any {
        return;
    }
    if watched_any && inner.fast_aux.may_be_watched_root_only(child_id) {
        inner.fast_aux.detached_orphan_attach_gen =
            inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
        if !has_realms {
            return;
        }
    }
    let need_orphan_check =
        !connected && (!inner.fast_aux.watched_roots_filter_active.get() || watched_any);
    if !need_orphan_check && !has_realms {
        return;
    }
    let dst_root = match known_dst_root {
        Some(r) if inner.template_hosts_by_contents.is_empty() => r,
        _ => aux_root_of(inner, parent_id),
    };
    if need_orphan_check
        && dst_root != inner.document
        && inner.fast_aux.should_bump_orphan_attach(dst_root)
        && !inner.subdoc_roots.contains(&dst_root)
    {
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
pub(in super::super) fn on_node_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    child_id: NodeId,
    connected: bool,
) {
    on_node_attached_with_root(inner, parent_id, child_id, connected, None);
}

#[inline]
pub(in super::super) fn on_nodes_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    children: &[NodeId],
    connected: bool,
) {
    if children.is_empty() {
        return;
    }
    shadow::on_shadow_anc_nodes_attached(inner, parent_id, children);
    let has_realms = !inner.fast_aux.root_default_realms.is_empty();
    let watched_any = inner.fast_aux.watched_roots_any.get();
    if connected && !has_realms && !watched_any {
        return;
    }
    let mut bumped_watch = false;
    if watched_any
        && children
            .iter()
            .any(|&c| inner.fast_aux.may_be_watched_root_only(c))
    {
        inner.fast_aux.detached_orphan_attach_gen =
            inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
        bumped_watch = true;
    }
    let need_orphan_check = !bumped_watch
        && !connected
        && (!inner.fast_aux.watched_roots_filter_active.get() || watched_any);
    if !need_orphan_check && !has_realms {
        return;
    }
    let dst_root = aux_root_of(inner, parent_id);
    if need_orphan_check
        && dst_root != inner.document
        && inner.fast_aux.should_bump_orphan_attach(dst_root)
        && !inner.subdoc_roots.contains(&dst_root)
    {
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
pub(in super::super) fn on_detached_fast_reparent(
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
pub(in super::super) fn on_fragment_spliced(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    frag_id: NodeId,
    first_k: NodeId,
    connected: bool,
) {
    shadow::on_shadow_anc_fragment_spliced(inner, parent_id, frag_id);
    let has_realms = !inner.fast_aux.root_default_realms.is_empty();
    let watched_any = inner.fast_aux.watched_roots_any.get();
    let need_orphan_check =
        !connected && (!inner.fast_aux.watched_roots_filter_active.get() || watched_any);
    if !need_orphan_check && !has_realms {
        return;
    }
    let dst_root = aux_root_of(inner, parent_id);
    if need_orphan_check
        && dst_root != inner.document
        && inner.fast_aux.should_bump_orphan_attach(dst_root)
        && !inner.subdoc_roots.contains(&dst_root)
    {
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
pub(in super::super) fn on_text_replaced(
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
pub(in super::super) fn on_node_freed_realm(inner: &mut DomTreeInner, id: NodeId) {
    if !inner.fast_aux.root_default_realms.is_empty() {
        inner.fast_aux.remove_root_realm(id);
    }
    if inner.fast_aux.node_realm_override_count != 0 {
        inner.fast_aux.remove_node_override(id);
    }
}

impl DomReadView<'_> {
    #[inline(always)]
    pub fn detached_orphan_attach_gen(&self) -> u64 {
        self.0.fast_aux.detached_orphan_attach_gen
    }

    #[inline(always)]
    pub fn note_watched_root(&self, root: NodeId) {
        self.0.fast_aux.note_watched_root(root);
    }

    #[inline]
    pub fn clear_watched_roots(&self) {
        self.0.fast_aux.clear_watched_roots();
    }

    #[inline]
    pub fn sync_watched_roots(&self, words: &[u64; WATCHED_ROOTS_WORDS]) {
        self.0.fast_aux.sync_watched_roots(words);
    }

    #[inline(always)]
    pub fn shadow_host_single(&self) -> Option<NodeId> {
        (self.0.shadow_roots_by_host.len() == 1)
            .then(|| *self.0.shadow_roots_by_host.keys().next().unwrap())
    }

    #[inline(always)]
    pub fn has_any_dom_realms(&self) -> bool {
        !self.0.fast_aux.root_default_realms.is_empty()
            || self.0.fast_aux.node_realm_override_count != 0
    }

    #[inline(always)]
    pub fn has_node_realm_overrides(&self) -> bool {
        self.0.fast_aux.node_realm_override_count != 0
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
        let idx = id.index();
        if self.0.fast_aux.node_realm_override_count != 0
            && self.0.generations.get(idx).copied() == Some(id.generation())
            && let Some(rid) = self.0.fast_aux.get_node_override_slot(idx)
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
        let idx = id.index();
        if self.0.fast_aux.node_realm_override_count != 0
            && self.0.generations.get(idx).copied() == Some(id.generation())
            && let Some(rid) = self.0.fast_aux.get_node_override_slot(idx)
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

impl DomTree {
    /// Single-borrow stamp `(elem_tree_gen, realm_gen, has_node_realm_overrides)`
    /// for live `HTMLCollection` Rust fast-cache validation (invariant under
    /// attribute, style, text, live-control, and dead-subtree GC sweeps).
    #[inline(always)]
    pub fn hc_fast_stamp(&self) -> (u64, u64, bool) {
        let inner = self.inner.borrow();
        (
            inner.fast_aux.elem_tree_gen,
            inner.fast_aux.realm_gen,
            inner.fast_aux.node_realm_override_count != 0,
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
        if !dirty_bits::is_live_slot(&inner, root_id) {
            return;
        }
        let tree_root = aux_root_of(&inner, root_id);
        if include_root && root_id == tree_root {
            inner.fast_aux.set_root_realm(root_id, rid);
            if inner.fast_aux.node_realm_override_count != 0 {
                let ids = collect_owned_subtree_ids(&inner, root_id, true);
                for id in ids {
                    inner.fast_aux.remove_node_override(id);
                }
            }
            return;
        }
        let root_rid = inner.fast_aux.root_default_realm_fast(tree_root);
        if !include_root && root_rid == rid {
            if inner.fast_aux.node_realm_override_count == 0 {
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
        if !dirty_bits::is_live_slot(&inner, id) {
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
}

#[cfg(test)]
mod watched_roots_tests {
    use super::super::super::DomTree;
    use diting_html5ever::local_name;

    #[test]
    fn watched_roots_filter_avoids_unwatched_orphan_churn_and_catches_all_watched_moves() {
        let tree = DomTree::new();
        let doc = tree.document();
        let body = tree.new_plain_html_element(local_name!("body"), false);
        tree.append_child(doc, body);

        // 1) Before any watched-root registration, standalone DomTree preserves legacy bumps.
        let legacy_frag = tree.new_plain_html_element(local_name!("div"), false);
        let legacy_child = tree.new_plain_html_element(local_name!("span"), false);
        let g0 = tree.read_view().detached_orphan_attach_gen();
        tree.append_child(legacy_frag, legacy_child);
        assert!(tree.read_view().detached_orphan_attach_gen() > g0);

        // 2) Register `watched_li` (with descendant `watched_div`) as a watched detached root.
        let watched_li = tree.new_plain_html_element(local_name!("li"), false);
        let watched_div = tree.new_plain_html_element(local_name!("div"), false);
        tree.append_child(watched_li, watched_div);
        tree.read_view().note_watched_root(watched_li);

        // Unwatched detached `buildFragment` div + child attach must NOT bump attach_gen!
        let g1 = tree.read_view().detached_orphan_attach_gen();
        let build_frag = tree.new_plain_html_element(local_name!("div"), false);
        let frag_li = tree.new_plain_html_element(local_name!("li"), false);
        tree.append_child(build_frag, frag_li);
        assert_eq!(
            tree.read_view().detached_orphan_attach_gen(),
            g1,
            "unwatched detached buildFragment attach must not invalidate UnarmedRootWatch epoch"
        );

        // 3) Attaching into a descendant of `watched_li` MUST bump attach_gen!
        let nested_child = tree.new_plain_html_element(local_name!("span"), false);
        tree.append_child(watched_div, nested_child);
        let g2 = tree.read_view().detached_orphan_attach_gen();
        assert!(
            g2 > g1,
            "attaching into descendant of watched root must bump attach_gen"
        );

        // 4) Re-attaching `watched_li` itself into an UNWATCHED detached parent MUST bump!
        let unwatched_parent = tree.new_plain_html_element(local_name!("section"), false);
        tree.append_child(unwatched_parent, watched_li);
        let g3 = tree.read_view().detached_orphan_attach_gen();
        assert!(
            g3 > g2,
            "attaching watched root itself into unwatched parent must bump attach_gen"
        );

        // 5) Re-attaching `watched_li` into connected `body` MUST also bump!
        tree.detach(watched_li);
        tree.append_child(body, watched_li);
        let g4 = tree.read_view().detached_orphan_attach_gen();
        assert!(
            g4 > g3,
            "attaching watched root into connected document must bump attach_gen"
        );

        // 6) Clearing watched roots suppresses further unwatched orphan bumps.
        tree.read_view().clear_watched_roots();
        let other_frag = tree.new_plain_html_element(local_name!("div"), false);
        let other_child = tree.new_plain_html_element(local_name!("p"), false);
        tree.append_child(other_frag, other_child);
        assert_eq!(tree.read_view().detached_orphan_attach_gen(), g4);
    }
}
