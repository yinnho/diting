//! Epoch-validated per-realm fast cache and zero-allocation string helpers for
//! `Window.getComputedStyle` (`cb_cs_px_get` / `getPropertyValue`).
//!
//! Eliminates repeated `is_empty_computed_style` ancestor walks, JS
//! `_ditingIframeViewport` hops, and redundant `LayoutStyleHost::computed_style_prop`
//! cascade + float-parsing calls when Chart.js / layout code reads multiple
//! computed properties on the same element(s) within a single DOM/style epoch.

use std::borrow::Cow;
use std::collections::HashSet;
use v8::Local;

use crate::webidl::core::v8_util::{as_map, as_obj, istr, priv_get, priv_set};
use crate::webidl::fetch::blob_form::v8_str;

const CS_CACHE_CAP: usize = 64;
const EMPTY_SLOTS: usize = 32;
const PROP_SETS: usize = 64;
const PROP_SLOTS: usize = PROP_SETS * 2;
const MAX_CACHED_KEY_LEN: usize = 32;

struct CsRing {
    entries: Vec<(u32, v8::Global<v8::Object>, bool)>,
    head: usize,
}

impl CsRing {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            head: 0,
        }
    }

    fn get(&self, nid: u32) -> Option<&v8::Global<v8::Object>> {
        self.entries
            .iter()
            .find(|(k, _, _)| *k == nid)
            .map(|(_, g, _)| g)
    }

    fn is_definitely_empty(&self, nid: u32) -> bool {
        self.entries
            .iter()
            .find(|(k, _, _)| *k == nid)
            .is_some_and(|(_, _, populated)| !*populated)
    }

    fn mark_populated(&mut self, nid: u32) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _, _)| *k == nid) {
            slot.2 = true;
        }
    }

    fn insert(&mut self, nid: u32, snap: v8::Global<v8::Object>) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _, _)| *k == nid) {
            slot.1 = snap;
            slot.2 = false;
            return;
        }
        if self.entries.len() < CS_CACHE_CAP {
            self.entries.push((nid, snap, false));
        } else {
            self.entries[self.head] = (nid, snap, false);
            self.head = (self.head + 1) % CS_CACHE_CAP;
        }
    }

    fn has(&self, nid: u32) -> bool {
        self.entries.iter().any(|(k, _, _)| *k == nid)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.head = 0;
    }

    fn evict_nids(&mut self, nids: &HashSet<u32>) {
        if self.entries.is_empty() || nids.is_empty() {
            return;
        }
        self.entries.retain(|(k, _, _)| !nids.contains(k));
        if self.entries.is_empty() {
            self.head = 0;
        } else if self.head >= self.entries.len() {
            self.head %= self.entries.len();
        }
    }
}

/// Per-realm bounded FIFO cache for `getComputedStyle` snapshots plus the
/// epoch-validated `CsFastCache` (owned by `WebidlRealmState`).
pub(crate) struct ComputedStyleCache {
    elem: CsRing,
    pseudo: CsRing,
    fast: CsFastCache,
}

impl ComputedStyleCache {
    pub(crate) fn new() -> Self {
        Self {
            elem: CsRing::new(),
            pseudo: CsRing::new(),
            fast: CsFastCache::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.elem.clear();
        self.pseudo.clear();
        self.fast.clear();
    }

    pub(crate) fn has_elem_nid(&self, nid: u32) -> bool {
        self.elem.has(nid)
    }

    pub(crate) fn is_elem_definitely_empty(&self, nid: u32) -> bool {
        self.elem.is_definitely_empty(nid)
    }

    pub(crate) fn mark_elem_populated(&mut self, nid: u32) {
        self.elem.mark_populated(nid);
    }

    pub(crate) fn evict_nids(&mut self, nids: &HashSet<u32>) {
        self.elem.evict_nids(nids);
        self.pseudo.evict_nids(nids);
        if !nids.is_empty() {
            self.fast.clear();
        }
    }

    #[inline]
    pub(crate) fn fast_get_empty(&mut self, sig: CsEpochSig, nid: u32) -> Option<bool> {
        self.fast.get_empty(sig, nid)
    }

    #[inline]
    pub(crate) fn fast_put_empty(&mut self, sig: CsEpochSig, nid: u32, is_empty: bool) {
        self.fast.put_empty(sig, nid, is_empty);
    }

    #[inline]
    pub(crate) fn fast_get_prop(&mut self, sig: CsEpochSig, nid: u32, kebab: &str) -> Option<&str> {
        self.fast.get_prop(sig, nid, kebab)
    }

    #[inline]
    pub(crate) fn fast_put_prop(&mut self, sig: CsEpochSig, nid: u32, kebab: &str, val: &str) {
        self.fast.put_prop(sig, nid, kebab, val);
    }
}

pub(crate) fn cs_elem_snapshot_definitely_empty(scope: &v8::PinScope<'_, '_>, nid: u32) -> bool {
    crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow().is_elem_definitely_empty(nid)
    })
    .unwrap_or(false)
}

