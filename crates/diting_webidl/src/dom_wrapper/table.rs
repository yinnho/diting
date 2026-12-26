//! Per-realm `DomWrapperTable` strong/weak wrapper identity, GC draining, and
//! realm-scoped hot caches (HTML tag strings, C++ `ObjectTemplate` allocators,
//! `Private` keys, patch slots, and main `document`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use v8::Local;

use super::{HTML_TAG_FORM, HTML_TAG_SELECT, KNOWN_HTML_TAGS, html_tag_pair, istr};
use crate::dom_direct::{DirectDom, with_dom_tree_ref};

/// Dense vector cap (`1 << 20` = 1,048,576 slots). Nodes beyond this slot index
/// or with negative nids fall back to `overflow: HashMap<i32, WrapperSlot>`.
pub(super) const DENSE_SLOT_CAP: usize = 1 << 20;
const SLOT_INDEX_MASK: usize = 0x00FF_FFFF;

pub(super) enum WrapperSlot {
    Strong(v8::Global<v8::Object>),
    Weak(v8::Weak<v8::Object>),
}

pub(crate) struct DomWrapperTable {
    pub(super) dense: Vec<Option<(i32, WrapperSlot)>>,
    pub(super) overflow: HashMap<i32, WrapperSlot>,
    pub(super) pending_gc: Rc<RefCell<Vec<i32>>>,
    pub(super) pending_gc_flag: Rc<Cell<bool>>,
    /// Detached subtree roots kept alive solely because a queued `MutationRecord`
    /// still references them; parked out of `pending_gc` so normal allocations
    /// do not re-scan them quadratically, then re-queued once MO records drain.
    deferred_mo_gc: RefCell<Vec<i32>>,
    /// Nesting depth during which `drain_pending_gc_for_state` is deferred
    /// (e.g. while `MutationObserver` is materializing drained `DomMoRecord`s
    /// into V8 objects so detached targets are not freed mid-flush).
    gc_defer_depth: Rc<Cell<u32>>,
    upper_tag_strings: Vec<Option<v8::Global<v8::String>>>,
    lower_tag_strings: Vec<Option<v8::Global<v8::String>>>,
    /// Per-realm cached C++ `ObjectTemplate` + paired ctor `Function` (keeps
    /// `.prototype` rooted) for plain HTML tags, indexed by `tag_id - 1`.
    html_tag_templates: Vec<Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>>,
    /// Per-realm cached C++ `ObjectTemplate` for leaf DOM nodes
    /// (0=Comment, 1=Text, 2=DocumentFragment, 3=HTMLDocument, 4=Document, 5=Node).
    leaf_dom_templates: [Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>; 6],
    /// Per-realm cached native `NodeList` C++ `ObjectTemplate` (+ paired ctor).
    live_nl_template: Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>,
    /// Cached `v8::Private::for_api("diting#child-nodes")` for zero-alloc `.childNodes`.
    child_nodes_priv: Option<v8::Global<v8::Private>>,
    /// Lazily populated O(1) cache mirroring `globalThis.__diting_patch_slots`.
    patch_slots: Vec<Option<v8::Global<v8::Value>>>,
    /// Cached main `document` wrapper and override flag for O(1) `cb_win_doc_get`.
    main_doc: Option<v8::Global<v8::Object>>,
    doc_override_set: bool,
    foreign_doc_state: i8,
    main_doc_is_html: i8,
    main_doc_nid: i32,
    main_doc_ct_kind: i8,
    ce_binds_ever: bool,
    /// True once any non-Proxy isolated-world membrane wrapper has been created
    /// in this realm (`mark_membrane_object_backing`). When `false`,
    /// `unwrap_platform_proxy` skips the `get_private` V8 FFI check for all
    /// ordinary non-Proxy objects.
    has_membrane_objects: bool,
    /// True once any child iframe or isolated-world context has been attached
    /// to this realm. When `false`, `read_patch_slot` skips checking
    /// `top_global_for_child_global` before consulting `patch_slots`.
    has_child_iframes: bool,
    /// True once any unpaired UTF-16 surrogate attribute value has been written
    /// in this realm. When `false`, `getAttribute`/`setAttribute`/`removeAttribute`
    /// skip `PRIV_RAW_SURROGATE_ATTRS` V8 FFI lookups completely.
    has_surrogate_attrs: bool,
    /// True once `window`/`self`/`top` has been overwritten via `__ditingWinSlot`.
    has_win_self_override: bool,
    /// True once any `addEventListener(..., { capture: true })` has registered
    /// in this realm. When `false`, `dispatchEvent` skips empty capture walks.
    has_capture_listeners: bool,
    /// Root `NodeId`s of active `_IframeDocument` trees (`_isIframeDocRoot = true`)
    /// so wrappers inside live iframes stay `Strong` across GC cycles just like
    /// main-document connected nodes.
    pub(super) iframe_roots: HashSet<i32>,
    /// Refcounted per-iframe/frameless creation-realm prototype maps and node/attr
    /// creation-realm stamps (cleared automatically when subtrees are freed).
    pub(super) creation_realms: super::creation_realm::CreationRealmRegistry,
}

