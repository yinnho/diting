//! Zero-`LookupIterator` Rust side-table for child `<iframe>` contexts,
//! realm-local WebIDL mirror prototypes, and `_IframeDocument` fast metadata.
//!
//! Owned directly by [`super::DomWrapperTable`] (per-`WebidlRealmState`) and
//! cleared on `DomWrapperTable::clear()` before V8 isolate teardown.
//!
//! **Zero-leak / GC invariant**: every V8 handle stored here is an unarmed
//! `v8::Weak<...>` (zero finalizers, zero GC retention). Disposed iframe
//! entries are also explicitly marked and pruned so multi-iteration suites
//! maintain 0.0% cross-iteration memory drift.

#[path = "iframe_fast_doc.rs"]
mod doc;
pub(crate) use doc::*;

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

use v8::Local;

use super::{fast_ptrs_from_iso, with_wrappers_ref, with_wrappers_ref_mut};

#[derive(Default)]
struct FxI32Hasher(u64);

impl Hasher for FxI32Hasher {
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

type FxI32Map<V> = HashMap<i32, V, BuildHasherDefault<FxI32Hasher>>;

#[inline]
fn weak_eq_weak(a: &v8::Weak<v8::Object>, b: &v8::Weak<v8::Object>) -> bool {
    !a.is_empty() && !b.is_empty() && *a == *b
}

pub(crate) struct ChildGlobalEntry {
    pub(crate) ctx_id: u32,
    pub(crate) proxy_hash: i32,
    pub(crate) win_hash: i32,
    pub(crate) proxy: v8::Weak<v8::Object>,
    pub(crate) win: v8::Weak<v8::Object>,
    pub(crate) is_xo_or_sb: bool,
}

pub(crate) struct RealmFastEntry {
    pub(crate) rid: u32,
    pub(crate) win_hash: i32,
    pub(crate) win: v8::Weak<v8::Object>,
    pub(crate) proto_map: v8::Weak<v8::Map>,
    /// Direct-indexed `host_proto_id - 1 -> Weak<child_proto>`.
    pub(crate) mirrors: Vec<Option<v8::Weak<v8::Object>>>,
}

pub(crate) struct IframeDocEntry {
    pub(crate) doc: v8::Weak<v8::Object>,
    pub(crate) rid: u32,
    pub(crate) root_nid: i32,
    pub(crate) iframe_el_nid: i32,
    pub(crate) iframe_el: Option<v8::Weak<v8::Object>>,
    pub(crate) win: Option<v8::Weak<v8::Object>>,
    pub(crate) is_html: bool,
    pub(crate) is_iframe_doc: bool,
    pub(crate) is_aux_popup: bool,
    pub(crate) unloaded: bool,
    pub(crate) doc_allocs: Vec<Option<v8::Weak<v8::Function>>>,
}

pub(crate) enum ChildGlobalLookup<'s> {
    Hit(Local<'s, v8::Object>),
    MissKnownNotChild,
    Fallback,
}

pub(crate) enum UnwrapWinLookup<'s> {
    Unwrapped(Local<'s, v8::Object>),
    AlreadyBackingWin,
    Fallback,
}

pub(crate) enum ReprotoFastOutcome<'s> {
    SetProto(Local<'s, v8::Object>),
    SkipNotHostProto,
    WinDisposed(u32),
    Fallback,
}

pub(crate) const INTL_TZ_DAY_SLOTS: usize = 512;

#[derive(Clone, Copy)]
pub(crate) struct IntlTzDaySlot {
    pub(crate) tz_id: u32,
    pub(crate) day: i64,
    pub(crate) offset_min: f64,
}

impl Default for IntlTzDaySlot {
    fn default() -> Self {
        Self {
            tz_id: 0,
            day: i64::MIN,
            offset_min: 0.0,
        }
    }
}

#[derive(Default)]
pub(crate) struct IntlTzNameSlot {
    pub(crate) tz_id: u32,
    pub(crate) ui_lang_id: u32,
    pub(crate) offset_min_i32: i32,
    pub(crate) name: String,
    pub(crate) valid: bool,
}

#[derive(Default)]
pub(crate) struct IntlFastState {
    pub(crate) epoch: u64,
    pub(crate) child_override: bool,
    pub(crate) host_matches_tz: Option<bool>,
    pub(crate) tz_id: u32,
    pub(crate) ui_lang_id: u32,
    pub(crate) tz: String,
    pub(crate) default_locale: String,
    pub(crate) ui_lang: String,
    pub(crate) day_cache: Option<Box<[IntlTzDaySlot; INTL_TZ_DAY_SLOTS]>>,
    pub(crate) name_slots: [IntlTzNameSlot; 8],
    pub(crate) name_next: usize,
}

impl IntlFastState {
    pub(crate) fn clear(&mut self) {
        self.epoch = 0;
        self.child_override = false;
        self.host_matches_tz = None;
        self.tz_id = 0;
        self.ui_lang_id = 0;
        self.tz.clear();
        self.default_locale.clear();
        self.ui_lang.clear();
        self.day_cache = None;
        for s in &mut self.name_slots {
            s.valid = false;
            s.name.clear();
        }
        self.name_next = 0;
    }

