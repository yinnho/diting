//! GC sweep & detached-wrapper demotion helpers for [`super::table::DomWrapperTable`].
//!
//! Split out of `dom_wrapper/table.rs` to keep `table.rs` well below the
//! 1,500-line cap while keeping all `RefCell` borrows strictly non-overlapping.

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use v8::Local;

/// Minimal non-cryptographic Fx-style hasher for internal `i32` node-ID sets
/// (avoids SipHash-1-3 overhead during `drain_pending_gc_for_state` sweeps).
#[derive(Default)]
struct FxIntHasher(u64);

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

type FxIntSet = HashSet<i32, BuildHasherDefault<FxIntHasher>>;

use super::table::{
    DomWrapperTable, WrapperSlot, fast_ptrs_from_iso, with_fast_dom_tree, with_wrappers_ref,
    with_wrappers_ref_mut, wrapper_demote_nids, wrapper_promote_nids,
};
use super::{KNOWN_HTML_TAGS, html_tag_pair, istr};
use crate::dom_direct::{DirectDom, with_dom_tree_ref};

impl DomWrapperTable {
    #[inline]
    pub(super) fn insert_iframe_root(&mut self, nid: i32) {
        self.iframe_roots.insert(nid);
        self.iframe_root_realms.remove(&nid);
        let len = self.iframe_roots.len();
        self.single_iframe_root = if len == 1 { nid } else { -2 };
    }

    #[inline]
    pub(super) fn remove_iframe_root(&mut self, nid: i32) {
        if self.iframe_roots.remove(&nid) {
            self.iframe_root_realms.remove(&nid);
            self.single_iframe_root = match self.iframe_roots.len() {
                0 => -1,
                1 => self.iframe_roots.iter().next().copied().unwrap_or(-1),
                _ => -2,
            };
        }
    }

    #[inline]
    pub(super) fn insert_doc_root_nid(&mut self, nid: i32) {
        self.doc_root_nids.insert(nid);
        let len = self.doc_root_nids.len();
        self.single_doc_root = if len == 1 { nid } else { -2 };
    }

    #[inline]
    pub(super) fn remove_doc_root_nid(&mut self, nid: i32) {
        if self.single_doc_root == -1 {
            return;
        }
        if self.single_doc_root >= 0 && self.single_doc_root != nid {
            return;
        }
        if self.doc_root_nids.remove(&nid) {
            self.single_doc_root = match self.doc_root_nids.len() {
                0 => -1,
                1 => self.doc_root_nids.iter().next().copied().unwrap_or(-1),
                _ => -2,
            };
        }
    }

