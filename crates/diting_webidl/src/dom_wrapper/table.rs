//! Per-realm `DomWrapperTable` strong/weak wrapper identity, GC draining, and
//! realm-scoped hot caches (HTML tag strings, C++ `ObjectTemplate` allocators,
//! `Private` keys, patch slots, and main `document`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use v8::Local;

use super::{HTML_TAG_FORM, HTML_TAG_SELECT, KNOWN_HTML_TAGS};
use crate::dom_direct::DirectDom;

/// Dense vector cap (`1 << 20` = 1,048,576 slots). Nodes beyond this slot index
/// or with negative nids fall back to `overflow: HashMap<i32, WrapperSlot>`.
pub(super) const DENSE_SLOT_CAP: usize = 1 << 20;
const SLOT_INDEX_MASK: usize = 0x00FF_FFFF;

pub(super) enum WrapperSlot {
    Strong(v8::Global<v8::Object>),
    /// Unarmed weak handle (`v8::Weak::new` — zero closure Box, zero
    /// `finalizer_map` entry, zero V8 second-pass callback). Watched by the
    /// shared per-GC sentinel; if still alive after its first GC cycle,
    /// `drain_pending_gc_for_state` lazily upgrades it to `WeakArmed`.
    Weak(v8::Weak<v8::Object>),
    /// Weak handle armed with a guaranteed finalizer pushing its `nid` to
    /// `pending_gc` on collection.
    WeakArmed(v8::Weak<v8::Object>),
}

pub(super) const FP_HAS_IFRAMES: u8 = 1 << 0;
pub(super) const FP_HAS_SURROGATE: u8 = 1 << 1;
pub(super) const FP_HAS_CAPTURE: u8 = 1 << 2;
pub(super) const FP_HAS_MEMBRANE: u8 = 1 << 3;
pub(super) const FP_HAS_WIN_SELF: u8 = 1 << 4;
pub(super) const FP_CE_BINDS: u8 = 1 << 5;
pub(super) const PENDING_GC_AUTO_BATCH: usize = 64;