    #[inline(always)]
    pub(crate) fn lookup_day_offset(&self, tz_id: u32, day: i64) -> Option<f64> {
        let arr = self.day_cache.as_ref()?;
        let e = arr[(day as usize) & (INTL_TZ_DAY_SLOTS - 1)];
        (e.tz_id == tz_id && e.day == day).then_some(e.offset_min)
    }

    #[inline]
    pub(crate) fn store_day_offset(&mut self, tz_id: u32, day: i64, offset_min: f64) {
        if tz_id == 0 {
            return;
        }
        let arr = self
            .day_cache
            .get_or_insert_with(|| Box::new([IntlTzDaySlot::default(); INTL_TZ_DAY_SLOTS]));
        arr[(day as usize) & (INTL_TZ_DAY_SLOTS - 1)] = IntlTzDaySlot {
            tz_id,
            day,
            offset_min,
        };
    }

    #[inline]
    pub(crate) fn lookup_tz_name(&self, tz_id: u32, ui_lang_id: u32, off_i: i32) -> Option<&str> {
        for e in &self.name_slots {
            if e.valid
                && e.tz_id == tz_id
                && e.ui_lang_id == ui_lang_id
                && e.offset_min_i32 == off_i
            {
                return Some(e.name.as_str());
            }
        }
        None
    }