    /// True if `nid` currently maps to a live wrapper. Cleans up dead weak
    /// slots in place, and lazily upgrades any surviving unarmed `Weak` wrapper
    /// to `WeakArmed` so it notifies `pending_gc` when JS eventually drops it.
    #[inline]
    pub(super) fn is_live_or_arm(&mut self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            let Some(slot_opt) = self.dense.get_mut(idx) else {
                return false;
            };
            let Some((stored_nid, slot)) = slot_opt.as_ref() else {
                return false;
            };
            if *stored_nid != nid {
                return false;
            }
            match slot {
                WrapperSlot::Strong(_) => return true,
                WrapperSlot::WeakArmed(w) => {
                    if !w.is_empty() {
                        return true;
                    }
                    *slot_opt = None;
                    return false;
                }
                WrapperSlot::Weak(w) => {
                    if w.is_empty() {
                        *slot_opt = None;
                        return false;
                    }
                    let pg = Rc::clone(&self.pending_gc);
                    let armed = w.clone_with_guaranteed_finalizer(Box::new(move || {
                        diting_runtime::op_reg::guard_v8_boundary((), || {
                            pg.push(nid);
                        });
                    }));
                    *slot_opt = Some((nid, WrapperSlot::WeakArmed(armed)));
                    return true;
                }
            }
        }
        let upgrade_armed = match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => return true,
            Some(WrapperSlot::WeakArmed(w)) => {
                if !w.is_empty() {
                    return true;
                }
                self.overflow.remove(&nid);
                return false;
            }
            Some(WrapperSlot::Weak(w)) => {
                if w.is_empty() {
                    self.overflow.remove(&nid);
                    return false;
                }
                let pg = Rc::clone(&self.pending_gc);
                Some(w.clone_with_guaranteed_finalizer(Box::new(move || {
                    diting_runtime::op_reg::guard_v8_boundary((), || {
                        pg.push(nid);
                    });
                })))
            }
            None => return false,
        };
        if let Some(armed) = upgrade_armed {
            self.overflow.insert(nid, WrapperSlot::WeakArmed(armed));
            return true;
        }
        false
    }

    /// Stackless preorder live-wrapper scan over an already-borrowed `DomReadView`
    /// (zero `Vec` allocation when `!has_shadow && !has_tmpl`), optionally
    /// recording visited `nid`s into `visited_out` so callers can purge
    /// `creation_realms` without a second tree traversal.
    pub(super) fn has_live_in_subtree_view(
        &mut self,
        view: &diting_dom::DomReadView<'_>,
        root: i32,
        pinned: Option<&HashSet<i32>>,
        has_shadow: bool,
        has_tmpl: bool,
        mut visited_out: Option<&mut Vec<i32>>,
    ) -> bool {
        if root < 0 {
            return false;
        }
        let root_id = diting_dom::NodeId::new(root as u32);
        if !has_shadow && !has_tmpl {
            let cap = view.node_slot_count().min(200_000);
            let mut steps = 0usize;
            let mut cur = root_id;
            loop {
                steps += 1;
                if steps > cap {
                    break;
                }
                let n = cur.raw() as i32;
                if self.is_live_or_arm(n) || pinned.is_some_and(|p| p.contains(&n)) {
                    return true;
                }
                if let Some(ref mut out) = visited_out {
                    out.push(n);
                }
                let Some(cur_node) = view.get(cur) else {
                    break;
                };
                if let Some(child) = cur_node.first_child
                    && child != cur
                {
                    cur = child;
                    continue;
                }
                if cur == root_id {
                    break;
                }
                if let Some(next) = cur_node.next_sibling
                    && next != cur
                {
                    cur = next;
                    continue;
                }
                let mut parent = cur_node.parent;
                loop {
                    let Some(p) = parent else {
                        cur = root_id;
                        break;
                    };
                    if p == root_id {
                        cur = root_id;
                        break;
                    }
                    let Some(pnode) = view.get(p) else {
                        cur = root_id;
                        break;
                    };
                    if let Some(next) = pnode.next_sibling
                        && next != p
                    {
                        cur = next;
                        break;
                    }
                    parent = pnode.parent.filter(|&gp| gp != p);
                }
                if cur == root_id {
                    break;
                }
            }
            return false;
        }
        let mut stack = vec![root_id];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) || seen.len() > 200_000 {
                continue;
            }
            let n = id.raw() as i32;
            if self.is_live_or_arm(n) || pinned.is_some_and(|p| p.contains(&n)) {
                return true;
            }
            if let Some(ref mut out) = visited_out {
                out.push(n);
            }
            let Some(node) = view.get(id) else {
                continue;
            };
            let mut child = node.first_child;
            while let Some(cid) = child {
                if cid == id {
                    break;
                }
                stack.push(cid);
                child = view.get(cid).and_then(|cn| cn.next_sibling);
            }
            if has_shadow && let Some(sr) = view.shadow_root(id) {
                stack.push(sr);
            }
            if let diting_dom::NodeData::Element {
                template_contents: Some(tc),
                ..
            } = &node.data
            {
                stack.push(*tc);
            }
        }
        false
    }

    #[inline]
    fn resolve_wrap_template_inner<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        nid: i32,
        tag_id: u8,
        leaf_slot: Option<usize>,
        in_main_doc: bool,
        root_nid: i32,
    ) -> Option<(Local<'s, v8::ObjectTemplate>, bool)> {
        let creation_rid = self.creation_realms.node_realm(nid);
        let in_iframe_root = !in_main_doc && root_nid >= 0 && self.is_iframe_root(root_nid);
        let is_strong = in_main_doc || in_iframe_root;
        let tmpl = if creation_rid != 0 {
            if let Some(ls) = leaf_slot {
                self.creation_realms
                    .cached_leaf_template(scope, creation_rid, ls)
            } else {
                self.creation_realms
                    .cached_html_tag_template(scope, creation_rid, tag_id)
            }
        } else if !in_iframe_root {
            if let Some(ls) = leaf_slot {
                self.leaf_dom_templates
                    .get(ls)
                    .and_then(|o| o.as_ref())
                    .map(|(g, _)| Local::new(scope, g))
            } else {
                let idx = tag_id.checked_sub(1)? as usize;
                self.html_tag_templates
                    .get(idx)
                    .and_then(|o| o.as_ref())
                    .map(|(g, _)| Local::new(scope, g))
            }
        } else {
            None
        }?;
        Some((tmpl, is_strong))
    }
}

#[inline]
fn dom_subtree_root_view(
    view: &diting_dom::DomReadView<'_>,
    nid: i32,
    has_shadow: bool,
    has_tmpl: bool,
) -> i32 {
    if nid < 0 {
        return nid;
    }
    let mut cur = diting_dom::NodeId::new(nid as u32);
    for _ in 0..100_000 {
        if let Some(p) = view.get(cur).and_then(|n| n.parent) {
            cur = p;
            continue;
        }
        if has_shadow && let Some(host) = view.shadow_host(cur) {
            cur = host;
            continue;
        }
        if has_tmpl && let Some(thost) = view.template_host(cur) {
            cur = thost;
            continue;
        }
        break;
    }
    cur.raw() as i32
}

pub(super) fn dom_subtree_root(dom: DirectDom<'_>, nid: i32) -> i32 {
    if nid < 0 {
        return nid;
    }
    let view = dom.0.read_view();
    dom_subtree_root_view(
        &view,
        nid,
        view.has_shadow_roots(),
        view.has_template_hosts(),
    )
}

pub(super) fn collect_subtree_nids(dom: DirectDom<'_>, root: i32) -> Vec<i32> {
    if root < 0 {
        return Vec::new();
    }
    if dom.first_child(root) < 0 {
        let sr = dom.shadow_root_nid(root);
        let tc = dom.template_contents_existing(root);
        if sr < 0 && tc < 0 {
            return vec![root];
        }
    }
    let view = dom.0.read_view();
    let has_shadow = view.has_shadow_roots();
    let has_tmpl = view.has_template_hosts();
    let mut out = Vec::new();
    let mut stack = vec![diting_dom::NodeId::new(root as u32)];
    if !has_shadow && !has_tmpl {
        let cap = view.node_slot_count().min(200_000);
        while let Some(id) = stack.pop() {
            if out.len() >= cap {
                break;
            }
            out.push(id.raw() as i32);
            let Some(node) = view.get(id) else {
                continue;
            };
            let mut child = node.first_child;
            while let Some(cid) = child {
                if cid == id {
                    break;
                }
                stack.push(cid);
                child = view.get(cid).and_then(|n| n.next_sibling);
            }
        }
        return out;
    }
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) || seen.len() > 200_000 {
            continue;
        }
        out.push(id.raw() as i32);
        let Some(node) = view.get(id) else {
            continue;
        };
        let mut child = node.first_child;
        while let Some(cid) = child {
            if cid == id {
                break;
            }
            stack.push(cid);
            child = view.get(cid).and_then(|n| n.next_sibling);
        }
        if has_shadow && let Some(sr) = view.shadow_root(id) {
            stack.push(sr);
        }
        if let diting_dom::NodeData::Element {
            template_contents: Some(tc),
            ..
        } = &node.data
        {
            stack.push(*tc);
        }
    }
    out
}

