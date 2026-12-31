//! Branch-minimal fast paths for `wrapper_demote_subtrees_inner`,
//! `has_live_in_subtree_view`, and zero-`Local::new` template instantiation.
//!
//! Both the clean `plain_fast` path and the multi-suite `general` path (when
//! `has_shadow || has_tmpl || has_cr` from earlier suites) hoist `dense` and
//! `live_bits` slices, use a stack-allocated `[NodeId; 32]` DFS stack instead
//! of parent-re-fetching `step_preorder`, and reject non-shadow elements in
//! O(1) via `ShadowHostCheck` (slot range + 256-bit Bloom).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use v8::Local;

use super::super::table::iframe_fast::with_fast_realm_mut;
use super::super::table::{
    DENSE_SLOT_CAP, DomWrapperTable, PendingGcQueue, UnarmedRootWatch, WrapperSlot,
    drain_pending_gc, fast_ptrs_from_iso, sync_isolate_fast_ptrs, with_wrappers_ref,
    with_wrappers_ref_mut,
};

/// Minimal non-cryptographic Fx-style hasher for internal `i32` node-ID maps
/// and sets (avoids SipHash-1-3 overhead on `doc_root_nids`, `iframe_roots`,
/// and `drain_pending_gc_for_state` sweeps).
#[derive(Default)]
pub(crate) struct FxIntHasher(u64);

impl Hasher for FxIntHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }
    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.0 = (self.0.rotate_left(5) ^ (i as u32 as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

pub(crate) type FxIntSet = HashSet<i32, BuildHasherDefault<FxIntHasher>>;
pub(in super::super) type FxIntMap<V> = HashMap<i32, V, BuildHasherDefault<FxIntHasher>>;

pub(super) struct PooledCheckedRoots<'a> {
    pub(super) set: FxIntSet,
    pool: &'a RefCell<FxIntSet>,
}

impl<'a> PooledCheckedRoots<'a> {
    #[inline]
    pub(super) fn take(pool: &'a RefCell<FxIntSet>, hint: usize) -> Self {
        let mut set = pool
            .try_borrow_mut()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default();
        if set.capacity() < hint {
            set.reserve(hint);
        }
        Self { set, pool }
    }
}

impl Drop for PooledCheckedRoots<'_> {
    fn drop(&mut self) {
        self.set.clear();
        if self.set.capacity() > 4096 {
            self.set.shrink_to(1024);
        }
        let set = std::mem::take(&mut self.set);
        if let Ok(mut b) = self.pool.try_borrow_mut()
            && b.capacity() < set.capacity()
        {
            *b = set;
        }
    }
}

/// Single-`IsolateFastPtrs`-lookup wrapper insertion (replaces 4× `get_data(0)`
/// and 3× `RefCell::borrow` in `wrapper_insert_impl`) with O(1) `WatchRootBloom`
/// filtering so wrapping children inside unwatched detached trees (e.g.
/// `DOMParser` results) does not invalidate `UnarmedRootWatch` epochs.
#[inline]
pub(in super::super) fn wrapper_insert_fast(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
    strong: bool,
) {
    if fast_ptrs_from_iso(scope).is_none() {
        sync_isolate_fast_ptrs(scope);
    }
    let handled = with_fast_realm_mut(scope, |scope, st| {
        if st.dom_wrappers.borrow().has_pending_gc_auto() {
            let _ = super::drain_pending_gc_for_state(st);
        }
        let bump_child = if strong || !st.dom_wrappers.borrow().pending_gc.has_watches.get() {
            false
        } else if nid < 0 {
            true
        } else {
            let root_opt = st.dom_tree.borrow().as_ref().map(|dom| {
                let rv = dom.read_view();
                if !rv.has_parent_or_host(diting_dom::NodeId::new(nid as u32)) {
                    -1
                } else {
                    super::dom_subtree_root_in_view(
                        &rv,
                        nid,
                        rv.has_shadow_roots(),
                        rv.has_template_hosts(),
                    )
                }
            });
            match root_opt {
                None => true,
                Some(r) if r < 0 => false,
                Some(r) => st
                    .dom_wrappers
                    .borrow()
                    .pending_gc
                    .watch_bloom
                    .may_contain(r),
            }
        };
        let mut t = st.dom_wrappers.borrow_mut();
        if strong {
            t.insert_strong(scope, nid, obj);
        } else {
            t.insert_weak_raw(scope, nid, obj, bump_child);
        }
    });
    if handled.is_none() {
        wrapper_insert_slow(scope, nid, obj, strong);
    }
}

#[cold]
#[inline(never)]
fn wrapper_insert_slow(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
    strong: bool,
) {
    if with_wrappers_ref(scope, |tbl| tbl.borrow().has_pending_gc_auto()) == Some(true) {
        drain_pending_gc(scope);
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if strong {
            t.insert_strong(scope, nid, obj);
        } else {
            let bump_child = t.pending_gc.has_watches.get();
            t.insert_weak_raw(scope, nid, obj, bump_child);
        }
    });
}

#[derive(Clone, Copy)]
pub(super) enum ShadowHostCheck {
    Empty,
    Single(diting_dom::NodeId),
    Bloom {
        min_slot: u32,
        max_slot: u32,
        bits: [u64; 4],
    },
    Full,
}

impl ShadowHostCheck {
    #[inline]
    pub(super) fn from_view(
        view: &diting_dom::DomReadView<'_>,
        has_shadow: bool,
        worth_bloom: bool,
    ) -> Self {
        if !has_shadow {
            return Self::Empty;
        }
        if let Some(h) = view.shadow_host_single() {
            return Self::Single(h);
        }
        if let Some((min_slot, max_slot, bits)) = view.shadow_host_bloom(worth_bloom) {
            Self::Bloom {
                min_slot,
                max_slot,
                bits,
            }
        } else {
            Self::Full
        }
    }

    #[inline(always)]
    pub(super) fn may_contain(self, id: diting_dom::NodeId) -> bool {
        match self {
            Self::Empty => false,
            Self::Single(h) => h == id,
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
            Self::Full => true,
        }
    }
}

const HOT_IF_TAG_CAP: usize = 32;

/// Compact L1-hot single-iframe HTML tag template cache owned by `DomWrapperTable`.
///
/// Eliminates repeated `realm_dense -> ctx_templates -> html_tag_templates`
/// pointer chases when wrapping elements inside an active `<iframe>`. Every
/// non-null pointer in `ptrs` / `ctx_ptr` is backed by a live `v8::Global` in
/// `owners` / `ctx_owner` (zero UAF even across disposal), and `clear()` drops
/// all globals on `insert_iframe_root` / `remove_iframe_root` / `clear()`
/// (zero cross-iteration memory retention).
pub(in super::super) struct HotIframeTmplCache {
    root_nid: i32,
    rid: u32,
    ctx_ptr: *const v8::Context,
    ptrs: [*const v8::ObjectTemplate; HOT_IF_TAG_CAP],
    /// 1-based index into `owners` for `Local::new` callers (0 = miss).
    owner_idx: [u8; HOT_IF_TAG_CAP],
    ctx_owner: Option<v8::Global<v8::Context>>,
    owners: Vec<v8::Global<v8::ObjectTemplate>>,
}

impl HotIframeTmplCache {
    pub(in super::super) const fn new() -> Self {
        Self {
            root_nid: -1,
            rid: 0,
            ctx_ptr: std::ptr::null(),
            ptrs: [std::ptr::null(); HOT_IF_TAG_CAP],
            owner_idx: [0; HOT_IF_TAG_CAP],
            ctx_owner: None,
            owners: Vec::new(),
        }
    }

    pub(in super::super) fn clear(&mut self) {
        if self.root_nid == -1 && self.owners.is_empty() && self.ctx_owner.is_none() {
            return;
        }
        self.root_nid = -1;
        self.rid = 0;
        self.ctx_ptr = std::ptr::null();
        self.ptrs = [std::ptr::null(); HOT_IF_TAG_CAP];
        self.owner_idx = [0; HOT_IF_TAG_CAP];
        self.ctx_owner = None;
        self.owners.clear();
    }

