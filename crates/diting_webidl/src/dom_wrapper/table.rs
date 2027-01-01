//! Per-realm `DomWrapperTable` strong/weak wrapper identity, GC draining, and
//! realm-scoped hot caches (HTML tag strings, C++ `ObjectTemplate` allocators,
//! `Private` keys, patch slots, and main `document`).

#[path = "cppgc_store.rs"]
pub(super) mod cppgc_store;
#[path = "table_gc_epochs.rs"]
pub(super) mod gc_epochs;
#[path = "iframe_fast.rs"]
pub(crate) mod iframe_fast;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use v8::Local;

use super::table_gc::{FxIntMap, FxIntSet};
use super::{HTML_TAG_FORM, HTML_TAG_SELECT, KNOWN_HTML_TAGS};
pub(crate) use cppgc_store::DomNodeCppObj;
pub(crate) use gc_epochs::PooledV8Str;
pub(super) use gc_epochs::{PendingGcQueue, UnarmedRootWatch};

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

impl WrapperSlot {
    #[inline(always)]
    pub(super) fn to_local<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
    ) -> Option<Local<'s, v8::Object>> {
        match self {
            Self::Strong(g) => Some(Local::new(scope, g)),
            Self::Weak(w) | Self::WeakArmed(w) => w.to_local(scope),
        }
    }
}