pub(super) fn collect_subtrees_nids(dom: DirectDom<'_>, roots: &[i32]) -> Vec<i32> {
    if roots.is_empty() {
        return Vec::new();
    }
    if roots.len() == 1 {
        return collect_subtree_nids(dom, roots[0]);
    }
    let view = dom.0.read_view();
    let has_shadow = view.has_shadow_roots();
    let has_tmpl = view.has_template_hosts();
    let mut out = Vec::with_capacity(roots.len().saturating_mul(4));
    let mut stack = Vec::with_capacity(roots.len().saturating_mul(2));
    if !has_shadow && !has_tmpl {
        let cap = view.node_slot_count().min(200_000);
        for &r in roots {
            if r >= 0 {
                stack.push(diting_dom::NodeId::new(r as u32));
            }
        }
        while let Some(id) = stack.pop() {
            if out.len() >= cap {
                break;
            }
            out.push(id.raw() as i32);
            let Some(node) = view.get(id) else {
                continue;
            };
            let mut child = node.first_child;
            while let Some(cid) = child {
                if cid == id {
                    break;
                }
                stack.push(cid);
                child = view.get(cid).and_then(|n| n.next_sibling);
            }
        }
        return out;
    }
    let mut seen = HashSet::with_capacity(roots.len().saturating_mul(4));
    for &r in roots {
        if r >= 0 {
            stack.push(diting_dom::NodeId::new(r as u32));
        }
    }
    while let Some(id) = stack.pop() {
        if !seen.insert(id) || seen.len() > 200_000 {
            continue;
        }
        out.push(id.raw() as i32);
        let Some(node) = view.get(id) else {
            continue;
        };
        let mut child = node.first_child;
        while let Some(cid) = child {
            if cid == id {
                break;
            }
            stack.push(cid);
            child = view.get(cid).and_then(|n| n.next_sibling);
        }
        if has_shadow && let Some(sr) = view.shadow_root(id) {
            stack.push(sr);
        }
        if let diting_dom::NodeData::Element {
            template_contents: Some(tc),
            ..
        } = &node.data
        {
            stack.push(*tc);
        }
    }
    out
}

/// Set `_isIframeDocRoot` on `node` and keep `DomWrapperTable::iframe_roots`,
/// `doc_root_nids`, and wrapper strong/weak promotion in sync so wrappers
/// inside a live `<iframe>` document (and their event listeners / expandos)
/// cannot be collected by V8 GC.
pub(crate) fn set_iframe_doc_root_flag(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    active: bool,
) {
    crate::webidl::core::v8_util::set_prop_bool(scope, node, "_isIframeDocRoot", active);
    let Some(nid) = super::dom_node_nid(scope, node) else {
        return;
    };
    if nid < 0 {
        return;
    }
    if active {
        let is_xml_owner = crate::webidl::fetch::blob_form::get_prop(scope, node, "_ownerDoc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|od| !crate::webidl::dom::live_collections::is_html_document(scope, od));
        let nids = with_dom_tree_ref(scope, |dom| {
            dom.set_subdoc_root(nid, true);
            collect_subtree_nids(dom, nid)
        })
        .unwrap_or_else(|| vec![nid]);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            if is_xml_owner {
                t.has_non_html_doc = true;
            }
            t.insert_iframe_root(nid);
            t.insert_doc_root_nid(nid);
            t.promote_nids(scope, &nids, Some((nid, node)));
            if !t.is_live_ref(nid) {
                t.insert_strong(scope, nid, node);
            }
        });
    } else {
        let demote = with_dom_tree_ref(scope, |dom| {
            dom.set_subdoc_root(nid, false);
            if dom.is_connected(nid) {
                Vec::new()
            } else {
                collect_subtree_nids(dom, nid)
            }
        })
        .unwrap_or_default();
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            t.remove_iframe_root(nid);
            // Keep `nid` in `doc_root_nids` because `_isIframeDocRoot` remains
            // an own property (value `false`) on the detached document root so
            // `doc.firstChild.parentNode` still resolves to `doc` until freed.
            if !demote.is_empty() {
                t.demote_nids(scope, &demote);
            }
        });
        demote_disconnected_strong_wrappers(scope);
    }
}

/// Track or untrack a detached foreign document root `nid` (e.g. `DOMParser`
/// document element) that carries own `_isIframeDocRoot` without pinning it as
/// a live iframe root.
#[inline]
pub(crate) fn set_doc_root_nid_flag(scope: &v8::PinScope<'_, '_>, nid: i32, active: bool) {
    if nid < 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if active {
            t.insert_doc_root_nid(nid);
        } else {
            t.remove_doc_root_nid(nid);
        }
    });
}

