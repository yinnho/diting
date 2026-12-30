//! Branch-minimal fast path for `wrapper_demote_subtrees_inner` (plain detached
//! subtrees with no shadow roots, template hosts, overflow slots, or tracked
//! non-DOM creation-realm entries) and zero-`Local::new` template instantiation.

use v8::Local;

use super::super::table::{
    DENSE_SLOT_CAP, DomWrapperTable, PendingGcQueue, UnarmedRootWatch, WrapperSlot,
};
use super::step_preorder;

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

    #[inline]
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

#[inline]
fn demote_dense_slot_inline(
    scope: &mut v8::PinScope<'_, '_>,
    dense: &mut [Option<(i32, WrapperSlot)>],
    live_bits: &mut [u64],
    idx: usize,
    n: i32,
) -> (bool, bool) {
    let Some((sn, slot)) = dense[idx].as_ref() else {
        return (false, false);
    };
    if *sn != n {
        return (false, false);
    }
    match slot {
        WrapperSlot::Strong(g) => {
            let w = v8::Weak::new(scope, g);
            dense[idx] = Some((n, WrapperSlot::Weak(w)));
            (true, true)
        }
        WrapperSlot::Weak(w) => {
            if w.is_empty() {
                dense[idx] = None;
                live_bits[idx >> 6] &= !(1u64 << (idx & 63));
                (false, false)
            } else {
                (true, true)
            }
        }
        WrapperSlot::WeakArmed(w) => {
            if w.is_empty() {
                dense[idx] = None;
                live_bits[idx >> 6] &= !(1u64 << (idx & 63));
                (false, false)
            } else {
                (true, false)
            }
        }
    }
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

    for &r in roots {
        if r < 0 {
            continue;
        }
        let root_id = diting_dom::NodeId::new(r as u32);
        let Some(root_node) = view.get(root_id) else {
            continue;
        };
        let root_plain_no_st = r != doc_nid && !t.is_iframe_root(r) && root_node.parent.is_none();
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

        let mut root_has_live = false;
        let mut root_needs_unarmed = false;
        let mut steps = 1usize;
        let watch_start = uwn_guard.as_ref().map_or(0, |v| v.len());

        // Split-borrow `dense` and `live_bits` across the entire subtree walk.
        {
            let dense = t.dense.as_mut_slice();
            let live_bits = t.live_bits.as_mut_slice();
            let r_idx = (r as usize) & 0x00FF_FFFF;
            let rw = r_idx >> 6;
            if rw < live_words && (live_bits[rw] & (1u64 << (r_idx & 63))) != 0 {
                let (live, unarmed) = demote_dense_slot_inline(scope, dense, live_bits, r_idx, r);
                if live {
                    root_has_live = true;
                    root_needs_unarmed |= unarmed;
                    if root_plain_no_st && let Some(uwn) = uwn_guard.as_mut() {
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
                            if root_plain_no_st && let Some(uwn) = uwn_guard.as_mut() {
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
        } else if let Some(q) = q_guard.as_mut() {
            q.push(r);
        }
        if !kept_watch && let Some(uwn) = uwn_guard.as_mut() {
            uwn.truncate(watch_start);
        }
    }
    need_sentinel
}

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
    shadow_single: Option<diting_dom::NodeId>,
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
    let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
    let mut need_sentinel = false;
    for &r in roots {
        if r < 0 {
            continue;
        }
        let root_id = diting_dom::NodeId::new(r as u32);
        let Some(root_node) = view.get(root_id) else {
            continue;
        };
        if can_reclaim
            && root_node.parent.is_none()
            && root_node.first_child.is_none()
            && !matches!(root_node.data, diting_dom::NodeData::Element { .. })
            && r != doc_nid
            && !t.is_iframe_root(r)
            && (!has_shadow || view.shadow_host(root_id).is_none())
            && (!has_tmpl || view.template_host(root_id).is_none())
        {
            let idx = (r as usize) & 0x00FF_FFFF;
            if !t.has_live_bit(idx) && (!has_overflow || idx < DENSE_SLOT_CAP) {
                if has_cr {
                    cr_buf.push(r);
                }
                t.remove_doc_root_nid(r);
                roots_to_free.push(root_id);
                continue;
            }
        }
        let mut root_plain_no_st = r != doc_nid
            && !t.is_iframe_root(r)
            && root_node.parent.is_none()
            && (!has_shadow || view.shadow_host(root_id).is_none())
            && (!has_tmpl || view.template_host(root_id).is_none());
        let mut root_plain_detached = can_reclaim && root_plain_no_st;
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
        let mut next_sub_root = Some(root_id);
        while let Some(sub_root) = next_sub_root {
            let mut cur = sub_root;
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
                let Some(cur_node) = view.get(cur) else {
                    break;
                };
                if (has_shadow || has_tmpl)
                    && let diting_dom::NodeData::Element {
                        template_contents, ..
                    } = &cur_node.data
                {
                    if has_shadow
                        && shadow_single.is_none_or(|h| h == cur)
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
                let Some(next) = step_preorder(view, cur, cur_node, sub_root) else {
                    break;
                };
                cur = next;
            }
            if steps > cap {
                break;
            }
            next_sub_root = extra_roots.pop();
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