    fn insert(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        root_nid: i32,
        rid: u32,
        tag_id: u8,
        tmpl_global: &v8::Global<v8::ObjectTemplate>,
    ) -> *const v8::ObjectTemplate {
        let cur_ctx = scope.get_current_context();
        let ctx_matches = !self.ctx_ptr.is_null()
            // SAFETY: `self.ctx_ptr` points to `self.ctx_owner`, a live
            // `v8::Global<v8::Context>` owned by this cache in `scope`'s isolate.
            && unsafe { &*self.ctx_ptr } == &*cur_ctx;
        if self.root_nid != root_nid || self.rid != rid || !ctx_matches {
            self.clear();
            let g_ctx = v8::Global::new(scope, cur_ctx);
            // SAFETY: `g_ctx` was just created in `scope`; its GlobalHandles
            // slot address stays fixed until `g_ctx` is dropped in `clear()`.
            self.ctx_ptr = unsafe { g_ctx.open(scope) as *const v8::Context };
            self.ctx_owner = Some(g_ctx);
            self.root_nid = root_nid;
            self.rid = rid;
        }
        let idx = tag_id as usize;
        if !self.ptrs[idx].is_null() {
            return self.ptrs[idx];
        }
        let loc = Local::new(scope, tmpl_global);
        let g_tmpl = v8::Global::new(scope, loc);
        // SAFETY: `g_tmpl` was just created in `scope`; its GlobalHandles
        // slot address stays fixed until dropped in `clear()`.
        let own_ptr = unsafe { g_tmpl.open(scope) as *const v8::ObjectTemplate };
        self.owners.push(g_tmpl);
        self.ptrs[idx] = own_ptr;
        self.owner_idx[idx] = self.owners.len() as u8;
        own_ptr
    }
}