pub(super) const FP_HAS_IFRAMES: u8 = 1 << 0;
pub(super) const FP_HAS_SURROGATE: u8 = 1 << 1;
pub(super) const FP_HAS_CAPTURE: u8 = 1 << 2;
pub(super) const FP_HAS_MEMBRANE: u8 = 1 << 3;
pub(super) const FP_HAS_WIN_SELF: u8 = 1 << 4;
pub(super) const FP_CE_BINDS: u8 = 1 << 5;
pub(super) const FP_HAS_CDATA: u8 = 1 << 6;
pub(crate) const LEAF_SLOT_SHADOW_ROOT: usize = 6;
pub(crate) const LEAF_DOM_SLOT_COUNT: usize = 7;
pub(super) const PENDING_GC_AUTO_BATCH: usize = 256;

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
    pub(crate) utf8_str_pool: RefCell<String>,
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
            utf8_str_pool: RefCell::new(String::new()),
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
        if let Ok(mut s) = self.utf8_str_pool.try_borrow_mut() {
            s.clear();
            s.shrink_to_fit();
        }
    }
}
struct FastPtrsOwner(#[allow(dead_code)] Rc<IsolateFastPtrs>);
const ISO_FAST_PTRS_SLOT: u32 = 0;
const MULTI_REALM_SENTINEL: usize = 1;

pub(super) type CachedDomTmpl = (
    v8::Global<v8::ObjectTemplate>,
    v8::Global<v8::Function>,
    *const v8::ObjectTemplate,
);

pub(crate) struct DomWrapperTable {
    /// Unified Oilpan (`cppgc`) root holding heap-pinned 256-slot wrapper chunks
    /// (`DomCppChunk`). Lazily allocated on first API-wrapper DOM insert and
    /// dropped while the isolate is alive in `clear()` / `Drop`.
    pub(super) cpp_store: Option<v8::cppgc::Persistent<cppgc_store::DomWrapperStoreCppObj>>,
    /// Dense O(1) index directory (`idx >> 8 -> *mut DomCppChunk`) pointing to
    /// heap-pinned chunks owned exclusively by `cpp_store`.
    pub(super) cpp_chunks: Vec<*mut cppgc_store::DomCppChunk>,
    /// Count of currently occupied detached (weak-only) `cppgc` slots.
    pub(super) detached_cpp_count: usize,
    /// Detached subtree roots that themselves have NO JS wrapper while one or
    /// more descendants have `cppgc` wrappers (guards against leaks if those
    /// descendants are later reparented back into a connected document).
    pub(super) orphan_unwrapped_roots: Vec<i32>,
    /// Flat L1-hot occupancy bitset mirroring `cpp_chunks` (plus any `overflow`
    /// entry whose `dense_index(nid)` is `Some(idx)`).
    pub(super) live_bits: Vec<u64>,
    pub(super) listener_bits: Vec<u64>,
    /// Fallback `GlobalHandles` table for non-API-wrapper objects (e.g.
    /// `<form>`/`<select>` `v8::Proxy`, plain `v8::Object::new()` in tests)
    /// and out-of-range (`nid < 0` or `idx >= DENSE_SLOT_CAP`) node IDs.
    pub(super) overflow: HashMap<i32, WrapperSlot>,
    pub(super) pending_gc: Rc<PendingGcQueue>,
    pub(super) deferred_mo_gc: RefCell<Vec<i32>>,
    pub(super) gc_defer_depth: Rc<Cell<u32>>,
    pub(super) detached_child_wrap_gen: u64,
    /// 1-slot cache `(dom_ep, owner_nid, root_nid, root_realm_id)` for live `HTMLCollection` scans.
    pub(crate) last_hc_owner: Cell<(u64, i32, i32, u32)>,
    pub(crate) hc_fast_cache:
        Option<Box<[crate::webidl::dom::live_collections_native::HcFastEntry; 64]>>,
    pub(crate) query_sel_cache:
        Option<Box<RefCell<crate::webidl::dom::domcore_query_fast::QuerySelEpochCache>>>,
    pub(super) upper_tag_strings: Vec<Option<v8::Global<v8::String>>>,
    pub(super) lower_tag_strings: Vec<Option<v8::Global<v8::String>>>,
    pub(super) node_name_strings: [Option<v8::Global<v8::String>>; 5],
    pub(super) html_tag_templates: Vec<Option<CachedDomTmpl>>,
    /// 0=Comment, 1=Text, 2=DocumentFragment, 3=HTMLDocument, 4=Document, 5=Node, 6=ShadowRoot.
    pub(super) leaf_dom_templates: [Option<CachedDomTmpl>; LEAF_DOM_SLOT_COUNT],
    live_nl_template: Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>,
    live_hc_template: Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>,
    child_nodes_priv: Option<v8::Global<v8::Private>>,
    pub(super) parser_ceil_key: Option<v8::Global<v8::String>>,
    /// `DOMParser.parseFromString` document templates (0 = HTML, 1 = XML).
    pub(super) dp_doc_templates:
        [Option<(v8::Global<v8::ObjectTemplate>, v8::Global<v8::Function>)>; 2],
    patch_slots: Vec<Option<v8::Global<v8::Value>>>,
    main_doc: Option<v8::Global<v8::Object>>,
    /// Top-level `v8::Context` in which `html_tag_templates`, `leaf_dom_templates`,
    /// `live_nl_template`, `live_hc_template`, and `dp_doc_templates` were built.
    /// Cleared automatically in `clear()` / `Drop`.
    pub(super) top_ctx: Option<v8::Global<v8::Context>>,
    doc_override_set: bool,
    pub(super) foreign_doc_state: i8,
    pub(super) main_doc_is_html: i8,
    pub(super) has_non_html_doc: bool,
    main_doc_nid: i32,
    main_doc_ct_kind: i8,
    pub(super) ce_binds_ever: bool,
    pub(super) has_cdata_ever: bool,
    pub(super) has_membrane_objects: bool,
    pub(super) has_child_iframes: bool,
    pub(super) has_surrogate_attrs: bool,
    has_win_self_override: bool,
    pub(super) has_capture_listeners: bool,
    pub(super) iframe_roots: FxIntSet,
    pub(super) single_iframe_root: i32,
    pub(super) iframe_root_realms: FxIntMap<u32>,
    pub(super) doc_root_nids: FxIntSet,
    pub(super) single_doc_root: i32,
    pub(super) creation_realms: super::creation_realm::CreationRealmRegistry,
    pub(super) hot_iframe_tmpls: RefCell<super::table_gc::HotIframeTmplCache>,
    pub(crate) ev_proto_tmpls: RefCell<crate::native::event::EvProtoTmplCache>,
    pub(super) c2d_weaks: HashMap<u64, v8::Weak<v8::Object>>,
    pub(crate) fast_ptrs: Rc<IsolateFastPtrs>,
    pub(crate) iframe_fast: iframe_fast::IframeFastCache,
}

impl Drop for DomWrapperTable {
    fn drop(&mut self) {
        self.cpp_chunks.clear();
        self.cpp_store = None;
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
        Self::new_with_shared(
            Rc::new(IsolateFastPtrs::new()),
            Rc::new(PendingGcQueue::new()),
            Rc::new(Cell::new(0)),
        )
    }

    fn new_with_shared(
        fast_ptrs: Rc<IsolateFastPtrs>,
        pending_gc: Rc<PendingGcQueue>,
        gc_defer_depth: Rc<Cell<u32>>,
    ) -> Self {
        Self {
            cpp_store: None,
            cpp_chunks: Vec::new(),
            detached_cpp_count: 0,
            orphan_unwrapped_roots: Vec::new(),
            live_bits: Vec::new(),
            listener_bits: Vec::new(),
            overflow: HashMap::new(),
            pending_gc,
            deferred_mo_gc: RefCell::new(Vec::new()),
            gc_defer_depth,
            detached_child_wrap_gen: 0,
            last_hc_owner: Cell::new((u64::MAX, -1, -1, 0)),
            hc_fast_cache: None,
            query_sel_cache: None,
            upper_tag_strings: Vec::new(),
            lower_tag_strings: Vec::new(),
            node_name_strings: [const { None }; 5],
            html_tag_templates: Vec::new(),
            leaf_dom_templates: [const { None }; LEAF_DOM_SLOT_COUNT],
            live_nl_template: None,
            live_hc_template: None,
            child_nodes_priv: None,
            parser_ceil_key: None,
            dp_doc_templates: [const { None }; 2],
            patch_slots: Vec::new(),
            main_doc: None,
            top_ctx: None,
            doc_override_set: false,
            foreign_doc_state: -1,
            main_doc_is_html: -1,
            has_non_html_doc: false,
            main_doc_nid: -1,
            main_doc_ct_kind: -1,
            ce_binds_ever: false,
            has_cdata_ever: false,
            has_membrane_objects: false,
            has_child_iframes: false,
            has_surrogate_attrs: false,
            has_win_self_override: false,
            has_capture_listeners: false,
            iframe_roots: FxIntSet::default(),
            single_iframe_root: -1,
            iframe_root_realms: FxIntMap::default(),
            doc_root_nids: FxIntSet::default(),
            single_doc_root: -1,
            creation_realms: super::creation_realm::CreationRealmRegistry::new(),
            hot_iframe_tmpls: RefCell::new(super::table_gc::HotIframeTmplCache::new()),
            ev_proto_tmpls: RefCell::new(crate::native::event::EvProtoTmplCache::new()),
            c2d_weaks: HashMap::new(),
            fast_ptrs,
            iframe_fast: iframe_fast::IframeFastCache::new(),
        }
    }

    #[inline(always)]
    pub(crate) fn has_live_bit(&self, idx: usize) -> bool {
        let w = idx >> 6;
        w < self.live_bits.len() && (self.live_bits[w] & (1u64 << (idx & 63))) != 0
    }

    #[inline(always)]
    pub(super) fn clear_live_bit(&mut self, idx: usize) {
        if let Some(word) = self.live_bits.get_mut(idx >> 6) {
            *word &= !(1u64 << (idx & 63));
        }
    }

    #[inline(always)]
    pub(crate) fn has_listener_bit(&self, idx: usize) -> bool {
        let w = idx >> 6;
        w < self.listener_bits.len() && (self.listener_bits[w] & (1u64 << (idx & 63))) != 0
    }

    #[inline(always)]
    pub(super) fn set_listener_bit(&mut self, idx: usize) {
        let w = idx >> 6;
        if self.listener_bits.len() <= w {
            self.listener_bits.resize(w + 1, 0);
        }
        self.listener_bits[w] |= 1u64 << (idx & 63);
    }

    #[inline(always)]
    pub(super) fn clear_listener_bit(&mut self, idx: usize) {
        if let Some(word) = self.listener_bits.get_mut(idx >> 6) {
            *word &= !(1u64 << (idx & 63));
        }
    }

    #[inline]
    pub(crate) fn dense_index(nid: i32) -> Option<usize> {
        if nid < 0 {
            return None;
        }
        let idx = (nid as usize) & SLOT_INDEX_MASK;
        (idx < DENSE_SLOT_CAP).then_some(idx)
    }

    #[inline]
    pub(super) fn ensure_gc_sentinel(&mut self, scope: &mut v8::PinScope<'_, '_>) {
        self.pending_gc.ensure_epochs_hooked(scope);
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
            if !self.has_live_bit(idx) {
                return Ok(None);
            }
            return self.get_ref_dense_live(scope, idx, nid);
        }
        if self.overflow.is_empty() {
            return Ok(None);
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
            if self.clear_dead_cpp_slot(idx, nid) {
                self.pending_gc.push_from_cppgc_drop(nid);
                return None;
            }
            self.overflow.remove(&nid);
            self.maybe_clear_flat_live_bit(idx);
        } else {
            self.overflow.remove(&nid);
        }
        self.pending_gc.push_from_finalizer(nid);
        None
    }

    #[inline(always)]
    pub(super) fn is_strong_ref(&self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            if !self.has_live_bit(idx) {
                return false;
            }
            if self.is_cpp_strong_ref(idx, nid) {
                return true;
            }
            if self.overflow.is_empty() {
                return false;
            }
        }
        matches!(self.overflow.get(&nid), Some(WrapperSlot::Strong(_)))
    }

    #[inline]
    pub(crate) fn is_live_ref(&self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            if !self.has_live_bit(idx) {
                return false;
            }
            if self.is_cpp_live_ref(idx, nid) {
                return true;
            }
            if self.overflow.is_empty() {
                return false;
            }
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
            if !self.has_live_bit(idx) {
                return false;
            }
            if let Some(live) = self.check_cpp_slot_live(idx, nid) {
                return live;
            }
            if self.overflow.is_empty() {
                return false;
            }
        }
        match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => true,
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) => {
                if !w.is_empty() {
                    true
                } else {
                    self.overflow.remove(&nid);
                    if let Some(idx) = Self::dense_index(nid) {
                        self.maybe_clear_flat_live_bit(idx);
                    }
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
            if !self.has_live_bit(idx) {
                return false;
            }
            if self.is_cpp_live_ref(idx, nid) && !self.is_cpp_strong_ref(idx, nid) {
                return true;
            }
            if self.overflow.is_empty() {
                return false;
            }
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
        if let Some(idx) = Self::dense_index(nid)
            && self.insert_cppgc_dense(scope, nid, idx, obj, true, false)
        {
            return;
        }
        let g = v8::Global::new(scope, obj);
        self.store_overflow_slot(scope, nid, WrapperSlot::Strong(g));
    }

    pub(crate) fn insert_weak(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
    ) {
        self.insert_weak_raw(scope, nid, obj, true);
    }

    pub(super) fn insert_weak_raw(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
        bump_detached_child_gen: bool,
    ) {
        if let Some(idx) = Self::dense_index(nid)
            && self.insert_cppgc_dense(scope, nid, idx, obj, false, false)
        {
            if bump_detached_child_gen {
                self.detached_child_wrap_gen = self.detached_child_wrap_gen.wrapping_add(1);
            }
            self.ensure_gc_sentinel(scope);
            return;
        }
        let weak = v8::Weak::new(scope, obj);
        self.store_overflow_slot(scope, nid, WrapperSlot::Weak(weak));
        if bump_detached_child_gen {
            self.detached_child_wrap_gen = self.detached_child_wrap_gen.wrapping_add(1);
        }
        if nid >= 0
            && let Ok(mut u) = self.pending_gc.unarmed_roots.try_borrow_mut()
        {
            u.push(nid);
            self.pending_gc.note_unarmed_pushed(1);
        }
        self.ensure_gc_sentinel(scope);
    }

    #[inline(always)]
    pub(crate) fn has_pending_gc(&self) -> bool {
        self.pending_gc.has_pending_work()
    }

    #[inline(always)]
    pub(crate) fn has_pending_gc_auto(&self) -> bool {
        self.pending_gc.has_auto_drain_work()
    }

    #[inline]
    pub(super) fn take_pending_gc_all(&self) -> (Vec<i32>, Vec<UnarmedRootWatch>, Vec<i32>) {
        self.pending_gc.flag.set(false);
        self.pending_gc.auto_drain_ready.set(false);
        let q = self
            .pending_gc
            .queue
            .try_borrow_mut()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        let w = self
            .pending_gc
            .watch_queue
            .try_borrow_mut()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        let wn = self
            .pending_gc
            .watch_nids_queue
            .try_borrow_mut()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        self.pending_gc.watch_bloom.clear_queued();
        self.pending_gc.refresh_has_watches();
        (q, w, wn)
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
        self.cpp_chunks.clear();
        self.cpp_store = None;
        self.detached_cpp_count = 0;
        self.orphan_unwrapped_roots.clear();
        self.fast_ptrs.invalidate();
        self.iframe_fast.clear();
        self.creation_realms.clear();
        for (id, _) in self.c2d_weaks.drain() {
            crate::webidl::canvas::canvas2d_raster::remove_c2d_native(id);
        }
        self.pending_gc.clear();
        self.gc_defer_depth.set(0);
        let fp = Rc::clone(&self.fast_ptrs);
        let pg = Rc::clone(&self.pending_gc);
        let gd = Rc::clone(&self.gc_defer_depth);
        *self = Self::new_with_shared(fp, pg, gd);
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

pub(crate) use iframe_fast::{with_fast_dom_tree, with_fast_realm};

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
        let mut t = st.dom_wrappers.borrow_mut();
        if t.top_ctx.is_none() && !t.has_child_iframes && !t.has_membrane_objects {
            let cur = scope.get_current_context();
            t.top_ctx = Some(v8::Global::new(scope, cur));
        }
        let fp = Rc::clone(&t.fast_ptrs);
        fp.foreign_doc_state.set(t.foreign_doc_state);
        fp.main_doc_is_html.set(t.main_doc_is_html);
        let f = (u8::from(t.has_child_iframes) * FP_HAS_IFRAMES)
            | (u8::from(t.has_surrogate_attrs) * FP_HAS_SURROGATE)
            | (u8::from(t.has_capture_listeners) * FP_HAS_CAPTURE)
            | (u8::from(t.has_membrane_objects) * FP_HAS_MEMBRANE)
            | (u8::from(t.has_win_self_override) * FP_HAS_WIN_SELF)
            | (u8::from(t.ce_binds_ever) * FP_CE_BINDS)
            | (u8::from(t.has_cdata_ever) * FP_HAS_CDATA);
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

#[inline]
pub(crate) fn set_node_listener_bit(scope: &v8::PinScope<'_, '_>, nid: i32, has_listeners: bool) {
    let Some(idx) = DomWrapperTable::dense_index(nid) else {
        return;
    };
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if has_listeners {
            t.set_listener_bit(idx);
        } else {
            t.clear_listener_bit(idx);
        }
    });
}