impl Default for DomWrapperTable {
    fn default() -> Self {
        Self::new()
    }
}

impl DomWrapperTable {
    pub(crate) fn new() -> Self {
        Self {
            dense: Vec::new(),
            overflow: HashMap::new(),
            pending_gc: Rc::new(RefCell::new(Vec::new())),
            pending_gc_flag: Rc::new(Cell::new(false)),
            deferred_mo_gc: RefCell::new(Vec::new()),
            gc_defer_depth: Rc::new(Cell::new(0)),
            upper_tag_strings: Vec::new(),
            lower_tag_strings: Vec::new(),
            html_tag_templates: Vec::new(),
            leaf_dom_templates: [const { None }; 6],
            live_nl_template: None,
            child_nodes_priv: None,
            patch_slots: Vec::new(),
            main_doc: None,
            doc_override_set: false,
            foreign_doc_state: -1,
            main_doc_is_html: -1,
            main_doc_nid: -1,
            main_doc_ct_kind: -1,
            ce_binds_ever: false,
            has_membrane_objects: false,
            has_child_iframes: false,
            has_surrogate_attrs: false,
            has_win_self_override: false,
            has_capture_listeners: false,
            iframe_roots: HashSet::new(),
            creation_realms: super::creation_realm::CreationRealmRegistry::new(),
        }
    }

    #[inline]
    fn dense_index(nid: i32) -> Option<usize> {
        if nid < 0 {
            return None;
        }
        let idx = (nid as usize) & SLOT_INDEX_MASK;
        (idx < DENSE_SLOT_CAP).then_some(idx)
    }

    #[inline]
    fn make_weak(
        pending_gc: &Rc<RefCell<Vec<i32>>>,
        pending_gc_flag: &Rc<Cell<bool>>,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
    ) -> WrapperSlot {
        let q = Rc::clone(pending_gc);
        let flag = Rc::clone(pending_gc_flag);
        let weak = v8::Weak::with_guaranteed_finalizer(
            scope,
            obj,
            Box::new(move || {
                diting_runtime::op_reg::guard_v8_boundary((), || {
                    if let Ok(mut pending) = q.try_borrow_mut() {
                        pending.push(nid);
                        flag.set(true);
                    }
                });
            }),
        );
        WrapperSlot::Weak(weak)
    }