#[inline]
pub(crate) fn is_doc_root_nid(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    if nid < 0 {
        return false;
    }
    with_wrappers_ref(scope, |tbl| tbl.borrow().is_doc_root_nid(nid)).unwrap_or(true)
}

#[inline]
pub(crate) fn wrapper_is_in_live_iframe(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    if nid < 0 || with_wrappers_ref(scope, |tbl| tbl.borrow().has_iframe_roots()) != Some(true) {
        return false;
    }
    let Some(root) = with_dom_tree_ref(scope, |dom| dom_subtree_root(dom, nid)) else {
        return false;
    };
    with_wrappers_ref(scope, |tbl| tbl.borrow().is_iframe_root(root)) == Some(true)
}

pub(crate) fn wrapper_promote_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    root_nid: i32,
    hint: Option<(i32, Local<'_, v8::Object>)>,
) {
    if root_nid < 0 {
        return;
    }
    let nids = with_dom_tree_ref(scope, |dom| collect_subtree_nids(dom, root_nid))
        .unwrap_or_else(|| vec![root_nid]);
    wrapper_promote_nids(scope, &nids, hint);
}

/// Promote all owned subtrees rooted at `roots` in a single `DomTree` read +
/// single `DomWrapperTable` borrow (used by `replaceChildren` bulk path).
pub(crate) fn wrapper_promote_subtrees(scope: &mut v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let all = with_dom_tree_ref(scope, |dom| collect_subtrees_nids(dom, roots))
        .unwrap_or_else(|| roots.to_vec());
    wrapper_promote_nids(scope, &all, None);
}

pub(crate) fn wrapper_demote_subtree_if_iframes(scope: &mut v8::PinScope<'_, '_>, root_nid: i32) {
    if root_nid < 0 || with_wrappers_ref(scope, |tbl| tbl.borrow().has_iframe_roots()) != Some(true)
    {
        return;
    }
    let nids = with_dom_tree_ref(scope, |dom| {
        if dom.is_connected(root_nid) {
            Vec::new()
        } else {
            collect_subtree_nids(dom, root_nid)
        }
    })
    .unwrap_or_default();
    if !nids.is_empty() {
        wrapper_demote_nids(scope, &nids);
    }
}

pub(crate) fn drain_pending_gc_for_state(state: &crate::realm_state::WebidlRealmState) -> bool {
    {
        let tbl = state.dom_wrappers.borrow();
        if tbl.gc_defer_depth.get() > 0 || !tbl.has_pending_gc() {
            return false;
        }
    }
    let mut pending = state.dom_wrappers.borrow().take_pending_gc();
    if pending.is_empty() {
        return false;
    }
    let Some(dom_tree) = state.dom_tree.borrow().clone() else {
        return false;
    };
    let mo_pinned = {
        let core = state.dom_core.borrow();
        if core.mo_has_pending_records() {
            let mut set = HashSet::new();
            if !core.mo_collect_pending_nids(&mut set) {
                // `mo_registry` is mutably borrowed up the stack; re-queue
                // `pending` and abort this drain so we never free an MO-pinned node.
                let tbl = state.dom_wrappers.borrow();
                if let Ok(mut q) = tbl.pending_gc.queue.try_borrow_mut() {
                    q.extend(pending);
                    tbl.pending_gc.flag.set(true);
                }
                return false;
            }
            (!set.is_empty()).then_some(set)
        } else {
            None
        }
    };
    if mo_pinned.is_none() {
        let tbl = state.dom_wrappers.borrow();
        if let Ok(mut mo_q) = tbl.deferred_mo_gc.try_borrow_mut()
            && !mo_q.is_empty()
        {
            pending.extend(mo_q.drain(..));
        };
    }
    let mut deferred_mo: Vec<i32> = Vec::new();
    let mut checked_roots: FxIntSet =
        HashSet::with_capacity_and_hasher(pending.len().min(64), BuildHasherDefault::default());
    let mut roots_to_free: Vec<diting_dom::NodeId> = Vec::new();
    let mut cr_buf: Vec<i32> = Vec::new();
    let had_shadow_or_tmpl = {
        let view = dom_tree.read_view();
        let doc_nid = view.document().raw() as i32;
        let has_shadow = view.has_shadow_roots();
        let has_tmpl = view.has_template_hosts();
        let mut tbl = state.dom_wrappers.borrow_mut();
        let has_cr = tbl.creation_realms.has_any_tracked_nodes_or_attrs();
        let mut last_parent: i32 = -1;
        let mut last_root: i32 = -1;
        for nid in pending {
            if nid < 0 {
                continue;
            }
            let Some(node) = view.get(diting_dom::NodeId::new(nid as u32)) else {
                // Node already freed: clear any stale dead weak slot without arming.
                let _ = tbl.is_live_or_arm(nid);
                continue;
            };
            // Fast short-circuit for siblings/children of a root already checked
            // in this pass (skipping `is_live_or_arm`, ancestor walk, and hashing).
            if !has_shadow
                && !has_tmpl
                && let Some(p) = node.parent
            {
                let p_raw = p.raw() as i32;
                if p_raw == last_parent || p_raw == last_root {
                    continue;
                }
            }
            if tbl.is_live_or_arm(nid) {
                continue;
            }
            // Fast path for unnested detached leaves & sibling-leaf dedup.
            let root = if !has_shadow && !has_tmpl {
                if node.parent.is_none() && node.first_child.is_none() {
                    if !checked_roots.insert(nid) || nid == doc_nid || tbl.is_iframe_root(nid) {
                        continue;
                    }
                    if mo_pinned.as_ref().is_some_and(|p| p.contains(&nid)) {
                        deferred_mo.push(nid);
                        continue;
                    }
                    tbl.remove_doc_root_nid(nid);
                    if has_cr {
                        tbl.creation_realms.purge_single_nid(nid);
                    }
                    roots_to_free.push(diting_dom::NodeId::new(nid as u32));
                    continue;
                }
                match node.parent {
                    None => nid,
                    Some(p) => {
                        let p_raw = p.raw() as i32;
                        last_parent = p_raw;
                        dom_subtree_root_view(&view, p_raw, false, false)
                    }
                }
            } else {
                if let Some(p) = node.parent {
                    let p_raw = p.raw() as i32;
                    if p_raw == last_parent {
                        continue;
                    }
                    last_parent = p_raw;
                }
                dom_subtree_root_view(&view, nid, has_shadow, has_tmpl)
            };
            last_root = root;
            if !checked_roots.insert(root) || root == doc_nid || tbl.is_iframe_root(root) {
                continue;
            }
            cr_buf.clear();
            let visited_arg = has_cr.then_some(&mut cr_buf);
            if !tbl.has_live_in_subtree_view(
                &view,
                root,
                mo_pinned.as_ref(),
                has_shadow,
                has_tmpl,
                visited_arg,
            ) {
                tbl.remove_doc_root_nid(root);
                if has_cr {
                    tbl.creation_realms.purge_nids_slice(&cr_buf);
                }
                roots_to_free.push(diting_dom::NodeId::new(root as u32));
            } else if mo_pinned.is_some()
                && !tbl.has_live_in_subtree_view(&view, root, None, has_shadow, has_tmpl, None)
            {
                deferred_mo.push(root);
            }
        }
        has_shadow || has_tmpl
    };
    let freed_any = if roots_to_free.is_empty() {
        false
    } else if had_shadow_or_tmpl && roots_to_free.len() == 1 {
        DirectDom(&dom_tree).free_subtree(roots_to_free[0].raw() as i32)
    } else {
        dom_tree.free_detached_subtrees_bulk(&roots_to_free)
    };
    if freed_any {
        let host = state.layout_host.borrow().clone();
        if let Some(host) = host {
            host.purge_dead_canvas_nodes(None);
        }
    }
    if !deferred_mo.is_empty() {
        let tbl = state.dom_wrappers.borrow();
        if let Ok(mut mo_q) = tbl.deferred_mo_gc.try_borrow_mut() {
            mo_q.extend(deferred_mo);
        };
    }
    freed_any
}