    pub(crate) fn store_tz_name(&mut self, tz_id: u32, ui_lang_id: u32, off_i: i32, name: &str) {
        for e in &mut self.name_slots {
            if e.valid
                && e.tz_id == tz_id
                && e.ui_lang_id == ui_lang_id
                && e.offset_min_i32 == off_i
            {
                e.name.clear();
                e.name.push_str(name);
                return;
            }
        }
        let idx = self.name_next & 7;
        self.name_next = self.name_next.wrapping_add(1);
        self.name_slots[idx] = IntlTzNameSlot {
            tz_id,
            ui_lang_id,
            offset_min_i32: off_i,
            name: name.to_string(),
            valid: true,
        };
    }
}

#[inline(always)]
pub(crate) fn prop_attr_bits(writable: bool, enumerable: bool, configurable: bool) -> u8 {
    let mut b = 0u8;
    if !writable {
        b |= 1;
    }
    if !enumerable {
        b |= 2;
    }
    if !configurable {
        b |= 4;
    }
    b
}

#[inline(always)]
pub(crate) fn prop_attr_from_bits(bits: u8) -> v8::PropertyAttribute {
    let mut a = v8::PropertyAttribute::NONE;
    if (bits & 1) != 0 {
        a = a | v8::PropertyAttribute::READ_ONLY;
    }
    if (bits & 2) != 0 {
        a = a | v8::PropertyAttribute::DONT_ENUM;
    }
    if (bits & 4) != 0 {
        a = a | v8::PropertyAttribute::DONT_DELETE;
    }
    a
}

pub(crate) enum HostProtoProp {
    Data {
        key: v8::Global<v8::Name>,
        val: v8::Global<v8::Value>,
        attrs_bits: u8,
    },
    Accessor {
        key: v8::Global<v8::Name>,
        get: v8::Global<v8::Value>,
        set: v8::Global<v8::Value>,
        enumerable: bool,
        configurable: bool,
    },
    LazyCtor {
        cname: v8::Global<v8::String>,
        orig_ctor: v8::Global<v8::Function>,
    },
}

pub(crate) type HostProtoPlan = Rc<Vec<HostProtoProp>>;

pub(crate) enum IframeWinExtraKind {
    Data {
        val: v8::Global<v8::Value>,
        attrs_bits: u8,
    },
    Accessor {
        get: v8::Global<v8::Value>,
        set: v8::Global<v8::Value>,
        enumerable: bool,
        configurable: bool,
    },
    LazyIdx {
        idx: i32,
        attrs_bits: u8,
    },
}

pub(crate) struct IframeWinExtraProp {
    pub(crate) key: v8::Global<v8::Name>,
    pub(crate) kind: IframeWinExtraKind,
}

pub(crate) struct IframeWinTmplCache {
    pub(crate) tmpl: v8::Global<v8::ObjectTemplate>,
    pub(crate) extra_all: Rc<Vec<IframeWinExtraProp>>,
    pub(crate) extra_xo: Rc<Vec<IframeWinExtraProp>>,
    pub(crate) fg_len: u32,
    pub(crate) fon_len: u32,
}

type ChildProtoHostMap = FxI32Map<Vec<(v8::Weak<v8::Object>, v8::Weak<v8::Object>, u16)>>;

pub(crate) struct IframeFastCache {
    top_global: Option<v8::Weak<v8::Object>>,
    /// Live (non-disposed) child iframe globals — typically 0 or 1 entries.
    child_globals: Vec<ChildGlobalEntry>,
    /// Disposed child globals indexed by `proxy_hash` for O(1) cold lookups.
    retired_child_by_proxy: FxI32Map<Vec<ChildGlobalEntry>>,
    /// Disposed backing iframe windows indexed by `win_hash` -> `(Weak<win>, is_xo_or_sb)`.
    retired_child_by_win: FxI32Map<Vec<(v8::Weak<v8::Object>, bool)>>,
    /// Canonical host WebIDL prototypes (`index = host_proto_id - 1`).
    host_protos: Vec<v8::Weak<v8::Object>>,
    /// Maps `host_proto.get_identity_hash().get()` -> dense 1-based `host_proto_id`s.
    host_protos_by_hash: FxI32Map<Vec<u16>>,
    host_proto_set_populated: bool,
    /// Cached descriptor plans per canonical `host_proto_id` (host-realm handles only).
    host_proto_plans: Vec<Option<HostProtoPlan>>,
    /// Cached boilerplate `ObjectTemplate` + extra props for `_IframeWindow` (host-realm only).
    win_tmpl: Option<IframeWinTmplCache>,
    /// Zero-TLS per-realm Intl/Date persona & TZ day/name cache (zero V8 handles).
    pub(crate) intl_fast: IntlFastState,
    /// Maps `child_proto.get_identity_hash().get()` -> `(Weak<cp>, Weak<host_proto>, host_proto_id)`.
    child_proto_to_host: ChildProtoHostMap,
    /// Child prototypes tagged with `PRIV_PROTO_HAS_WIN_FREE_CTOR`, keyed by identity hash.
    win_free_ctor_protos: FxI32Map<Vec<v8::Weak<v8::Object>>>,
    /// Canonical top-realm prototype functions verified clean of `PRIV_FN_REALM_WIN`.
    clean_host_fns: FxI32Map<Vec<v8::Weak<v8::Object>>>,
    /// Live (non-disposed) iframe realms — typically 0 or 1 entries.
    realms: Vec<RealmFastEntry>,
    /// Disposed iframe realms indexed by `win_hash` -> `(Weak<win>, rid)` for O(1) checks.
    retired_realms_by_win: FxI32Map<Vec<(v8::Weak<v8::Object>, u32)>>,
    pub(super) docs: Vec<IframeDocEntry>,
}

impl Default for IframeFastCache {
    fn default() -> Self {
        Self::new()
    }
}

impl IframeFastCache {
    pub(crate) fn new() -> Self {
        Self {
            top_global: None,
            child_globals: Vec::new(),
            retired_child_by_proxy: FxI32Map::default(),
            retired_child_by_win: FxI32Map::default(),
            host_protos: Vec::new(),
            host_protos_by_hash: FxI32Map::default(),
            host_proto_set_populated: false,
            host_proto_plans: Vec::new(),
            win_tmpl: None,
            intl_fast: IntlFastState::default(),
            child_proto_to_host: FxI32Map::default(),
            win_free_ctor_protos: FxI32Map::default(),
            clean_host_fns: FxI32Map::default(),
            realms: Vec::new(),
            retired_realms_by_win: FxI32Map::default(),
            docs: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.top_global = None;
        self.child_globals.clear();
        self.retired_child_by_proxy.clear();
        self.retired_child_by_win.clear();
        self.host_protos.clear();
        self.host_protos_by_hash.clear();
        self.host_proto_set_populated = false;
        self.host_proto_plans.clear();
        self.win_tmpl = None;
        self.intl_fast.clear();
        self.child_proto_to_host.clear();
        self.win_free_ctor_protos.clear();
        self.clean_host_fns.clear();
        self.realms.clear();
        self.retired_realms_by_win.clear();
        self.docs.clear();
    }

    #[inline]
    fn note_top_global(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        top_global: Local<'_, v8::Object>,
    ) {
        if self.top_global.as_ref().is_none_or(|tg| tg.is_empty()) {
            self.top_global = Some(v8::Weak::new(scope, top_global));
        }
    }

    #[inline]
    fn is_top_global(&self, obj: Local<'_, v8::Object>) -> bool {
        self.top_global.as_ref().is_some_and(|tg| *tg == obj)
    }

    #[inline]
    fn host_proto_id(&self, obj: Local<'_, v8::Object>) -> u16 {
        if self.host_protos.is_empty() {
            return 0;
        }
        let h = obj.get_identity_hash().get();
        let Some(ids) = self.host_protos_by_hash.get(&h) else {
            return 0;
        };
        for &id in ids {
            if let Some(w) = self.host_protos.get((id - 1) as usize)
                && *w == obj
            {
                return id;
            }
        }
        0
    }

    #[inline]
    fn lookup_child_proto_entry(
        &self,
        obj: Local<'_, v8::Object>,
    ) -> Option<&(v8::Weak<v8::Object>, v8::Weak<v8::Object>, u16)> {
        if self.child_proto_to_host.is_empty() {
            return None;
        }
        let h = obj.get_identity_hash().get();
        let bucket = self.child_proto_to_host.get(&h)?;
        bucket.iter().find(|(cp, _, _)| *cp == obj)
    }

    #[inline]
    fn canonical_host_proto_id(&self, obj: Local<'_, v8::Object>) -> u16 {
        let direct = self.host_proto_id(obj);
        if direct != 0 {
            return direct;
        }
        self.lookup_child_proto_entry(obj)
            .map_or(0, |(_, _, id)| *id)
    }

    fn register_host_proto(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        proto: Local<'_, v8::Object>,
    ) -> u16 {
        let existing = self.host_proto_id(proto);
        if existing != 0 {
            return existing;
        }
        if self.host_protos.len() >= (u16::MAX as usize - 1) {
            return 0;
        }
        let id = (self.host_protos.len() + 1) as u16;
        let h = proto.get_identity_hash().get();
        self.host_protos.push(v8::Weak::new(scope, proto));
        self.host_protos_by_hash.entry(h).or_default().push(id);
        id
    }

    fn prune_dead_child_globals(&mut self) {
        self.child_globals.retain(|e| !e.proxy.is_empty());
        if !self.retired_child_by_proxy.is_empty() {
            self.retired_child_by_proxy.retain(|_, v| {
                v.retain(|e| !e.proxy.is_empty());
                !v.is_empty()
            });
        }
        if !self.retired_child_by_win.is_empty() {
            self.retired_child_by_win.retain(|_, v| {
                v.retain(|(w, _)| !w.is_empty());
                !v.is_empty()
            });
        }
    }

    fn prune_dead_proto_tables(&mut self) {
        self.child_proto_to_host.retain(|_, v| {
            v.retain(|(cp, _, _)| !cp.is_empty());
            !v.is_empty()
        });
        self.win_free_ctor_protos.retain(|_, v| {
            v.retain(|w| !w.is_empty());
            !v.is_empty()
        });
        self.realms
            .retain(|r| !r.win.is_empty() || !r.proto_map.is_empty());
        if !self.retired_realms_by_win.is_empty() {
            self.retired_realms_by_win.retain(|_, v| {
                v.retain(|(w, _)| !w.is_empty());
                !v.is_empty()
            });
        }
    }

    #[inline]
    fn find_retired_child_by_proxy(&self, obj: Local<'_, v8::Object>) -> Option<&ChildGlobalEntry> {
        if self.retired_child_by_proxy.is_empty() {
            return None;
        }
        let h = obj.get_identity_hash().get();
        self.retired_child_by_proxy
            .get(&h)?
            .iter()
            .rev()
            .find(|e| e.proxy == obj)
    }

    #[inline]
    fn find_retired_child_by_win(&self, obj: Local<'_, v8::Object>) -> Option<bool> {
        if self.retired_child_by_win.is_empty() {
            return None;
        }
        let h = obj.get_identity_hash().get();
        self.retired_child_by_win
            .get(&h)?
            .iter()
            .rev()
            .find(|(w, _)| *w == obj)
            .map(|(_, xo)| *xo)
    }

    #[inline]
    fn find_retired_realm_rid(&self, win: Local<'_, v8::Object>) -> Option<u32> {
        if self.retired_realms_by_win.is_empty() {
            return None;
        }
        let h = win.get_identity_hash().get();
        if let Some(bucket) = self.retired_realms_by_win.get(&h)
            && let Some((_, rid)) = bucket.iter().rev().find(|(w, _)| *w == win)
        {
            return Some(*rid);
        }
        if let Some(ce) = self.find_retired_child_by_proxy(win)
            && let Some(bucket) = self.retired_realms_by_win.get(&ce.win_hash)
            && let Some((_, rid)) = bucket.iter().rev().find(|(w, _)| weak_eq_weak(w, &ce.win))
        {
            return Some(*rid);
        }
        None
    }

    #[inline]
    fn find_realm_by_win(&self, win: Local<'_, v8::Object>) -> Option<&RealmFastEntry> {
        self.realms.iter().rev().find(|r| r.win == win)
    }

    #[inline]
    fn find_realm_by_win_or_proxy(&self, win: Local<'_, v8::Object>) -> Option<&RealmFastEntry> {
        self.find_realm_by_win(win).or_else(|| {
            let e = self.child_globals.iter().rev().find(|e| e.proxy == win)?;
            self.realms
                .iter()
                .rev()
                .find(|r| weak_eq_weak(&r.win, &e.win))
        })
    }

    #[inline]
    fn find_realm_by_rid(&self, rid: u32) -> Option<&RealmFastEntry> {
        self.realms.iter().rev().find(|r| r.rid == rid)
    }
}

#[inline]
fn has_iso_worlds_or_membrane(scope: &v8::PinScope<'_, '_>) -> bool {
    if let Some(fp) = fast_ptrs_from_iso(scope)
        && fp.has_membrane()
    {
        return true;
    }
    with_fast_realm(scope, |st| {
        st.iframe_contexts
            .borrow()
            .as_ref()
            .is_some_and(|r| !r.borrow().iso_contexts.is_empty())
    })
    .unwrap_or(true)
}

pub(crate) fn iframe_fast_register_child_global(
    scope: &mut v8::PinScope<'_, '_>,
    ctx_id: u32,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    is_xo_or_sb: bool,
) {
    let proxy_hash = child_proxy.get_identity_hash().get();
    let win_hash = win.get_identity_hash().get();
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        c.note_top_global(scope, top_global);
        c.prune_dead_child_globals();
        c.child_globals.push(ChildGlobalEntry {
            ctx_id,
            proxy_hash,
            win_hash,
            proxy: v8::Weak::new(scope, child_proxy),
            win: v8::Weak::new(scope, win),
            is_xo_or_sb,
        });
    });
}