    /// Immutable fast-path lookup (`&self`). Returns `Err(())` only if a dead
    /// weak slot was found and needs mutable cleanup.
    #[inline]
    pub(crate) fn get_ref<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        nid: i32,
    ) -> Result<Option<Local<'s, v8::Object>>, ()> {
        if let Some(idx) = Self::dense_index(nid) {
            let Some(Some((stored_nid, slot))) = self.dense.get(idx) else {
                return Ok(None);
            };
            if *stored_nid != nid {
                return Ok(None);
            }
            return match slot {
                WrapperSlot::Strong(g) => Ok(Some(Local::new(scope, g))),
                WrapperSlot::Weak(w) => match w.to_local(scope) {
                    Some(local) => Ok(Some(local)),
                    None => Err(()),
                },
            };
        }
        match self.overflow.get(&nid) {
            None => Ok(None),
            Some(WrapperSlot::Strong(g)) => Ok(Some(Local::new(scope, g))),
            Some(WrapperSlot::Weak(w)) => match w.to_local(scope) {
                Some(local) => Ok(Some(local)),
                None => Err(()),
            },
        }
    }

    /// Look up the live JS wrapper for `nid`, returning `None` if absent,
    /// generation-mismatched, or already collected by V8 GC.
    pub(crate) fn get<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        nid: i32,
    ) -> Option<Local<'s, v8::Object>> {
        if let Ok(hit) = self.get_ref(scope, nid) {
            return hit;
        }
        if let Some(idx) = Self::dense_index(nid) {
            if let Some(slot_opt) = self.dense.get_mut(idx) {
                *slot_opt = None;
            }
        } else {
            self.overflow.remove(&nid);
        }
        if let Ok(mut q) = self.pending_gc.try_borrow_mut() {
            q.push(nid);
            self.pending_gc_flag.set(true);
        }
        None
    }

    #[inline]
    pub(crate) fn is_live_ref(&self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            return match self.dense.get(idx) {
                Some(Some((stored_nid, WrapperSlot::Strong(_)))) => *stored_nid == nid,
                Some(Some((stored_nid, WrapperSlot::Weak(w)))) => {
                    *stored_nid == nid && !w.is_empty()
                }
                _ => false,
            };
        }
        match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => true,
            Some(WrapperSlot::Weak(w)) => !w.is_empty(),
            None => false,
        }
    }

    /// True if `nid` currently maps to a live Strong or non-empty Weak wrapper.
    /// Zero V8 HandleScope allocations.
    #[inline]
    pub(crate) fn is_live(&mut self, nid: i32) -> bool {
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
                WrapperSlot::Weak(w) => {
                    if !w.is_empty() {
                        return true;
                    }
                    *slot_opt = None;
                    return false;
                }
            }
        }
        match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => true,
            Some(WrapperSlot::Weak(w)) => {
                if !w.is_empty() {
                    true
                } else {
                    self.overflow.remove(&nid);
                    false
                }
            }
            None => false,
        }
    }

    /// True iff `nid` is currently stored as a live `Weak` wrapper.
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_weak(&self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            return matches!(
                self.dense.get(idx),
                Some(Some((stored_nid, WrapperSlot::Weak(w)))) if *stored_nid == nid && !w.is_empty()
            );
        }
        matches!(self.overflow.get(&nid), Some(WrapperSlot::Weak(w)) if !w.is_empty())
    }

    pub(crate) fn insert_strong(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
    ) {
        let g = v8::Global::new(scope, obj);
        self.store_slot(nid, WrapperSlot::Strong(g));
    }

    pub(crate) fn insert_weak(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
    ) {
        let slot = Self::make_weak(&self.pending_gc, &self.pending_gc_flag, scope, nid, obj);
        self.store_slot(nid, slot);
    }

    #[inline]
    fn store_slot(&mut self, nid: i32, slot: WrapperSlot) {
        if let Some(idx) = Self::dense_index(nid) {
            let len = self.dense.len();
            if idx == len {
                self.dense.push(Some((nid, slot)));
            } else if idx < len {
                self.dense[idx] = Some((nid, slot));
            } else {
                self.dense.resize_with(idx + 1, || None);
                self.dense[idx] = Some((nid, slot));
            }
        } else {
            self.overflow.insert(nid, slot);
        }
    }

    pub(crate) fn promote_nids(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nids: &[i32],
        hint: Option<(i32, Local<'_, v8::Object>)>,
    ) {
        for &nid in nids {
            if let Some(idx) = Self::dense_index(nid) {
                let Some(slot_opt) = self.dense.get_mut(idx) else {
                    continue;
                };
                let needs_promote = matches!(
                    slot_opt.as_ref(),
                    Some((stored_nid, WrapperSlot::Weak(_))) if *stored_nid == nid
                );
                if !needs_promote {
                    continue;
                }
                let local_opt = match hint {
                    Some((hnid, hobj)) if hnid == nid => Some(hobj),
                    _ => match slot_opt.as_ref() {
                        Some((_, WrapperSlot::Weak(w))) => w.to_local(scope),
                        _ => None,
                    },
                };
                match local_opt {
                    Some(local) => {
                        let g = v8::Global::new(scope, local);
                        *slot_opt = Some((nid, WrapperSlot::Strong(g)));
                    }
                    None => {
                        *slot_opt = None;
                    }
                }
            } else if matches!(self.overflow.get(&nid), Some(WrapperSlot::Weak(_))) {
                let local_opt = match hint {
                    Some((hnid, hobj)) if hnid == nid => Some(hobj),
                    _ => match self.overflow.get(&nid) {
                        Some(WrapperSlot::Weak(w)) => w.to_local(scope),
                        _ => None,
                    },
                };
                match local_opt {
                    Some(local) => {
                        let g = v8::Global::new(scope, local);
                        self.overflow.insert(nid, WrapperSlot::Strong(g));
                    }
                    None => {
                        self.overflow.remove(&nid);
                    }
                }
            }
        }
    }

    pub(crate) fn demote_nids(&mut self, scope: &mut v8::PinScope<'_, '_>, nids: &[i32]) {
        for &nid in nids {
            if let Some(idx) = Self::dense_index(nid) {
                let Some(slot_opt) = self.dense.get_mut(idx) else {
                    continue;
                };
                let local_opt = match slot_opt.as_ref() {
                    Some((stored_nid, WrapperSlot::Strong(g))) if *stored_nid == nid => {
                        Some(Local::new(scope, g))
                    }
                    _ => None,
                };
                if let Some(local) = local_opt {
                    let weak =
                        Self::make_weak(&self.pending_gc, &self.pending_gc_flag, scope, nid, local);
                    *slot_opt = Some((nid, weak));
                }
            } else {
                let local_opt = match self.overflow.get(&nid) {
                    Some(WrapperSlot::Strong(g)) => Some(Local::new(scope, g)),
                    _ => None,
                };
                if let Some(local) = local_opt {
                    let weak =
                        Self::make_weak(&self.pending_gc, &self.pending_gc_flag, scope, nid, local);
                    self.overflow.insert(nid, weak);
                }
            }
        }
    }

    pub(crate) fn has_live_in_subtree(
        &mut self,
        dom: DirectDom<'_>,
        root: i32,
        pinned: Option<&HashSet<i32>>,
    ) -> bool {
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(n) = stack.pop() {
            if !seen.insert(n) || seen.len() > 200_000 {
                continue;
            }
            if self.is_live(n) || pinned.is_some_and(|p| p.contains(&n)) {
                return true;
            }
            let mut c = dom.first_child(n);
            while c >= 0 {
                if c == n {
                    break;
                }
                stack.push(c);
                c = dom.next_sibling(c);
            }
            let sr = dom.shadow_root_nid(n);
            if sr >= 0 {
                stack.push(sr);
            }
            let tc = dom.template_contents_existing(n);
            if tc >= 0 {
                stack.push(tc);
            }
        }
        false
    }

    #[inline]
    pub(crate) fn has_pending_gc(&self) -> bool {
        self.pending_gc_flag.get()
    }

    #[inline]
    pub(crate) fn take_pending_gc(&self) -> Vec<i32> {
        self.pending_gc_flag.set(false);
        self.pending_gc
            .try_borrow_mut()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    #[inline]
    pub(crate) fn has_iframe_roots(&self) -> bool {
        !self.iframe_roots.is_empty()
    }

    #[inline]
    pub(crate) fn is_iframe_root(&self, nid: i32) -> bool {
        !self.iframe_roots.is_empty() && self.iframe_roots.contains(&nid)
    }

    pub(crate) fn clear(&mut self) {
        self.dense.clear();
        self.overflow.clear();
        self.upper_tag_strings.clear();
        self.lower_tag_strings.clear();
        self.html_tag_templates.clear();
        self.leaf_dom_templates = [const { None }; 6];
        self.live_nl_template = None;
        self.child_nodes_priv = None;
        self.patch_slots.clear();
        self.main_doc = None;
        self.doc_override_set = false;
        self.foreign_doc_state = -1;
        self.main_doc_is_html = -1;
        self.main_doc_nid = -1;
        self.main_doc_ct_kind = -1;
        self.ce_binds_ever = false;
        self.has_membrane_objects = false;
        self.has_child_iframes = false;
        self.has_surrogate_attrs = false;
        self.has_win_self_override = false;
        self.has_capture_listeners = false;
        self.iframe_roots.clear();
        self.creation_realms.clear();
        self.pending_gc_flag.set(false);
        self.gc_defer_depth.set(0);
        if let Ok(mut q) = self.pending_gc.try_borrow_mut() {
            q.clear();
        }
    }
}

// ============================================================================
// Realm-scoped fast helpers (zero-Rc-clone TLS mirror + Context slot fallback)
// ============================================================================

#[inline]
pub(super) fn with_wrappers_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&RefCell<DomWrapperTable>) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_ref(scope, |st| {
        (f_opt.take().unwrap())(&st.dom_wrappers)
    }) {
        return Some(res);
    }
    let st = crate::realm_state::ensure_realm_from_scope(scope)?;
    Some((f_opt.take().unwrap())(&st.dom_wrappers))
}