/// Sweep `DomWrapperTable` after an iframe document unloads and demote any
/// `Strong` wrapper whose owning tree root is neither the main `Document` nor
/// a live `iframe_roots` entry.
///
/// Preserves JS wrapper identity while any JS reference exists, and ensures
/// previously detached subtrees (e.g. elements, `ShadowRoot`s, `<template>`
/// contents, `<script>`s, inert template documents from the unloaded iframe)
/// cannot stay `Strong` forever or pin disposed iframe prototype chains.
pub(crate) fn demote_disconnected_strong_wrappers(scope: &mut v8::PinScope<'_, '_>) {
    let (strong_nids, iframe_roots) = match with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let mut nids = Vec::new();
        for slot in t.dense.iter().flatten() {
            if matches!(slot.1, WrapperSlot::Strong(_)) {
                nids.push(slot.0);
            }
        }
        for (&nid, slot) in &t.overflow {
            if matches!(slot, WrapperSlot::Strong(_)) {
                nids.push(nid);
            }
        }
        (nids, t.iframe_roots.clone())
    }) {
        Some((nids, roots)) if !nids.is_empty() => (nids, roots),
        _ => return,
    };

    let to_demote = with_dom_tree_ref(scope, |dom| {
        let doc_nid = dom.0.document().raw() as i32;
        let mut out = Vec::new();
        for nid in strong_nids {
            if nid < 0 || nid == doc_nid {
                continue;
            }
            let root = dom_subtree_root(dom, nid);
            if root == doc_nid || iframe_roots.contains(&root) {
                continue;
            }
            out.push(nid);
        }
        out
    })
    .unwrap_or_default();

    if !to_demote.is_empty() {
        wrapper_demote_nids(scope, &to_demote);
    }
}

/// Demote any `Strong` wrappers in `nids` to `Weak`, and enqueue any
/// unmaterialized (`!is_live_ref`) `nid`s into `pending_gc` so detached DOM
/// nodes that never had a JS wrapper are also reclaimed by `drain_pending_gc`.
pub(crate) fn wrapper_demote_and_queue_gc(scope: &mut v8::PinScope<'_, '_>, nids: &[i32]) {
    if nids.is_empty() {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        t.demote_nids(scope, nids);
        if let Ok(mut q) = t.pending_gc.queue.try_borrow_mut() {
            let before = q.len();
            for &nid in nids {
                if nid >= 0 && !t.is_live_ref(nid) {
                    q.push(nid);
                }
            }
            if q.len() > before {
                t.pending_gc.flag.set(true);
            }
        }
    });
}

/// Collect full owned subtrees (descendants + `ShadowRoot` + `<template>`
/// contents) for every detached root in `roots`, demote any `Strong` wrappers,
/// and queue unmaterialized roots for `drain_pending_gc`.
pub(crate) fn wrapper_demote_subtrees(scope: &mut v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let all = with_dom_tree_ref(scope, |dom| collect_subtrees_nids(dom, roots))
        .unwrap_or_else(|| roots.to_vec());
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow_mut()
            .demote_nids_with_roots(scope, &all, Some(roots));
    });
    queue_detached_roots_for_gc(scope, roots);
}