pub(crate) fn iframe_fast_dispose_child_ctx(scope: &v8::PinScope<'_, '_>, ctx_id: u32) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        let mut i = 0;
        while i < c.child_globals.len() {
            if c.child_globals[i].ctx_id == ctx_id {
                let e = c.child_globals.swap_remove(i);
                if !e.win.is_empty() {
                    c.retired_child_by_win
                        .entry(e.win_hash)
                        .or_default()
                        .push((e.win.clone(), e.is_xo_or_sb));
                }
                if !e.proxy.is_empty() {
                    c.retired_child_by_proxy
                        .entry(e.proxy_hash)
                        .or_default()
                        .push(e);
                }
            } else {
                i += 1;
            }
        }
        c.prune_dead_child_globals();
    });
}

#[inline]
pub(crate) fn iframe_fast_top_global_for_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> ChildGlobalLookup<'s> {
    if super::super::dom_node_brand_fast(obj).is_some() {
        return ChildGlobalLookup::MissKnownNotChild;
    }
    let res = with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        if c.is_top_global(obj) {
            return ChildGlobalLookup::MissKnownNotChild;
        }
        for e in c.child_globals.iter().rev() {
            if e.proxy == obj {
                return match c.top_global.as_ref().and_then(|tg| tg.to_local(scope)) {
                    Some(tg) => ChildGlobalLookup::Hit(tg),
                    None => ChildGlobalLookup::Fallback,
                };
            }
        }
        if c.find_realm_by_win(obj).is_some() || c.find_doc(obj).is_some() {
            return ChildGlobalLookup::MissKnownNotChild;
        }
        if c.find_retired_child_by_proxy(obj).is_some() {
            return match c.top_global.as_ref().and_then(|tg| tg.to_local(scope)) {
                Some(tg) => ChildGlobalLookup::Hit(tg),
                None => ChildGlobalLookup::Fallback,
            };
        }
        ChildGlobalLookup::Fallback
    });
    match res {
        Some(ChildGlobalLookup::Fallback) => {
            if !has_iso_worlds_or_membrane(scope) {
                ChildGlobalLookup::MissKnownNotChild
            } else {
                ChildGlobalLookup::Fallback
            }
        }
        Some(other) => other,
        None => ChildGlobalLookup::Fallback,
    }
}

