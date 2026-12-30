//! Branch-minimal fast paths for `wrapper_demote_subtrees_inner`,
//! `has_live_in_subtree_view`, and zero-`Local::new` template instantiation.
//!
//! Both the clean `plain_fast` path and the multi-suite `general` path (when
//! `has_shadow || has_tmpl || has_cr` from earlier suites) hoist `dense` and
//! `live_bits` slices, use a stack-allocated `[NodeId; 32]` DFS stack instead
//! of parent-re-fetching `step_preorder`, and reject non-shadow elements in
//! O(1) via `ShadowHostCheck` (slot range + 256-bit Bloom).

use std::collections::HashSet;
use v8::Local;

use super::super::table::{
    DENSE_SLOT_CAP, DomWrapperTable, PendingGcQueue, UnarmedRootWatch, WrapperSlot,
};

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
    let Some(cell) = dense.get_mut(idx) else {
        return (false, false);
    };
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
                live_bits[idx >> 6] &= !(1u64 << (idx & 63));
                (false, false)
            } else {
                (true, true)
            }
        }
        WrapperSlot::WeakArmed(w) => {
            if w.is_empty() {
                *cell = None;
                live_bits[idx >> 6] &= !(1u64 << (idx & 63));
                (false, false)
            } else {
                (true, false)
            }
        }
    }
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
    let mut dfs_buf = [diting_dom::NodeId::new(0); 32];
    let mut dfs_overflow: Vec<diting_dom::NodeId> = Vec::new();
    let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
    let mut next_sub_root = Some(root_id);
    let mut found_live = false;

    while let Some(sub_root) = next_sub_root {
        steps += 1;
        if steps > cap {
            return found_live;
        }
        let sr_raw = sub_root.raw();
        let sr_n = sr_raw as i32;
        let sr_idx = (sr_raw as usize) & 0x00FF_FFFF;
        let sr_w = sr_idx >> 6;
        if sr_w < live_words && (t.live_bits[sr_w] & (1u64 << (sr_idx & 63))) != 0 {
            if t.check_dense_slot(sr_idx, sr_n, arm_survivors) {
                if !arm_survivors {
                    return true;
                }
                found_live = true;
            }
        } else if has_overflow
            && sr_idx >= DENSE_SLOT_CAP
            && t.is_live_or_arm_overflow(sr_n, arm_survivors)
        {
            if !arm_survivors {
                return true;
            }
            found_live = true;
        }
        if !found_live && pinned.is_some_and(|p| p.contains(&sr_n)) {
            if !arm_survivors {
                return true;
            }
            found_live = true;
        }
        if !found_live && let Some(ref mut out) = visited_out {
            out.push(sr_n);
        }
        if let Some(sr_node) = view.get(sub_root) {
            if (has_shadow || has_tmpl)
                && let diting_dom::NodeData::Element {
                    template_contents, ..
                } = &sr_node.data
            {
                if has_shadow
                    && shadow_check.may_contain(sub_root)
                    && let Some(sr) = view.shadow_root(sub_root)
                {
                    extra_roots.push(sr);
                }
                if has_tmpl && let Some(tc) = template_contents {
                    extra_roots.push(*tc);
                }
            }
            if let Some(first_ch) = sr_node.first_child.filter(|&c| c != sub_root) {
                let mut cur = first_ch;
                let mut sp = 0usize;
                dfs_overflow.clear();
                loop {
                    steps += 1;
                    if steps > cap {
                        return found_live;
                    }
                    let raw_u = cur.raw();
                    let n = raw_u as i32;
                    let idx = (raw_u as usize) & 0x00FF_FFFF;
                    let w = idx >> 6;
                    if w < live_words && (t.live_bits[w] & (1u64 << (idx & 63))) != 0 {
                        if t.check_dense_slot(idx, n, arm_survivors) {
                            if !arm_survivors {
                                return true;
                            }
                            found_live = true;
                        }
                    } else if has_overflow
                        && idx >= DENSE_SLOT_CAP
                        && t.is_live_or_arm_overflow(n, arm_survivors)
                    {
                        if !arm_survivors {
                            return true;
                        }
                        found_live = true;
                    }
                    if !found_live && pinned.is_some_and(|p| p.contains(&n)) {
                        if !arm_survivors {
                            return true;
                        }
                        found_live = true;
                    }
                    if !found_live && let Some(ref mut out) = visited_out {
                        out.push(n);
                    }
                    if let Some(cn) = view.get(cur) {
                        if (has_shadow || has_tmpl)
                            && let diting_dom::NodeData::Element {
                                template_contents, ..
                            } = &cn.data
                        {
                            if has_shadow
                                && shadow_check.may_contain(cur)
                                && let Some(sr) = view.shadow_root(cur)
                            {
                                extra_roots.push(sr);
                            }
                            if has_tmpl && let Some(tc) = template_contents {
                                extra_roots.push(*tc);
                            }
                        }
                        if let Some(fc) = cn.first_child
                            && fc != cur
                        {
                            if let Some(ns) = cn.next_sibling
                                && ns != cur
                            {
                                if sp < dfs_buf.len() {
                                    dfs_buf[sp] = ns;
                                    sp += 1;
                                } else {
                                    dfs_overflow.push(ns);
                                }
                            }
                            cur = fc;
                            continue;
                        }
                        if let Some(ns) = cn.next_sibling
                            && ns != cur
                        {
                            cur = ns;
                            continue;
                        }
                    }
                    cur = if let Some(next) = dfs_overflow.pop() {
                        next
                    } else if sp > 0 {
                        sp -= 1;
                        dfs_buf[sp]
                    } else {
                        break;
                    };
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
    let mut dfs_buf = [diting_dom::NodeId::new(0); 32];
    let mut dfs_overflow: Vec<diting_dom::NodeId> = Vec::new();
    let live_words = t.live_bits.len();
    let single_if = t.single_iframe_root;
    let has_doc_roots = t.single_doc_root != -1;
    let mut u_vec = u_guard.as_deref_mut();
    let mut uw_vec = uw_guard.as_deref_mut();
    let mut uwn_vec = uwn_guard.as_deref_mut();
    let mut q_vec = q_guard.as_deref_mut();
    let mut reserved_watches = roots.len() < 8;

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
                    if has_doc_roots {
                        t.remove_doc_root_nid(r);
                    }
                    roots_to_free.push(root_id);
                } else if let Some(q) = q_vec.as_deref_mut() {
                    q.push(r);
                }
            } else if unarmed {
                need_sentinel = true;
                if root_plain_no_st
                    && let Some(uw) = uw_vec.as_deref_mut()
                    && let Some(uwn) = uwn_vec.as_deref_mut()
                {
                    let watch_start = uwn.len();
                    uwn.push(r);
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: watch_start as u32,
                        len: 1,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.has_watches.set(true);
                } else if let Some(u) = u_vec.as_deref_mut() {
                    u.push(r);
                }
            }
            continue;
        }

        let mut root_has_live = false;
        let mut root_needs_unarmed = false;
        let mut steps = 1usize;
        let watch_start = uwn_vec.as_deref().map_or(0, Vec::len);

        // Split-borrow `dense` and `live_bits` across the entire subtree walk.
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
                    if let Some(uwn) = uwn_push.as_deref_mut() {
                        if !reserved_watches {
                            reserved_watches = true;
                            uwn.reserve((roots.len() * 4).min(2048));
                            if let Some(uw) = uw_vec.as_deref_mut() {
                                uw.reserve(roots.len().min(512));
                            }
                        }
                        uwn.push(r);
                    }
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
                                if !reserved_watches {
                                    reserved_watches = true;
                                    uwn.reserve((roots.len() * 4).min(2048));
                                    if let Some(uw) = uw_vec.as_deref_mut() {
                                        uw.reserve(roots.len().min(512));
                                    }
                                }
                                uwn.push(raw_u as i32);
                            }
                        }
                    }
                    if let Some(cn) = view.get(cur) {
                        if let Some(fc) = cn.first_child
                            && fc != cur
                        {
                            if let Some(ns) = cn.next_sibling
                                && ns != cur
                            {
                                if sp < dfs_buf.len() {
                                    dfs_buf[sp] = ns;
                                    sp += 1;
                                } else {
                                    dfs_overflow.push(ns);
                                }
                            }
                            cur = fc;
                            continue;
                        }
                        if let Some(ns) = cn.next_sibling
                            && ns != cur
                        {
                            cur = ns;
                            continue;
                        }
                    }
                    cur = if let Some(next) = dfs_overflow.pop() {
                        next
                    } else if sp > 0 {
                        sp -= 1;
                        dfs_buf[sp]
                    } else {
                        break;
                    };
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
                    && wn_len > 0
                    && let Some(uw) = uw_vec.as_deref_mut()
                {
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: watch_start as u32,
                        len: wn_len as u32,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.has_watches.set(true);
                    kept_watch = true;
                } else if let Some(u) = u_vec.as_deref_mut() {
                    u.push(r);
                }
            }
        } else if root_plain_detached {
            if has_doc_roots {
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
    need_sentinel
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
    let mut dfs_buf = [diting_dom::NodeId::new(0); 32];
    let mut dfs_overflow: Vec<diting_dom::NodeId> = Vec::new();
    let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
    let mut need_sentinel = false;
    let live_words = t.live_bits.len();
    let fast_dense = !has_overflow && has_wrappers;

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
                if root_plain_no_st
                    && let Some(uw) = uw_guard.as_mut()
                    && let Some(uwn) = uwn_guard.as_mut()
                {
                    let watch_start = uwn.len();
                    uwn.push(r);
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: watch_start as u32,
                        len: 1,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.has_watches.set(true);
                } else if let Some(u) = u_guard.as_mut() {
                    u.push(r);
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

        if fast_dense {
            let dense = t.dense.as_mut_slice();
            let live_bits = t.live_bits.as_mut_slice();
            let mut next_sub_root = Some(root_id);
            while let Some(sub_root) = next_sub_root {
                steps += 1;
                if steps > cap {
                    root_has_live = true;
                    root_needs_unarmed = true;
                    break;
                }
                let sr_raw = sub_root.raw();
                let sr_idx = (sr_raw as usize) & 0x00FF_FFFF;
                let sr_w = sr_idx >> 6;
                let (live, unarmed) =
                    if sr_w < live_words && (live_bits[sr_w] & (1u64 << (sr_idx & 63))) != 0 {
                        demote_dense_slot_inline(scope, dense, live_bits, sr_idx, sr_raw as i32)
                    } else {
                        (false, false)
                    };
                if live {
                    root_has_live = true;
                    root_needs_unarmed |= unarmed;
                    if root_plain_no_st && let Some(uwn) = uwn_guard.as_mut() {
                        uwn.push(sr_raw as i32);
                    }
                } else if has_cr && root_plain_detached && !root_has_live {
                    cr_buf.push(sr_raw as i32);
                }
                if let Some(sr_node) = view.get(sub_root) {
                    if (has_shadow || has_tmpl)
                        && let diting_dom::NodeData::Element {
                            template_contents, ..
                        } = &sr_node.data
                    {
                        if has_shadow
                            && shadow_check.may_contain(sub_root)
                            && let Some(sr) = view.shadow_root(sub_root)
                        {
                            root_plain_detached = false;
                            root_plain_no_st = false;
                            extra_roots.push(sr);
                        }
                        if has_tmpl && let Some(tc) = template_contents {
                            root_plain_detached = false;
                            root_plain_no_st = false;
                            extra_roots.push(*tc);
                        }
                    }
                    if let Some(first_ch) = sr_node.first_child.filter(|&c| c != sub_root) {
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
                                let (live, unarmed) = demote_dense_slot_inline(
                                    scope,
                                    dense,
                                    live_bits,
                                    idx,
                                    raw_u as i32,
                                );
                                if live {
                                    root_has_live = true;
                                    root_needs_unarmed |= unarmed;
                                    if root_plain_no_st && let Some(uwn) = uwn_guard.as_mut() {
                                        uwn.push(raw_u as i32);
                                    }
                                } else if has_cr && root_plain_detached && !root_has_live {
                                    cr_buf.push(raw_u as i32);
                                }
                            } else if has_cr && root_plain_detached && !root_has_live {
                                cr_buf.push(raw_u as i32);
                            }
                            if let Some(cn) = view.get(cur) {
                                if (has_shadow || has_tmpl)
                                    && let diting_dom::NodeData::Element {
                                        template_contents, ..
                                    } = &cn.data
                                {
                                    if has_shadow
                                        && shadow_check.may_contain(cur)
                                        && let Some(sr) = view.shadow_root(cur)
                                    {
                                        root_plain_detached = false;
                                        root_plain_no_st = false;
                                        extra_roots.push(sr);
                                    }
                                    if has_tmpl && let Some(tc) = template_contents {
                                        root_plain_detached = false;
                                        root_plain_no_st = false;
                                        extra_roots.push(*tc);
                                    }
                                }
                                if let Some(fc) = cn.first_child
                                    && fc != cur
                                {
                                    if let Some(ns) = cn.next_sibling
                                        && ns != cur
                                    {
                                        if sp < dfs_buf.len() {
                                            dfs_buf[sp] = ns;
                                            sp += 1;
                                        } else {
                                            dfs_overflow.push(ns);
                                        }
                                    }
                                    cur = fc;
                                    continue;
                                }
                                if let Some(ns) = cn.next_sibling
                                    && ns != cur
                                {
                                    cur = ns;
                                    continue;
                                }
                            }
                            cur = if let Some(next) = dfs_overflow.pop() {
                                next
                            } else if sp > 0 {
                                sp -= 1;
                                dfs_buf[sp]
                            } else {
                                break;
                            };
                        }
                    }
                }
                if steps > cap {
                    break;
                }
                next_sub_root = extra_roots.pop();
            }
        } else {
            let mut next_sub_root = Some(root_id);
            while let Some(sub_root) = next_sub_root {
                steps += 1;
                if steps > cap {
                    root_has_live = true;
                    root_needs_unarmed = true;
                    break;
                }
                let sr_raw = sub_root.raw();
                let (live, unarmed) = if has_wrappers {
                    t.demote_one_slot(
                        scope,
                        (sr_raw as usize) & 0x00FF_FFFF,
                        sr_raw as i32,
                        has_overflow,
                    )
                } else {
                    (false, false)
                };
                if live {
                    root_has_live = true;
                    root_needs_unarmed |= unarmed;
                    if root_plain_no_st && let Some(uwn) = uwn_guard.as_mut() {
                        uwn.push(sr_raw as i32);
                    }
                } else if has_cr && root_plain_detached && !root_has_live {
                    cr_buf.push(sr_raw as i32);
                }
                if let Some(sr_node) = view.get(sub_root) {
                    if (has_shadow || has_tmpl)
                        && let diting_dom::NodeData::Element {
                            template_contents, ..
                        } = &sr_node.data
                    {
                        if has_shadow
                            && shadow_check.may_contain(sub_root)
                            && let Some(sr) = view.shadow_root(sub_root)
                        {
                            root_plain_detached = false;
                            root_plain_no_st = false;
                            extra_roots.push(sr);
                        }
                        if has_tmpl && let Some(tc) = template_contents {
                            root_plain_detached = false;
                            root_plain_no_st = false;
                            extra_roots.push(*tc);
                        }
                    }
                    if let Some(first_ch) = sr_node.first_child.filter(|&c| c != sub_root) {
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
                            let (live, unarmed) = if has_wrappers {
                                t.demote_one_slot(
                                    scope,
                                    (raw_u as usize) & 0x00FF_FFFF,
                                    raw_u as i32,
                                    has_overflow,
                                )
                            } else {
                                (false, false)
                            };
                            if live {
                                root_has_live = true;
                                root_needs_unarmed |= unarmed;
                                if root_plain_no_st && let Some(uwn) = uwn_guard.as_mut() {
                                    uwn.push(raw_u as i32);
                                }
                            } else if has_cr && root_plain_detached && !root_has_live {
                                cr_buf.push(raw_u as i32);
                            }
                            if let Some(cn) = view.get(cur) {
                                if (has_shadow || has_tmpl)
                                    && let diting_dom::NodeData::Element {
                                        template_contents, ..
                                    } = &cn.data
                                {
                                    if has_shadow
                                        && shadow_check.may_contain(cur)
                                        && let Some(sr) = view.shadow_root(cur)
                                    {
                                        root_plain_detached = false;
                                        root_plain_no_st = false;
                                        extra_roots.push(sr);
                                    }
                                    if has_tmpl && let Some(tc) = template_contents {
                                        root_plain_detached = false;
                                        root_plain_no_st = false;
                                        extra_roots.push(*tc);
                                    }
                                }
                                if let Some(fc) = cn.first_child
                                    && fc != cur
                                {
                                    if let Some(ns) = cn.next_sibling
                                        && ns != cur
                                    {
                                        if sp < dfs_buf.len() {
                                            dfs_buf[sp] = ns;
                                            sp += 1;
                                        } else {
                                            dfs_overflow.push(ns);
                                        }
                                    }
                                    cur = fc;
                                    continue;
                                }
                                if let Some(ns) = cn.next_sibling
                                    && ns != cur
                                {
                                    cur = ns;
                                    continue;
                                }
                            }
                            cur = if let Some(next) = dfs_overflow.pop() {
                                next
                            } else if sp > 0 {
                                sp -= 1;
                                dfs_buf[sp]
                            } else {
                                break;
                            };
                        }
                    }
                }
                if steps > cap {
                    break;
                }
                next_sub_root = extra_roots.pop();
            }
        }

        let mut kept_watch = false;
        if root_has_live {
            cr_buf.truncate(cr_mark);
            let wn_len = uwn_guard.as_ref().map_or(0, |v| v.len() - watch_start);
            if root_needs_unarmed {
                need_sentinel = true;
                if root_plain_no_st
                    && steps <= cap
                    && wn_len > 0
                    && let Some(uw) = uw_guard.as_mut()
                {
                    uw.push(UnarmedRootWatch {
                        root: r,
                        start: watch_start as u32,
                        len: wn_len as u32,
                        wrap_epoch,
                        attach_epoch,
                    });
                    pg.has_watches.set(true);
                    kept_watch = true;
                } else if let Some(u) = u_guard.as_mut() {
                    u.push(r);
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
}