/// Cached per-realm `DOMParser` document `ObjectTemplate` (`0` = HTML, `1` = XML).
#[inline]
pub(crate) fn cached_dp_doc_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if slot == 1 {
        mark_non_html_doc_present(scope);
    }
    with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .dp_doc_templates
            .get(slot)
            .and_then(|o| o.as_ref())
            .map(|(g, _)| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_dp_doc_template(
    scope: &mut v8::PinScope<'_, '_>,
    slot: usize,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if slot == 1 {
            t.has_non_html_doc = true;
        }
        if let Some(entry) = t.dp_doc_templates.get_mut(slot) {
            *entry = Some((
                v8::Global::new(scope, tmpl),
                v8::Global::new(scope, alloc_fn),
            ));
        }
    });
}

/// Cached internalized `"__parserScriptCeiling"` V8 string key for live
/// `HTMLCollection` / `NodeList` cache-stamp checks (eliminates hashing 21
/// bytes in V8's string table on every indexed read).
#[inline]
pub(crate) fn cached_parser_ceil_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::String> {
    if let Some(hit) = with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .parser_ceil_key
            .as_ref()
            .map(|g| Local::new(scope, g))
    })
    .flatten()
    {
        return hit;
    }
    let key = super::istr(scope, b"__parserScriptCeiling");
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().parser_ceil_key = Some(v8::Global::new(scope, key));
    });
    key
}

/// Single-borrow template + strength resolver for [`dom_wrap_sel::wrap_nid_fast`]:
/// returns `Some((tmpl, is_strong))` when `nid` can be instantiated directly
/// from either the main realm's or its creation realm's cached C++
/// `ObjectTemplate` with zero `set_prototype`, zero `reproto_host_obj_to_realm`,
/// and zero synchronous `drain_pending_gc` thrashing inside hot wrapper loops.
#[inline]
pub(crate) fn resolve_fast_wrap_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    tag_id: u8,
    leaf_slot: Option<usize>,
    in_main_doc: bool,
    root_nid: i32,
) -> Option<(Local<'s, v8::ObjectTemplate>, bool)> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow().resolve_wrap_template_inner(
            scope,
            nid,
            tag_id,
            leaf_slot,
            in_main_doc,
            root_nid,
        )
    })
    .flatten()
}

/// Zero-`ContextScope`, zero-`drain_pending_gc` element wrapper for hot live
/// `HTMLCollection` indexed traversal (`hc_idx_getter`): uses `IsolateFastPtrs`
/// in a single hop to read `DomTree` and `DomWrapperTable` directly without
/// extra `get_data(0)` or `DomTree::document()` double borrows.
#[inline]
pub(crate) fn try_wrap_hc_elem_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    owner_nid: i32,
) -> Option<Local<'s, v8::Object>> {
    #[inline]
    fn inspect_hc_node(
        dom: &diting_dom::DomTree,
        nid: i32,
        owner_nid: i32,
    ) -> Option<(u8, bool, i32)> {
        let rv = dom.read_view();
        let id = diting_dom::NodeId::new(nid as u32);
        let node = rv.get(id)?;
        let tag_id = match &node.data {
            diting_dom::NodeData::Element { name, .. }
                if name.ns == diting_dom::diting_html5ever::ns!(html) && name.prefix.is_none() =>
            {
                let tid = super::known_html_tag_id(name.local.as_str());
                if tid == 0
                    || tid == super::HTML_TAG_FORM
                    || tid == super::HTML_TAG_SELECT
                    || tid == super::HTML_TAG_SCRIPT
                {
                    return None;
                }
                tid
            }
            _ => return None,
        };
        let has_shadow = rv.has_shadow_roots();
        let has_tmpl = rv.has_template_hosts();
        let doc_nid = rv.document().raw() as i32;
        let start = if owner_nid >= 0 && rv.get(diting_dom::NodeId::new(owner_nid as u32)).is_some()
        {
            owner_nid
        } else {
            nid
        };
        let root_nid = dom_subtree_root_view(&rv, start, has_shadow, has_tmpl);
        Some((tag_id, root_nid == doc_nid, root_nid))
    }

    if let Some(fp) = fast_ptrs_from_iso(scope) {
        let st_ptr = fp.realm_state.get();
        let w_ptr = fp.wrappers.get();
        if !st_ptr.is_null() && !w_ptr.is_null() {
            // SAFETY: `fp.alive && fp.active` guarantees both pointers are valid
            // for the active realm turn.
            let st = unsafe { &*st_ptr };
            let tbl = unsafe { &*w_ptr };
            let (tag_id, in_main_doc, root_nid) = {
                let dom_g = st.dom_tree.borrow();
                inspect_hc_node(dom_g.as_ref()?, nid, owner_nid)?
            };
            let (tmpl, is_strong) = tbl.borrow().resolve_wrap_template_inner(
                scope,
                nid,
                tag_id,
                None,
                in_main_doc,
                root_nid,
            )?;
            let brand =
                super::dom_brand_with_tag(super::DOM_BRAND_ELEMENT | super::DOM_BRAND_HTML, tag_id);
            let el = super::alloc_dom_node_from_template(scope, tmpl, nid, brand)?;
            let mut t = tbl.borrow_mut();
            if is_strong {
                t.insert_strong(scope, nid, el);
            } else {
                t.insert_weak(scope, nid, el);
            }
            return Some(el);
        }
    }

    let (tag_id, in_main_doc, root_nid) =
        with_fast_dom_tree(scope, |h| inspect_hc_node(h.0, nid, owner_nid))??;
    let (tmpl, is_strong) =
        resolve_fast_wrap_template(scope, nid, tag_id, None, in_main_doc, root_nid)?;
    let brand = super::dom_brand_with_tag(super::DOM_BRAND_ELEMENT | super::DOM_BRAND_HTML, tag_id);
    let el = super::alloc_dom_node_from_template(scope, tmpl, nid, brand)?;
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if is_strong {
            t.insert_strong(scope, nid, el);
        } else {
            t.insert_weak(scope, nid, el);
        }
    });
    Some(el)
}