#[inline]
pub(crate) fn iframe_fast_win_for_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> ChildGlobalLookup<'s> {
    if super::super::dom_node_brand_fast(obj).is_some() {
        return ChildGlobalLookup::MissKnownNotChild;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        if c.is_top_global(obj) {
            return ChildGlobalLookup::MissKnownNotChild;
        }
        for e in c.child_globals.iter().rev() {
            if e.proxy == obj {
                return match e.win.to_local(scope) {
                    Some(w) => ChildGlobalLookup::Hit(w),
                    None => ChildGlobalLookup::MissKnownNotChild,
                };
            }
        }
        if let Some(e) = c.find_retired_child_by_proxy(obj) {
            return match e.win.to_local(scope) {
                Some(w) => ChildGlobalLookup::Hit(w),
                None => ChildGlobalLookup::MissKnownNotChild,
            };
        }
        ChildGlobalLookup::MissKnownNotChild
    })
    .unwrap_or(ChildGlobalLookup::Fallback)
}

#[inline]
pub(crate) fn iframe_fast_unwrap_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> UnwrapWinLookup<'s> {
    if super::super::dom_node_brand_fast(obj).is_some() {
        return UnwrapWinLookup::AlreadyBackingWin;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        if c.is_top_global(obj) {
            return UnwrapWinLookup::AlreadyBackingWin;
        }
        for e in c.child_globals.iter().rev() {
            if e.proxy == obj {
                return match e.win.to_local(scope) {
                    Some(w) => UnwrapWinLookup::Unwrapped(w),
                    None => UnwrapWinLookup::Fallback,
                };
            }
            if e.win == obj {
                return UnwrapWinLookup::AlreadyBackingWin;
            }
        }
        if c.find_realm_by_win(obj).is_some() {
            return UnwrapWinLookup::AlreadyBackingWin;
        }
        if let Some(e) = c.find_retired_child_by_proxy(obj) {
            return match e.win.to_local(scope) {
                Some(w) => UnwrapWinLookup::Unwrapped(w),
                None => UnwrapWinLookup::Fallback,
            };
        }
        if c.find_retired_child_by_win(obj).is_some() {
            return UnwrapWinLookup::AlreadyBackingWin;
        }
        UnwrapWinLookup::Fallback
    })
    .unwrap_or(UnwrapWinLookup::Fallback)
}