pub(crate) fn mark_cs_elem_snapshot_populated(scope: &v8::PinScope<'_, '_>, nid: u32) {
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow_mut().mark_elem_populated(nid);
    });
}

/// Evict cached `getComputedStyle` snapshots for unloaded iframe `NodeId`s.
pub(crate) fn cs_cache_evict_nids(scope: &v8::PinScope<'_, '_>, nids: &HashSet<u32>) {
    if nids.is_empty() {
        return;
    }
    if crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow_mut().evict_nids(nids);
    })
    .is_none()
        && let Some(st) = crate::realm_state::realm_from_scope(scope)
    {
        st.cs_cache.borrow_mut().evict_nids(nids);
    }
}

/// Inspect whether the active realm's `getComputedStyle` snapshot cache retains
/// an entry for element `nid` (used by eviction-cap tests).
pub fn cs_cache_has_elem_nid(scope: &v8::PinScope<'_, '_>, nid: u32) -> bool {
    crate::realm_state::realm_from_scope(scope)
        .is_some_and(|st| st.cs_cache.borrow().has_elem_nid(nid))
}

fn new_empty_snapshot<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    v8::Object::new(scope)
}

pub(crate) fn get_snapshot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
) -> Local<'s, v8::Object> {
    let Some(el_obj) = as_obj(el).filter(|_| !el.is_null()) else {
        return new_empty_snapshot(scope);
    };
    if let Some(nid) =
        crate::dom_wrapper::dom_node_nid(scope, el_obj).and_then(|n| u32::try_from(n).ok())
        && let Some(realm) = crate::realm_state::realm_from_scope(scope)
    {
        if let Some(pn) = pseudo_name {
            let per_pseudo_opt = realm
                .cs_cache
                .borrow()
                .pseudo
                .get(nid)
                .map(|g| v8::Local::new(scope, g))
                .and_then(as_map);
            let per_pseudo = match per_pseudo_opt {
                Some(m) => m,
                None => {
                    let m = v8::Map::new(scope);
                    let m_obj: Local<v8::Object> = m.into();
                    realm
                        .cs_cache
                        .borrow_mut()
                        .pseudo
                        .insert(nid, v8::Global::new(scope, m_obj));
                    m
                }
            };
            let pk = v8_str(scope, pn);
            if let Some(hit) = per_pseudo
                .get(scope, pk.into())
                .filter(|v| !v.is_undefined())
                .and_then(as_obj)
            {
                return hit;
            }
            let snap = new_empty_snapshot(scope);
            let _ = per_pseudo.set(scope, pk.into(), snap.into());
            return snap;
        }
        if let Some(hit) = realm
            .cs_cache
            .borrow()
            .elem
            .get(nid)
            .map(|g| v8::Local::new(scope, g))
        {
            return hit;
        }
        let snap = new_empty_snapshot(scope);
        realm
            .cs_cache
            .borrow_mut()
            .elem
            .insert(nid, v8::Global::new(scope, snap));
        return snap;
    }
    if let Some(pn) = pseudo_name {
        let per_pseudo = match priv_get(scope, el_obj, b"diting#cs_psnap").and_then(as_map) {
            Some(m) => m,
            None => {
                let m = v8::Map::new(scope);
                priv_set(scope, el_obj, b"diting#cs_psnap", m.into());
                m
            }
        };
        let pk = v8_str(scope, pn);
        if let Some(hit) = per_pseudo
            .get(scope, pk.into())
            .filter(|v| !v.is_undefined())
            .and_then(as_obj)
        {
            return hit;
        }
        let snap = new_empty_snapshot(scope);
        let _ = per_pseudo.set(scope, pk.into(), snap.into());
        return snap;
    }
    if let Some(hit) = priv_get(scope, el_obj, b"diting#cs_snap").and_then(as_obj) {
        return hit;
    }
    let snap = new_empty_snapshot(scope);
    priv_set(scope, el_obj, b"diting#cs_snap", snap.into());
    snap
}