/// Insert a weak wrapper for a brand-new iframe node AND record its creation
/// realm `rid` in a single `DomWrapperTable` borrow.
#[inline]
pub(crate) fn wrapper_insert_weak_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
    rid: u32,
) {
    let need_drain = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if t.has_pending_gc() {
            true
        } else {
            t.insert_weak(scope, nid, obj);
            if rid != 0 {
                t.creation_realms.set_node_realm(nid, rid);
            }
            false
        }
    });
    if need_drain == Some(true) {
        super::table::drain_pending_gc(scope);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            t.insert_weak(scope, nid, obj);
            if rid != 0 {
                t.creation_realms.set_node_realm(nid, rid);
            }
        });
    }
}

/// Enqueue unmaterialized detached subtree roots into `pending_gc` and drain
/// them immediately at an existing mutation boundary (e.g. `innerHTML`), so
/// unreferenced detached leaves are reclaimed once instead of stalling later
/// read-only `HTMLCollection` traversals.
pub(crate) fn queue_detached_roots_and_drain(scope: &v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    queue_detached_roots_for_gc(scope, roots);
    let _ = super::table::drain_pending_gc(scope);
}

/// Enqueue unmaterialized detached subtree roots into `pending_gc` so
/// `drain_pending_gc` frees them once no wrappers or MO records pin them.
pub(crate) fn queue_detached_roots_for_gc(scope: &v8::PinScope<'_, '_>, roots: &[i32]) {
    if roots.is_empty() {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if let Ok(mut q) = t.pending_gc.queue.try_borrow_mut() {
            let before = q.len();
            for &nid in roots {
                if nid >= 0 && !t.is_live_ref(nid) {
                    q.push(nid);
                }
            }
            if q.len() > before {
                t.pending_gc.flag.set(true);
            }
        }
    });
}

/// Zero-V8-FFI helper safe for V8 Fast API callbacks: enqueue unmaterialized
/// detached nodes into `pending_gc` using the active realm address.
pub(crate) fn queue_pending_gc_by_addr(addr: usize, nids: &[i32]) {
    if nids.is_empty() {
        return;
    }
    let _ = crate::realm_state::with_active_realm_addr(addr, |st| {
        let t = st.dom_wrappers.borrow();
        if let Ok(mut q) = t.pending_gc.queue.try_borrow_mut() {
            let before = q.len();
            for &nid in nids {
                if nid >= 0 && !t.is_live_ref(nid) {
                    q.push(nid);
                }
            }
            if q.len() > before {
                t.pending_gc.flag.set(true);
            }
        }
    });
}

/// Synchronously prune dead `doc_root_nids` entries (whose nodes no longer
/// exist or have no live JS wrapper references) and drain pending GC for
/// unloaded iframe subtrees (D.4) without breaking live detached JS references.
pub(crate) fn prune_dead_doc_root_nids_and_drain(
    scope: &mut v8::PinScope<'_, '_>,
    unloaded_root_nid: i32,
) -> bool {
    let Some(state) = crate::realm_state::realm_from_scope(scope) else {
        return false;
    };
    let dom_tree_opt = state.dom_tree.borrow().clone();
    {
        let mut t = state.dom_wrappers.borrow_mut();
        let mut remove_missing: Vec<i32> = Vec::new();
        let mut to_queue: Vec<i32> = Vec::new();
        if let Some(ref dom_tree) = dom_tree_opt {
            let view = dom_tree.read_view();
            for &rnid in &t.doc_root_nids {
                if rnid < 0 || t.iframe_roots.contains(&rnid) {
                    continue;
                }
                if view.get(diting_dom::NodeId::new(rnid as u32)).is_none() {
                    remove_missing.push(rnid);
                } else if !t.is_live_ref(rnid) {
                    to_queue.push(rnid);
                }
            }
        }
        if unloaded_root_nid >= 0
            && !t.iframe_roots.contains(&unloaded_root_nid)
            && !t.is_live_ref(unloaded_root_nid)
        {
            to_queue.push(unloaded_root_nid);
        }
        for rnid in remove_missing {
            t.remove_doc_root_nid(rnid);
        }
        if !to_queue.is_empty()
            && let Ok(mut q) = t.pending_gc.queue.try_borrow_mut()
        {
            q.extend(to_queue);
            t.pending_gc.flag.set(true);
        }
    }
    drain_pending_gc_for_state(&state)
}

/// Return the count of `Strong` wrapper entries currently rooted in
/// `DomWrapperTable` for the active realm.
pub fn strong_wrapper_count(scope: &v8::PinScope<'_, '_>) -> usize {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let dense_n = t
            .dense
            .iter()
            .flatten()
            .filter(|(_, s)| matches!(s, WrapperSlot::Strong(_)))
            .count();
        let over_n = t
            .overflow
            .values()
            .filter(|s| matches!(s, WrapperSlot::Strong(_)))
            .count();
        dense_n + over_n
    })
    .unwrap_or(0)
}