/// Per-isolate fast pointer table in V8 `Isolate::set_data(0)`, eliminating
/// `_tlv_get_addr` TLS lookups across hot DOM/collection/Fast-API paths.
/// Jointly owned by `DomWrapperTable` + `FastPtrsOwner` (Isolate slot) so
/// `SharedIsolate` teardown never UAFs; concurrent multi-VM isolates poison
/// slot `0` with `MULTI_REALM_SENTINEL` and fall back to `ACTIVE_WEBIDL_REALM`.
#[repr(C)]
pub(crate) struct IsolateFastPtrs {
    pub(crate) alive: Cell<bool>,
    pub(crate) active: Cell<bool>,
    pub(crate) multi_realm: Cell<bool>,
    pub(crate) foreign_doc_state: Cell<i8>,
    pub(crate) main_doc_is_html: Cell<i8>,
    pub(crate) flags: Cell<u8>,
    pub(crate) realm_state: Cell<*const crate::realm_state::WebidlRealmState>,
    pub(crate) wrappers: Cell<*const RefCell<DomWrapperTable>>,
    pub(crate) priv_keys: Cell<*const RefCell<crate::webidl::core::v8_util::PrivKeyMap>>,
    pub(crate) in_click_nids: RefCell<Vec<i32>>,
}
impl IsolateFastPtrs {
    fn new() -> Self {
        Self {
            alive: Cell::new(false),
            active: Cell::new(false),
            multi_realm: Cell::new(false),
            foreign_doc_state: Cell::new(-1),
            main_doc_is_html: Cell::new(-1),
            flags: Cell::new(0),
            realm_state: Cell::new(std::ptr::null()),
            wrappers: Cell::new(std::ptr::null()),
            priv_keys: Cell::new(std::ptr::null()),
            in_click_nids: RefCell::new(Vec::new()),
        }
    }
    #[inline(always)]
    pub(crate) fn set_flag(&self, bit: u8) {
        self.flags.set(self.flags.get() | bit);
    }
    #[inline(always)]
    pub(crate) fn clear_flag(&self, bit: u8) {
        self.flags.set(self.flags.get() & !bit);
    }
    #[inline(always)]
    pub(crate) fn has_membrane(&self) -> bool {
        (self.flags.get() & FP_HAS_MEMBRANE) != 0
    }
    pub(crate) fn invalidate(&self) {
        self.alive.set(false);
        self.realm_state.set(std::ptr::null());
        self.wrappers.set(std::ptr::null());
        self.priv_keys.set(std::ptr::null());
        self.foreign_doc_state.set(-1);
        self.main_doc_is_html.set(-1);
        self.flags.set(0);
        if let Ok(mut c) = self.in_click_nids.try_borrow_mut() {
            c.clear();
        }
    }
}
struct FastPtrsOwner(#[allow(dead_code)] Rc<IsolateFastPtrs>);
const ISO_FAST_PTRS_SLOT: u32 = 0;
const MULTI_REALM_SENTINEL: usize = 1;

pub(super) struct PendingGcQueue {
    pub(super) flag: Cell<bool>,
    pub(super) auto_drain_ready: Cell<bool>,
    pub(super) needs_arm: Cell<bool>,
    pub(super) queue: RefCell<Vec<i32>>,
    /// Detached `nid`s demoted or inserted as unarmed `WrapperSlot::Weak` since
    /// the current GC sentinel was armed; moved in bulk to `queue` when the
    /// single sentinel finalizer fires on V8 GC.
    pub(super) unarmed_roots: RefCell<Vec<i32>>,
    pub(super) sentinel_armed: Cell<bool>,
}

impl PendingGcQueue {
    fn new() -> Self {
        Self {
            flag: Cell::new(false),
            auto_drain_ready: Cell::new(false),
            needs_arm: Cell::new(false),
            queue: RefCell::new(Vec::new()),
            unarmed_roots: RefCell::new(Vec::new()),
            sentinel_armed: Cell::new(false),
        }
    }

    #[inline(always)]
    pub(super) fn push_from_finalizer(&self, nid: i32) {
        if let Ok(mut q) = self.queue.try_borrow_mut() {
            q.push(nid);
            self.flag.set(true);
            self.auto_drain_ready.set(true);
            self.needs_arm.set(true);
        }
    }

    #[inline]
    pub(super) fn flush_unarmed_on_gc(&self) {
        self.sentinel_armed.set(false);
        if let (Ok(mut u), Ok(mut q)) = (
            self.unarmed_roots.try_borrow_mut(),
            self.queue.try_borrow_mut(),
        ) && !u.is_empty()
        {
            q.extend(u.drain(..));
            self.flag.set(true);
            self.auto_drain_ready.set(true);
            self.needs_arm.set(true);
        }
    }
}

pub(crate) struct DomWrapperTable {
    pub(super) dense: Vec<Option<(i32, WrapperSlot)>>,
    pub(super) overflow: HashMap<i32, WrapperSlot>,
    pub(super) pending_gc: Rc<PendingGcQueue>,
    /// Single shared per-GC-cycle sentinel whose guaranteed finalizer flushes
    /// `pending_gc.unarmed_roots` on V8 GC, replacing hundreds of per-wrapper
    /// `Box<dyn FnOnce()>` finalizers with 1 callback per GC cycle.
    pub(super) gc_sentinel: Option<v8::Weak<v8::Object>>,
    /// Detached subtree roots kept alive solely because a queued `MutationRecord`
    /// still references them; parked out of `pending_gc` so normal allocations
    /// do not re-scan them quadratically, then re-queued once MO records drain.
    pub(super) deferred_mo_gc: RefCell<Vec<i32>>,
    /// Nesting depth during which `drain_pending_gc_for_state` is deferred
    /// (e.g. while `MutationObserver` is materializing drained `DomMoRecord`s
    /// into V8 objects so detached targets are not freed mid-flush).
    pub(super) gc_defer_depth: Rc<Cell<u32>>,
    pub(super) upper_tag_strings: Vec<Option<v8::Global<v8::String>>>,
    pub(super) lower_tag_strings: Vec<Option<v8::Global<v8::String>>>,
    pub(super) node_name_strings: [Option<v8::Global<v8::String>>; 5],
    /// Per-realm cached C++ `ObjectTemplate` + paired ctor `Function` (keeps
    /// `.prototype` rooted) for plain HTML tags, indexed by `tag_id - 1`.
    pub(super) html_tag_templates:
        Vec<Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>>,
    /// Per-realm cached C++ `ObjectTemplate` for leaf DOM nodes
    /// (0=Comment, 1=Text, 2=DocumentFragment, 3=HTMLDocument, 4=Document, 5=Node).
    pub(super) leaf_dom_templates:
        [Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>; 6],
    /// Per-realm cached native `NodeList` C++ `ObjectTemplate` (+ paired ctor).
    live_nl_template: Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>,
    /// Per-realm cached native `HTMLCollection` C++ `ObjectTemplate` (+ paired ctor).
    live_hc_template: Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>,
    /// Cached `v8::Private::for_api("diting#child-nodes")` for zero-alloc `.childNodes`.
    child_nodes_priv: Option<v8::Global<v8::Private>>,
    /// Cached internalized `"__parserScriptCeiling"` key for live collections.
    pub(super) parser_ceil_key: Option<v8::Global<v8::String>>,
    /// Per-realm cached C++ `ObjectTemplate` (+ paired ctor `Function`) for
    /// `DOMParser.parseFromString` documents (0 = HTML, 1 = XML).
    pub(super) dp_doc_templates:
        [Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>; 2],
    /// Lazily populated O(1) cache mirroring `globalThis.__diting_patch_slots`.
    patch_slots: Vec<Option<v8::Global<v8::Value>>>,
    /// Cached main `document` wrapper and override flag for O(1) `cb_win_doc_get`.
    main_doc: Option<v8::Global<v8::Object>>,
    doc_override_set: bool,
    pub(super) foreign_doc_state: i8,
    pub(super) main_doc_is_html: i8,
    pub(super) has_non_html_doc: bool,
    main_doc_nid: i32,
    main_doc_ct_kind: i8,
    pub(super) ce_binds_ever: bool,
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
    pub(super) has_surrogate_attrs: bool,
    /// True once `window`/`self`/`top` has been overwritten via `__ditingWinSlot`.
    has_win_self_override: bool,
    /// True once any `addEventListener(..., { capture: true })` has registered
    /// in this realm. When `false`, `dispatchEvent` skips empty capture walks.
    pub(super) has_capture_listeners: bool,
    /// Root `NodeId`s of active `_IframeDocument` trees (`_isIframeDocRoot = true`)
    /// so wrappers inside live iframes stay `Strong` across GC cycles just like
    /// main-document connected nodes.
    pub(super) iframe_roots: HashSet<i32>,
    pub(super) single_iframe_root: i32,
    /// Cached `iframe_root_nid -> creation_realm_id` map so hot `innerHTML`
    /// inside live iframes resolves the creation realm in O(1) without JS lookups.
    pub(super) iframe_root_realms: HashMap<i32, u32>,
    /// Every `NodeId` that currently carries own `_isIframeDocRoot` (live
    /// iframes AND detached `DOMParser` roots). Lets `parentNode` / `parentElement`
    /// / `previousSibling` skip V8 `has_own_property("_isIframeDocRoot")` in O(1)
    /// pure Rust for all other 99.9% of nodes inside iframes.
    pub(super) doc_root_nids: HashSet<i32>,
    pub(super) single_doc_root: i32,
    /// Refcounted per-iframe/frameless creation-realm prototype maps and node/attr
    /// creation-realm stamps (cleared automatically when subtrees are freed).
    pub(super) creation_realms: super::creation_realm::CreationRealmRegistry,
    /// Weak handles tying `CanvasRenderingContext2D` native backing stores to
    /// V8 GC (cleared on `DomWrapperTable::clear()` before isolate disposal).
    pub(super) c2d_weaks: HashMap<u64, v8::Weak<v8::Object>>,
    /// Per-realm zero-TLS fast-pointer bundle mirrored in V8 `Isolate::set_data(0)`.
    pub(crate) fast_ptrs: Rc<IsolateFastPtrs>,
}

impl Drop for DomWrapperTable {
    fn drop(&mut self) {
        self.fast_ptrs.invalidate();
    }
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
            pending_gc: Rc::new(PendingGcQueue::new()),
            gc_sentinel: None,
            deferred_mo_gc: RefCell::new(Vec::new()),
            gc_defer_depth: Rc::new(Cell::new(0)),
            upper_tag_strings: Vec::new(),
            lower_tag_strings: Vec::new(),
            node_name_strings: [const { None }; 5],
            html_tag_templates: Vec::new(),
            leaf_dom_templates: [const { None }; 6],
            live_nl_template: None,
            live_hc_template: None,
            child_nodes_priv: None,
            parser_ceil_key: None,
            dp_doc_templates: [const { None }; 2],
            patch_slots: Vec::new(),
            main_doc: None,
            doc_override_set: false,
            foreign_doc_state: -1,
            main_doc_is_html: -1,
            has_non_html_doc: false,
            main_doc_nid: -1,
            main_doc_ct_kind: -1,
            ce_binds_ever: false,
            has_membrane_objects: false,
            has_child_iframes: false,
            has_surrogate_attrs: false,
            has_win_self_override: false,
            has_capture_listeners: false,
            iframe_roots: HashSet::new(),
            single_iframe_root: -1,
            iframe_root_realms: HashMap::new(),
            doc_root_nids: HashSet::new(),
            single_doc_root: -1,
            creation_realms: super::creation_realm::CreationRealmRegistry::new(),
            c2d_weaks: HashMap::new(),
            fast_ptrs: Rc::new(IsolateFastPtrs::new()),
        }
    }

    #[inline]
    pub(super) fn dense_index(nid: i32) -> Option<usize> {
        if nid < 0 {
            return None;
        }
        let idx = (nid as usize) & SLOT_INDEX_MASK;
        (idx < DENSE_SLOT_CAP).then_some(idx)
    }

    #[inline]
    fn ensure_gc_sentinel(&mut self, scope: &mut v8::PinScope<'_, '_>) {
        if self.pending_gc.sentinel_armed.get() {
            return;
        }
        // Allocate dummy sentinel inside a nested HandleScope so it is never
        // kept alive by the caller's outer HandleScope.
        v8::scope!(let inner, scope);
        let dummy = v8::Object::new(inner);
        let pg = Rc::clone(&self.pending_gc);
        self.pending_gc.sentinel_armed.set(true);
        let weak = v8::Weak::with_guaranteed_finalizer(
            inner,
            dummy,
            Box::new(move || {
                diting_runtime::op_reg::guard_v8_boundary((), || {
                    pg.flush_unarmed_on_gc();
                });
            }),
        );
        self.gc_sentinel = Some(weak);
    }

    /// Immutable fast-path lookup (`&self`). Returns `Err(())` only if a dead
    /// weak slot was found and needs mutable cleanup.
    #[inline(always)]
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
                WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w) => match w.to_local(scope) {
                    Some(local) => Ok(Some(local)),
                    None => Err(()),
                },
            };
        }
        match self.overflow.get(&nid) {
            None => Ok(None),
            Some(WrapperSlot::Strong(g)) => Ok(Some(Local::new(scope, g))),
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) => match w.to_local(scope) {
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
        self.pending_gc.push_from_finalizer(nid);
        None
    }

    #[inline]
    pub(crate) fn is_live_ref(&self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            return match self.dense.get(idx) {
                Some(Some((stored_nid, WrapperSlot::Strong(_)))) => *stored_nid == nid,
                Some(Some((stored_nid, WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)))) => {
                    *stored_nid == nid && !w.is_empty()
                }
                _ => false,
            };
        }
        match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => true,
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) => !w.is_empty(),
            None => false,
        }
    }

    /// True if `nid` currently maps to a live Strong or non-empty Weak wrapper.
    /// Zero V8 HandleScope allocations.
    #[cfg(test)]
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
                WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w) => {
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
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) => {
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
                Some(Some((stored_nid, WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w))))
                    if *stored_nid == nid && !w.is_empty()
            );
        }
        matches!(
            self.overflow.get(&nid),
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) if !w.is_empty()
        )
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
        let weak = v8::Weak::new(scope, obj);
        self.store_slot(nid, WrapperSlot::Weak(weak));
        if nid >= 0
            && let Ok(mut u) = self.pending_gc.unarmed_roots.try_borrow_mut()
        {
            u.push(nid);
        }
        self.ensure_gc_sentinel(scope);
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
                    Some((stored_nid, WrapperSlot::Weak(_) | WrapperSlot::WeakArmed(_)))
                        if *stored_nid == nid
                );
                if !needs_promote {
                    continue;
                }
                let local_opt = match hint {
                    Some((hnid, hobj)) if hnid == nid => Some(hobj),
                    _ => match slot_opt.as_ref() {
                        Some((_, WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w))) => {
                            w.to_local(scope)
                        }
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
            } else if matches!(
                self.overflow.get(&nid),
                Some(WrapperSlot::Weak(_) | WrapperSlot::WeakArmed(_))
            ) {
                let local_opt = match hint {
                    Some((hnid, hobj)) if hnid == nid => Some(hobj),
                    _ => match self.overflow.get(&nid) {
                        Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) => w.to_local(scope),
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
        self.demote_nids_with_roots(scope, nids, None);
    }

    pub(super) fn demote_nids_with_roots(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nids: &[i32],
        roots_override: Option<&[i32]>,
    ) {
        if nids.is_empty() || (self.dense.is_empty() && self.overflow.is_empty()) {
            return;
        }
        let mut demoted_any = false;
        let record_individual = roots_override.is_none();
        let mut u_guard = self.pending_gc.unarmed_roots.try_borrow_mut().ok();
        let dense_len = self.dense.len();
        for &nid in nids {
            if let Some(idx) = Self::dense_index(nid) {
                if idx >= dense_len {
                    continue;
                }
                let slot_opt = &mut self.dense[idx];
                let weak_opt = match slot_opt.as_ref() {
                    Some((stored_nid, WrapperSlot::Strong(g))) if *stored_nid == nid => {
                        Some(v8::Weak::new(scope, g))
                    }
                    _ => None,
                };
                if let Some(weak) = weak_opt {
                    *slot_opt = Some((nid, WrapperSlot::Weak(weak)));
                    demoted_any = true;
                    if record_individual && let Some(ref mut u) = u_guard {
                        u.push(nid);
                    }
                }
            } else {
                let weak_opt = match self.overflow.get(&nid) {
                    Some(WrapperSlot::Strong(g)) => Some(v8::Weak::new(scope, g)),
                    _ => None,
                };
                if let Some(weak) = weak_opt {
                    self.overflow.insert(nid, WrapperSlot::Weak(weak));
                    demoted_any = true;
                    if record_individual
                        && nid >= 0
                        && let Some(ref mut u) = u_guard
                    {
                        u.push(nid);
                    }
                }
            }
        }
        if demoted_any {
            if let Some(roots) = roots_override
                && let Some(ref mut u) = u_guard
            {
                for &r in roots {
                    if r >= 0 {
                        u.push(r);
                    }
                }
            }
            drop(u_guard);
            self.ensure_gc_sentinel(scope);
        }
    }

    #[inline(always)]
    pub(crate) fn has_pending_gc(&self) -> bool {
        self.pending_gc.flag.get()
    }

    #[inline(always)]
    pub(crate) fn has_pending_gc_auto(&self) -> bool {
        self.pending_gc.auto_drain_ready.get()
    }

    #[inline]
    pub(crate) fn take_pending_gc(&self) -> Vec<i32> {
        self.pending_gc.flag.set(false);
        self.pending_gc.auto_drain_ready.set(false);
        self.pending_gc
            .queue
            .try_borrow_mut()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    #[inline(always)]
    pub(crate) fn has_iframe_roots(&self) -> bool {
        self.single_iframe_root != -1
    }

    #[inline(always)]
    pub(crate) fn is_iframe_root(&self, nid: i32) -> bool {
        let s = self.single_iframe_root;
        if s >= 0 {
            s == nid
        } else {
            s == -2 && self.iframe_roots.contains(&nid)
        }
    }

    #[inline(always)]
    pub(crate) fn is_doc_root_nid(&self, nid: i32) -> bool {
        let s = self.single_doc_root;
        if s >= 0 {
            s == nid
        } else {
            s == -2 && self.doc_root_nids.contains(&nid)
        }
    }

    #[inline]
    pub(crate) fn has_surrogate_or_creation_realm(&self, nid: i32) -> bool {
        self.has_surrogate_attrs
            || self.creation_realms.is_active()
            || self.creation_realms.node_realm(nid) != 0
    }

    pub(crate) fn clear(&mut self) {
        self.fast_ptrs.invalidate();
        self.dense.clear();
        self.overflow.clear();
        self.upper_tag_strings.clear();
        self.lower_tag_strings.clear();
        self.node_name_strings = [const { None }; 5];
        self.html_tag_templates.clear();
        self.leaf_dom_templates = [const { None }; 6];
        self.live_nl_template = None;
        self.live_hc_template = None;
        self.child_nodes_priv = None;
        self.parser_ceil_key = None;
        self.dp_doc_templates = [const { None }; 2];
        self.patch_slots.clear();
        self.main_doc = None;
        self.doc_override_set = false;
        self.foreign_doc_state = -1;
        self.main_doc_is_html = -1;
        self.has_non_html_doc = false;
        self.main_doc_nid = -1;
        self.main_doc_ct_kind = -1;
        self.ce_binds_ever = false;
        self.has_membrane_objects = false;
        self.has_child_iframes = false;
        self.has_surrogate_attrs = false;
        self.has_win_self_override = false;
        self.has_capture_listeners = false;
        self.iframe_roots.clear();
        self.single_iframe_root = -1;
        self.iframe_root_realms.clear();
        self.doc_root_nids.clear();
        self.single_doc_root = -1;
        self.creation_realms.clear();
        for (id, _) in self.c2d_weaks.drain() {
            crate::webidl::canvas::canvas2d_raster::remove_c2d_native(id);
        }
        self.gc_sentinel = None;
        self.pending_gc.sentinel_armed.set(false);
        if let Ok(mut u) = self.pending_gc.unarmed_roots.try_borrow_mut() {
            u.clear();
        }
        self.pending_gc.flag.set(false);
        self.pending_gc.auto_drain_ready.set(false);
        self.pending_gc.needs_arm.set(false);
        self.gc_defer_depth.set(0);
        if let Ok(mut q) = self.pending_gc.queue.try_borrow_mut() {
            q.clear();
        }
    }
}

// ============================================================================
// IsolateFastPtrs (zero-TLS V8 Isolate embedder slot 0) + realm-scoped helpers
// ============================================================================

#[inline(always)]
pub(crate) fn fast_ptrs_from_iso(iso: &v8::Isolate) -> Option<&IsolateFastPtrs> {
    let raw = iso.get_data(ISO_FAST_PTRS_SLOT) as usize;
    if raw <= MULTI_REALM_SENTINEL {
        return None;
    }
    let fp = unsafe { &*(raw as *const IsolateFastPtrs) };
    (fp.alive.get() && fp.active.get()).then_some(fp)
}

#[inline(always)]
pub(crate) fn with_fast_ptrs<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(&IsolateFastPtrs) -> R,
) -> Option<R> {
    fast_ptrs_from_iso(iso).map(f)
}