/// Single-borrow event-path lookup: fetches existing live JS wrappers for
/// `nids[1..]` into `out_objs` AND builds the `has_listener` bitmask/overflow
/// across ALL `nids[0..]` (index `0` is assumed already pushed by the caller).
#[inline]
pub(crate) fn lookup_path_wrappers_and_listeners<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nids: &[i32],
    out_objs: &mut Vec<Option<Local<'s, v8::Object>>>,
) -> (u64, Vec<bool>) {
    let mut mask = 0u64;
    let mut overflow = if nids.len() > 64 {
        Vec::with_capacity(nids.len() - 64)
    } else {
        Vec::new()
    };
    let ran = with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        for (i, &nid) in nids.iter().enumerate() {
            let (obj_opt, has_l) = if let Some(idx) = DomWrapperTable::dense_index(nid) {
                let obj = if i == 0 {
                    None
                } else if t.has_live_bit(idx) {
                    t.get_ref_dense_live(scope, idx, nid).ok().flatten()
                } else {
                    None
                };
                // Unwrapped nodes (no JS wrapper for `i > 0`) cannot carry JS
                // listeners; for wrapped nodes (or `i == 0`), consult `listener_bits`.
                let hl = (i == 0 || obj.is_some()) && t.has_listener_bit(idx);
                (obj, hl)
            } else {
                let obj = if i == 0 {
                    None
                } else {
                    t.overflow.get(&nid).and_then(|s| s.to_local(scope))
                };
                (obj, i == 0 || obj.is_some())
            };
            if i > 0 {
                out_objs.push(obj_opt);
            }
            if i < 64 {
                if has_l {
                    mask |= 1u64 << i;
                }
            } else {
                overflow.push(has_l);
            }
        }
    })
    .is_some();
    if !ran {
        for &nid in &nids[1..] {
            out_objs.push(wrapper_get_fast(scope, nid));
        }
        mask = if nids.len() >= 64 {
            u64::MAX
        } else {
            (1u64 << nids.len()) - 1
        };
        if nids.len() > 64 {
            overflow.resize(nids.len() - 64, true);
        }
    }
    (mask, overflow)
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
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        if !t.is_in_top_ctx(scope) {
            return None;
        }
        t.html_tag_templates
            .get(idx)
            .and_then(|o| o.as_ref())
            .map(|(g, _, _)| Local::new(scope, g))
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
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if !t.is_in_top_ctx(scope) {
            return;
        }
        t.ensure_top_ctx_recorded(scope);
        if t.html_tag_templates.len() <= idx {
            t.html_tag_templates
                .resize_with(KNOWN_HTML_TAGS.len(), || None);
        }
        let g = v8::Global::new(scope, tmpl);
        let ptr = unsafe { g.open(scope) as *const v8::ObjectTemplate };
        t.html_tag_templates[idx] = Some((g, v8::Global::new(scope, alloc_fn), ptr));
    });
}