#[inline]
pub(crate) fn mark_non_html_doc_present(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_non_html_doc = true;
    });
}

#[inline]
fn get_or_init_tag_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tbl: &RefCell<DomWrapperTable>,
    idx: usize,
    raw: &str,
    upper: bool,
) -> Local<'s, v8::String> {
    let hit = {
        let t = tbl.borrow();
        let vec = if upper {
            &t.upper_tag_strings
        } else {
            &t.lower_tag_strings
        };
        vec.get(idx)
            .and_then(|o| o.as_ref())
            .map(|g| Local::new(scope, g))
    };
    if let Some(s) = hit {
        return s;
    }
    let s = istr(scope, raw.as_bytes());
    let mut t = tbl.borrow_mut();
    let vec = if upper {
        &mut t.upper_tag_strings
    } else {
        &mut t.lower_tag_strings
    };
    if vec.len() <= idx {
        vec.resize_with(KNOWN_HTML_TAGS.len(), || None);
    }
    vec[idx] = Some(v8::Global::new(scope, s));
    s
}

#[inline]
pub(crate) fn cached_html_tag_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
    upper: bool,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let raw = if upper { upper_s } else { lower_s };
    let idx = (tag_id - 1) as usize;
    let cached = with_wrappers_ref_mut(scope, |scope, tbl| {
        get_or_init_tag_str(scope, tbl, idx, raw, upper)
    });
    Some(cached.unwrap_or_else(|| istr(scope, raw.as_bytes())))
}

/// Merged single-hop fast path for `Element.prototype.tagName` / `nodeName` on
/// known HTML tags: hits in ONE `DomWrapperTable` borrow on both main documents
/// (`foreign_doc_state == 0`) AND HTML-only iframe realms (`foreign_doc_state == 1`
/// with no XML documents present).
#[inline]
pub(crate) fn cached_html_tag_str_if_main<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let idx = (tag_id - 1) as usize;
    let res = with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let (upper, check_xml) = if t.foreign_doc_state == 0 && t.main_doc_is_html >= 0 {
            (t.main_doc_is_html != 0, false)
        } else if t.foreign_doc_state == 1 && !t.has_non_html_doc {
            if t.main_doc_is_html == 1 {
                (true, true)
            } else if t.main_doc_is_html < 0 {
                return Err(1u8);
            } else {
                return Err(0u8);
            }
        } else {
            return Err(0u8);
        };
        if check_xml && super::any_detached_xml_on_thread() {
            return Err(2u8);
        }
        let vec = if upper {
            &t.upper_tag_strings
        } else {
            &t.lower_tag_strings
        };
        if let Some(Some(g)) = vec.get(idx) {
            return Ok(Local::new(scope, g));
        }
        drop(t);
        let raw = if upper { upper_s } else { lower_s };
        Ok(get_or_init_tag_str(scope, tbl, idx, raw, upper))
    })?;
    match res {
        Ok(s) => Some(s),
        Err(0) => None,
        Err(code) => cached_html_tag_str_if_main_slow(scope, idx, upper_s, code),
    }
}

#[inline(never)]
fn cached_html_tag_str_if_main_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx: usize,
    upper_s: &str,
    code: u8,
) -> Option<Local<'s, v8::String>> {
    if super::any_detached_xml_on_thread()
        && with_fast_dom_tree(scope, |h| super::tree_has_detached_xml(h.0.tree_id()))
            .unwrap_or(true)
    {
        return None;
    }
    if code == 1 {
        if !crate::layout_host::has_layout_host(scope) {
            return None;
        }
        let g = scope.get_current_context().global(scope);
        let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, g)
            .unwrap_or(g);
        if !crate::webidl::dom::domcore_node::main_doc_is_html_fast(scope, top_g) {
            return None;
        }
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        get_or_init_tag_str(scope, tbl, idx, upper_s, true)
    })
}

const NODE_NAME_SLOT_BYTES: [&[u8]; 5] = [
    b"#text",
    b"#comment",
    b"#document",
    b"#document-fragment",
    b"#cdata-section",
];

#[inline]
pub(crate) fn cached_node_name_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Local<'s, v8::String> {
    let bytes = NODE_NAME_SLOT_BYTES[slot];
    if let Some(s) = with_wrappers_ref_mut(scope, |scope, tbl| {
        if let Some(g) = tbl.borrow().node_name_strings[slot].as_ref() {
            return Local::new(scope, g);
        }
        let s = super::istr(scope, bytes);
        tbl.borrow_mut().node_name_strings[slot] = Some(v8::Global::new(scope, s));
        s
    }) {
        return s;
    }
    super::istr(scope, bytes)
}

#[inline]
pub(crate) fn cached_iframe_root_realm(scope: &v8::PinScope<'_, '_>, root_nid: i32) -> Option<u32> {
    if root_nid < 0 {
        return None;
    }
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if !t.is_iframe_root(root_nid) {
            return None;
        }
        t.iframe_root_realms.get(&root_nid).copied()
    })
    .flatten()
}

#[inline]
pub(crate) fn store_iframe_root_realm(scope: &v8::PinScope<'_, '_>, root_nid: i32, rid: u32) {
    if root_nid < 0 || rid == 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if t.is_iframe_root(root_nid) {
            t.iframe_root_realms.insert(root_nid, rid);
        }
    });
}