#[cold]
#[inline(never)]
fn with_fast_realm_cold<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(&crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    crate::realm_state::with_active_realm_ref(iso, f)
}

#[inline(always)]
pub(crate) fn with_fast_realm<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(&crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    if let Some(ptr) = with_fast_ptrs(iso, |fp| fp.realm_state.get())
        && !ptr.is_null()
    {
        return Some(f(unsafe { &*ptr }));
    }
    with_fast_realm_cold(iso, f)
}

#[inline(always)]
pub(crate) fn with_fast_dom_tree<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(DirectDom<'_>) -> R,
) -> Option<R> {
    with_fast_realm(iso, |st| {
        let guard = st.dom_tree.borrow();
        guard.as_ref().map(|dom| f(DirectDom(dom)))
    })
    .flatten()
}

#[inline(always)]
pub(crate) fn with_fast_dom_core_tree<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(
        &crate::dom_core::DomCore,
        &diting_dom::DomTree,
        &dyn crate::layout_host::LayoutStyleHost,
    ) -> R,
) -> Option<R> {
    with_fast_realm(iso, |st| {
        let core = st.dom_core.borrow();
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let host_g = st.layout_host.borrow();
        let host = host_g.as_ref()?;
        Some(f(&core, dom, host.as_ref()))
    })
    .flatten()
}