/// Zero-alloc fast-path lookup returning a V8 `String` directly from `CsFastCache`
/// for non-pseudo DOM elements when no animation/WAAPI/adopted-sheet overrides exist.
#[inline]
pub(crate) fn try_lookup_prop_v8_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    kebab: &str,
) -> Option<Local<'s, v8::String>> {
    if !is_prop_cacheable(kebab) {
        return None;
    }
    let sig = CsEpochSig::current(scope)?;
    if !sig.prop_cache_safe {
        return None;
    }
    if ctx.get_index(scope, 2).is_some_and(|v| v.is_string()) {
        return None;
    }
    let el_o = ctx.get_index(scope, 0).and_then(as_obj)?;
    let nid = u32::try_from(crate::dom_wrapper::dom_node_nid(scope, el_o)?).ok()?;
    cs_fast_get_prop_v8(scope, sig, nid, kebab)
}

/// Combined pure-Rust epoch signature capturing every source of computed-style
/// invalidation (DOM tree mutations, layout/attr mutations, scroll changes,
/// stylesheet / CSSOM / `@font-face` / WAAPI override changes, viewport/media
/// changes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CsEpochSig {
    dom_mut_ep: u64,
    dom_layout_ep: u64,
    dom_scroll_gen: u64,
    sheet_ep: u64,
    cssom_anim_gen: u64,
    anim_ov_ep: u64,
    font_seq: u64,
    pub(crate) prop_cache_safe: bool,
}

impl CsEpochSig {
    /// Read the active realm's current epoch signature in O(1) pure Rust.
    /// Returns `None` when no live `DomTree` + `LayoutStyleHost` is attached.
    #[inline]
    pub(crate) fn current(scope: &v8::PinScope<'_, '_>) -> Option<Self> {
        crate::realm_state::with_active_realm_ref(scope, |st| {
            let has_host = st.layout_host.borrow().is_some();
            if !has_host {
                return None;
            }
            let (dom_layout_ep, dom_scroll_gen, dom_sheet_ep) = {
                let dom_guard = st.dom_tree.borrow();
                let dom = dom_guard.as_ref()?;
                (
                    dom.layout_epoch(),
                    dom.scroll_gen(),
                    dom.stylesheet_epoch() & 0x000f_ffff,
                )
            };
            let dom_mut_ep = st.dom_core.borrow().mutation_epoch();
            let ext_ep = st.dom_core.borrow().ext_sheets.borrow().rev() & 0x000f_ffff;
            let sheet_ep = (dom_sheet_ep << 20) | ext_ep;
            let cssom_anim_gen = st.cssom_anim_gen.get();
            let anim_ov_ep = st.anim_override_epoch.get();
            let font_seq = st.font_face_seq.get();
            let prop_cache_safe = !st.has_waapi_or_reg_props.get()
                && !st.anim_custom_pushed.get()
                && !st.has_adopted_sheets.get()
                && !st.reg_sheet_has_any.get()
                && st.active_css_anims.get() == 0
                && !st.has_css_transitions.borrow().get();
            Some(Self {
                dom_mut_ep,
                dom_layout_ep,
                dom_scroll_gen,
                sheet_ep,
                cssom_anim_gen,
                anim_ov_ep,
                font_seq,
                prop_cache_safe,
            })
        })
        .flatten()
    }
}

#[derive(Clone, Copy, Default)]
struct EmptySlot {
    stamp: u32,
    nid: u32,
    is_empty: bool,
}

#[derive(Default)]
struct PropSlot {
    stamp: u32,
    nid: u32,
    hash: u64,
    key_len: u8,
    key: [u8; MAX_CACHED_KEY_LEN],
    val: String,
}

/// Generation-stamped cache for `is_empty_computed_style` and 2-way
/// set-associative single-property `getComputedStyle` lookups within a single
/// [`CsEpochSig`].
pub(crate) struct CsFastCache {
    epoch: CsEpochSig,
    has_epoch: bool,
    stamp: u32,
    way_toggle: u8,
    empty_slots: [EmptySlot; EMPTY_SLOTS],
    prop_slots: Option<Box<[PropSlot; PROP_SLOTS]>>,
}