#[inline]
pub(crate) fn iframe_fast_is_global_xo_or_sb(
    scope: &v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<bool> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        if c.is_top_global(global) {
            return Some(false);
        }
        for e in c.child_globals.iter().rev() {
            if e.proxy == global || e.win == global {
                return Some(e.is_xo_or_sb);
            }
        }
        if let Some(e) = c.find_retired_child_by_proxy(global) {
            return Some(e.is_xo_or_sb);
        }
        if let Some(xo) = c.find_retired_child_by_win(global) {
            return Some(xo);
        }
        Some(false)
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_is_win_xo_or_sb(
    scope: &v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<bool> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        if c.is_top_global(win) {
            return Some(false);
        }
        for e in c.child_globals.iter().rev() {
            if e.win == win || e.proxy == win {
                return Some(e.is_xo_or_sb);
            }
        }
        if let Some(xo) = c.find_retired_child_by_win(win) {
            return Some(xo);
        }
        if let Some(e) = c.find_retired_child_by_proxy(win) {
            return Some(e.is_xo_or_sb);
        }
        None
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_ctx_id_of_win(
    scope: &v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Option<u32>> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        for e in t.iframe_fast.child_globals.iter().rev() {
            if e.win == win {
                return Some(e.ctx_id);
            }
        }
        None
    })
}

// ============================================================================
// Host prototype set & Child mirror prototype fast side-table
// ============================================================================

#[inline]
pub(crate) fn iframe_fast_is_host_proto(
    scope: &v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<bool> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        c.host_proto_set_populated
            .then(|| c.host_proto_id(proto) != 0)
    })
    .flatten()
}

pub(crate) fn iframe_fast_register_host_proto(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
) -> u16 {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        t.iframe_fast.note_top_global(scope, top_global);
        t.iframe_fast.register_host_proto(scope, proto)
    })
    .unwrap_or(0)
}

pub(crate) fn iframe_fast_finish_host_proto_set(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().iframe_fast.host_proto_set_populated = true;
    });
}

#[inline]
pub(crate) fn iframe_fast_host_proto_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto_obj: Local<'_, v8::Object>,
) -> Option<Option<Local<'s, v8::Object>>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        t.iframe_fast
            .lookup_child_proto_entry(proto_obj)
            .and_then(|(_, hp, _)| hp.to_local(scope))
    })
}

#[inline]
pub(crate) fn iframe_fast_proto_matches(
    scope: &v8::PinScope<'_, '_>,
    candidate: Local<'_, v8::Object>,
    target_host_proto: Local<'_, v8::Object>,
) -> Option<bool> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        t.iframe_fast
            .lookup_child_proto_entry(candidate)
            .is_some_and(|(_, hp, _)| *hp == target_host_proto)
    })
}

pub(crate) fn iframe_fast_register_realm(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    rid: u32,
    win: Local<'_, v8::Object>,
    proto_map: Local<'_, v8::Map>,
) {
    if rid == 0 {
        return;
    }
    let win_hash = win.get_identity_hash().get();
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        c.note_top_global(scope, top_global);
        c.prune_dead_proto_tables();
        if let Some(existing) = c.realms.iter_mut().rev().find(|r| r.rid == rid) {
            existing.win_hash = win_hash;
            existing.win = v8::Weak::new(scope, win);
            existing.proto_map = v8::Weak::new(scope, proto_map);
            return;
        }
        c.realms.push(RealmFastEntry {
            rid,
            win_hash,
            win: v8::Weak::new(scope, win),
            proto_map: v8::Weak::new(scope, proto_map),
            mirrors: Vec::new(),
        });
    });
}