#[inline]
pub(super) fn with_wrappers_ref_mut<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &RefCell<DomWrapperTable>) -> R,
) -> Option<R> {
    let addr = diting_runtime::isolate_identity(scope);
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_addr(addr, |st| {
        (f_opt.take().unwrap())(scope, &st.dom_wrappers)
    }) {
        return Some(res);
    }
    let st = crate::realm_state::ensure_realm_from_scope(scope)?;
    Some((f_opt.take().unwrap())(scope, &st.dom_wrappers))
}

#[inline]
fn resolve_wrappers(scope: &v8::PinScope<'_, '_>) -> Option<Rc<RefCell<DomWrapperTable>>> {
    crate::realm_state::ensure_realm_from_scope(scope).map(|st| st.dom_wrappers.clone())
}

#[inline]
pub(crate) fn wrapper_get_fast_by_addr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    addr: usize,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    if let Some(hit) = crate::realm_state::with_active_realm_addr(addr, |st| {
        let tbl = &st.dom_wrappers;
        let fast = tbl.borrow().get_ref(scope, nid);
        match fast {
            Ok(v) => v,
            Err(()) => tbl.borrow_mut().get(scope, nid),
        }
    }) {
        return hit;
    }
    wrapper_get_fast(scope, nid)
}

#[inline]
pub(crate) fn wrapper_get_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let hit = tbl.borrow().get_ref(scope, nid);
        match hit {
            Ok(v) => v,
            Err(()) => tbl.borrow_mut().get(scope, nid),
        }
    })
    .flatten()
}