impl CsFastCache {
    pub(crate) fn new() -> Self {
        Self {
            epoch: CsEpochSig::default(),
            has_epoch: false,
            stamp: 1,
            way_toggle: 0,
            empty_slots: [EmptySlot::default(); EMPTY_SLOTS],
            prop_slots: None,
        }
    }

    #[inline]
    fn bump_stamp(&mut self) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.stamp = 1;
            self.empty_slots = [EmptySlot::default(); EMPTY_SLOTS];
            if let Some(slots) = self.prop_slots.as_mut() {
                for s in slots.iter_mut() {
                    s.stamp = 0;
                }
            }
        }
    }

    #[inline]
    fn sync_epoch(&mut self, sig: CsEpochSig) {
        if !self.has_epoch || self.epoch != sig {
            self.epoch = sig;
            self.has_epoch = true;
            self.bump_stamp();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.has_epoch = false;
        self.bump_stamp();
    }

    #[inline]
    pub(crate) fn get_empty(&mut self, sig: CsEpochSig, nid: u32) -> Option<bool> {
        self.sync_epoch(sig);
        let slot = self.empty_slots[(nid as usize) & (EMPTY_SLOTS - 1)];
        (slot.stamp == self.stamp && slot.nid == nid).then_some(slot.is_empty)
    }

    #[inline]
    pub(crate) fn put_empty(&mut self, sig: CsEpochSig, nid: u32, is_empty: bool) {
        self.sync_epoch(sig);
        let idx = (nid as usize) & (EMPTY_SLOTS - 1);
        self.empty_slots[idx] = EmptySlot {
            stamp: self.stamp,
            nid,
            is_empty,
        };
    }

    #[inline]
    pub(crate) fn get_prop(&mut self, sig: CsEpochSig, nid: u32, kebab: &str) -> Option<&str> {
        if !sig.prop_cache_safe || kebab.len() > MAX_CACHED_KEY_LEN {
            return None;
        }
        self.sync_epoch(sig);
        let slots = self.prop_slots.as_ref()?;
        let hash = fnv1a_bytes(kebab.as_bytes());
        let base = prop_set_base(nid, hash);
        let kb = kebab.as_bytes();
        for way in 0..2 {
            let slot = &slots[base + way];
            if slot.stamp == self.stamp
                && slot.nid == nid
                && slot.hash == hash
                && slot.key_len as usize == kb.len()
                && &slot.key[..kb.len()] == kb
            {
                return Some(slot.val.as_str());
            }
        }
        None
    }

    #[inline]
    pub(crate) fn put_prop(&mut self, sig: CsEpochSig, nid: u32, kebab: &str, val: &str) {
        if !sig.prop_cache_safe || kebab.len() > MAX_CACHED_KEY_LEN {
            return;
        }
        self.sync_epoch(sig);
        let slots = self
            .prop_slots
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| PropSlot::default())));
        let hash = fnv1a_bytes(kebab.as_bytes());
        let base = prop_set_base(nid, hash);
        let kb = kebab.as_bytes();
        let target_way = if slots[base].stamp != self.stamp
            || (slots[base].nid == nid
                && slots[base].hash == hash
                && slots[base].key_len as usize == kb.len()
                && &slots[base].key[..kb.len()] == kb)
        {
            0
        } else if slots[base + 1].stamp != self.stamp
            || (slots[base + 1].nid == nid
                && slots[base + 1].hash == hash
                && slots[base + 1].key_len as usize == kb.len()
                && &slots[base + 1].key[..kb.len()] == kb)
        {
            1
        } else {
            self.way_toggle ^= 1;
            self.way_toggle as usize
        };
        let slot = &mut slots[base + target_way];
        slot.stamp = self.stamp;
        slot.nid = nid;
        slot.hash = hash;
        slot.key_len = kb.len() as u8;
        slot.key[..kb.len()].copy_from_slice(kb);
        slot.val.clear();
        slot.val.push_str(val);
    }
}

#[inline(always)]
fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[inline(always)]
fn prop_set_base(nid: u32, hash: u64) -> usize {
    (((nid as usize).wrapping_mul(2_654_435_761) ^ (hash as usize) ^ ((hash >> 32) as usize))
        & (PROP_SETS - 1))
        * 2
}

/// True when `kebab` is safe to cache in `CsFastCache::prop_slots` (standard
/// non-custom, non-URL CSS properties).
#[inline(always)]
pub(crate) fn is_prop_cacheable(kebab: &str) -> bool {
    !kebab.is_empty()
        && kebab.len() <= MAX_CACHED_KEY_LEN
        && !kebab.starts_with("--")
        && !kebab.starts_with('_')
        && !matches!(
            kebab,
            "background-image" | "mask-image" | "list-style-image" | "border-image-source"
        )
}