#[inline]
pub(crate) fn iframe_fast_win_realm_id(
    scope: &v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<u32> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        c.find_realm_by_win_or_proxy(win)
            .map(|r| r.rid)
            .or_else(|| c.find_retired_realm_rid(win))
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_proto_map_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Map>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let r = t.iframe_fast.find_realm_by_win(win)?;
        r.proto_map.to_local(scope)
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_get_mirror_by_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    host_proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        let hp_id = c.canonical_host_proto_id(host_proto);
        if hp_id == 0 {
            return None;
        }
        let realm = c.find_realm_by_win_or_proxy(win)?;
        realm
            .mirrors
            .get((hp_id - 1) as usize)
            .and_then(|o| o.as_ref())
            .and_then(|w| w.to_local(scope))
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_reproto_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    cur_p: Local<'_, v8::Object>,
) -> ReprotoFastOutcome<'s> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        let Some(realm) = c.find_realm_by_win_or_proxy(win) else {
            if let Some(rid) = c.find_retired_realm_rid(win) {
                return ReprotoFastOutcome::WinDisposed(rid);
            }
            return ReprotoFastOutcome::Fallback;
        };
        if !c.host_proto_set_populated {
            return ReprotoFastOutcome::Fallback;
        }
        let hp_id = c.host_proto_id(cur_p);
        if hp_id == 0 {
            return ReprotoFastOutcome::SkipNotHostProto;
        }
        if let Some(cp) = realm
            .mirrors
            .get((hp_id - 1) as usize)
            .and_then(|o| o.as_ref())
            .and_then(|w| w.to_local(scope))
        {
            return ReprotoFastOutcome::SetProto(cp);
        }
        ReprotoFastOutcome::Fallback
    })
    .unwrap_or(ReprotoFastOutcome::Fallback)
}

#[inline]
pub(crate) fn iframe_fast_reproto_for_rid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
    cur_p: Local<'_, v8::Object>,
) -> ReprotoFastOutcome<'s> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        if !c.host_proto_set_populated {
            return ReprotoFastOutcome::Fallback;
        }
        let hp_id = c.host_proto_id(cur_p);
        if hp_id == 0 {
            return ReprotoFastOutcome::SkipNotHostProto;
        }
        let Some(realm) = c.find_realm_by_rid(rid) else {
            return ReprotoFastOutcome::Fallback;
        };
        if let Some(cp) = realm
            .mirrors
            .get((hp_id - 1) as usize)
            .and_then(|o| o.as_ref())
            .and_then(|w| w.to_local(scope))
        {
            return ReprotoFastOutcome::SetProto(cp);
        }
        ReprotoFastOutcome::Fallback
    })
    .unwrap_or(ReprotoFastOutcome::Fallback)
}

pub(crate) fn iframe_fast_store_mirror(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    host_proto: Local<'_, v8::Object>,
    child_proto: Local<'_, v8::Object>,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        let hp_id = c.host_proto_id(host_proto);
        let cp_hash = child_proto.get_identity_hash().get();
        let bucket = c.child_proto_to_host.entry(cp_hash).or_default();
        if !bucket.iter().any(|(cp, _, _)| *cp == child_proto) {
            bucket.push((
                v8::Weak::new(scope, child_proto),
                v8::Weak::new(scope, host_proto),
                hp_id,
            ));
        }
        if rid != 0
            && hp_id != 0
            && let Some(realm) = c.realms.iter_mut().rev().find(|r| r.rid == rid)
        {
            let idx = (hp_id - 1) as usize;
            if realm.mirrors.len() <= idx {
                realm.mirrors.resize_with(idx + 1, || None);
            }
            realm.mirrors[idx] = Some(v8::Weak::new(scope, child_proto));
        }
    });
}

pub(crate) fn iframe_fast_mark_win_free_ctor_proto(
    scope: &mut v8::PinScope<'_, '_>,
    child_proto: Local<'_, v8::Object>,
) {
    let h = child_proto.get_identity_hash().get();
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let bucket = t.iframe_fast.win_free_ctor_protos.entry(h).or_default();
        if !bucket.iter().any(|w| *w == child_proto) {
            bucket.push(v8::Weak::new(scope, child_proto));
        }
    });
}

#[inline]
pub(crate) fn iframe_fast_has_win_free_ctor_proto(
    scope: &v8::PinScope<'_, '_>,
    child_proto: Local<'_, v8::Object>,
) -> Option<bool> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let map = &t.iframe_fast.win_free_ctor_protos;
        if map.is_empty() {
            return false;
        }
        let h = child_proto.get_identity_hash().get();
        map.get(&h)
            .is_some_and(|bucket| bucket.iter().any(|w| *w == child_proto))
    })
}