#[inline]
pub(crate) fn wrapper_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    wrapper_get_fast(scope, nid)
}

#[inline]
pub(crate) fn wrapper_is_live(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().is_live_ref(nid)).unwrap_or(false)
}

#[inline]
pub(crate) fn wrapper_is_live_by_addr(addr: usize, nid: i32) -> bool {
    crate::realm_state::with_active_realm_addr(addr, |st| st.dom_wrappers.borrow().is_live_ref(nid))
        .unwrap_or(false)
}

/// Merged single-TLS-hop check for detached `appendChild`: returns
/// `Some(has_pending_gc)` iff `foreign_doc_state == 0` in the active realm.
#[inline]
pub(crate) fn detached_append_realm_ready(scope: &v8::PinScope<'_, '_>) -> Option<bool> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        (t.foreign_doc_state == 0).then(|| t.has_pending_gc())
    })
    .flatten()
}

#[inline]
pub(crate) fn cached_html_tag_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
    upper: bool,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let idx = (tag_id - 1) as usize;
    let cached = with_wrappers_ref_mut(scope, |scope, tbl| {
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
        let s = istr(
            scope,
            if upper {
                upper_s.as_bytes()
            } else {
                lower_s.as_bytes()
            },
        );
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
    });
    Some(cached.unwrap_or_else(|| {
        istr(
            scope,
            if upper {
                upper_s.as_bytes()
            } else {
                lower_s.as_bytes()
            },
        )
    }))
}

/// Merged single-TLS-hop fast path for `Element.prototype.tagName` on known HTML
/// tags: checks `foreign_doc_state == 0 && main_doc_is_html >= 0` AND fetches (or
/// lazily populates) the cached tag string in ONE `DomWrapperTable` access.
#[inline]
pub(crate) fn cached_html_tag_str_if_main<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let idx = (tag_id - 1) as usize;
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let fast = {
            let t = tbl.borrow();
            if t.foreign_doc_state != 0 || t.main_doc_is_html < 0 {
                return None;
            }
            let upper = t.main_doc_is_html != 0;
            let vec = if upper {
                &t.upper_tag_strings
            } else {
                &t.lower_tag_strings
            };
            (
                upper,
                vec.get(idx)
                    .and_then(|o| o.as_ref())
                    .map(|g| Local::new(scope, g)),
            )
        };
        if let Some(s) = fast.1 {
            return Some(s);
        }
        let upper = fast.0;
        let s = istr(
            scope,
            if upper {
                upper_s.as_bytes()
            } else {
                lower_s.as_bytes()
            },
        );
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
        Some(s)
    })
    .flatten()
}

#[inline]
pub(crate) fn cached_html_tag_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if tag_id == 0 {
        return None;
    }
    let idx = (tag_id - 1) as usize;
    with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .html_tag_templates
            .get(idx)
            .and_then(|o| o.as_ref())
            .map(|(g, _)| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_html_tag_template(
    scope: &mut v8::PinScope<'_, '_>,
    tag_id: u8,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    if tag_id == 0 || tag_id == HTML_TAG_FORM || tag_id == HTML_TAG_SELECT {
        return;
    }
    let idx = (tag_id - 1) as usize;
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if t.html_tag_templates.len() <= idx {
            t.html_tag_templates
                .resize_with(KNOWN_HTML_TAGS.len(), || None);
        }
        t.html_tag_templates[idx] = Some((
            v8::Global::new(scope, tmpl),
            v8::Global::new(scope, alloc_fn),
        ));
    });
}

#[inline]
pub(crate) fn cached_leaf_dom_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .leaf_dom_templates
            .get(slot)
            .and_then(|o| o.as_ref())
            .map(|(g, _)| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_leaf_dom_template(
    scope: &mut v8::PinScope<'_, '_>,
    slot: usize,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    let _ = with_wrappers_ref(scope, |tbl| {
        if let Some(entry) = tbl.borrow_mut().leaf_dom_templates.get_mut(slot) {
            *entry = Some((
                v8::Global::new(scope, tmpl),
                v8::Global::new(scope, alloc_fn),
            ));
        }
    });
}

#[inline]
pub(crate) fn cached_live_nl_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .live_nl_template
            .as_ref()
            .map(|(g, _)| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_live_nl_template(
    scope: &mut v8::PinScope<'_, '_>,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().live_nl_template = Some((
            v8::Global::new(scope, tmpl),
            v8::Global::new(scope, alloc_fn),
        ));
    });
}