/// Convert a CSS property name (camelCase or kebab-case) to canonical kebab
/// form using a stack scratch buffer whenever possible (zero heap allocation
/// on all standard CSS property names).
#[inline]
pub(crate) fn prop_to_kebab_cow<'a>(raw_prop: &'a str, buf: &'a mut [u8; 96]) -> Cow<'a, str> {
    if raw_prop.starts_with("--") {
        return Cow::Borrowed(raw_prop);
    }
    let bytes = raw_prop.as_bytes();
    let mut has_upper = false;
    for &b in bytes {
        if b >= 0x80 {
            return Cow::Owned(super::super::computed_style_norm::prop_to_kebab(raw_prop));
        }
        if b.is_ascii_uppercase() {
            has_upper = true;
        }
    }
    let starts_webkit = bytes.len() >= 7
        && bytes[0].eq_ignore_ascii_case(&b'w')
        && bytes[1..6].eq_ignore_ascii_case(b"ebkit")
        && (bytes[6] == b'-' || bytes[6].is_ascii_uppercase());
    if !has_upper && !starts_webkit {
        return Cow::Borrowed(raw_prop);
    }
    let mut out_len = 0usize;
    if starts_webkit {
        buf[0] = b'-';
        out_len = 1;
    }
    for &b in bytes {
        if b.is_ascii_uppercase() {
            if out_len + 2 > buf.len() {
                return Cow::Owned(super::super::computed_style_norm::prop_to_kebab(raw_prop));
            }
            buf[out_len] = b'-';
            buf[out_len + 1] = b + 32;
            out_len += 2;
        } else {
            if out_len + 1 > buf.len() {
                return Cow::Owned(super::super::computed_style_norm::prop_to_kebab(raw_prop));
            }
            buf[out_len] = b;
            out_len += 1;
        }
    }
    // Check whether the output actually starts with `-webkit-` (e.g. `WebkitTransform`
    // produced `--webkit-transform` if `starts_webkit` prepended `-` before uppercase `W`).
    let slice = if starts_webkit && out_len >= 2 && buf[0] == b'-' && buf[1] == b'-' {
        &buf[1..out_len]
    } else {
        &buf[..out_len]
    };
    // SAFETY: Every byte written to `buf[..out_len]` is ASCII (`< 0x80`).
    Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(slice) })
}

/// Read a V8 property key into a stack ASCII buffer when it is a short ASCII
/// string, avoiding a heap `String` allocation on 99.9% of `getComputedStyle`
/// property reads.
#[inline]
pub(crate) fn v8_val_ascii_cow<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    buf: &'a mut [u8; 96],
) -> Cow<'a, str> {
    if let Ok(s) = Local::<v8::String>::try_from(val)
        && let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, buf)
    {
        return Cow::Borrowed(ascii);
    }
    Cow::Owned(val.to_rust_string_lossy(scope))
}

/// Convert a computed CSS value string to a V8 `String`, using V8's
/// internalized string table for hot short values (`"0px"`, `"none"`,
/// `"block"`, `"content-box"`, `"border-box"`, etc.) to cut heap allocations.
#[inline]
pub(crate) fn cs_val_v8_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: &str,
) -> Local<'s, v8::String> {
    match val {
        "" => istr(scope, b""),
        "0px" => istr(scope, b"0px"),
        "none" => istr(scope, b"none"),
        "auto" => istr(scope, b"auto"),
        "normal" => istr(scope, b"normal"),
        "block" => istr(scope, b"block"),
        "inline" => istr(scope, b"inline"),
        "inline-block" => istr(scope, b"inline-block"),
        "flex" => istr(scope, b"flex"),
        "grid" => istr(scope, b"grid"),
        "content-box" => istr(scope, b"content-box"),
        "border-box" => istr(scope, b"border-box"),
        "visible" => istr(scope, b"visible"),
        "hidden" => istr(scope, b"hidden"),
        "static" => istr(scope, b"static"),
        "relative" => istr(scope, b"relative"),
        "absolute" => istr(scope, b"absolute"),
        "fixed" => istr(scope, b"fixed"),
        "ltr" => istr(scope, b"ltr"),
        "rtl" => istr(scope, b"rtl"),
        "400" => istr(scope, b"400"),
        "700" => istr(scope, b"700"),
        "0" => istr(scope, b"0"),
        "1" => istr(scope, b"1"),
        "16px" => istr(scope, b"16px"),
        "100%" => istr(scope, b"100%"),
        "solid" => istr(scope, b"solid"),
        "rgb(0, 0, 0)" => istr(scope, b"rgb(0, 0, 0)"),
        "rgba(0, 0, 0, 0)" => istr(scope, b"rgba(0, 0, 0, 0)"),
        _ => v8_str(scope, val),
    }
}