/// Bind or reconcile the active realm's [`IsolateFastPtrs`] with `scope`'s
/// `v8::Isolate` data slot `0`. Skipped during snapshot bake (no `DomTree`).
pub(crate) fn sync_isolate_fast_ptrs(scope: &mut v8::PinScope<'_, '_>) {
    let raw = scope.get_data(ISO_FAST_PTRS_SLOT) as usize;
    if raw == MULTI_REALM_SENTINEL {
        return;
    }
    let Some(st) = crate::realm_state::realm_from_scope(scope) else {
        return;
    };
    if st.dom_tree.borrow().is_none() {
        return;
    }
    let st_ptr = Rc::as_ptr(&st);
    let wrappers_ptr = Rc::as_ptr(&st.dom_wrappers);
    let fp = {
        let t = st.dom_wrappers.borrow();
        let fp = Rc::clone(&t.fast_ptrs);
        fp.foreign_doc_state.set(t.foreign_doc_state);
        fp.main_doc_is_html.set(t.main_doc_is_html);
        let f = (u8::from(t.has_child_iframes) * FP_HAS_IFRAMES)
            | (u8::from(t.has_surrogate_attrs) * FP_HAS_SURROGATE)
            | (u8::from(t.has_capture_listeners) * FP_HAS_CAPTURE)
            | (u8::from(t.has_membrane_objects) * FP_HAS_MEMBRANE)
            | (u8::from(t.has_win_self_override) * FP_HAS_WIN_SELF)
            | (u8::from(t.ce_binds_ever) * FP_CE_BINDS);
        fp.flags.set(f);
        fp
    };
    let fp_ptr = Rc::as_ptr(&fp) as usize;
    if raw == fp_ptr {
        fp.realm_state.set(st_ptr);
        fp.wrappers.set(wrappers_ptr);
        fp.alive.set(true);
        return;
    }
    if raw > MULTI_REALM_SENTINEL {
        let prev = unsafe { &*(raw as *const IsolateFastPtrs) };
        if prev.alive.get() && prev.realm_state.get() != st_ptr {
            prev.multi_realm.set(true);
            fp.multi_realm.set(true);
            scope.set_data(
                ISO_FAST_PTRS_SLOT,
                MULTI_REALM_SENTINEL as *mut std::ffi::c_void,
            );
            return;
        }
    }
    fp.realm_state.set(st_ptr);
    fp.wrappers.set(wrappers_ptr);
    fp.alive.set(true);
    scope.set_slot(FastPtrsOwner(fp));
    scope.set_data(ISO_FAST_PTRS_SLOT, fp_ptr as *mut std::ffi::c_void);
}