#[inline]
pub(crate) fn cached_child_nodes_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Private> {
    if let Some(pk) = with_wrappers_ref_mut(scope, |scope, tbl| {
        let hit = tbl
            .borrow()
            .child_nodes_priv
            .as_ref()
            .map(|g| Local::new(scope, g));
        if let Some(pk) = hit {
            return pk;
        }
        let k = istr(scope, b"diting#child-nodes");
        let pk = v8::Private::for_api(scope, Some(k));
        tbl.borrow_mut().child_nodes_priv = Some(v8::Global::new(scope, pk));
        pk
    }) {
        return pk;
    }
    let k = istr(scope, b"diting#child-nodes");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(crate) fn cached_patch_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx: usize,
) -> Option<Local<'s, v8::Value>> {
    with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .patch_slots
            .get(idx)
            .and_then(|o| o.as_ref())
            .map(|g| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_patch_slot(
    scope: &mut v8::PinScope<'_, '_>,
    idx: usize,
    val: Local<'_, v8::Value>,
) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if t.patch_slots.len() <= idx {
            t.patch_slots.resize_with(idx + 1, || None);
        }
        t.patch_slots[idx] = Some(v8::Global::new(scope, val));
    });
}

#[inline]
pub(crate) fn cached_patch_slots_len(scope: &v8::PinScope<'_, '_>) -> usize {
    with_wrappers_ref(scope, |tbl| tbl.borrow().patch_slots.len()).unwrap_or(0)
}

#[inline]
pub(crate) fn cached_main_doc_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Object>> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if t.doc_override_set {
            return None;
        }
        t.main_doc.as_ref().map(|g| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_cached_main_doc(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().main_doc = Some(v8::Global::new(scope, doc));
    });
}

#[inline]
pub(crate) fn set_doc_override_active(scope: &v8::PinScope<'_, '_>, active: bool) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().doc_override_set = active;
    });
}

#[inline]
pub(crate) fn has_membrane_objects(scope: &v8::PinScope<'_, '_>) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().has_membrane_objects).unwrap_or(true)
}

#[inline]
pub(crate) fn mark_membrane_objects_present(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_membrane_objects = true;
    });
}

#[inline]
pub(crate) fn has_child_iframes(scope: &v8::PinScope<'_, '_>) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().has_child_iframes).unwrap_or(true)
}

#[inline]
pub(crate) fn mark_child_iframes_present(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_child_iframes = true;
    });
}

#[inline]
pub(crate) fn has_surrogate_attrs(scope: &v8::PinScope<'_, '_>) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().has_surrogate_attrs).unwrap_or(true)
}

#[inline]
pub(crate) fn mark_surrogate_attrs_present(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_surrogate_attrs = true;
    });
}

#[inline]
pub(crate) fn has_win_self_override(scope: &v8::PinScope<'_, '_>) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().has_win_self_override).unwrap_or(true)
}

#[inline]
pub fn mark_win_self_override(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_win_self_override = true;
    });
}

#[inline]
pub(crate) fn has_capture_listeners(scope: &v8::PinScope<'_, '_>) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().has_capture_listeners).unwrap_or(true)
}

#[inline]
pub(crate) fn mark_capture_listeners_present(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_capture_listeners = true;
    });
}

#[inline]
pub(crate) fn cached_realm_doc_flags(scope: &v8::PinScope<'_, '_>) -> Option<(i8, i8)> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        (t.foreign_doc_state, t.main_doc_is_html)
    })
}

#[inline]
pub(crate) fn set_cached_foreign_doc_state(scope: &v8::PinScope<'_, '_>, level: i32) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if (level as i8) > t.foreign_doc_state {
            t.foreign_doc_state = level as i8;
        }
    });
}

#[inline]
pub(crate) fn set_cached_main_doc_is_html(scope: &v8::PinScope<'_, '_>, is_html: bool) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().main_doc_is_html = i8::from(is_html);
    });
}

#[inline]
pub(crate) fn cached_main_doc_create_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc_nid: i32,
    tag_id: u8,
) -> Option<(bool, bool, Option<Local<'s, v8::ObjectTemplate>>)> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if t.main_doc_nid != doc_nid || t.main_doc_ct_kind < 0 {
            return None;
        }
        let tmpl = if tag_id > 0 && tag_id != HTML_TAG_FORM && tag_id != HTML_TAG_SELECT {
            t.html_tag_templates
                .get((tag_id - 1) as usize)
                .and_then(|o| o.as_ref())
                .map(|(g, _)| Local::new(scope, g))
        } else {
            None
        };
        Some((t.main_doc_ct_kind == 0, t.main_doc_ct_kind <= 1, tmpl))
    })
    .flatten()
}

#[inline]
pub(crate) fn set_cached_main_doc_info(scope: &v8::PinScope<'_, '_>, doc_nid: i32, ct_kind: i8) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        t.main_doc_nid = doc_nid;
        t.main_doc_ct_kind = ct_kind;
    });
}

#[inline]
pub(crate) fn reset_cached_main_doc_info(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        t.main_doc_nid = -1;
        t.main_doc_ct_kind = -1;
        t.main_doc_is_html = -1;
        t.main_doc = None;
    });
}