pub(crate) fn iframe_fast_mark_realm_disposed(scope: &v8::PinScope<'_, '_>, rid: u32) {
    if rid == 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        if let Some(pos) = c.realms.iter().position(|r| r.rid == rid) {
            let realm = c.realms.swap_remove(pos);
            if !realm.win.is_empty() {
                c.retired_realms_by_win
                    .entry(realm.win_hash)
                    .or_default()
                    .push((realm.win, realm.rid));
            }
        }
        c.prune_dead_proto_tables();
    });
}

pub(crate) fn iframe_fast_record_clean_host_fn(
    scope: &mut v8::PinScope<'_, '_>,
    func_obj: Local<'_, v8::Object>,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let map = &mut t.iframe_fast.clean_host_fns;
        if map.len() > 16_384 {
            return;
        }
        let h = func_obj.get_identity_hash().get();
        let bucket = map.entry(h).or_default();
        if !bucket.iter().any(|w| *w == func_obj) {
            bucket.push(v8::Weak::new(scope, func_obj));
        }
    });
}

#[inline]
pub(crate) fn iframe_fast_is_clean_host_fn(
    scope: &v8::PinScope<'_, '_>,
    func_obj: Local<'_, v8::Object>,
) -> bool {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let map = &t.iframe_fast.clean_host_fns;
        if map.is_empty() {
            return false;
        }
        let h = func_obj.get_identity_hash().get();
        map.get(&h)
            .is_some_and(|bucket| bucket.iter().any(|w| *w == func_obj))
    })
    .unwrap_or(false)
}

/// Prune GC-cleared weak handles from all iframe side-table buckets after GC.
pub(crate) fn iframe_fast_prune_dead(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        c.prune_dead_child_globals();
        c.prune_dead_proto_tables();
        c.prune_dead_docs();
    });
}

// ============================================================================
// Zero-TLS Intl/Date fast cache, HostProtoPlan cache, and _IframeWindow template
// ============================================================================

#[inline(always)]
pub(crate) fn with_intl_fast_iso<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(&IntlFastState) -> R,
) -> Option<R> {
    let fp = fast_ptrs_from_iso(iso)?;
    let tbl_ptr = fp.wrappers.get();
    if tbl_ptr.is_null() {
        return None;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `tbl_ptr` is live on this thread.
    let tbl = unsafe { &*tbl_ptr };
    let guard = tbl.try_borrow().ok()?;
    Some(f(&guard.iframe_fast.intl_fast))
}

#[inline(always)]
pub(crate) fn with_intl_fast_iso_mut<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(&mut IntlFastState) -> R,
) -> Option<R> {
    let fp = fast_ptrs_from_iso(iso)?;
    let tbl_ptr = fp.wrappers.get();
    if tbl_ptr.is_null() {
        return None;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `tbl_ptr` is live on this thread.
    let tbl = unsafe { &*tbl_ptr };
    let mut guard = tbl.try_borrow_mut().ok()?;
    Some(f(&mut guard.iframe_fast.intl_fast))
}

#[inline]
pub(crate) fn iframe_fast_get_host_proto_plan(
    scope: &v8::PinScope<'_, '_>,
    host_proto: Local<'_, v8::Object>,
) -> Option<HostProtoPlan> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let c = &t.iframe_fast;
        let hp_id = c.host_proto_id(host_proto);
        if hp_id == 0 {
            return None;
        }
        c.host_proto_plans
            .get((hp_id - 1) as usize)
            .and_then(|o| o.as_ref())
            .map(Rc::clone)
    })
    .flatten()
}

pub(crate) fn iframe_fast_store_host_proto_plan(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    host_proto: Local<'_, v8::Object>,
    plan: HostProtoPlan,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        c.note_top_global(scope, top_global);
        let hp_id = c.register_host_proto(scope, host_proto);
        if hp_id == 0 {
            return;
        }
        let idx = (hp_id - 1) as usize;
        if c.host_proto_plans.len() <= idx {
            c.host_proto_plans.resize_with(idx + 1, || None);
        }
        c.host_proto_plans[idx] = Some(plan);
    });
}

pub(crate) type IframeWinExtraList = Rc<Vec<IframeWinExtraProp>>;

#[inline]
pub(crate) fn iframe_fast_get_win_tmpl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fg_len: u32,
    fon_len: u32,
) -> Option<(
    Local<'s, v8::ObjectTemplate>,
    IframeWinExtraList,
    IframeWinExtraList,
)> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let wt = t.iframe_fast.win_tmpl.as_ref()?;
        if wt.fg_len != fg_len || wt.fon_len != fon_len {
            return None;
        }
        let tmpl = Local::new(scope, &wt.tmpl);
        Some((tmpl, Rc::clone(&wt.extra_all), Rc::clone(&wt.extra_xo)))
    })
    .flatten()
}

pub(crate) fn iframe_fast_store_win_tmpl(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    cache: IframeWinTmplCache,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        t.iframe_fast.note_top_global(scope, top_global);
        t.iframe_fast.win_tmpl = Some(cache);
    });
}