#[inline(always)]
pub(super) fn ensure_isolate_fast_ptrs_synced(scope: &mut v8::PinScope<'_, '_>) {
    let raw = scope.get_data(ISO_FAST_PTRS_SLOT) as usize;
    if raw == MULTI_REALM_SENTINEL {
        return;
    }
    if raw > MULTI_REALM_SENTINEL {
        let fp = unsafe { &*(raw as *const IsolateFastPtrs) };
        if fp.alive.get() && fp.active.get() {
            return;
        }
    }
    sync_isolate_fast_ptrs(scope);
}

#[inline(always)]
pub(crate) fn wrapper_get_from_tbl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tbl: &RefCell<DomWrapperTable>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    let fast = tbl.borrow().get_ref(scope, nid);
    match fast {
        Ok(v) => v,
        Err(()) => tbl.borrow_mut().get(scope, nid),
    }
}

#[cold]
#[inline(never)]
fn with_wrappers_ref_cold<R>(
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

#[inline(always)]
pub(super) fn with_wrappers_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&RefCell<DomWrapperTable>) -> R,
) -> Option<R> {
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        let w = fp.wrappers.get();
        if !w.is_null() {
            return Some(f(unsafe { &*w }));
        }
    }
    with_wrappers_ref_cold(scope, f)
}