#[inline]
pub(crate) fn cached_ce_binds_ever_fast(scope: &v8::PinScope<'_, '_>) -> Option<bool> {
    with_wrappers_ref(scope, |tbl| tbl.borrow().ce_binds_ever)
}

#[inline]
pub(crate) fn set_cached_ce_binds_ever(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().ce_binds_ever = true;
    });
}

pub(super) fn dom_subtree_root(dom: DirectDom<'_>, nid: i32) -> i32 {
    let mut root = nid;
    for _ in 0..100_000 {
        let p = dom.parent_node(root);
        if p >= 0 {
            root = p;
            continue;
        }
        let host = dom.shadow_host_nid(root);
        if host >= 0 {
            root = host;
            continue;
        }
        let thost = dom.template_host_nid(root);
        if thost >= 0 {
            root = thost;
            continue;
        }
        break;
    }
    root
}

pub(super) fn collect_subtree_nids(dom: DirectDom<'_>, root: i32) -> Vec<i32> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut seen = HashSet::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) || seen.len() > 200_000 {
            continue;
        }
        out.push(n);
        let mut c = dom.first_child(n);
        while c >= 0 {
            if c == n {
                break;
            }
            stack.push(c);
            c = dom.next_sibling(c);
        }
        let sr = dom.shadow_root_nid(n);
        if sr >= 0 {
            stack.push(sr);
        }
        let tc = dom.template_contents_existing(n);
        if tc >= 0 {
            stack.push(tc);
        }
    }
    out
}

/// Set `_isIframeDocRoot` on `node` and keep `DomWrapperTable::iframe_roots`
/// and wrapper strong/weak promotion in sync so wrappers inside a live
/// `<iframe>` document (and their event listeners / expandos) cannot be
/// collected by V8 GC.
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
        let nids = with_dom_tree_ref(scope, |dom| {
            dom.set_subdoc_root(nid, true);
            collect_subtree_nids(dom, nid)
        })
        .unwrap_or_else(|| vec![nid]);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            t.iframe_roots.insert(nid);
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
            t.iframe_roots.remove(&nid);
            if !demote.is_empty() {
                t.demote_nids(scope, &demote);
            }
        });
        super::table_gc::demote_disconnected_strong_wrappers(scope);
    }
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

pub(crate) fn wrapper_birth(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    let Some(table) = resolve_wrappers(scope) else {
        return;
    };
    let should_drain = table.borrow().has_pending_gc();
    if should_drain {
        drain_pending_gc(scope);
    }
    let (has_iframes, creation_rid) = {
        let t = table.borrow();
        (t.has_iframe_roots(), t.creation_realms.node_realm(nid))
    };
    let (weak_cand, root_nid) = with_dom_tree_ref(scope, |dom| {
        let cand = dom.is_detached_weak_candidate(nid);
        let root = if has_iframes && (cand || !dom.is_connected(nid)) {
            dom_subtree_root(dom, nid)
        } else {
            -1
        };
        (cand, root)
    })
    .unwrap_or((false, -1));
    let in_iframe_root = has_iframes && root_nid >= 0 && table.borrow().is_iframe_root(root_nid);
    let should_be_weak = weak_cand && !in_iframe_root;
    if should_be_weak {
        table.borrow_mut().insert_weak(scope, nid, obj);
    } else {
        table.borrow_mut().insert_strong(scope, nid, obj);
    }
    if creation_rid != 0 {
        crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm_cur(
            scope,
            creation_rid,
            obj,
        );
    } else if in_iframe_root && let Some(root_el) = wrapper_get_fast(scope, root_nid) {
        crate::webidl::iframe::iframe_proto::reproto_from_iframe_root(scope, root_el, obj);
    }
}

/// Return all currently materialized live JS wrappers in the DOM subtree rooted
/// at `root_nid` (used during iframe construction to re-prototype the initial
/// `<html>`/`<head>`/`<body>` nodes minted before `_IframeWindow` existed).
pub(crate) fn collect_live_subtree_wrappers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root_nid: i32,
) -> Vec<Local<'s, v8::Object>> {
    if root_nid < 0 {
        return Vec::new();
    }
    let nids = with_dom_tree_ref(scope, |dom| collect_subtree_nids(dom, root_nid))
        .unwrap_or_else(|| vec![root_nid]);
    let mut out = Vec::new();
    for n in nids {
        if let Some(w) = wrapper_get_fast(scope, n) {
            out.push(w);
        }
    }
    out
}

#[inline]
pub(crate) fn wrapper_insert_weak(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    let need_drain = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if t.has_pending_gc() {
            true
        } else {
            t.insert_weak(scope, nid, obj);
            false
        }
    });
    if need_drain == Some(true) {
        drain_pending_gc(scope);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            tbl.borrow_mut().insert_weak(scope, nid, obj);
        });
    }
}