/// Pure-Rust lookup helper into the active realm's `CsFastCache::empty_slots`.
#[inline]
pub(crate) fn cs_fast_get_empty(
    scope: &v8::PinScope<'_, '_>,
    sig: CsEpochSig,
    nid: u32,
) -> Option<bool> {
    crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow_mut().fast_get_empty(sig, nid)
    })
    .flatten()
}

/// Store an `is_empty_computed_style` decision in `CsFastCache::empty_slots`.
#[inline]
pub(crate) fn cs_fast_put_empty(
    scope: &v8::PinScope<'_, '_>,
    sig: CsEpochSig,
    nid: u32,
    is_empty: bool,
) {
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow_mut().fast_put_empty(sig, nid, is_empty);
    });
}

/// Pure-Rust lookup helper into the active realm's `CsFastCache::prop_slots`.
#[inline]
pub(crate) fn cs_fast_get_prop(
    scope: &v8::PinScope<'_, '_>,
    sig: CsEpochSig,
    nid: u32,
    kebab: &str,
) -> Option<String> {
    crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache
            .borrow_mut()
            .fast_get_prop(sig, nid, kebab)
            .map(str::to_owned)
    })
    .flatten()
}

/// Pure-Rust lookup helper returning a V8 string directly from `CsFastCache::prop_slots`
/// with zero intermediate heap `String` allocation on hit!
#[inline]
pub(crate) fn cs_fast_get_prop_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sig: CsEpochSig,
    nid: u32,
    kebab: &str,
) -> Option<Local<'s, v8::String>> {
    let mut stack_buf = [0u8; 64];
    let mut heap_val: Option<String> = None;
    let stack_len: Option<usize> = crate::realm_state::with_active_realm_ref(scope, |st| {
        let mut cache = st.cs_cache.borrow_mut();
        let hit = cache.fast_get_prop(sig, nid, kebab)?;
        if hit.len() <= stack_buf.len() {
            stack_buf[..hit.len()].copy_from_slice(hit.as_bytes());
            Some(hit.len())
        } else {
            heap_val = Some(hit.to_owned());
            Some(usize::MAX)
        }
    })
    .flatten();
    match stack_len {
        None => None,
        Some(usize::MAX) => heap_val.as_deref().map(|s| cs_val_v8_str(scope, s)),
        Some(n) => {
            // SAFETY: `hit` came from `&str` (`String` inside `PropSlot`), so valid UTF-8.
            let s = unsafe { std::str::from_utf8_unchecked(&stack_buf[..n]) };
            Some(cs_val_v8_str(scope, s))
        }
    }
}