#[cold]
#[inline(never)]
fn with_wrappers_ref_mut_cold<'s, 'i, R>(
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

#[inline(always)]
pub(super) fn with_wrappers_ref_mut<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &RefCell<DomWrapperTable>) -> R,
) -> Option<R> {
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        let w = fp.wrappers.get();
        if !w.is_null() {
            return Some(f(scope, unsafe { &*w }));
        }
    }
    with_wrappers_ref_mut_cold(scope, f)
}

#[inline]
pub(crate) fn wrapper_get_fast_by_addr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    addr: usize,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        let w = fp.wrappers.get();
        if !w.is_null() {
            return wrapper_get_from_tbl(scope, unsafe { &*w }, nid);
        }
    }
    if let Some(hit) = crate::realm_state::with_active_realm_addr(addr, |st| {
        wrapper_get_from_tbl(scope, &st.dom_wrappers, nid)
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
    with_wrappers_ref_mut(scope, |scope, tbl| wrapper_get_from_tbl(scope, tbl, nid)).flatten()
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

#[allow(dead_code)]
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
        (t.foreign_doc_state == 0).then(|| t.has_pending_gc_auto())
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
    if slot == 4 {
        super::table_gc::mark_non_html_doc_present(scope);
    }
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
        let mut t = tbl.borrow_mut();
        if slot == 4 {
            t.has_non_html_doc = true;
        }
        if let Some(entry) = t.leaf_dom_templates.get_mut(slot) {
            *entry = Some((
                v8::Global::new(scope, tmpl),
                v8::Global::new(scope, alloc_fn),
            ));
        }
    });
}

macro_rules! cached_opt_tmpl {
    ($get:ident, $set:ident, $field:ident) => {
        #[inline]
        pub(crate) fn $get<'s>(
            scope: &mut v8::PinScope<'s, '_>,
        ) -> Option<Local<'s, v8::ObjectTemplate>> {
            with_wrappers_ref(scope, |tbl| {
                tbl.borrow()
                    .$field
                    .as_ref()
                    .map(|(g, _)| Local::new(scope, g))
            })
            .flatten()
        }
        #[inline]
        pub(crate) fn $set(
            scope: &mut v8::PinScope<'_, '_>,
            tmpl: Local<'_, v8::ObjectTemplate>,
            alloc_fn: Local<'_, v8::Function>,
        ) {
            let _ = with_wrappers_ref(scope, |tbl| {
                tbl.borrow_mut().$field = Some((
                    v8::Global::new(scope, tmpl),
                    v8::Global::new(scope, alloc_fn),
                ));
            });
        }
    };
}
cached_opt_tmpl!(
    cached_live_nl_template,
    store_live_nl_template,
    live_nl_template
);
cached_opt_tmpl!(
    cached_live_hc_template,
    store_live_hc_template,
    live_hc_template
);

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
        let k = super::istr(scope, b"diting#child-nodes");
        let pk = v8::Private::for_api(scope, Some(k));
        tbl.borrow_mut().child_nodes_priv = Some(v8::Global::new(scope, pk));
        pk
    }) {
        return pk;
    }
    let k = super::istr(scope, b"diting#child-nodes");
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
    // `fast_ptrs_from_iso` checks `fp.alive && fp.active` (cleared on SharedIsolate
    // turn exit), falling back to `with_active_realm_ref` on multi-realm isolates.
    with_fast_realm(scope, |st| {
        let t = st.dom_wrappers.borrow();
        if t.doc_override_set {
            return None;
        }
        t.main_doc.as_ref().map(|g| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_cached_main_doc(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) {
    sync_isolate_fast_ptrs(scope);
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow_mut().main_doc = Some(v8::Global::new(scope, doc));
    });
}

#[inline]
pub(crate) fn set_doc_override_active(scope: &v8::PinScope<'_, '_>, active: bool) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().doc_override_set = active;
    });
}