impl DomWrapperTable {
    #[inline(always)]
    pub(in super::super) fn single_v8_ctx_fast(&self) -> bool {
        !self.has_child_iframes
            && !self.has_membrane_objects
            && !self.fast_ptrs.multi_realm.get()
            && self.fast_ptrs.alive.get()
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn resolve_wrap_template_entry(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        tag_id: u8,
        leaf_slot: Option<usize>,
        in_main_doc: bool,
        root_nid: i32,
        dom_rid: u32,
    ) -> Option<(
        &v8::Global<v8::ObjectTemplate>,
        *const v8::ObjectTemplate,
        bool,
    )> {
        let tbl_rid = self.creation_realms.node_realm(nid);
        let creation_rid = if tbl_rid != 0 { tbl_rid } else { dom_rid };
        let in_iframe_root = !in_main_doc && root_nid >= 0 && self.is_iframe_root(root_nid);
        let is_strong = in_main_doc || in_iframe_root;
        let (g, ptr) = if creation_rid != 0 {
            let single_ctx = self.single_v8_ctx_fast();
            if let Some(ls) = leaf_slot {
                self.creation_realms
                    .cached_leaf_entry(scope, creation_rid, ls, single_ctx)?
            } else {
                self.creation_realms.cached_html_tag_entry(
                    scope,
                    creation_rid,
                    tag_id,
                    single_ctx,
                )?
            }
        } else if !in_iframe_root {
            if let Some(ls) = leaf_slot {
                self.leaf_dom_templates
                    .get(ls)
                    .and_then(|o| o.as_ref())
                    .map(|(g, _, p)| (g, *p))?
            } else {
                let idx = tag_id.checked_sub(1)? as usize;
                self.html_tag_templates
                    .get(idx)
                    .and_then(|o| o.as_ref())
                    .map(|(g, _, p)| (g, *p))?
            }
        } else {
            return None;
        };
        Some((g, ptr, is_strong))
    }

    #[cold]
    #[inline(never)]
    fn resolve_wrap_template_ptr_iframe_miss(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        tag_id: u8,
        root_nid: i32,
        rid: u32,
    ) -> Option<(*const v8::ObjectTemplate, bool)> {
        let (g, ptr, is_strong) =
            self.resolve_wrap_template_entry(scope, nid, tag_id, None, false, root_nid, rid)?;
        if is_strong {
            let own_ptr = self
                .hot_iframe_tmpls
                .borrow_mut()
                .insert(scope, root_nid, rid, tag_id, g);
            return Some((own_ptr, true));
        }
        Some((ptr, is_strong))
    }

    /// Mutable zero-nested-`RefCell` variant of [`Self::resolve_hc_elem_template_ptr`]
    /// for callers that already hold `&mut DomWrapperTable` (e.g. `hc_idx_simple_fast`),
    /// indexing `hot_iframe_tmpls.get_mut()` directly and skipping `node_realm(nid)`
    /// when `creation_realms` has zero per-node overrides.
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(crate) fn resolve_hc_elem_template_ptr_mut(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        tag_id: u8,
        root_nid: i32,
        dom_rid: u32,
    ) -> Option<(*const v8::ObjectTemplate, bool)> {
        if root_nid >= 0
            && root_nid == self.single_iframe_root
            && (tag_id as usize) < HOT_IF_TAG_CAP
        {
            let rid = if self.creation_realms.has_any_tracked_nodes_or_attrs() {
                let tbl_rid = self.creation_realms.node_realm(nid);
                if tbl_rid != 0 { tbl_rid } else { dom_rid }
            } else {
                dom_rid
            };
            if rid != 0 {
                let single_ctx = self.single_v8_ctx_fast();
                let c = self.hot_iframe_tmpls.get_mut();
                if c.root_nid == root_nid && c.rid == rid && !c.ctx_ptr.is_null() {
                    let p = c.ptrs[tag_id as usize];
                    if !p.is_null() {
                        if single_ctx {
                            return Some((p, true));
                        }
                        let cur_ctx = scope.get_current_context();
                        // SAFETY: `c.ctx_ptr` points to `c.ctx_owner`, live in this isolate.
                        if unsafe { &*c.ctx_ptr } == &*cur_ctx {
                            return Some((p, true));
                        }
                    }
                }
                return self
                    .resolve_wrap_template_ptr_iframe_miss(scope, nid, tag_id, root_nid, rid);
            }
        }
        self.resolve_wrap_template_entry(scope, nid, tag_id, None, false, root_nid, dom_rid)
            .map(|(_, ptr, is_strong)| (ptr, is_strong))
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_wrap_template_ptr_inner(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        tag_id: u8,
        leaf_slot: Option<usize>,
        in_main_doc: bool,
        root_nid: i32,
        dom_rid: u32,
    ) -> Option<(*const v8::ObjectTemplate, bool)> {
        if leaf_slot.is_none()
            && !in_main_doc
            && root_nid >= 0
            && root_nid == self.single_iframe_root
            && (tag_id as usize) < HOT_IF_TAG_CAP
        {
            let tbl_rid = self.creation_realms.node_realm(nid);
            let rid = if tbl_rid != 0 { tbl_rid } else { dom_rid };
            if rid != 0 {
                let hit = {
                    let c = self.hot_iframe_tmpls.borrow();
                    if c.root_nid == root_nid && c.rid == rid && !c.ctx_ptr.is_null() {
                        let p = c.ptrs[tag_id as usize];
                        if !p.is_null() {
                            let cur_ctx = scope.get_current_context();
                            // SAFETY: `c.ctx_ptr` points to `c.ctx_owner`, live in this isolate.
                            if unsafe { &*c.ctx_ptr } == &*cur_ctx {
                                Some(p)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(p) = hit {
                    return Some((p, true));
                }
                return self
                    .resolve_wrap_template_ptr_iframe_miss(scope, nid, tag_id, root_nid, rid);
            }
        }
        self.resolve_wrap_template_entry(
            scope,
            nid,
            tag_id,
            leaf_slot,
            in_main_doc,
            root_nid,
            dom_rid,
        )
        .map(|(_, ptr, is_strong)| (ptr, is_strong))
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_wrap_template_inner<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        nid: i32,
        tag_id: u8,
        leaf_slot: Option<usize>,
        in_main_doc: bool,
        root_nid: i32,
        dom_rid: u32,
    ) -> Option<(Local<'s, v8::ObjectTemplate>, bool)> {
        if leaf_slot.is_none()
            && !in_main_doc
            && root_nid >= 0
            && root_nid == self.single_iframe_root
            && (tag_id as usize) < HOT_IF_TAG_CAP
        {
            let tbl_rid = self.creation_realms.node_realm(nid);
            let rid = if tbl_rid != 0 { tbl_rid } else { dom_rid };
            if rid != 0 {
                let hit = {
                    let c = self.hot_iframe_tmpls.borrow();
                    if c.root_nid == root_nid && c.rid == rid && !c.ctx_ptr.is_null() {
                        let slot = c.owner_idx[tag_id as usize];
                        if slot != 0 {
                            let cur_ctx = scope.get_current_context();
                            // SAFETY: `c.ctx_ptr` points to `c.ctx_owner`, live in this isolate.
                            if unsafe { &*c.ctx_ptr } == &*cur_ctx {
                                Some(Local::new(scope, &c.owners[(slot - 1) as usize]))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(loc) = hit {
                    return Some((loc, true));
                }
            }
        }
        let (g, _, is_strong) = self.resolve_wrap_template_entry(
            scope,
            nid,
            tag_id,
            leaf_slot,
            in_main_doc,
            root_nid,
            dom_rid,
        )?;
        Some((Local::new(scope, g), is_strong))
    }
}

/// Single-borrow template + strength resolver for [`dom_wrap_sel::wrap_nid_fast`].
#[inline]
pub(crate) fn resolve_fast_wrap_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    tag_id: u8,
    leaf_slot: Option<usize>,
    in_main_doc: bool,
    root_nid: i32,
) -> Option<(Local<'s, v8::ObjectTemplate>, bool)> {
    super::super::table::iframe_fast::with_fast_realm_mut(scope, |scope, st| {
        let cr_active = st.dom_wrappers.borrow().creation_realms.is_active();
        let dom_rid = if cr_active {
            st.dom_tree.borrow().as_ref().map_or(0, |d| {
                let rv = d.read_view();
                let id = diting_dom::NodeId::new(nid as u32);
                if root_nid >= 0 {
                    rv.effective_node_realm_with_root(id, diting_dom::NodeId::new(root_nid as u32))
                } else {
                    rv.effective_node_realm(id)
                }
            })
        } else {
            0
        };
        st.dom_wrappers.borrow().resolve_wrap_template_inner(
            scope,
            nid,
            tag_id,
            leaf_slot,
            in_main_doc,
            root_nid,
            dom_rid,
        )
    })
    .flatten()
}

/// Allocate a packed 3-field native DOM wrapper directly from a cached
/// `*const v8::ObjectTemplate` (fixed persistent-handle slot owned by
/// `DomWrapperTable` / `CreationRealmRegistry`), skipping per-call `Local::new`
/// (`assert_match_isolate` TLS + `v8__Local__New` FFI + HandleScope slot).
///
/// # Safety
/// `tmpl_ptr` must come from a live `v8::Global<v8::ObjectTemplate>` hosted in
/// `scope`'s isolate whose backing template was built by `build_dom_obj_template`
/// (no JS callbacks/interceptors, so `new_instance` cannot re-enter or drop the
/// owning `DomWrapperTable`).
#[inline]
pub(crate) unsafe fn alloc_dom_node_from_template_ptr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tmpl_ptr: *const v8::ObjectTemplate,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    // SAFETY: Caller guarantees `tmpl_ptr` points to a live persistent slot in
    // this isolate built by `build_dom_obj_template`.
    let obj = unsafe { &*tmpl_ptr }.new_instance(scope)?;
    super::super::stamp_dom_packed(obj, (nid >= 0).then_some(nid), brand_flags);
    Some(obj)
}

#[inline(always)]
fn demote_dense_slot_inline(
    scope: &mut v8::PinScope<'_, '_>,
    dense: &mut [Option<(i32, WrapperSlot)>],
    live_bits: &mut [u64],
    idx: usize,
    n: i32,
) -> (bool, bool) {
    debug_assert!(idx < dense.len() && (idx >> 6) < live_bits.len());
    // SAFETY: Caller verified `live_bits` bit `idx` is set, which guarantees `idx < dense.len()`.
    let cell = unsafe { dense.get_unchecked_mut(idx) };
    let Some((sn, slot)) = cell.as_mut() else {
        return (false, false);
    };
    if *sn != n {
        return (false, false);
    }
    match slot {
        WrapperSlot::Strong(g) => {
            let w = v8::Weak::new(scope, &*g);
            *slot = WrapperSlot::Weak(w);
            (true, true)
        }
        WrapperSlot::Weak(w) => {
            if w.is_empty() {
                *cell = None;
                // SAFETY: `(idx >> 6) < live_bits.len()`.
                unsafe {
                    *live_bits.get_unchecked_mut(idx >> 6) &= !(1u64 << (idx & 63));
                }
                (false, false)
            } else {
                (true, true)
            }
        }
        WrapperSlot::WeakArmed(w) => {
            if w.is_empty() {
                *cell = None;
                // SAFETY: `(idx >> 6) < live_bits.len()`.
                unsafe {
                    *live_bits.get_unchecked_mut(idx >> 6) &= !(1u64 << (idx & 63));
                }
                (false, false)
            } else {
                (true, false)
            }
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn check_live_node_in_scan(
    t: &mut DomWrapperTable,
    live_words: usize,
    has_overflow: bool,
    pinned: Option<&HashSet<i32>>,
    arm_survivors: bool,
    raw_u: u32,
    found_live: &mut bool,
    visited_out: &mut Option<&mut Vec<i32>>,
) -> bool {
    let n = raw_u as i32;
    let idx = (raw_u as usize) & 0x00FF_FFFF;
    let w = idx >> 6;
    if w < live_words && (t.live_bits[w] & (1u64 << (idx & 63))) != 0 {
        if t.check_dense_slot(idx, n, arm_survivors) {
            if !arm_survivors {
                return true;
            }
            *found_live = true;
        }
    } else if has_overflow && idx >= DENSE_SLOT_CAP && t.is_live_or_arm_overflow(n, arm_survivors) {
        if !arm_survivors {
            return true;
        }
        *found_live = true;
    }
    if !*found_live && pinned.is_some_and(|p| p.contains(&n)) {
        if !arm_survivors {
            return true;
        }
        *found_live = true;
    }
    if !*found_live && let Some(out) = visited_out.as_deref_mut() {
        out.push(n);
    }
    false
}

/// Stack-buffered preorder live-wrapper scan over an already-borrowed
/// `DomReadView` using L1-hot `live_bits` checks and `ShadowHostCheck`.
#[allow(clippy::too_many_arguments)]
pub(super) fn has_live_in_subtree_fast(
    t: &mut DomWrapperTable,
    view: &diting_dom::DomReadView<'_>,
    root: i32,
    pinned: Option<&HashSet<i32>>,
    has_shadow: bool,
    has_tmpl: bool,
    shadow_check: ShadowHostCheck,
    arm_survivors: bool,
    mut visited_out: Option<&mut Vec<i32>>,
) -> bool {
    if root < 0 {
        return false;
    }
    let root_id = diting_dom::NodeId::new(root as u32);
    let has_overflow = !t.overflow.is_empty();
    let live_words = t.live_bits.len();
    let cap = view.node_slot_count().min(200_000);
    let mut steps = 0usize;
    let mut dfs_buf = [std::mem::MaybeUninit::<diting_dom::NodeId>::uninit(); 32];
    let mut dfs_overflow: Vec<diting_dom::NodeId> = Vec::new();
    let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
    let mut next_sub_root = Some(root_id);
    let mut found_live = false;

    while let Some(sub_root) = next_sub_root {
        steps += 1;
        if steps > cap {
            return found_live;
        }
        if check_live_node_in_scan(
            t,
            live_words,
            has_overflow,
            pinned,
            arm_survivors,
            sub_root.raw(),
            &mut found_live,
            &mut visited_out,
        ) {
            return true;
        }
        if let Some(sr_node) = view.get(sub_root) {
            collect_node_shadow_tmpl(
                view,
                sub_root,
                sr_node,
                has_shadow,
                has_tmpl,
                shadow_check,
                None,
                &mut extra_roots,
            );
            if let Some(first_ch) = sr_node.first_child.filter(|&c| c != sub_root) {
                let mut cur = first_ch;
                let mut sp = 0usize;
                dfs_overflow.clear();
                loop {
                    steps += 1;
                    if steps > cap {
                        return found_live;
                    }
                    if check_live_node_in_scan(
                        t,
                        live_words,
                        has_overflow,
                        pinned,
                        arm_survivors,
                        cur.raw(),
                        &mut found_live,
                        &mut visited_out,
                    ) {
                        return true;
                    }
                    let next_opt = if let Some(cn) = view.get(cur) {
                        collect_node_shadow_tmpl(
                            view,
                            cur,
                            cn,
                            has_shadow,
                            has_tmpl,
                            shadow_check,
                            None,
                            &mut extra_roots,
                        );
                        step_dfs_buf(cur, cn, &mut dfs_buf, &mut sp, &mut dfs_overflow)
                    } else {
                        pop_dfs_buf(&dfs_buf, &mut sp, &mut dfs_overflow)
                    };
                    let Some(next) = next_opt else { break };
                    cur = next;
                }
            }
        }
        next_sub_root = extra_roots.pop();
    }
    found_live
}

/// Specialized plain-subtree demotion & synchronous leaf/unwrapped reclamation
/// when `!has_shadow && !has_tmpl && !has_overflow && !has_cr && has_wrappers`.
///
/// Hoists `live_bits` and `dense` slices out of the per-node loop and uses a
/// stack-allocated `[NodeId; 32]` DFS stack instead of `step_preorder` parent
/// re-fetches, turning unwrapped nodes into a single bitmask check.
#[allow(clippy::too_many_arguments)]
pub(super) fn wrapper_demote_subtrees_plain_fast(
    scope: &mut v8::PinScope<'_, '_>,
    t: &mut DomWrapperTable,
    view: &diting_dom::DomReadView<'_>,
    pg: &PendingGcQueue,
    roots: &[i32],
    doc_nid: i32,
    can_reclaim: bool,
    cap: usize,
    wrap_epoch: u64,
    attach_epoch: u64,
    roots_to_free: &mut Vec<diting_dom::NodeId>,
    u_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
    uw_guard: &mut Option<std::cell::RefMut<'_, Vec<UnarmedRootWatch>>>,
    uwn_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
    q_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
) -> bool {
    let mut need_sentinel = false;
    let mut unarmed_pushed = 0usize;
    let mut any_watch_added = false;
    let mut dfs_buf = [std::mem::MaybeUninit::<diting_dom::NodeId>::uninit(); 32];
    let mut dfs_overflow: Vec<diting_dom::NodeId> = Vec::new();
    let live_words = t.live_bits.len();
    let single_if = t.single_iframe_root;
    let single_doc = t.single_doc_root;
    let nodes = view.raw_nodes_slice();
    let mut u_vec = u_guard.as_deref_mut();
    let mut uw_vec = uw_guard.as_deref_mut();
    let mut uwn_vec = uwn_guard.as_deref_mut();
    let mut q_vec = q_guard.as_deref_mut();
    if roots.len() >= 8 {
        if let Some(uwn) = uwn_vec.as_deref_mut() {
            let want = (roots.len() * 4).min(2048);
            if uwn.capacity() < uwn.len() + want {
                uwn.reserve(want);
            }
        }
        if let Some(uw) = uw_vec.as_deref_mut() {
            let want = roots.len().min(512);
            if uw.capacity() < uw.len() + want {
                uw.reserve(want);
            }
        }
    }

    for &r in roots {
        if r < 0 {
            continue;
        }
        let root_id = diting_dom::NodeId::new(r as u32);
        let Some(root_node) = view.get(root_id) else {
            continue;
        };
        let is_if_root = if single_if >= 0 {
            r == single_if
        } else {
            single_if == -2 && t.iframe_roots.contains(&r)
        };
        let root_plain_no_st = r != doc_nid && !is_if_root && root_node.parent.is_none();
        let root_plain_detached = can_reclaim && root_plain_no_st;

        // Fast leaf bypass (all leaves — Text, Comment, void/empty Elements —
        // since `!has_shadow && !has_tmpl`).
        if root_node.first_child.is_none() {
            let r_idx = (r as usize) & 0x00FF_FFFF;
            let rw = r_idx >> 6;
            let (live, unarmed) =
                if rw < live_words && (t.live_bits[rw] & (1u64 << (r_idx & 63))) != 0 {
                    demote_dense_slot_inline(scope, &mut t.dense, &mut t.live_bits, r_idx, r)
                } else {
                    (false, false)
                };
            if !live {
                if root_plain_detached {
                    if single_doc == r || single_doc == -2 {
                        t.remove_doc_root_nid(r);
                    }
                    roots_to_free.push(root_id);
                } else if let Some(q) = q_vec.as_deref_mut() {
                    q.push(r);
                }
            } else if unarmed {
                need_sentinel = true;
                if root_plain_no_st && let Some(uw) = uw_vec.as_deref_mut() {
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: 0,
                        len: 0,
                        scav_age: 0,
                        major_age: 0,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.watch_bloom.note_unarmed(r);
                    view.note_watched_root(root_id);
                    unarmed_pushed += 1;
                    any_watch_added = true;
                } else if let Some(u) = u_vec.as_deref_mut() {
                    u.push(r);
                    unarmed_pushed += 1;
                }
            }
            continue;
        }

        let mut root_has_live = false;
        let mut root_needs_unarmed = false;
        let mut steps = 1usize;
        let watch_start = uwn_vec.as_deref().map_or(0, Vec::len);

        // Split-borrow `dense` and `live_bits` across the entire subtree walk.
        // Only strict live descendants are pushed into `uwn` (since `w.root` is
        // already stored on `UnarmedRootWatch` and checked first on drain).
        {
            let dense = t.dense.as_mut_slice();
            let live_bits = t.live_bits.as_mut_slice();
            let mut uwn_push = if root_plain_no_st {
                uwn_vec.as_deref_mut()
            } else {
                None
            };
            let r_idx = (r as usize) & 0x00FF_FFFF;
            let rw = r_idx >> 6;
            if rw < live_words && (live_bits[rw] & (1u64 << (r_idx & 63))) != 0 {
                let (live, unarmed) = demote_dense_slot_inline(scope, dense, live_bits, r_idx, r);
                if live {
                    root_has_live = true;
                    root_needs_unarmed |= unarmed;
                }
            }

            if let Some(first_ch) = root_node.first_child.filter(|&c| c != root_id) {
                let mut cur = first_ch;
                let mut sp = 0usize;
                dfs_overflow.clear();
                loop {
                    steps += 1;
                    if steps > cap {
                        root_has_live = true;
                        root_needs_unarmed = true;
                        break;
                    }
                    let raw_u = cur.raw();
                    let idx = (raw_u as usize) & 0x00FF_FFFF;
                    let w = idx >> 6;
                    if w < live_words && (live_bits[w] & (1u64 << (idx & 63))) != 0 {
                        let (live, unarmed) =
                            demote_dense_slot_inline(scope, dense, live_bits, idx, raw_u as i32);
                        if live {
                            root_has_live = true;
                            root_needs_unarmed |= unarmed;
                            if let Some(uwn) = uwn_push.as_deref_mut() {
                                uwn.push(raw_u as i32);
                            }
                        }
                    }
                    let next_opt = if let Some(Some(cn)) = nodes.get(idx) {
                        step_dfs_buf(cur, cn, &mut dfs_buf, &mut sp, &mut dfs_overflow)
                    } else {
                        pop_dfs_buf(&dfs_buf, &mut sp, &mut dfs_overflow)
                    };
                    let Some(next) = next_opt else { break };
                    cur = next;
                }
            }
        }

        let mut kept_watch = false;
        if root_has_live {
            let wn_len = uwn_vec.as_deref().map_or(0, |v| v.len() - watch_start);
            if root_needs_unarmed {
                need_sentinel = true;
                if root_plain_no_st
                    && steps <= cap
                    && uwn_vec.is_some()
                    && let Some(uw) = uw_vec.as_deref_mut()
                {
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: watch_start as u32,
                        len: wn_len as u32,
                        scav_age: 0,
                        major_age: 0,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.watch_bloom.note_unarmed(r);
                    view.note_watched_root(root_id);
                    unarmed_pushed += 1;
                    any_watch_added = true;
                    kept_watch = true;
                } else if let Some(u) = u_vec.as_deref_mut() {
                    u.push(r);
                    unarmed_pushed += 1;
                }
            }
        } else if root_plain_detached {
            if single_doc == r || single_doc == -2 {
                t.remove_doc_root_nid(r);
            }
            roots_to_free.push(root_id);
        } else if let Some(q) = q_vec.as_deref_mut() {
            q.push(r);
        }
        if !kept_watch && let Some(uwn) = uwn_vec.as_deref_mut() {
            uwn.truncate(watch_start);
        }
    }
    if unarmed_pushed > 0 {
        pg.note_unarmed_pushed(unarmed_pushed);
    }
    if any_watch_added {
        pg.has_watches.set(true);
    }
    need_sentinel
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn collect_node_shadow_tmpl(
    view: &diting_dom::DomReadView<'_>,
    id: diting_dom::NodeId,
    node: &diting_dom::tree::Node,
    has_shadow: bool,
    has_tmpl: bool,
    shadow_check: ShadowHostCheck,
    plain_flags: Option<(&mut bool, &mut bool)>,
    extra_roots: &mut Vec<diting_dom::NodeId>,
) {
    if !(has_shadow || has_tmpl) {
        return;
    }
    let diting_dom::NodeData::Element {
        template_contents, ..
    } = &node.data
    else {
        return;
    };
    let mut touched = false;
    if has_shadow
        && shadow_check.may_contain(id)
        && let Some(sr) = view.shadow_root(id)
    {
        extra_roots.push(sr);
        touched = true;
    }
    if has_tmpl && let Some(tc) = template_contents {
        extra_roots.push(*tc);
        touched = true;
    }
    if touched && let Some((a, b)) = plain_flags {
        *a = false;
        *b = false;
    }
}

#[inline(always)]
fn pop_dfs_buf(
    dfs_buf: &[std::mem::MaybeUninit<diting_dom::NodeId>; 32],
    sp: &mut usize,
    dfs_overflow: &mut Vec<diting_dom::NodeId>,
) -> Option<diting_dom::NodeId> {
    if *sp == dfs_buf.len() && !dfs_overflow.is_empty() {
        dfs_overflow.pop()
    } else if *sp > 0 {
        *sp -= 1;
        // SAFETY: `*sp` only increments after `dfs_buf[*sp].write(ns)`.
        Some(unsafe { dfs_buf[*sp].assume_init() })
    } else {
        None
    }
}

#[inline(always)]
fn step_dfs_buf(
    cur: diting_dom::NodeId,
    cn: &diting_dom::tree::Node,
    dfs_buf: &mut [std::mem::MaybeUninit<diting_dom::NodeId>; 32],
    sp: &mut usize,
    dfs_overflow: &mut Vec<diting_dom::NodeId>,
) -> Option<diting_dom::NodeId> {
    if let Some(fc) = cn.first_child
        && fc != cur
    {
        if let Some(ns) = cn.next_sibling
            && ns != cur
        {
            if *sp < dfs_buf.len() {
                dfs_buf[*sp].write(ns);
                *sp += 1;
            } else {
                dfs_overflow.push(ns);
            }
        }
        return Some(fc);
    }
    if let Some(ns) = cn.next_sibling
        && ns != cur
    {
        return Some(ns);
    }
    pop_dfs_buf(dfs_buf, sp, dfs_overflow)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn demote_general_one_node<const FAST_DENSE: bool>(
    scope: &mut v8::PinScope<'_, '_>,
    t: &mut DomWrapperTable,
    raw_u: u32,
    fl: &GeneralSubtreeFlags,
    root_plain_detached: bool,
    push_uwn: bool,
    root_has_live: &mut bool,
    root_needs_unarmed: &mut bool,
    cr_buf: &mut Vec<i32>,
    uwn_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
) {
    let n = raw_u as i32;
    let idx = (raw_u as usize) & 0x00FF_FFFF;
    let (live, unarmed) = if FAST_DENSE {
        let w = idx >> 6;
        if w < fl.live_words && (t.live_bits[w] & (1u64 << (idx & 63))) != 0 {
            demote_dense_slot_inline(scope, &mut t.dense, &mut t.live_bits, idx, n)
        } else {
            (false, false)
        }
    } else if fl.has_wrappers {
        t.demote_one_slot(scope, idx, n, fl.has_overflow)
    } else {
        (false, false)
    };
    if live {
        *root_has_live = true;
        *root_needs_unarmed |= unarmed;
        if push_uwn && let Some(uwn) = uwn_guard.as_mut() {
            uwn.push(n);
        }
    } else if fl.has_cr && root_plain_detached && !*root_has_live {
        cr_buf.push(n);
    }
}

struct GeneralSubtreeFlags {
    live_words: usize,
    has_wrappers: bool,
    has_overflow: bool,
    has_shadow: bool,
    has_tmpl: bool,
    shadow_check: ShadowHostCheck,
    has_cr: bool,
    cap: usize,
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn walk_demote_general_subtree<const FAST_DENSE: bool>(
    scope: &mut v8::PinScope<'_, '_>,
    t: &mut DomWrapperTable,
    view: &diting_dom::DomReadView<'_>,
    root_id: diting_dom::NodeId,
    fl: &GeneralSubtreeFlags,
    root_plain_detached: &mut bool,
    root_plain_no_st: &mut bool,
    root_has_live: &mut bool,
    root_needs_unarmed: &mut bool,
    steps: &mut usize,
    cr_buf: &mut Vec<i32>,
    uwn_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
    dfs_buf: &mut [std::mem::MaybeUninit<diting_dom::NodeId>; 32],
    dfs_overflow: &mut Vec<diting_dom::NodeId>,
    extra_roots: &mut Vec<diting_dom::NodeId>,
) {
    let mut next_sub_root = Some(root_id);
    while let Some(sub_root) = next_sub_root {
        *steps += 1;
        if *steps > fl.cap {
            *root_has_live = true;
            *root_needs_unarmed = true;
            break;
        }
        demote_general_one_node::<FAST_DENSE>(
            scope,
            t,
            sub_root.raw(),
            fl,
            *root_plain_detached,
            *root_plain_no_st && sub_root != root_id,
            root_has_live,
            root_needs_unarmed,
            cr_buf,
            uwn_guard,
        );
        if let Some(sr_node) = view.get(sub_root) {
            collect_node_shadow_tmpl(
                view,
                sub_root,
                sr_node,
                fl.has_shadow,
                fl.has_tmpl,
                fl.shadow_check,
                Some((root_plain_detached, root_plain_no_st)),
                extra_roots,
            );
            if let Some(first_ch) = sr_node.first_child.filter(|&c| c != sub_root) {
                let mut cur = first_ch;
                let mut sp = 0usize;
                dfs_overflow.clear();
                loop {
                    *steps += 1;
                    if *steps > fl.cap {
                        *root_has_live = true;
                        *root_needs_unarmed = true;
                        break;
                    }
                    demote_general_one_node::<FAST_DENSE>(
                        scope,
                        t,
                        cur.raw(),
                        fl,
                        *root_plain_detached,
                        *root_plain_no_st,
                        root_has_live,
                        root_needs_unarmed,
                        cr_buf,
                        uwn_guard,
                    );
                    let next_opt = if let Some(cn) = view.get(cur) {
                        collect_node_shadow_tmpl(
                            view,
                            cur,
                            cn,
                            fl.has_shadow,
                            fl.has_tmpl,
                            fl.shadow_check,
                            Some((root_plain_detached, root_plain_no_st)),
                            extra_roots,
                        );
                        step_dfs_buf(cur, cn, dfs_buf, &mut sp, dfs_overflow)
                    } else {
                        pop_dfs_buf(dfs_buf, &mut sp, dfs_overflow)
                    };
                    let Some(next) = next_opt else { break };
                    cur = next;
                }
            }
        }
        if *steps > fl.cap {
            break;
        }
        next_sub_root = extra_roots.pop();
    }
}

/// Multi-suite demotion & synchronous reclamation when `has_shadow || has_tmpl
/// || has_cr || has_overflow || !has_wrappers`.
///
/// When `!has_overflow && has_wrappers` (the 99.9% multi-suite case), uses the
/// same hoisted `dense`/`live_bits` split-borrow + `[NodeId; 32]` DFS stack as
/// `wrapper_demote_subtrees_plain_fast`, plus O(1) leaf bypass for plain
/// elements and `ShadowHostCheck` Bloom rejection of non-shadow elements.
#[allow(clippy::too_many_arguments)]
pub(super) fn wrapper_demote_subtrees_general(
    scope: &mut v8::PinScope<'_, '_>,
    t: &mut DomWrapperTable,
    view: &diting_dom::DomReadView<'_>,
    pg: &PendingGcQueue,
    roots: &[i32],
    doc_nid: i32,
    has_shadow: bool,
    has_tmpl: bool,
    shadow_check: ShadowHostCheck,
    has_overflow: bool,
    has_wrappers: bool,
    has_cr: bool,
    can_reclaim: bool,
    cap: usize,
    wrap_epoch: u64,
    attach_epoch: u64,
    cr_buf: &mut Vec<i32>,
    roots_to_free: &mut Vec<diting_dom::NodeId>,
    u_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
    uw_guard: &mut Option<std::cell::RefMut<'_, Vec<UnarmedRootWatch>>>,
    uwn_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
    q_guard: &mut Option<std::cell::RefMut<'_, Vec<i32>>>,
) -> bool {
    let mut dfs_buf = [std::mem::MaybeUninit::<diting_dom::NodeId>::uninit(); 32];
    let mut dfs_overflow: Vec<diting_dom::NodeId> = Vec::new();
    let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
    let mut need_sentinel = false;
    let live_words = t.live_bits.len();
    let fast_dense = !has_overflow && has_wrappers;

    let fl = GeneralSubtreeFlags {
        live_words,
        has_wrappers,
        has_overflow,
        has_shadow,
        has_tmpl,
        shadow_check,
        has_cr,
        cap,
    };

    for &r in roots {
        if r < 0 {
            continue;
        }
        let root_id = diting_dom::NodeId::new(r as u32);
        let Some(root_node) = view.get(root_id) else {
            continue;
        };
        let (root_is_elem, root_is_frag_or_doc, root_tc) = match &root_node.data {
            diting_dom::NodeData::Element {
                template_contents, ..
            } => (true, false, *template_contents),
            diting_dom::NodeData::DocumentFragment | diting_dom::NodeData::Document => {
                (false, true, None)
            }
            _ => (false, false, None),
        };
        let mut root_plain_no_st = r != doc_nid
            && !t.is_iframe_root(r)
            && root_node.parent.is_none()
            && (!root_is_frag_or_doc
                || ((!has_shadow || view.shadow_host(root_id).is_none())
                    && (!has_tmpl || view.template_host(root_id).is_none())));
        let mut root_plain_detached = can_reclaim && root_plain_no_st;

        // O(1) leaf bypass for Text, Comment, and plain leaf Elements without
        // owned shadow roots or template contents.
        if root_node.first_child.is_none()
            && (!has_tmpl || root_tc.is_none())
            && (!has_shadow
                || !root_is_elem
                || !shadow_check.may_contain(root_id)
                || view.shadow_root(root_id).is_none())
        {
            let r_idx = (r as usize) & 0x00FF_FFFF;
            let (live, unarmed) = if fast_dense {
                let rw = r_idx >> 6;
                if rw < live_words && (t.live_bits[rw] & (1u64 << (r_idx & 63))) != 0 {
                    demote_dense_slot_inline(scope, &mut t.dense, &mut t.live_bits, r_idx, r)
                } else {
                    (false, false)
                }
            } else if has_wrappers {
                t.demote_one_slot(scope, r_idx, r, has_overflow)
            } else {
                (false, false)
            };
            if !live {
                if root_plain_detached {
                    if has_cr {
                        cr_buf.push(r);
                    }
                    t.remove_doc_root_nid(r);
                    roots_to_free.push(root_id);
                } else if let Some(q) = q_guard.as_mut() {
                    q.push(r);
                }
            } else if unarmed {
                need_sentinel = true;
                if root_plain_no_st && let Some(uw) = uw_guard.as_mut() {
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: 0,
                        len: 0,
                        scav_age: 0,
                        major_age: 0,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.watch_bloom.note_unarmed(r);
                    view.note_watched_root(root_id);
                    pg.note_unarmed_pushed(1);
                    pg.has_watches.set(true);
                } else if let Some(u) = u_guard.as_mut() {
                    u.push(r);
                    pg.note_unarmed_pushed(1);
                }
            }
            continue;
        }

        if !has_wrappers && root_plain_detached && !has_cr && !has_shadow && !has_tmpl {
            t.remove_doc_root_nid(r);
            roots_to_free.push(root_id);
            continue;
        }

        let mut root_has_live = false;
        let mut root_needs_unarmed = false;
        let mut steps = 0usize;
        let cr_mark = cr_buf.len();
        let watch_start = uwn_guard.as_ref().map_or(0, |v| v.len());
        extra_roots.clear();

        let walk_fn = if fast_dense {
            walk_demote_general_subtree::<true>
        } else {
            walk_demote_general_subtree::<false>
        };
        walk_fn(
            scope,
            t,
            view,
            root_id,
            &fl,
            &mut root_plain_detached,
            &mut root_plain_no_st,
            &mut root_has_live,
            &mut root_needs_unarmed,
            &mut steps,
            cr_buf,
            uwn_guard,
            &mut dfs_buf,
            &mut dfs_overflow,
            &mut extra_roots,
        );

        let mut kept_watch = false;
        if root_has_live {
            cr_buf.truncate(cr_mark);
            let wn_len = uwn_guard.as_ref().map_or(0, |v| v.len() - watch_start);
            if root_needs_unarmed {
                need_sentinel = true;
                if root_plain_no_st
                    && steps <= cap
                    && uwn_guard.is_some()
                    && let Some(uw) = uw_guard.as_mut()
                {
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: watch_start as u32,
                        len: wn_len as u32,
                        scav_age: 0,
                        major_age: 0,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.watch_bloom.note_unarmed(r);
                    view.note_watched_root(root_id);
                    pg.note_unarmed_pushed(1);
                    pg.has_watches.set(true);
                    kept_watch = true;
                } else if let Some(u) = u_guard.as_mut() {
                    u.push(r);
                    pg.note_unarmed_pushed(1);
                }
            }
        } else if root_plain_detached {
            t.remove_doc_root_nid(r);
            roots_to_free.push(root_id);
        } else {
            cr_buf.truncate(cr_mark);
            if let Some(q) = q_guard.as_mut() {
                q.push(r);
            }
        }
        if !kept_watch && let Some(uwn) = uwn_guard.as_mut() {
            uwn.truncate(watch_start);
        }
    }
    need_sentinel
}

#[cfg(test)]
mod wave10b_table_gc_tests {
    use super::super::wrapper_demote_and_reclaim_subtrees;
    use diting_dom::diting_html5ever::LocalName;
    use diting_dom::{DomTree, ShadowRootMode};
    use diting_runtime::vm::Vm;

    fn mk_el(dom: &DomTree, tag: &str) -> diting_dom::NodeId {
        dom.new_plain_html_element(LocalName::from(tag), false)
    }

    #[test]
    fn general_hoisted_dfs_reclaims_leaves_and_subtrees_with_active_shadow_tmpl_and_cr() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        // Populate multiple live shadow roots and a live `<template>` on `body`
        // so `has_shadow` (with Bloom filter!) and `has_tmpl` are both true.
        for _ in 0..5 {
            let h = mk_el(&dom, "div");
            dom.append_child(body, h);
            let sr = dom.attach_shadow_root(h, ShadowRootMode::Open).unwrap();
            let s = mk_el(&dom, "span");
            dom.append_child(sr, s);
        }
        let live_tmpl = mk_el(&dom, "template");
        dom.append_child(body, live_tmpl);
        let live_tc = dom.template_contents(live_tmpl).unwrap();
        let live_tc_el = mk_el(&dom, "p");
        dom.append_child(live_tc, live_tc_el);

        // Detached items to demote & reclaim:
        // 1) Plain leaf element (`<input>`) — must hit fast leaf bypass & free synchronously.
        // 2) Unwrapped plain `<li>` subtree — must free synchronously via hoisted DFS.
        // 3) Wrapped `<li>` subtree with surviving JS wrapper — must record watch & stay alive.
        // 4) Detached shadow host whose shadow child has a live JS wrapper — must stay alive!
        // 5) Detached `<template>` whose content child has a live JS wrapper — must stay alive!
        let bare_leaf = mk_el(&dom, "input");
        let dead_li = mk_el(&dom, "li");
        let dead_span = mk_el(&dom, "span");
        dom.append_child(dead_li, dead_span);

        let live_li = mk_el(&dom, "li");
        let live_child = mk_el(&dom, "span");
        dom.append_child(live_li, live_child);

        let sh_host = mk_el(&dom, "div");
        let sh_sr = dom
            .attach_shadow_root(sh_host, ShadowRootMode::Open)
            .unwrap();
        let sh_inner = mk_el(&dom, "span");
        dom.append_child(sh_sr, sh_inner);

        let tmpl_host = mk_el(&dom, "template");
        let tmpl_tc = dom.template_contents(tmpl_host).unwrap();
        let tmpl_inner = mk_el(&dom, "b");
        dom.append_child(tmpl_tc, tmpl_inner);

        for n in [bare_leaf, dead_li, live_li, sh_host, tmpl_host] {
            dom.append_child(body, n);
        }

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_live_child: Option<v8::Global<v8::Object>> = None;
        let mut keep_sh_inner: Option<v8::Global<v8::Object>> = None;
        let mut keep_tmpl_inner: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner, scope);
                // Register a creation realm & cross-realm attr so `has_cr` is ALSO true!
                let win = v8::Object::new(inner);
                let pmap = v8::Map::new(inner);
                let rid =
                    super::super::super::creation_realm::register_creation_realm(inner, win, pmap);
                super::super::super::creation_realm::record_attr_creation_realm(
                    inner,
                    dead_span.raw() as i32,
                    "",
                    "data-x",
                    rid,
                );

                let w_lc = v8::Object::new(inner);
                let w_si = v8::Object::new(inner);
                let w_ti = v8::Object::new(inner);
                keep_live_child = Some(v8::Global::new(inner, w_lc));
                keep_sh_inner = Some(v8::Global::new(inner, w_si));
                keep_tmpl_inner = Some(v8::Global::new(inner, w_ti));
                super::super::super::table::wrapper_insert_strong(
                    inner,
                    live_child.raw() as i32,
                    w_lc,
                );
                super::super::super::table::wrapper_insert_strong(
                    inner,
                    sh_inner.raw() as i32,
                    w_si,
                );
                super::super::super::table::wrapper_insert_strong(
                    inner,
                    tmpl_inner.raw() as i32,
                    w_ti,
                );

                for n in [bare_leaf, dead_li, live_li, sh_host, tmpl_host] {
                    dom.detach(n);
                }
                wrapper_demote_and_reclaim_subtrees(
                    inner,
                    &[
                        bare_leaf.raw() as i32,
                        dead_li.raw() as i32,
                        live_li.raw() as i32,
                        sh_host.raw() as i32,
                        tmpl_host.raw() as i32,
                    ],
                );
            }
            // Synchronous frees: `bare_leaf` and `dead_li` subtree freed immediately.
            assert!(dom.get_node(bare_leaf).is_none());
            assert!(dom.get_node(dead_li).is_none());
            assert!(dom.get_node(dead_span).is_none());
            // Wrapped subtrees (plain, shadow, template) must remain alive!
            assert!(dom.get_node(live_li).is_some());
            assert!(dom.get_node(sh_host).is_some());
            assert!(dom.get_node(sh_sr).is_some());
            assert!(dom.get_node(sh_inner).is_some());
            assert!(dom.get_node(tmpl_host).is_some());
            assert!(dom.get_node(tmpl_tc).is_some());
            assert!(dom.get_node(tmpl_inner).is_some());

            // Drain while still rooted -> must keep all three alive.
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            let _ = super::super::super::table::drain_pending_gc(scope);
            assert!(dom.get_node(live_li).is_some());
            assert!(dom.get_node(sh_host).is_some());
            assert!(dom.get_node(tmpl_host).is_some());
        });

        // Drop all JS roots -> GC drain must now reclaim all three subtrees cleanly!
        drop((keep_live_child, keep_sh_inner, keep_tmpl_inner));
        vm.with_scope(|scope| {
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            assert!(super::super::super::table::drain_pending_gc(scope));
        });
        assert!(dom.get_node(live_li).is_none());
        assert!(dom.get_node(sh_host).is_none());
        assert!(dom.get_node(sh_sr).is_none());
        assert!(dom.get_node(sh_inner).is_none());
        assert!(dom.get_node(tmpl_host).is_none());
        assert!(dom.get_node(tmpl_tc).is_none());
        assert!(dom.get_node(tmpl_inner).is_none());
    }

    #[test]
    fn hot_iframe_tmpl_cache_hits_and_clears_on_iframe_root_change() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let iframe_root = mk_el(&dom, "html");
        let li = mk_el(&dom, "li");
        let div = mk_el(&dom, "div");
        dom.append_child(iframe_root, li);
        dom.append_child(li, div);
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));

        vm.with_scope(|scope| {
            super::super::super::table::sync_isolate_fast_ptrs(scope);
            let win = v8::Object::new(scope);
            let pmap = v8::Map::new(scope);
            let rid =
                super::super::super::creation_realm::register_creation_realm(scope, win, pmap);
            fn noop(
                _: &mut v8::PinScope<'_, '_>,
                _: v8::FunctionCallbackArguments<'_>,
                _: v8::ReturnValue<'_>,
            ) {
            }
            let fn_t = v8::FunctionTemplate::new(scope, noop);
            let f = fn_t.get_function(scope).unwrap();
            let tmpl_li = v8::ObjectTemplate::new(scope);
            let tmpl_div = v8::ObjectTemplate::new(scope);
            super::super::super::creation_realm::store_realm_html_tag_template(
                scope, rid, 5, tmpl_li, f,
            );
            super::super::super::creation_realm::store_realm_html_tag_template(
                scope, rid, 1, tmpl_div, f,
            );

            let root_nid = iframe_root.raw() as i32;
            let li_nid = li.raw() as i32;
            let div_nid = div.raw() as i32;
            let _ = super::super::super::table::with_wrappers_ref_mut(scope, |scope, tbl| {
                tbl.borrow_mut().insert_iframe_root(root_nid);
                let t = tbl.borrow();
                // Miss populates cache, 2nd call hits cache with identical owned pointer.
                let (p1, strong1) = t
                    .resolve_hc_elem_template_ptr(scope, li_nid, 5, root_nid, rid)
                    .expect("li template resolved");
                assert!(strong1);
                let (p2, strong2) = t
                    .resolve_hc_elem_template_ptr(scope, li_nid, 5, root_nid, rid)
                    .expect("li template hit");
                assert!(strong2);
                assert_eq!(p1, p2);
                let (pd1, _) = t
                    .resolve_hc_elem_template_ptr(scope, div_nid, 1, root_nid, rid)
                    .expect("div template resolved");
                let (pd2, _) = t
                    .resolve_hc_elem_template_ptr(scope, div_nid, 1, root_nid, rid)
                    .expect("div template hit");
                assert_eq!(pd1, pd2);
                assert_ne!(p1, pd1);
                assert_eq!(t.hot_iframe_tmpls.borrow().owners.len(), 2);
                drop(t);

                // Removing iframe root immediately clears cached globals (zero retention).
                tbl.borrow_mut().remove_iframe_root(root_nid);
                assert!(tbl.borrow().hot_iframe_tmpls.borrow().owners.is_empty());
            });
        });
    }

    #[test]
    fn watch_root_bloom_keeps_epoch_warm_for_unwatched_trees_and_catches_watched_children() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        dom.append_child(doc, body);

        let watched_li = mk_el(&dom, "li");
        let watched_span = mk_el(&dom, "span");
        dom.append_child(watched_li, watched_span);
        dom.append_child(body, watched_li);

        // Brand-new unwatched detached DOMParser-like document tree.
        let dp_html = mk_el(&dom, "html");
        let dp_body = mk_el(&dom, "body");
        let dp_li = mk_el(&dom, "li");
        dom.append_child(dp_html, dp_body);
        dom.append_child(dp_body, dp_li);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let mut keep_watched_span: Option<v8::Global<v8::Object>> = None;

        vm.with_scope(|scope| {
            super::super::super::table::sync_isolate_fast_ptrs(scope);
            {
                v8::scope!(let inner, scope);
                let w_li = v8::Object::new(inner);
                super::super::super::table::wrapper_insert_strong(
                    inner,
                    watched_li.raw() as i32,
                    w_li,
                );
                dom.detach(watched_li);
                wrapper_demote_and_reclaim_subtrees(inner, &[watched_li.raw() as i32]);

                let gen_before = super::super::super::table::with_wrappers_ref(inner, |t| {
                    t.borrow().detached_child_wrap_gen
                })
                .unwrap();

                // Wrapping child `dp_li` inside unwatched `dp_html` must NOT bump wrap_gen.
                let w_dp_li = v8::Object::new(inner);
                super::super::super::table::wrapper_insert_weak(inner, dp_li.raw() as i32, w_dp_li);
                let gen_after_unwatched =
                    super::super::super::table::with_wrappers_ref(inner, |t| {
                        t.borrow().detached_child_wrap_gen
                    })
                    .unwrap();
                assert_eq!(
                    gen_before, gen_after_unwatched,
                    "unwatched detached child wrap must not invalidate UnarmedRootWatch epoch"
                );

                // Wrapping child `watched_span` inside watched `watched_li` MUST bump wrap_gen!
                let w_ws = v8::Object::new(inner);
                keep_watched_span = Some(v8::Global::new(inner, w_ws));
                super::super::super::table::wrapper_insert_weak(
                    inner,
                    watched_span.raw() as i32,
                    w_ws,
                );
                let gen_after_watched = super::super::super::table::with_wrappers_ref(inner, |t| {
                    t.borrow().detached_child_wrap_gen
                })
                .unwrap();
                assert_ne!(
                    gen_before, gen_after_watched,
                    "child inside watched root must bump wrap_gen (zero false negatives)"
                );
            }
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            let _ = super::super::super::table::drain_pending_gc(scope);
        });

        // `watched_li` subtree MUST remain alive while `keep_watched_span` is rooted!
        assert!(dom.get_node(watched_li).is_some());
        assert!(dom.get_node(watched_span).is_some());

        // Dropping `keep_watched_span` reclaims the entire watched subtree cleanly.
        drop(keep_watched_span);
        vm.with_scope(|scope| {
            for _ in 0..3 {
                scope.low_memory_notification();
            }
            assert!(super::super::super::table::drain_pending_gc(scope));
        });
        assert!(dom.get_node(watched_li).is_none());
        assert!(dom.get_node(watched_span).is_none());
    }

    #[test]
    #[ignore]
    fn bench_es5_gc_drain_churn() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc = dom.document();
        let body = mk_el(&dom, "body");
        let ul = mk_el(&dom, "ul");
        dom.append_child(doc, body);
        dom.append_child(body, ul);
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));

        let rounds = 60usize;
        let items_per_round = 60usize;
        let t0 = std::time::Instant::now();
        let mut prev_lis: Vec<diting_dom::NodeId> = Vec::new();
        vm.with_scope(|scope| {
            super::super::super::table::sync_isolate_fast_ptrs(scope);
            for round in 0..rounds {
                v8::scope!(let inner, scope);
                // Simulate DOMParser doc (`doc_nid` + `html_root` + `body` + `items_per_round` `<li>`s).
                let dp_doc = dom.new_node(diting_dom::NodeData::Document);
                let dp_html = mk_el(&dom, "html");
                let dp_body = mk_el(&dom, "body");
                dom.append_child(dp_html, dp_body);
                super::super::set_doc_root_nid_flag(inner, dp_html.raw() as i32, true);
                let w_doc = v8::Object::new(inner);
                let w_html = v8::Object::new(inner);
                let w_body = v8::Object::new(inner);
                super::super::super::table::wrapper_insert_weak(inner, dp_doc.raw() as i32, w_doc);
                super::super::super::table::wrapper_insert_weak(
                    inner,
                    dp_html.raw() as i32,
                    w_html,
                );
                super::super::super::table::wrapper_insert_weak(
                    inner,
                    dp_body.raw() as i32,
                    w_body,
                );

                let mut new_lis = Vec::with_capacity(items_per_round);
                let mut new_nids = Vec::with_capacity(items_per_round);
                for _ in 0..items_per_round {
                    let li = mk_el(&dom, "li");
                    let div = mk_el(&dom, "div");
                    let inp = mk_el(&dom, "input");
                    let lbl = mk_el(&dom, "label");
                    let txt = dom.new_node(diting_dom::NodeData::Text {
                        contents: "todo item".into(),
                    });
                    let btn = mk_el(&dom, "button");
                    dom.append_child(lbl, txt);
                    dom.append_child(div, inp);
                    dom.append_child(div, lbl);
                    dom.append_child(div, btn);
                    dom.append_child(li, div);
                    dom.append_child(dp_body, li);
                    // Spread `...parsedDocument.body.childNodes` wraps each `<li>` weakly!
                    let w_li = v8::Object::new(inner);
                    super::super::super::table::wrapper_insert_weak(inner, li.raw() as i32, w_li);
                    new_lis.push(li);
                    new_nids.push(li.raw() as i32);
                }

                // Simulate `ul.replaceChildren(...new_lis)`: detach old, demote, move new, promote.
                let mut old_nids = Vec::with_capacity(prev_lis.len());
                for old in prev_lis.drain(..) {
                    dom.detach(old);
                    old_nids.push(old.raw() as i32);
                }
                for &li in &new_lis {
                    dom.append_child(ul, li);
                }
                super::super::wrapper_demote_subtrees(inner, &old_nids);
                super::super::wrapper_promote_subtrees(inner, &new_nids);
                prev_lis = new_lis;
                if round % 5 == 4 {
                    inner.low_memory_notification();
                    let _ = super::super::super::table::drain_pending_gc(inner);
                }
            }
            // Final GC + drain to verify zero leaks!
            for _ in 0..3 {
                scope.low_memory_notification();
                let _ = super::super::super::table::drain_pending_gc(scope);
            }
        });
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let expected_live = 1 + 1 + 1 + items_per_round * 6; // doc + body + ul + 60*(li+div+inp+lbl+txt+btn)
        eprintln!(
            "bench_es5_gc_drain_churn: {ms:.2} ms  live_nodes={} (expected={expected_live})",
            dom.len()
        );
        assert_eq!(dom.len(), expected_live, "zero leaked detached nodes");
    }
}