#[inline]
pub(crate) fn cached_leaf_dom_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if slot == 4 {
        iframe_fast::mark_non_html_doc_present(scope);
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        if !t.is_in_top_ctx(scope) {
            return None;
        }
        t.leaf_dom_templates
            .get(slot)
            .and_then(|o| o.as_ref())
            .map(|(g, _, _)| Local::new(scope, g))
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
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if slot == 4 {
            t.has_non_html_doc = true;
        }
        if !t.is_in_top_ctx(scope) {
            return;
        }
        t.ensure_top_ctx_recorded(scope);
        if let Some(entry) = t.leaf_dom_templates.get_mut(slot) {
            let g = v8::Global::new(scope, tmpl);
            let ptr = unsafe { g.open(scope) as *const v8::ObjectTemplate };
            *entry = Some((g, v8::Global::new(scope, alloc_fn), ptr));
        }
    });
}

macro_rules! cached_opt_tmpl {
    ($get:ident, $set:ident, $field:ident) => {
        #[inline]
        pub(crate) fn $get<'s>(
            scope: &mut v8::PinScope<'s, '_>,
        ) -> Option<Local<'s, v8::ObjectTemplate>> {
            with_wrappers_ref_mut(scope, |scope, tbl| {
                let t = tbl.borrow();
                if !t.is_in_top_ctx(scope) {
                    return None;
                }
                t.$field.as_ref().map(|(g, _)| Local::new(scope, g))
            })
            .flatten()
        }
        #[inline]
        pub(crate) fn $set(
            scope: &mut v8::PinScope<'_, '_>,
            tmpl: Local<'_, v8::ObjectTemplate>,
            alloc_fn: Local<'_, v8::Function>,
        ) {
            let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
                let mut t = tbl.borrow_mut();
                if !t.is_in_top_ctx(scope) {
                    return;
                }
                t.ensure_top_ctx_recorded(scope);
                t.$field = Some((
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
    let top_ctx = doc
        .get_creation_context(scope)
        .unwrap_or_else(|| scope.get_current_context());
    let g_doc = v8::Global::new(scope, doc);
    let g_ctx = v8::Global::new(scope, top_ctx);
    let _ = with_wrappers_ref_mut(scope, |_scope, tbl| {
        let mut t = tbl.borrow_mut();
        t.main_doc = Some(g_doc);
        t.top_ctx = Some(g_ctx);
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
realm_bool_flag!(has_cdata_present, pub(crate) mark_cdata_present, has_cdata_ever, FP_HAS_CDATA);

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
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        if t.main_doc_nid != doc_nid || t.main_doc_ct_kind < 0 {
            return None;
        }
        let tmpl = if tag_id > 0
            && tag_id != HTML_TAG_FORM
            && tag_id != HTML_TAG_SELECT
            && t.is_in_top_ctx(scope)
        {
            t.html_tag_templates
                .get((tag_id - 1) as usize)
                .and_then(|o| o.as_ref())
                .map(|(g, _, _)| Local::new(scope, g))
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
    let (is_iframe, hit) = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if !t.is_iframe_root(root_nid) {
            return (false, None);
        }
        let r = t.iframe_root_realms.get(&root_nid).copied().or_else(|| {
            let nr = t.creation_realms.node_realm(root_nid);
            (nr != 0).then_some(nr)
        });
        (true, r)
    })?;
    if !is_iframe {
        return None;
    }
    if hit.is_some() {
        return hit;
    }
    let resolved = with_fast_dom_tree(scope, |dom| {
        let r = dom
            .0
            .read_view()
            .root_default_realm(diting_dom::NodeId::new(root_nid as u32));
        (r != 0).then_some(r)
    })
    .flatten();
    if let Some(r) = resolved {
        let _ = with_wrappers_ref(scope, |tbl| {
            if let Ok(mut t) = tbl.try_borrow_mut() {
                t.iframe_root_realms.insert(root_nid, r);
            }
        });
    }
    resolved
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
    let Some((should_drain, has_iframes, has_watches, has_cr, tbl_rid)) =
        with_wrappers_ref(scope, |tbl| {
            let t = tbl.borrow();
            (
                t.has_pending_gc_auto(),
                t.has_iframe_roots(),
                t.pending_gc.has_watches.get(),
                t.creation_realms.is_active(),
                t.creation_realms.node_realm(nid),
            )
        })
    else {
        return;
    };
    if should_drain {
        drain_pending_gc(scope);
    }
    let (weak_cand, root_nid, is_child, dom_rid) = with_fast_dom_tree(scope, |dom| {
        let cand = dom.is_detached_weak_candidate(nid);
        let rv = dom.0.read_view();
        let id = diting_dom::NodeId::new(nid as u32);
        let child = cand && rv.has_parent_or_host(id);
        let root = if (has_iframes && (cand || !dom.is_connected(nid))) || (has_watches && child) {
            super::table_gc::dom_subtree_root_in_view(
                &rv,
                nid,
                rv.has_shadow_roots(),
                rv.has_template_hosts(),
            )
        } else {
            -1
        };
        let drid = if tbl_rid == 0 && has_cr {
            if root >= 0 {
                rv.effective_node_realm_with_root(id, diting_dom::NodeId::new(root as u32))
            } else {
                rv.effective_node_realm(id)
            }
        } else {
            0
        };
        (cand, root, child, drid)
    })
    .unwrap_or((false, -1, true, 0));
    let creation_rid = if tbl_rid != 0 { tbl_rid } else { dom_rid };
    let in_iframe_root = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let in_iframe = has_iframes && root_nid >= 0 && t.is_iframe_root(root_nid);
        if weak_cand && !in_iframe {
            let bump_child = is_child
                && t.pending_gc.has_watches.get()
                && (root_nid < 0 || t.pending_gc.watch_bloom.may_contain(root_nid));
            t.insert_weak_raw(scope, nid, obj, bump_child);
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
        if super::dom_node_brand_fast(obj).is_some_and(|b| (b & super::DOM_BRAND_SHADOW_ROOT) != 0)
        {
            super::maybe_cache_realm_template_from_obj(scope, nid, obj);
        }
    } else if in_iframe_root && let Some(root_el) = wrapper_get_fast(scope, root_nid) {
        crate::webidl::iframe::iframe_proto::reproto_from_iframe_root(scope, root_el, obj);
    }
}

#[inline]
pub(crate) fn wrapper_insert_weak(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    super::table_gc::wrapper_insert_fast_with_root(scope, nid, obj, false, None);
}

#[inline]
pub(crate) fn wrapper_insert_weak_with_known_root(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
    root_nid: i32,
) {
    super::table_gc::wrapper_insert_fast_with_root(scope, nid, obj, false, Some(root_nid));
}

#[inline]
pub(crate) fn wrapper_insert_strong(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    super::table_gc::wrapper_insert_fast_with_root(scope, nid, obj, true, None);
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

    impl DomWrapperTable {
        pub(crate) fn diag_summary(
            &self,
        ) -> (usize, usize, usize, usize, usize, usize, usize, usize, u64) {
            let (dense_cap, mut strong, mut weak_live, mut weak_dead) = self.diag_cpp_counts();
            let mut armed_live = 0usize;
            let mut armed_dead = 0usize;
            for slot in self.overflow.values() {
                match slot {
                    WrapperSlot::Strong(_) => strong += 1,
                    WrapperSlot::Weak(w) if w.is_empty() => weak_dead += 1,
                    WrapperSlot::Weak(_) => weak_live += 1,
                    WrapperSlot::WeakArmed(w) if w.is_empty() => armed_dead += 1,
                    WrapperSlot::WeakArmed(_) => armed_live += 1,
                }
            }
            let u_watches = self
                .pending_gc
                .unarmed_watches
                .try_borrow()
                .map_or(0, |v| v.len())
                + self
                    .pending_gc
                    .old_gen_watches
                    .try_borrow()
                    .map_or(0, |v| v.len());
            let q_len = self.pending_gc.queue.try_borrow().map_or(0, |v| v.len())
                + self
                    .pending_gc
                    .watch_queue
                    .try_borrow()
                    .map_or(0, |v| v.len());
            (
                dense_cap,
                strong,
                weak_live,
                weak_dead,
                armed_live,
                armed_dead,
                u_watches,
                q_len,
                self.detached_child_wrap_gen,
            )
        }

        pub(crate) fn diag_live_slots(&self, dom: &diting_dom::DomTree) -> Vec<String> {
            let rv = dom.read_view();
            let mut info = Vec::new();
            self.diag_cpp_live_slots(&rv, &mut info);
            for (&nid, slot) in &self.overflow {
                if info.len() >= 16 {
                    break;
                }
                let tag = rv
                    .get(diting_dom::NodeId::new(nid as u32))
                    .map(|n| format!("{:?}(p={:?})", n.data, n.parent))
                    .unwrap_or_else(|| "FREED".to_string());
                let kind = match slot {
                    WrapperSlot::Strong(_) => "S",
                    WrapperSlot::Weak(w) if w.is_empty() => "Wd",
                    WrapperSlot::Weak(_) => "Wl",
                    WrapperSlot::WeakArmed(w) if w.is_empty() => "Ad",
                    WrapperSlot::WeakArmed(_) => "Al",
                };
                info.push(format!("ov:{nid}:{kind}:{tag}"));
            }
            info
        }
    }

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

    #[test]
    fn top_ctx_template_caches_do_not_leak_across_v8_contexts() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc_nid = dom.document().raw() as i32;
        crate::realm_state::set_dom_tree(&mut vm, Some(dom));

        vm.with_scope(|scope| {
            let main_doc = v8::Object::new(scope);
            store_cached_main_doc(scope, main_doc);
            set_cached_main_doc_info(scope, doc_nid, 0);

            let top_proto = v8::Object::new(scope);
            let (t_html, f_html) = super::super::build_dom_obj_template(scope, top_proto).unwrap();
            let (t_leaf, f_leaf) = super::super::build_dom_obj_template(scope, top_proto).unwrap();
            let (t_nl, f_nl) = super::super::build_dom_obj_template(scope, top_proto).unwrap();
            let (t_hc, f_hc) = super::super::build_dom_obj_template(scope, top_proto).unwrap();
            let (t_dp, f_dp) = super::super::build_dom_obj_template(scope, top_proto).unwrap();

            store_html_tag_template(scope, 1, t_html, f_html);
            store_leaf_dom_template(scope, 1, t_leaf, f_leaf);
            store_live_nl_template(scope, t_nl, f_nl);
            store_live_hc_template(scope, t_hc, f_hc);
            super::super::store_dp_doc_template(scope, 0, t_dp, f_dp);

            // Flip multi-context mode (simulating an iframe existing in the isolate).
            super::super::mark_child_iframes_present(scope);

            // Top context still hits every top-level template cache and mints `top_proto`.
            let top_hit = cached_html_tag_template(scope, 1).expect("top ctx html hit");
            let top_el = super::super::alloc_dom_node_from_template(
                scope,
                top_hit,
                10,
                super::super::DOM_BRAND_ELEMENT | super::super::DOM_BRAND_HTML,
            )
            .unwrap();
            assert!(
                top_el
                    .get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(top_proto.into()))
            );
            assert!(cached_leaf_dom_template(scope, 1).is_some());
            assert!(cached_live_nl_template(scope).is_some());
            assert!(cached_live_hc_template(scope).is_some());
            assert!(super::super::cached_dp_doc_template(scope, 0).is_some());
            assert!(
                cached_main_doc_create_fast(scope, doc_nid, 1)
                    .and_then(|(_, _, tmpl)| tmpl)
                    .is_some()
            );

            // Inside a child `v8::Context`, ALL top-level template caches MUST miss
            // (never leaking top-ctx `ObjectTemplate`s whose `alloc_fn.prototype` is
            // absent in the child context) and stores MUST NOT overwrite top caches.
            let child_ctx = v8::Context::new(scope, Default::default());
            {
                let cscope = &mut v8::ContextScope::new(scope, child_ctx);
                assert!(cached_html_tag_template(cscope, 1).is_none());
                assert!(cached_leaf_dom_template(cscope, 1).is_none());
                assert!(cached_live_nl_template(cscope).is_none());
                assert!(cached_live_hc_template(cscope).is_none());
                assert!(super::super::cached_dp_doc_template(cscope, 0).is_none());
                assert!(
                    cached_main_doc_create_fast(cscope, doc_nid, 1)
                        .and_then(|(_, _, tmpl)| tmpl)
                        .is_none()
                );

                // Attempt to poison caches from child context — must be ignored.
                let child_proto = v8::Object::new(cscope);
                let (ct, cf) = super::super::build_dom_obj_template(cscope, child_proto).unwrap();
                store_html_tag_template(cscope, 1, ct, cf);
                store_html_tag_template(cscope, 2, ct, cf);
                store_leaf_dom_template(cscope, 1, ct, cf);
                store_live_nl_template(cscope, ct, cf);
                store_live_hc_template(cscope, ct, cf);
                super::super::store_dp_doc_template(cscope, 0, ct, cf);
            }

            // Back in top context: tag 1 still mints `top_proto`, tag 2 was NOT poisoned.
            assert!(cached_html_tag_template(scope, 2).is_none());
            let top_hit2 = cached_html_tag_template(scope, 1).expect("top ctx html still cached");
            let top_el2 = super::super::alloc_dom_node_from_template(
                scope,
                top_hit2,
                11,
                super::super::DOM_BRAND_ELEMENT | super::super::DOM_BRAND_HTML,
            )
            .unwrap();
            assert!(
                top_el2
                    .get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(top_proto.into()))
            );

            // `clear()` drops `top_ctx` cleanly without leaking the Global handle.
            let _ = with_wrappers_ref(scope, |tbl| {
                let mut t = tbl.borrow_mut();
                assert!(t.top_ctx.is_some());
                t.clear();
                assert!(t.top_ctx.is_none());
            });
        });
    }
}