macro_rules! realm_bool_flag {
    ($get:ident, $vis:vis $set:ident, $field:ident, $bit:expr) => {
        #[inline]
        pub(crate) fn $get(scope: &v8::PinScope<'_, '_>) -> bool {
            if let Some(fp) = fast_ptrs_from_iso(scope) {
                return (fp.flags.get() & $bit) != 0;
            }
            with_wrappers_ref(scope, |tbl| tbl.borrow().$field).unwrap_or(true)
        }
        #[inline]
        $vis fn $set(scope: &v8::PinScope<'_, '_>) {
            let _ = with_wrappers_ref(scope, |tbl| {
                let mut t = tbl.borrow_mut();
                t.$field = true;
                t.fast_ptrs.set_flag($bit);
            });
        }
    };
}
realm_bool_flag!(has_membrane_objects, pub(crate) mark_membrane_objects_present, has_membrane_objects, FP_HAS_MEMBRANE);
realm_bool_flag!(has_child_iframes, pub(crate) mark_child_iframes_present, has_child_iframes, FP_HAS_IFRAMES);
realm_bool_flag!(has_surrogate_attrs, pub(crate) mark_surrogate_attrs_present, has_surrogate_attrs, FP_HAS_SURROGATE);
realm_bool_flag!(has_win_self_override, pub mark_win_self_override, has_win_self_override, FP_HAS_WIN_SELF);
realm_bool_flag!(has_capture_listeners, pub(crate) mark_capture_listeners_present, has_capture_listeners, FP_HAS_CAPTURE);

#[inline]
pub(crate) fn cached_realm_doc_flags(scope: &v8::PinScope<'_, '_>) -> Option<(i8, i8)> {
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        return Some((fp.foreign_doc_state.get(), fp.main_doc_is_html.get()));
    }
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
            t.fast_ptrs.foreign_doc_state.set(level as i8);
        }
    });
}

#[inline]
pub(crate) fn set_cached_main_doc_is_html(scope: &v8::PinScope<'_, '_>, is_html: bool) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        let v = i8::from(is_html);
        t.main_doc_is_html = v;
        t.fast_ptrs.main_doc_is_html.set(v);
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
        t.fast_ptrs.main_doc_is_html.set(-1);
        t.main_doc = None;
    });
}

#[inline]
pub(crate) fn cached_ce_binds_ever_fast(scope: &v8::PinScope<'_, '_>) -> Option<bool> {
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        return Some((fp.flags.get() & FP_CE_BINDS) != 0);
    }
    with_wrappers_ref(scope, |tbl| tbl.borrow().ce_binds_ever)
}

#[inline]
pub(crate) fn set_cached_ce_binds_ever(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        t.ce_binds_ever = true;
        t.fast_ptrs.set_flag(FP_CE_BINDS);
    });
}

#[inline]
pub(crate) fn iframe_root_realm_fast(scope: &v8::PinScope<'_, '_>, root_nid: i32) -> Option<u32> {
    if root_nid < 0 {
        return None;
    }
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if !t.is_iframe_root(root_nid) {
            return None;
        }
        t.iframe_root_realms.get(&root_nid).copied().or_else(|| {
            let r = t.creation_realms.node_realm(root_nid);
            (r != 0).then_some(r)
        })
    })
    .flatten()
}

#[inline]
pub(crate) fn single_iframe_root_nid(scope: &v8::PinScope<'_, '_>) -> Option<i32> {
    with_wrappers_ref(scope, |tbl| {
        let s = tbl.borrow().single_iframe_root;
        (s >= 0).then_some(s)
    })
    .flatten()
}

pub(crate) fn wrapper_birth(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    ensure_isolate_fast_ptrs_synced(scope);
    let Some((should_drain, has_iframes, creation_rid)) = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        (
            t.has_pending_gc_auto(),
            t.has_iframe_roots(),
            t.creation_realms.node_realm(nid),
        )
    }) else {
        return;
    };
    if should_drain {
        drain_pending_gc(scope);
    }
    let (weak_cand, root_nid) = with_fast_dom_tree(scope, |dom| {
        let cand = dom.is_detached_weak_candidate(nid);
        let root = if has_iframes && (cand || !dom.is_connected(nid)) {
            super::table_gc::dom_subtree_root(dom, nid)
        } else {
            -1
        };
        (cand, root)
    })
    .unwrap_or((false, -1));
    let in_iframe_root = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let in_iframe = has_iframes && root_nid >= 0 && t.is_iframe_root(root_nid);
        if weak_cand && !in_iframe {
            t.insert_weak(scope, nid, obj);
        } else {
            t.insert_strong(scope, nid, obj);
        }
        in_iframe
    })
    .unwrap_or(false);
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

fn wrapper_insert_impl(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
    strong: bool,
) {
    ensure_isolate_fast_ptrs_synced(scope);
    let need_drain = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if t.has_pending_gc_auto() {
            true
        } else {
            if strong {
                t.insert_strong(scope, nid, obj);
            } else {
                t.insert_weak(scope, nid, obj);
            }
            false
        }
    });
    if need_drain == Some(true) {
        drain_pending_gc(scope);
        let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
            let mut t = tbl.borrow_mut();
            if strong {
                t.insert_strong(scope, nid, obj);
            } else {
                t.insert_weak(scope, nid, obj);
            }
        });
    }
}

#[inline]
pub(crate) fn wrapper_insert_weak(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    wrapper_insert_impl(scope, nid, obj, false);
}