#[inline]
pub(crate) fn wrapper_insert_strong(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    let need_drain = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if t.has_pending_gc() {
            true
        } else {
            t.insert_strong(scope, nid, obj);
            false
        }
    });
    if need_drain == Some(true) {
        drain_pending_gc(scope);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            tbl.borrow_mut().insert_strong(scope, nid, obj);
        });
    }
}

#[inline]
pub(crate) fn wrapper_promote_nids(
    scope: &mut v8::PinScope<'_, '_>,
    nids: &[i32],
    hint: Option<(i32, Local<'_, v8::Object>)>,
) {
    if nids.is_empty() {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow_mut().promote_nids(scope, nids, hint);
    });
}

#[inline]
pub(crate) fn wrapper_demote_nids(scope: &mut v8::PinScope<'_, '_>, nids: &[i32]) {
    if nids.is_empty() {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow_mut().demote_nids(scope, nids);
    });
}

pub(crate) fn drain_pending_gc(scope: &v8::PinScope<'_, '_>) -> bool {
    if with_wrappers_ref(scope, |tbl| tbl.borrow().has_pending_gc()) == Some(false) {
        return false;
    }
    let Some(state) = crate::realm_state::realm_from_context(scope.get_current_context())
        .or_else(|| crate::realm_state::realm_from_scope(scope))
    else {
        return false;
    };
    drain_pending_gc_for_state(&state)
}

/// RAII guard for `gc_defer_depth` so early returns or unwinds never leave
/// DOM subtree GC permanently disabled for the realm.
pub(crate) struct GcDeferGuard {
    depth: Option<Rc<Cell<u32>>>,
}

impl Drop for GcDeferGuard {
    fn drop(&mut self) {
        if let Some(d) = self.depth.take() {
            d.set(d.get().saturating_sub(1));
        }
    }
}

pub(crate) fn defer_pending_gc_guard(scope: &v8::PinScope<'_, '_>) -> GcDeferGuard {
    let depth = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        t.gc_defer_depth
            .set(t.gc_defer_depth.get().saturating_add(1));
        Rc::clone(&t.gc_defer_depth)
    });
    GcDeferGuard { depth }
}

/// Move any MO-pinned subtree roots back onto `pending_gc` once MutationObserver
/// records have drained, so the next GC pass reclaims them without quadratic
/// rescans while records were queued.
pub(crate) fn requeue_deferred_mo_gc(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let Ok(mut mo_q) = t.deferred_mo_gc.try_borrow_mut() else {
            return;
        };
        if mo_q.is_empty() {
            return;
        }
        if let Ok(mut q) = t.pending_gc.try_borrow_mut() {
            q.extend(mo_q.drain(..));
            t.pending_gc_flag.set(true);
        };
    });
}

#[inline]
pub(crate) fn has_surrogate_attrs_by_addr(addr: usize) -> bool {
    crate::realm_state::with_active_realm_addr(addr, |st| {
        st.dom_wrappers.borrow().has_surrogate_attrs
    })
    .unwrap_or(true)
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
    let dom = DirectDom(&dom_tree);
    let mo_pinned = {
        let core = state.dom_core.borrow();
        if core.mo_has_pending_records() {
            let mut set = HashSet::new();
            if !core.mo_collect_pending_nids(&mut set) {
                // `mo_registry` is mutably borrowed up the stack; re-queue
                // `pending` and abort this drain so we never free an MO-pinned node.
                let tbl = state.dom_wrappers.borrow();
                if let Ok(mut q) = tbl.pending_gc.try_borrow_mut() {
                    q.extend(pending);
                    tbl.pending_gc_flag.set(true);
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
    let mut checked_roots: HashSet<i32> = HashSet::new();
    let mut freed_any = false;
    for nid in pending {
        if nid < 0 {
            continue;
        }
        if state.dom_wrappers.borrow_mut().is_live(nid) {
            continue;
        }
        let root = dom_subtree_root(dom, nid);
        if !checked_roots.insert(root) {
            continue;
        }
        if dom.is_connected(root) || state.dom_wrappers.borrow().is_iframe_root(root) {
            continue;
        }
        let any_live =
            state
                .dom_wrappers
                .borrow_mut()
                .has_live_in_subtree(dom, root, mo_pinned.as_ref());
        if !any_live {
            super::creation_realm::purge_subtree_creation_realms_for_state(state, dom, root);
            if dom.free_subtree(root) {
                freed_any = true;
            }
        } else if mo_pinned.is_some()
            && !state
                .dom_wrappers
                .borrow_mut()
                .has_live_in_subtree(dom, root, None)
        {
            deferred_mo.push(root);
        }
    }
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