/// Store a computed property value into `CsFastCache::prop_slots`.
#[inline]
pub(crate) fn cs_fast_put_prop(
    scope: &v8::PinScope<'_, '_>,
    sig: CsEpochSig,
    nid: u32,
    kebab: &str,
    val: &str,
) {
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.cs_cache.borrow_mut().fast_put_prop(sig, nid, kebab, val);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prop_to_kebab_cow_matches_prop_to_kebab_all_forms() {
        let cases = [
            "padding-left",
            "paddingLeft",
            "borderTopWidth",
            "boxSizing",
            "width",
            "height",
            "display",
            "fontSize",
            "lineHeight",
            "webkitTransform",
            "WebkitTransform",
            "-webkit-transform",
            "webkit-line-clamp",
            "--customProp",
            "--My-Var",
            "cssFloat",
            "backgroundColor",
        ];
        for raw in cases {
            let mut buf = [0u8; 96];
            let fast = prop_to_kebab_cow(raw, &mut buf);
            let slow = crate::webidl::cssom::computed_style_norm::prop_to_kebab(raw);
            assert_eq!(fast.as_ref(), slow.as_str(), "mismatch for {raw:?}");
        }
    }

    #[test]
    fn cs_fast_cache_hits_and_invalidates_on_epoch_or_clear() {
        let mut cache = CsFastCache::new();
        let sig1 = CsEpochSig {
            dom_mut_ep: 1,
            dom_layout_ep: 10,
            dom_scroll_gen: 0,
            sheet_ep: 2,
            cssom_anim_gen: 0,
            anim_ov_ep: 0,
            font_seq: 1,
            prop_cache_safe: true,
        };
        assert_eq!(cache.get_empty(sig1, 42), None);
        cache.put_empty(sig1, 42, false);
        assert_eq!(cache.get_empty(sig1, 42), Some(false));

        cache.put_prop(sig1, 42, "padding-left", "12px");
        cache.put_prop(sig1, 42, "box-sizing", "border-box");
        assert_eq!(cache.get_prop(sig1, 42, "padding-left"), Some("12px"));
        assert_eq!(cache.get_prop(sig1, 42, "box-sizing"), Some("border-box"));

        // Any epoch change immediately invalidates all cached entries in O(1).
        let sig2 = CsEpochSig {
            dom_layout_ep: 11,
            ..sig1
        };
        assert_eq!(cache.get_empty(sig2, 42), None);
        assert_eq!(cache.get_prop(sig2, 42, "padding-left"), None);

        // Unsafe animation/WAAPI flag disables prop cache while leaving empty cache intact.
        let sig_anim = CsEpochSig {
            prop_cache_safe: false,
            ..sig2
        };
        cache.put_empty(sig_anim, 42, false);
        cache.put_prop(sig_anim, 42, "opacity", "0.5");
        assert_eq!(cache.get_empty(sig_anim, 42), Some(false));
        assert_eq!(cache.get_prop(sig_anim, 42, "opacity"), None);

        cache.clear();
        assert_eq!(cache.get_empty(sig_anim, 42), None);
    }

    #[test]
    fn wave17b_computed_style_prop_cache_bench_and_invalidation() {
        use crate::dom_core::DomCore;
        use crate::layout_host::{
            DomFallbackBoxGeom, DomIoStyleProps, IframeVpLookup, LayoutStyleHost,
            RegisteredPropReply,
        };
        use crate::webidl::cssom::computed_style::install_computed_style;
        use std::cell::Cell;
        use std::rc::Rc;

        struct CountingHost {
            calls: Rc<Cell<u32>>,
            val_pad: Rc<Cell<i32>>,
        }
        impl LayoutStyleHost for CountingHost {
            fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
                (0.0, 0.0)
            }
            fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
                false
            }
            fn has_layout_observers(&self) -> bool {
                false
            }
            fn invalidate_layout(&self, _: bool) {}
            fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
            fn csp_meta(&self, _: Option<&str>) -> bool {
                false
            }
            fn set_viewport(&self, _: f32, _: f32) {}
            fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
            fn document_base_url(&self) -> String {
                String::new()
            }
            fn document_write(&self, _: Option<&str>) -> Vec<crate::layout_host::WritePlacement> {
                Vec::new()
            }
            fn computed_style_prop(&self, _: i32, arg2: &str) -> String {
                self.calls.set(self.calls.get() + 1);
                let prop = arg2.split('|').next().unwrap_or(arg2);
                match prop {
                    "padding-left" | "padding-right" | "padding-top" | "padding-bottom" => {
                        format!("{}px", self.val_pad.get())
                    }
                    "border-left-width"
                    | "border-right-width"
                    | "border-top-width"
                    | "border-bottom-width" => "0px".to_string(),
                    "box-sizing" => "border-box".to_string(),
                    "width" => "600px".to_string(),
                    "height" => "300px".to_string(),
                    "display" => "block".to_string(),
                    _ => "auto".to_string(),
                }
            }
            fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
                None
            }
            fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
                None
            }
            fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
                String::new()
            }
            fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
                Vec::new()
            }
            fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
                RegisteredPropReply::Entries(Vec::new())
            }
            fn css_zoom(&self, _: i32) -> f64 {
                1.0
            }
            fn anim_candidate_selectors(&self) -> Option<(String, String)> {
                None
            }
            fn add_css_transition(
                &self,
                _: i32,
                _: &str,
                _: &str,
                _: &str,
                _: f64,
                _: f64,
                _: &str,
            ) {
            }
            fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
                None
            }
            fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
                None
            }
            fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
                None
            }
            fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
                None
            }
            fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
                None
            }
            fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
                None
            }
            fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
                None
            }
            fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
                DomFallbackBoxGeom::default()
            }
            fn is_viewport_fixed(&self, _: i32) -> bool {
                false
            }
            fn is_scroll_container(&self, _: i32, _: &str) -> bool {
                false
            }
            fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
                None
            }
            fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
                None
            }
            fn paint_order(&self) -> Vec<i32> {
                Vec::new()
            }
            fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
                None
            }
            fn observer_geom_stamp(&self) -> String {
                String::new()
            }
            fn inner_text(&self, _: i32) -> Option<String> {
                None
            }
            fn inner_text_style(&self, _: i32) -> Option<crate::layout_host::DomInnerTextStyle> {
                None
            }
            fn font_validate(&self, _: u64, _: &str) -> bool {
                true
            }
            fn font_sync(&self, _: u32, _: Vec<crate::layout_host::DomSyncedFontFace>) {}
            fn font_css_rules(&self, _: u32, _: &str) -> Vec<crate::layout_host::DomFontCssRule> {
                Vec::new()
            }
            fn cached_iframe_viewport(&self, _: i32) -> Option<IframeVpLookup> {
                Some(IframeVpLookup::MainDoc)
            }
        }

        let mut vm = diting_runtime::vm::Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        let calls = Rc::new(Cell::new(0u32));
        let val_pad = Rc::new(Cell::new(8i32));
        let dom = diting_dom::parse_html(
            "<!doctype html><html><body><canvas id='c'></canvas></body></html>",
        );
        let canvas_nid = dom.get_element_by_id("c").expect("canvas nid").raw() as i32;
        let core = Rc::new(DomCore::new());
        let host: crate::layout_host::LayoutStyleHostHandle = Rc::new(CountingHost {
            calls: Rc::clone(&calls),
            val_pad: Rc::clone(&val_pad),
        });
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::clone(&core));
        crate::set_layout_host(&mut vm, host);
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let global = scope.get_current_context().global(scope);
            install_computed_style(scope, global);
            // Create a real packed DOM element wrapper pointing to `canvas_nid`.
            let proto = v8::Object::new(scope);
            let (tmpl, _) = crate::dom_wrapper::build_dom_obj_template(scope, proto).unwrap();
            let tmpl_ptr = &*tmpl as *const v8::ObjectTemplate;
            let brand = crate::dom_wrapper::dom_brand_with_tag(
                crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
                4,
            );
            let el = unsafe {
                crate::dom_wrapper::alloc_dom_node_from_template_ptr(
                    scope, tmpl_ptr, canvas_nid, brand,
                )
                .unwrap()
            };
            let ek = v8::String::new(scope, "__el").unwrap();
            let _ = global.set(scope, ek.into(), el.into());

            let run_js = |sc: &mut v8::PinScope<'_, '_>, code: &str| {
                let s = v8::String::new(sc, code).unwrap();
                v8::Script::compile(sc, s, None)
                    .unwrap()
                    .run(sc)
                    .unwrap()
                    .to_rust_string_lossy(sc)
            };

            // Warm read of 10 Chart.js properties repeated 500x (5,000 reads total).
            let t0 = std::time::Instant::now();
            let res = run_js(
                scope,
                r#"(() => {
                    const cs = getComputedStyle(__el);
                    let last = '';
                    for (let i = 0; i < 500; i++) {
                        last = cs.paddingLeft + ',' + cs.paddingRight + ',' + cs.paddingTop
                            + ',' + cs.paddingBottom + ',' + cs.borderLeftWidth + ','
                            + cs.borderRightWidth + ',' + cs.boxSizing + ',' + cs.width
                            + ',' + cs.height + ',' + cs.getPropertyValue('display');
                    }
                    return last;
                })()"#,
            );
            let elapsed = t0.elapsed();
            assert_eq!(res, "8px,8px,8px,8px,0px,0px,border-box,600px,300px,block");
            assert_eq!(
                calls.get(),
                10,
                "5,000 reads of 10 props at same epoch must call LayoutStyleHost only 10 times"
            );
            eprintln!(
                "wave17b_computed_style_5000_reads: elapsed={elapsed:?} host_calls={}",
                calls.get()
            );

            // Mutation invalidates the prop cache immediately.
            val_pad.set(16);
            core.bump_mutation_epoch();
            let after = run_js(scope, "getComputedStyle(__el).paddingLeft");
            assert_eq!(after, "16px");
            assert_eq!(calls.get(), 11);
        });
    }
}