#[inline]
pub(crate) fn wrapper_insert_strong(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    wrapper_insert_impl(scope, nid, obj, true);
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
    let c2d_dead = crate::webidl::canvas::canvas2d_raster::has_dead_c2d_ids();
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        let w = fp.wrappers.get();
        let st = fp.realm_state.get();
        if !w.is_null() && !st.is_null() {
            if !c2d_dead && !unsafe { &*w }.borrow().has_pending_gc() {
                return false;
            }
            return super::table_gc::drain_pending_gc_for_state(unsafe { &*st });
        }
    }
    if !c2d_dead && with_wrappers_ref(scope, |tbl| tbl.borrow().has_pending_gc()) == Some(false) {
        return false;
    }
    let Some(state) = crate::realm_state::realm_from_context(scope.get_current_context())
        .or_else(|| crate::realm_state::realm_from_scope(scope))
    else {
        return false;
    };
    super::table_gc::drain_pending_gc_for_state(&state)
}

#[cfg(test)]
mod fast_ptrs_tests {
    use super::super::try_push_in_click;
    use super::*;
    use diting_dom::DomTree;
    use diting_runtime::vm::{SharedIsolate, Vm};

    #[test]
    fn isolate_fast_ptrs_teardown_and_shared_isolate_safety() {
        let shared = SharedIsolate::new();

        // 1. Single VM populates IsolateFastPtrs slot 0.
        let mut vm_a = Vm::new_in_shared_isolate(Rc::clone(&shared));
        let dom_a = DomTree::new();
        let a_root = dom_a.document().raw() as i32;
        crate::realm_state::set_dom_tree(&mut vm_a, Some(dom_a));
        vm_a.with_scope(|scope| {
            sync_isolate_fast_ptrs(scope);
            assert!(fast_ptrs_from_iso(scope).is_some());
            assert_eq!(
                with_fast_dom_tree(scope, |h| h.0.document().raw() as i32),
                Some(a_root)
            );
            // Re-entrancy guard prevents duplicate click on same nid, then frees cleanly.
            let g1 = try_push_in_click(scope, 42).expect("first push succeeds");
            assert!(
                try_push_in_click(scope, 42).is_none(),
                "reentrant click blocked"
            );
            drop(g1);
            assert!(try_push_in_click(scope, 42).is_some(), "popped on drop");
        });

        // 2. Second concurrent VM on the SAME SharedIsolate poisons slot 0 with
        //    MULTI_REALM_SENTINEL so there is ZERO cross-realm leakage.
        let mut vm_b = Vm::new_in_shared_isolate(Rc::clone(&shared));
        let dom_b = DomTree::new();
        let b_div = dom_b
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("div"), false);
        dom_b.append_child(dom_b.document(), b_div);
        let b_div_nid = b_div.raw() as i32;
        crate::realm_state::set_dom_tree(&mut vm_b, Some(dom_b));
        vm_b.with_scope(|scope| {
            // Even BEFORE vm_b calls sync_isolate_fast_ptrs, slot 0 still holds
            // vm_a's pointer whose `active` bit was cleared on vm_a's turn exit:
            // vm_b must NEVER read vm_a's DomTree!
            assert!(
                fast_ptrs_from_iso(scope).is_none(),
                "inactive sibling realm slot 0 pointer must not fire on vm_b entry"
            );
            assert_eq!(
                with_fast_dom_tree(scope, |h| h.first_child(h.0.document().raw() as i32)),
                Some(b_div_nid)
            );
            sync_isolate_fast_ptrs(scope);
            assert!(
                fast_ptrs_from_iso(scope).is_none(),
                "concurrent multi-VM isolate must disable slot 0 fast ptr"
            );
            // Fallback still resolves vm_b's own DomTree cleanly.
            assert_eq!(
                with_fast_dom_tree(scope, |h| h.first_child(h.0.document().raw() as i32)),
                Some(b_div_nid)
            );
        });

        // 3. Dropping vm_a while vm_b remains alive must NOT UAF during GC or eval.
        drop(vm_a);
        vm_b.with_scope(|scope| {
            scope.low_memory_notification();
            assert!(fast_ptrs_from_iso(scope).is_none());
            assert_eq!(
                with_fast_dom_tree(scope, |h| h.first_child(h.0.document().raw() as i32)),
                Some(b_div_nid)
            );
        });
        drop(vm_b);
    }

    #[test]
    fn isolate_fast_ptrs_sequential_reuse_without_uaf() {
        let shared = SharedIsolate::new();
        {
            let mut vm1 = Vm::new_in_shared_isolate(Rc::clone(&shared));
            crate::realm_state::set_dom_tree(&mut vm1, Some(DomTree::new()));
            vm1.with_scope(|scope| {
                sync_isolate_fast_ptrs(scope);
                assert!(fast_ptrs_from_iso(scope).is_some());
            });
        }
        // vm1 dropped -> its IsolateFastPtrs is invalidated; vm2 reuses slot 0 safely.
        let mut vm2 = Vm::new_in_shared_isolate(Rc::clone(&shared));
        crate::realm_state::set_dom_tree(&mut vm2, Some(DomTree::new()));
        vm2.with_scope(|scope| {
            assert!(
                fast_ptrs_from_iso(scope).is_none(),
                "dropped vm1 fast_ptrs must report alive == false"
            );
            sync_isolate_fast_ptrs(scope);
            assert!(
                fast_ptrs_from_iso(scope).is_some(),
                "vm2 cleanly reclaims slot 0 after vm1 drop"
            );
        });
    }
}
