//! Hidden `v8::Private` per-object & per-global slot helpers (invisible to JS,
//! V8 152 snapshot-serializable, zero ephemeron `WeakMap` overhead, zero
//! `globalThis.__diting_*` property pollution).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use v8::{self, Local};

use super::{as_arr, as_fn, as_map, as_obj, as_set, istr};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, make_native_fn, read_patch_slot,
};

#[derive(Default)]
pub(crate) struct FxByteHasher(u64);

impl Hasher for FxByteHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            h = (h.rotate_left(5) ^ w).wrapping_mul(K);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u64::from(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
            h = (h.rotate_left(5) ^ w).wrapping_mul(K);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(K);
    }
}

/// Global monotonic generation counter bumped whenever any realm writes or
/// deletes `diting#g:tz`, `diting#g:lang`, or `diting#g:locale` (or tears down
/// a cached Intl/Date realm/isolate). Lets `intl_date::cb_proxy_trap` validate
/// its per-thread persona cache with a single atomic load on the hot path.
static INTL_PERSONA_GEN: AtomicU64 = AtomicU64::new(1);

#[inline(always)]
pub(crate) fn intl_persona_gen() -> u64 {
    INTL_PERSONA_GEN.load(Ordering::Acquire)
}

#[inline(always)]
pub(crate) fn bump_intl_persona_gen() {
    INTL_PERSONA_GEN.fetch_add(1, Ordering::AcqRel);
}

#[inline(always)]
fn is_intl_persona_key(name: &[u8]) -> bool {
    matches!(name, b"diting#g:tz" | b"diting#g:lang" | b"diting#g:locale")
}

const PRIV_KEY_CACHE_CAP: usize = 2048;
const PRIV_CACHE_SETS: usize = 512;
const PRIV_INLINE_CAP: usize = 32;
const PRIV_EMPTY: u16 = u16::MAX;
const HOT_PRIV_KEY_COUNT: usize = 64;

#[inline(always)]
const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Compile-time direct slot table for the 64 hottest `v8::Private` keys across
/// DOM, Events, CSSOM, Animations, Collections, Canvas 2D, Trusted Types,
/// Iframes, and Intl/Date.
///
/// Switches on `name.len()` and a discriminating tail/body byte before checking
/// full slice equality: compile-time literal keys constant-fold to `Some(idx)`
/// or `None`, while dynamic runtime slices dispatch in 2–3 instructions instead
/// of scanning 64 byte slices linearly.
#[inline(always)]
pub(crate) const fn hot_priv_key_slot(name: &[u8]) -> Option<usize> {
    let len = name.len();
    if len < 10 || len > 24 || name[0] != b'd' {
        return None;
    }
    match len {
        10 => {
            if bytes_eq(name, b"diting#evx") {
                Some(26)
            } else {
                None
            }
        }
        11 => match name[6] {
            b'#' if bytes_eq(name, b"diting#g:tz") => Some(15),
            b':' if bytes_eq(name, b"diting:ains") => Some(63),
            _ => None,
        },
        12 => match name[7] {
            b'g' if bytes_eq(name, b"diting#g:ops") => Some(2),
            b'e' if bytes_eq(name, b"diting#ev-dp") => Some(27),
            _ => None,
        },
        13 => match name[11] {
            b'n' if bytes_eq(name, b"diting#g:lang") => Some(16),
            b'i' if bytes_eq(name, b"diting#c2d_id") => Some(37),
            b's' if bytes_eq(name, b"diting#c2d_st") => Some(38),
            b't' if bytes_eq(name, b"diting#cs_ctx") => Some(50),
            _ => None,
        },
        14 => match name[7] {
            b'f' if bytes_eq(name, b"diting#frameOn") => Some(32),
            b'i' if bytes_eq(name, b"diting#ib_rgba") => Some(43),
            _ => None,
        },
        15 => match name[11] {
            b'c' if bytes_eq(name, b"diting#g:locale") => Some(17),
            b'm' if bytes_eq(name, b"diting#iframeEl") => Some(18),
            b'r' if bytes_eq(name, b"diting#et-order") => Some(30),
            b'f' if bytes_eq(name, b"diting#c2d_font") => Some(39),
            b'a' if bytes_eq(name, b"diting#c2d_attr") => Some(40),
            b'd' if bytes_eq(name, b"diting#children") => Some(49),
            b'w' if bytes_eq(name, b"diting#nl-owner") => Some(60),
            _ => None,
        },
        16 => match name[13] {
            b'd' if bytes_eq(name, b"diting#owner_doc") => Some(3),
            b's' if bytes_eq(name, b"diting#g:focused") => Some(5),
            b'W' if bytes_eq(name, b"diting#iframeWin") => Some(19),
            b'D' if bytes_eq(name, b"diting#iframeDoc") => Some(20),
            b'C' if bytes_eq(name, b"diting#iframeCsp") => Some(21),
            b'e' if bytes_eq(name, b"diting#ev-itdesc") => Some(28),
            b'e' if bytes_eq(name, b"diting#incumbent") => Some(31),
            b'y' if bytes_eq(name, b"diting#c2d_style") => Some(41),
            b'a' if bytes_eq(name, b"diting#img_state") => Some(42),
            b'c' if bytes_eq(name, b"diting#s:raf_ctx") => Some(47),
            _ => None,
        },
        17 => match name[10] {
            b't' if bytes_eq(name, b"diting#s:ptr_caps") => Some(34),
            b'n' if bytes_eq(name, b"diting#trans_last") => Some(48),
            b's' if bytes_eq(name, b"diting#g:cssNames") => Some(53),
            b'l' if bytes_eq(name, b"diting#coll_store") => Some(56),
            b'o' if bytes_eq(name, b"diting#s:coll_ctx") => Some(57),
            _ => None,
        },
        18 => match name[7] {
            b'g' if bytes_eq(name, b"diting#g:tiFocused") => Some(6),
            b'c' if bytes_eq(name, b"diting#ctrl-labels") => Some(61),
            _ => None,
        },
        19 => match name[12] {
            b'c' if bytes_eq(name, b"diting#g:patchSlots") => Some(0),
            b'k' if bytes_eq(name, b"diting#g:markNative") => Some(4),
            b'x' if bytes_eq(name, b"diting#ev-ctx-itget") => Some(29),
            b'o' if bytes_eq(name, b"diting#g:mkNodeList") => Some(46),
            b'A' if bytes_eq(name, b"diting#g:dtlAllocFn") => Some(55),
            _ => None,
        },
        20 => match name[9] {
            b'c' if bytes_eq(name, b"diting#g:clickTarget") => Some(7),
            b'm' if bytes_eq(name, b"diting#dom-exception") => Some(33),
            b'o' if bytes_eq(name, b"diting:from_el_click") => Some(35),
            b'a' if bytes_eq(name, b"diting#static-nl-len") => Some(44),
            b'd' if bytes_eq(name, b"diting#g:domExcAlloc") => Some(58),
            b'i' if bytes_eq(name, b"diting#anim_last_ins") => Some(62),
            _ => None,
        },
        21 => match name[11] {
            b'M' if bytes_eq(name, b"diting#g:inMoveBefore") => Some(8),
            b'd' if bytes_eq(name, b"diting#g:modalDialogs") => Some(11),
            b'l' if bytes_eq(name, b"diting#d:fullscreenEl") => Some(12),
            b'u' if bytes_eq(name, b"diting#g:touchEnabled") => Some(14),
            b'a' if bytes_eq(name, b"diting#tt_cached_head") => Some(22),
            b'c' if bytes_eq(name, b"diting#tt_script_text") => Some(24),
            b'C' if bytes_eq(name, b"diting#g:mkCollection") => Some(59),
            _ => None,
        },
        22 => match name[9] {
            b'h' if bytes_eq(name, b"diting#g:hasForeignDoc") => Some(13),
            b'n' if bytes_eq(name, b"diting#g:nextSpvTarget") => Some(25),
            b'a' if bytes_eq(name, b"diting#static-nl-items") => Some(45),
            _ => None,
        },
        23 => match name[7] {
            b's' if bytes_eq(name, b"diting#s:native_sr_slot") => Some(1),
            b'g' if bytes_eq(name, b"diting#g:openCloseables") => Some(10),
            b'c' if bytes_eq(name, b"diting#cs_default_proto") => Some(52),
            _ => None,
        },
        24 => match name[11] {
            b't' if bytes_eq(name, b"diting#g:activeNodeIters") => Some(9),
            b'c' if bytes_eq(name, b"diting#tt_script_tainted") => Some(23),
            b'i' if bytes_eq(name, b"diting:ev_dispatch_stack") => Some(36),
            b'h' if bytes_eq(name, b"diting#cs_shared_handler") => Some(51),
            b'a' if bytes_eq(name, b"diting#g:staticNlAllocFn") => Some(54),
            _ => None,
        },
        _ => None,
    }
}

enum PrivKeyBytes {
    Inline([u8; PRIV_INLINE_CAP], u8),
    Heap(Box<[u8]>),
}

impl PrivKeyBytes {
    #[inline(always)]
    fn from_slice(s: &[u8]) -> Self {
        if s.len() <= PRIV_INLINE_CAP {
            let mut buf = [0u8; PRIV_INLINE_CAP];
            buf[..s.len()].copy_from_slice(s);
            Self::Inline(buf, s.len() as u8)
        } else {
            Self::Heap(Box::<[u8]>::from(s))
        }
    }

    #[inline(always)]
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Inline(buf, len) => &buf[..*len as usize],
            Self::Heap(b) => b.as_ref(),
        }
    }
}

struct PrivKeyEntry {
    hash: u64,
    key: PrivKeyBytes,
    global: v8::Global<v8::Private>,
}

/// Direct-indexed L1-hot slot array for the 48 hottest private keys (zero
/// hashing) + 512-set × 2-way direct cache (2 KB) with inline ≤32-byte keys
/// backed by `entries` + lazy overflow `HashMap` (only populated on 3-way set
/// collision).
pub(crate) struct PrivKeyMap {
    hot: [Option<v8::Global<v8::Private>>; HOT_PRIV_KEY_COUNT],
    sets: [(u16, u16); PRIV_CACHE_SETS],
    entries: Vec<PrivKeyEntry>,
    overflow: HashMap<Box<[u8]>, u16, BuildHasherDefault<FxByteHasher>>,
}

impl Default for PrivKeyMap {
    fn default() -> Self {
        Self {
            hot: [const { None }; HOT_PRIV_KEY_COUNT],
            sets: [(PRIV_EMPTY, PRIV_EMPTY); PRIV_CACHE_SETS],
            entries: Vec::new(),
            overflow: HashMap::default(),
        }
    }
}

#[inline(always)]
fn priv_key_hash(name: &[u8]) -> u64 {
    let len = name.len();
    let tail = if len >= 8 {
        let off = len - 8;
        u64::from_ne_bytes([
            name[off],
            name[off + 1],
            name[off + 2],
            name[off + 3],
            name[off + 4],
            name[off + 5],
            name[off + 6],
            name[off + 7],
        ])
    } else if len >= 4 {
        let off = len - 4;
        u64::from(u32::from_ne_bytes([
            name[off],
            name[off + 1],
            name[off + 2],
            name[off + 3],
        ]))
    } else if len > 0 {
        u64::from(name[0]) | (u64::from(name[len - 1]) << 8)
    } else {
        0
    };
    let head = if len >= 12 {
        u64::from(u32::from_ne_bytes([name[7], name[8], name[9], name[10]]))
    } else if len >= 4 {
        u64::from(u32::from_ne_bytes([name[0], name[1], name[2], name[3]]))
    } else {
        0
    };
    let mid = if len >= 20 {
        u64::from(u32::from_ne_bytes([name[11], name[12], name[13], name[14]]))
    } else {
        0
    };
    (tail ^ head.rotate_left(17) ^ mid.rotate_left(33) ^ (len as u64))
        .wrapping_mul(0x517c_c1b7_2722_0a95)
}

impl PrivKeyMap {
    #[inline(always)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline(always)]
    fn contains_key(&self, name: &[u8]) -> bool {
        self.get(name).is_some()
    }

    #[inline(always)]
    fn get(&self, name: &[u8]) -> Option<&v8::Global<v8::Private>> {
        let h = priv_key_hash(name);
        let (i0, i1) = self.sets[(h >> 55) as usize];
        if i0 != PRIV_EMPTY {
            let e0 = &self.entries[i0 as usize];
            if e0.hash == h && e0.key.as_bytes() == name {
                return Some(&e0.global);
            }
            if i1 != PRIV_EMPTY {
                let e1 = &self.entries[i1 as usize];
                if e1.hash == h && e1.key.as_bytes() == name {
                    return Some(&e1.global);
                }
                if !self.overflow.is_empty()
                    && let Some(&idx) = self.overflow.get(name)
                {
                    return Some(&self.entries[idx as usize].global);
                }
            }
        }
        None
    }

    fn insert(&mut self, name: &[u8], global: v8::Global<v8::Private>) {
        if self.entries.len() >= PRIV_KEY_CACHE_CAP || self.get(name).is_some() {
            return;
        }
        let h = priv_key_hash(name);
        let b = (h >> 55) as usize;
        let idx = self.entries.len() as u16;
        self.entries.push(PrivKeyEntry {
            hash: h,
            key: PrivKeyBytes::from_slice(name),
            global,
        });
        let (i0, i1) = self.sets[b];
        if i1 != PRIV_EMPTY {
            let evicted = Box::<[u8]>::from(self.entries[i1 as usize].key.as_bytes());
            self.overflow.insert(evicted, i1);
        }
        self.sets[b] = (idx, i0);
    }
}

/// Isolate-slot owner for cached `v8::Global<v8::Private>` handles.
///
/// Safety invariant: `v8::Global<v8::Private>` handles live exclusively inside
/// an Isolate slot (`scope.set_slot`), never in `WebidlRealmState` or
/// `IsolateFastPtrs`, so `v8::Isolate::drop` drops them before V8 heap
/// teardown. On drop, every linked `IsolateFastPtrs::priv_keys` pointer is
/// nulled out so no dangling pointer can ever be observed.
struct PrivKeyCacheOwner {
    map: Box<RefCell<PrivKeyMap>>,
    linked_fps: RefCell<Vec<Weak<crate::dom_wrapper::IsolateFastPtrs>>>,
}

impl Drop for PrivKeyCacheOwner {
    fn drop(&mut self) {
        for w in self.linked_fps.get_mut().drain(..) {
            if let Some(fp) = w.upgrade() {
                fp.priv_keys.set(std::ptr::null());
            }
        }
    }
}

#[cold]
#[inline(never)]
fn priv_key_bytes_cold<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &[u8],
    hot_slot: Option<usize>,
) -> Local<'s, v8::Private> {
    let k = istr(scope, name);
    let pk = v8::Private::for_api(scope, Some(k));
    // Only populate the Isolate slot cache when `IsolateFastPtrs` is active
    // (automatically skipped during snapshot bake where `dom_tree` is `None`
    // and `SnapshotCreator::create_blob` requires zero live `v8::Global`s).
    let link_info = crate::dom_wrapper::fast_ptrs_from_iso(scope).map(|fp| {
        let existing_ptr = fp.priv_keys.get();
        let st_ptr = fp.realm_state.get();
        let fp_weak = if !st_ptr.is_null() {
            // SAFETY: `fp.alive && fp.active` guarantees `realm_state` is live.
            Some(Rc::downgrade(&unsafe { &*st_ptr }.fast_ptrs))
        } else {
            None
        };
        (existing_ptr, fp_weak)
    });
    let Some((existing_ptr, fp_weak)) = link_info else {
        return pk;
    };
    let map_ptr: *const RefCell<PrivKeyMap> = if !existing_ptr.is_null() {
        existing_ptr
    } else {
        let Some(weak) = fp_weak else {
            return pk;
        };
        let mut weak_opt = Some(weak);
        let existing_owner_ptr: Option<*const RefCell<PrivKeyMap>> =
            scope.get_slot::<PrivKeyCacheOwner>().map(|owner| {
                if let Ok(mut fps) = owner.linked_fps.try_borrow_mut() {
                    fps.retain(|w| w.strong_count() > 0);
                    if let Some(w) = weak_opt.take() {
                        fps.push(w);
                    }
                    std::ptr::from_ref(owner.map.as_ref())
                } else {
                    std::ptr::null()
                }
            });
        let ptr = match existing_owner_ptr {
            Some(p) if !p.is_null() => p,
            Some(_) => return pk,
            None => {
                let map = Box::new(RefCell::new(PrivKeyMap::default()));
                let p = std::ptr::from_ref(map.as_ref());
                let owner = PrivKeyCacheOwner {
                    map,
                    linked_fps: RefCell::new(weak_opt.into_iter().collect()),
                };
                scope.set_slot(owner);
                p
            }
        };
        if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
            fp.priv_keys.set(ptr);
        }
        ptr
    };
    // SAFETY: `map_ptr` points to the heap-boxed `RefCell<PrivKeyMap>` owned
    // by `PrivKeyCacheOwner` in `scope`'s live Isolate slot table.
    let map_cell = unsafe { &*map_ptr };
    let need_insert = map_cell.try_borrow().is_ok_and(|m| match hot_slot {
        Some(slot) => m.hot[slot].is_none(),
        None => m.len() < PRIV_KEY_CACHE_CAP && !m.contains_key(name),
    });
    if need_insert {
        let g = v8::Global::new(scope, pk);
        if let Ok(mut m) = map_cell.try_borrow_mut() {
            match hot_slot {
                Some(slot) => {
                    if m.hot[slot].is_none() {
                        m.hot[slot] = Some(g);
                    }
                }
                None => {
                    if m.len() < PRIV_KEY_CACHE_CAP {
                        m.insert(name, g);
                    }
                }
            }
        }
    }
    pk
}

#[inline]
fn priv_key_hot_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &[u8],
    slot: usize,
) -> Local<'s, v8::Private> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.priv_keys.get();
        if !ptr.is_null() {
            // SAFETY: `ptr` is nulled by both `PrivKeyCacheOwner::drop` and
            // `IsolateFastPtrs::invalidate`, so it always points to a live
            // heap-boxed `RefCell<PrivKeyMap>` belonging to this Isolate.
            let map_cell = unsafe { &*ptr };
            if let Ok(map) = map_cell.try_borrow()
                && let Some(g) = map.hot[slot].as_ref()
            {
                return Local::new(scope, g);
            }
        }
    }
    priv_key_bytes_cold(scope, name, Some(slot))
}

#[inline]
fn priv_key_dynamic<'s>(scope: &mut v8::PinScope<'s, '_>, name: &[u8]) -> Local<'s, v8::Private> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.priv_keys.get();
        if !ptr.is_null() {
            // SAFETY: `ptr` is nulled by both `PrivKeyCacheOwner::drop` and
            // `IsolateFastPtrs::invalidate`, so it always points to a live
            // heap-boxed `RefCell<PrivKeyMap>` belonging to this Isolate.
            let map_cell = unsafe { &*ptr };
            if let Ok(map) = map_cell.try_borrow()
                && let Some(g) = map.get(name)
            {
                return Local::new(scope, g);
            }
        }
    }
    priv_key_bytes_cold(scope, name, None)
}

/// Internalized `v8::Private` key for hidden per-object slots (invisible to JS,
/// zero ephemeron WeakMap overhead, zero `alloc_patch_slot`). Cached per-Isolate
/// via `IsolateFastPtrs::priv_keys` with an O(1) direct-indexed hot-key table
/// (zero hashing) and 512-set 2-way cache fallback for cold keys.
#[inline(always)]
pub(crate) fn priv_key_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &[u8],
) -> Local<'s, v8::Private> {
    match hot_priv_key_slot(name) {
        Some(slot) => priv_key_hot_slot(scope, name, slot),
        None => priv_key_dynamic(scope, name),
    }
}

#[inline]
pub(super) fn priv_unwrapped<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if obj.is_proxy() {
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj)
    } else {
        None
    }
}

/// Read hidden `v8::Private` slot `name` on `obj` (`None` if absent or `undefined`).
#[inline]
pub(crate) fn priv_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key_bytes(scope, name);
    let v = if let Some(t) = priv_unwrapped(scope, obj) {
        t.get_private(scope, pk)
    } else {
        obj.get_private(scope, pk)
    };
    v.filter(|v| !v.is_undefined())
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Object`.
#[inline]
pub(crate) fn priv_get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Object>> {
    priv_get(scope, obj, name).and_then(as_obj)
}

/// Read hidden `v8::Private` slot `name` on an arbitrary JS value (`None` for primitives/null).
#[inline]
pub(crate) fn priv_get_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    priv_get(scope, obj, name)
}

/// Read hidden `v8::Private` slot `name` on an arbitrary JS value as a `v8::Object`.
#[inline]
pub(crate) fn priv_get_val_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> Option<Local<'s, v8::Object>> {
    priv_get_val(scope, val, name).and_then(as_obj)
}

/// Set hidden `v8::Private` slot `name` on `obj`.
#[inline]
pub(crate) fn priv_set(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: Local<'_, v8::Value>,
) {
    let pk = priv_key_bytes(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.set_private(scope, pk, val);
    } else {
        let _ = obj.set_private(scope, pk, val);
    }
    if is_intl_persona_key(name) {
        bump_intl_persona_gen();
    }
}

/// Set hidden `v8::Private` slot `name` on an arbitrary JS value (no-op for primitives/null).
#[inline]
pub(crate) fn priv_set_val(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Value>,
    name: &[u8],
    val: Local<'_, v8::Value>,
) {
    if let Ok(obj) = Local::<v8::Object>::try_from(target) {
        priv_set(scope, obj, name, val);
    }
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Array`.
#[inline]
pub(crate) fn priv_get_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Array>> {
    priv_get(scope, obj, name).and_then(as_arr)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Function`.
#[inline]
pub(crate) fn priv_get_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Function>> {
    priv_get(scope, obj, name).and_then(as_fn)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `bool` (`false` if absent).
#[inline]
pub(crate) fn priv_get_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    priv_get(scope, obj, name).is_some_and(|v| v.boolean_value(scope))
}

/// Read hidden `v8::Private` slot `name` on `obj` as an `i32`.
#[inline]
pub(crate) fn priv_get_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<i32> {
    priv_get(scope, obj, name).and_then(|v| v.int32_value(scope))
}

/// Set hidden `v8::Private` slot `name` on `obj` to a boolean.
#[inline]
pub(crate) fn priv_set_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: bool,
) {
    let bv = v8::Boolean::new(scope, val);
    priv_set(scope, obj, name, bv.into());
}

/// Set hidden `v8::Private` slot `name` on `obj` to an `i32`.
#[inline]
pub(crate) fn priv_set_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: i32,
) {
    let iv = v8::Integer::new(scope, val);
    priv_set(scope, obj, name, iv.into());
}

/// Call a function stored at hidden `v8::Private` slot `name` on `obj`.
#[inline]
pub(crate) fn priv_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = priv_get_fn(scope, obj, name)?;
    f.call(scope, obj.into(), args)
}

/// Delete hidden `v8::Private` slot `name` on `obj`.
#[inline]
pub(crate) fn priv_delete(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) {
    let pk = priv_key_bytes(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.delete_private(scope, pk);
    } else {
        let _ = obj.delete_private(scope, pk);
    }
    if is_intl_persona_key(name) {
        bump_intl_persona_gen();
    }
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Map`.
#[inline]
pub(crate) fn priv_get_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Map>> {
    priv_get(scope, obj, name).and_then(as_map)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Set`.
#[inline]
pub(crate) fn priv_get_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Set>> {
    priv_get(scope, obj, name).and_then(as_set)
}

/// Read hidden `v8::Private` slot `name` on `obj` as `f64`.
#[inline]
pub(crate) fn priv_get_f64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<f64> {
    priv_get(scope, obj, name).and_then(|v| v.number_value(scope))
}

/// Read hidden `v8::Private` slot `name` on `obj` as `u32`.
#[inline]
pub(crate) fn priv_get_u32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<u32> {
    priv_get(scope, obj, name).and_then(|v| v.uint32_value(scope))
}

/// Return (or lazily create) a `v8::Map` at hidden `v8::Private` slot `name` on `obj`.
pub(crate) fn priv_ensure_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Local<'s, v8::Map> {
    if let Some(m) = priv_get_map(scope, obj, name) {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, obj, name, m.into());
    m
}

/// Call a function stored at hidden `v8::Private` slot `name` on the current context's `global`.
#[inline]
pub(crate) fn priv_call_cur<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &[u8],
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    priv_call(scope, global, name, args)
}

/// Install a native function directly onto `global`'s hidden `v8::Private` slot `name`.
pub(crate) fn priv_install_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &[u8],
    fn_name: &str,
    len: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let f = make_native_fn(scope, cb, fn_name, len, data)?;
    priv_set(scope, global, priv_name, f.into());
    Some(f)
}

/// Install a zero-arity unnamed native function onto `global`'s hidden `v8::Private` slot `name`.
pub(crate) fn priv_install_fn0<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &[u8],
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    let _ = priv_install_fn(scope, global, priv_name, "", 0, cb, data);
}

/// Test whether `obj` carries hidden `v8::Private` slot `name`.
#[inline]
pub(crate) fn priv_has(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    let pk = priv_key_bytes(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        t.has_private(scope, pk).unwrap_or(false)
    } else {
        obj.has_private(scope, pk).unwrap_or(false)
    }
}

/// Test whether an arbitrary JS value carries hidden `v8::Private` slot `name`.
#[inline]
pub(crate) fn priv_has_val(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> bool {
    Local::<v8::Object>::try_from(val)
        .ok()
        .is_some_and(|obj| priv_has(scope, obj, name))
}

/// Internal engine property names that must live exclusively in non-scriptable
/// `v8::Private` slots rather than ordinary JS properties (prevents untrusted
/// page scripts from reading cross-origin iframe handles or tampering with
/// per-element / per-iframe CSP markers).
#[inline]
pub(crate) fn internal_priv_key(name: &str) -> Option<&'static [u8]> {
    match name {
        "_iframeDoc" => Some(b"diting#iframeDoc"),
        "_iframeWin" => Some(b"diting#iframeWin"),
        "_iframeEl" => Some(b"diting#iframeEl"),
        "_iframeWinProxy" => Some(b"diting#iframeWinProxy"),
        "_iframeLoadUrl" => Some(b"diting#iframeLoadUrl"),
        "_iframeLoadSeq" => Some(b"diting#iframeLoadSeq"),
        "_isAuxPopup" => Some(b"diting#isAuxPopup"),
        "_parentWin" => Some(b"diting#parentWin"),
        "_blobCreatorPart" => Some(b"diting#blobCreatorPart"),
        "_iframeBlocked" => Some(b"diting#iframeBlocked"),
        "__diting_iframeCsp" => Some(b"diting#iframeCsp"),
        "__diting_sw_only" => Some(b"diting#fetchSwOnly"),
        "_ditingRestoredIframeCsp" => Some(b"diting#restoredIframeCsp"),
        "_ditingObjCspRedirectChecked" => Some(b"diting#objCspRedirectChecked"),
        "_ditingObjCspBlocked" => Some(b"diting#objCspBlocked"),
        "__diting_activeRequiredCsp" => Some(b"diting#activeRequiredCsp"),
        "__diting_iframeDoc" => Some(b"diting#ctorIframeDoc"),
        "__diting_iframeWin" => Some(b"diting#ctorIframeWin"),
        "_ditingCspBlockedStyle" => Some(b"diting#cspBlockedStyle"),
        "_ditingNonParserScript" => Some(b"diting#nonParserScript"),
        "_ditingStyleAttrChecked" => Some(b"diting#styleAttrChecked"),
        "_ditingObjCspChecked" => Some(b"diting#objCspChecked"),
        "_ditingRtBooted" => Some(b"diting#rtBooted"),
        "_ditingClonedCssom" => Some(b"diting#clonedCssom"),
        "_ditingStyleCspChecked" => Some(b"diting#styleCspChecked"),
        "_ditingMarkupHandlerChecked" => Some(b"diting#markupHandlerChecked"),
        "_ditingLinkCspChecked" => Some(b"diting#linkCspChecked"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Unified frozen hidden CDP bridge namespace (`globalThis.__diting_cdp`)
// ---------------------------------------------------------------------------

const PRIV_CDP_NS: &[u8] = b"diting#g:cdpNs";

super::webidl_cb!(pub(crate) fn cb_cdp_ns_get(scope, global, _, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set_undefined();
        return;
    }
    if let Some(ns) = priv_get(scope, global, PRIV_CDP_NS) {
        rv.set(ns);
    } else {
        rv.set_undefined();
    }
});

super::webidl_cb!(pub(crate) fn cb_cdp_priv_gate(scope, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        if let Some(msg) = v8::String::new(scope, "Illegal invocation") {
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
        }
        return;
    }
    let Some(inner) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
        rv.set_undefined();
        return;
    };
    let n = args.length().min(16);
    let mut fwd: Vec<Local<v8::Value>> = Vec::with_capacity(n as usize);
    for i in 0..n {
        fwd.push(args.get(i));
    }
    if let Some(res) = inner.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
});

super::webidl_cb!(pub(crate) fn cb_cdp_backend_id_for_node(scope, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        if let Some(msg) = v8::String::new(scope, "Illegal invocation") {
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
        }
        return;
    }
    let Some(obj) = as_obj(args.get(0)) else {
        rv.set_int32(0);
        return;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, obj).filter(|&n| n >= 0) else {
        rv.set_int32(0);
        return;
    };
    let min_next = args.get(1).int32_value(scope).unwrap_or(1).max(1);
    let bid = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        h.0.ensure_backend_id(diting_dom::NodeId::new(nid as u32), min_next)
    })
    .flatten()
    .unwrap_or(0);
    rv.set_int32(bid);
});

super::webidl_cb!(pub(crate) fn cb_cdp_wrap_node_by_backend_id(scope, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        if let Some(msg) = v8::String::new(scope, "Illegal invocation") {
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
        }
        return;
    }
    let Some(bid) = args.get(0).int32_value(scope).filter(|&n| n > 0) else {
        rv.set_null();
        return;
    };
    let Some(nid) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        h.0.node_by_backend_id(bid).map(|id| id.raw() as i32)
    })
    .flatten() else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let val = crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid);
    rv.set(val);
});

super::webidl_cb!(pub(crate) fn cb_cdp_reset_backend_ids(scope, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        if let Some(msg) = v8::String::new(scope, "Illegal invocation") {
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
        }
        return;
    }
    let min_next = args.get(0).int32_value(scope).unwrap_or(1).max(1);
    let _ = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        h.0.reset_backend_ids(min_next);
    });
    rv.set_undefined();
});

super::webidl_cb!(pub(crate) fn cb_cdp_wrap_node_by_id(scope, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        if let Some(msg) = v8::String::new(scope, "Illegal invocation") {
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
        }
        return;
    }
    let Some(nid) = args.get(0).int32_value(scope).filter(|&n| n >= 0) else {
        rv.set_null();
        return;
    };
    let exists = crate::dom_direct::with_dom_tree_ref(scope, |h| h.wrap_meta(nid).node_type != 0)
        .unwrap_or(false);
    if !exists {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    let val = crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid);
    rv.set(val);
});

super::webidl_cb!(pub(crate) fn cb_cdp_iframe_handles(scope, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        if let Some(msg) = v8::String::new(scope, "Illegal invocation") {
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
        }
        return;
    }
    let Some(obj) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    let nl: Local<v8::Value> = v8::null(scope).into();
    let out = v8::Object::new(scope);
    if let Some(owner_el) = priv_get_obj(scope, obj, b"diting#iframeEl") {
        let win = priv_get(scope, owner_el, b"diting#iframeWin")
            .filter(|v| !v.is_null_or_undefined());
        if let Some(dk) = v8::String::new(scope, "doc") {
            let _ = out.set(scope, dk.into(), obj.into());
        }
        if let Some(wk) = v8::String::new(scope, "win") {
            let _ = out.set(scope, wk.into(), win.unwrap_or(nl));
        }
        if let Some(ek) = v8::String::new(scope, "el") {
            let _ = out.set(scope, ek.into(), owner_el.into());
        }
        rv.set(out.into());
        return;
    }
    let mut doc = priv_get(scope, obj, b"diting#iframeDoc").filter(|v| !v.is_null_or_undefined());
    let mut win = priv_get(scope, obj, b"diting#iframeWin").filter(|v| !v.is_null_or_undefined());
    let lazy = args.get(1).boolean_value(scope);
    if lazy && (doc.is_none() || win.is_none()) {
        v8::tc_scope!(let tc, scope);
        if let Some(k) = v8::String::new(tc, "contentDocument") {
            let _ = obj.get(tc, k.into());
        }
        if tc.has_caught() && !tc.has_terminated() {
            tc.reset();
        }
        if let Some(k) = v8::String::new(tc, "contentWindow") {
            let _ = obj.get(tc, k.into());
        }
        if tc.has_caught() && !tc.has_terminated() {
            tc.reset();
        }
        doc = priv_get(tc, obj, b"diting#iframeDoc").filter(|v| !v.is_null_or_undefined());
        win = priv_get(tc, obj, b"diting#iframeWin").filter(|v| !v.is_null_or_undefined());
    }
    if let Some(dk) = v8::String::new(scope, "doc") {
        let _ = out.set(scope, dk.into(), doc.unwrap_or(nl));
    }
    if let Some(wk) = v8::String::new(scope, "win") {
        let _ = out.set(scope, wk.into(), win.unwrap_or(nl));
    }
    if let Some(ek) = v8::String::new(scope, "el") {
        let _ = out.set(scope, ek.into(), nl);
    }
    rv.set(out.into());
});

super::webidl_cb!(pub(crate) fn cb_cdp_priv_get(scope, global, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set_undefined();
        return;
    }
    let key = args.data().to_rust_string_lossy(scope);
    if let Some(v) = priv_get(scope, global, key.as_bytes()) {
        rv.set(v);
    } else {
        rv.set_undefined();
    }
});

super::webidl_cb!(pub(crate) fn cb_cdp_priv_set(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        return;
    }
    let key = args.data().to_rust_string_lossy(scope);
    let val = args.get(0);
    if key == "diting#g:beforeEventListener" {
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.has_before_event_listener.set(val.is_function());
        });
    }
    priv_set(scope, global, key.as_bytes(), val);
});

super::webidl_cb!(pub(crate) fn cb_cdp_cargs_is_on(scope, global, _args, mut rv) {
    let on = priv_get(scope, global, b"diting#g:cdpCargs")
        .is_some_and(|v| v.boolean_value(scope));
    rv.set_bool(on);
});

super::webidl_cb!(pub(crate) fn cb_cdp_cargs_set(scope, global, args) {
    let v = v8::Boolean::new(scope, args.get(0).boolean_value(scope));
    priv_set(scope, global, b"diting#g:cdpCargs", v.into());
});

super::webidl_cb!(pub(crate) fn cb_cdp_mint_cargs_control(scope, _args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set_undefined();
        return;
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let ctrl = v8::Object::with_prototype_and_properties(scope, nl, &[], &[]);
    if let (Some(is_on), Some(set_fn)) = (
        make_native_fn(scope, cb_cdp_cargs_is_on, "isOn", 0, None),
        make_native_fn(scope, cb_cdp_cargs_set, "set", 1, None),
    ) {
        if let Some(k1) = v8::String::new(scope, "isOn") {
            let _ = ctrl.set(scope, k1.into(), is_on.into());
        }
        if let Some(k2) = v8::String::new(scope, "set") {
            let _ = ctrl.set(scope, k2.into(), set_fn.into());
        }
    }
    rv.set(ctrl.into());
});

super::webidl_cb!(pub(crate) fn cb_cdp_objects_table(scope, global, _args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set_undefined();
        return;
    }
    if let Some(existing) = priv_get_obj(scope, global, b"diting#g:objects") {
        rv.set(existing.into());
        return;
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let table = v8::Object::with_prototype_and_properties(scope, nl, &[], &[]);
    priv_set(scope, global, b"diting#g:objects", table.into());
    rv.set(table.into());
});

super::webidl_cb!(pub(crate) fn cb_cdp_priv_set_once(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        return;
    }
    let val = args.get(0);
    if !val.is_function() {
        return;
    }
    let key = args.data().to_rust_string_lossy(scope);
    if priv_get(scope, global, key.as_bytes()).is_some_and(|v| v.is_function()) {
        return;
    }
    priv_set(scope, global, key.as_bytes(), val);
});

/// Return (or lazily create) the realm's internal CDP bridge object stored in
/// `v8::Private` `diting#g:cdpNs`. Frozen and exposed once at snapshot
/// finalization as `globalThis.__diting_cdp`.
pub(crate) fn ensure_cdp_ns<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(ns) = priv_get_obj(scope, global, PRIV_CDP_NS) {
        return ns;
    }
    let nl = v8::null(scope);
    let ns = v8::Object::with_prototype_and_properties(scope, nl.into(), &[], &[]);
    priv_set(scope, global, PRIV_CDP_NS, ns.into());
    ns
}

/// Register a data property (typically a native helper function) on the
/// unified `globalThis.__diting_cdp` bridge namespace. Function values are
/// wrapped behind `cb_cdp_priv_gate` so untrusted page JS cannot invoke them
/// even if a reference leaks across turns.
pub(crate) fn cdp_ns_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
    val: Local<'_, v8::Value>,
) {
    let ns = ensure_cdp_ns(scope, global);
    let stored: Local<v8::Value> = if let Some(inner_fn) = as_fn(val) {
        let len = v8::String::new(scope, "length")
            .and_then(|lk| inner_fn.get(scope, lk.into()))
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let val_l = Local::new(scope, val);
        // Store the wrapped JS function in this realm's per-context patch
        // slot array (passing only its Smi index as `data`) so multi-context
        // V8 snapshots never pin `inner_fn` to default snapshot Context 0.
        let slot = alloc_patch_slot(scope, global, val_l);
        make_native_fn(scope, cb_cdp_priv_gate, prop, len, Some(slot))
            .map(Into::into)
            .unwrap_or(val_l)
    } else {
        val
    };
    if let Some(k) = v8::String::new(scope, prop) {
        let _ = ns.define_own_property(scope, k.into(), stored, v8::PropertyAttribute::NONE);
    }
}

/// Register a custom getter/setter accessor property on `globalThis.__diting_cdp`.
pub(crate) fn cdp_ns_set_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
    get: Local<'_, v8::Function>,
    set: Local<'_, v8::Function>,
) {
    let ns = ensure_cdp_ns(scope, global);
    if let Some(k) = v8::String::new(scope, prop) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(get.into(), set.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = ns.define_property(scope, k.into(), &desc);
    }
}

/// Register a mutable accessor on `globalThis.__diting_cdp.<prop>` backed by
/// hidden `v8::Private` slot `priv_key` on `global`. Because ECMAScript
/// `Object.freeze` preserves accessor setters while locking configurability,
/// CDP JS can read/write `globalThis.__diting_cdp.<prop>` even after freeze.
pub(crate) fn cdp_ns_set_priv_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
    priv_key: &[u8],
) {
    let pk_str: Local<v8::Value> = istr(scope, priv_key).into();
    let Some(gf) = make_native_fn(scope, cb_cdp_priv_get, "", 0, Some(pk_str)) else {
        return;
    };
    let Some(sf) = make_native_fn(scope, cb_cdp_priv_set, "", 1, Some(pk_str)) else {
        return;
    };
    cdp_ns_set_accessor(scope, global, prop, gf, sf);
}

/// Register a write-once function accessor on `globalThis.__diting_cdp.<prop>`
/// backed by hidden `v8::Private` slot `priv_key` on `global`. Once installed
/// by CDP, untrusted page scripts cannot overwrite or tamper with the helper.
pub(crate) fn cdp_ns_set_write_once_priv_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
    priv_key: &[u8],
) {
    let pk_str: Local<v8::Value> = istr(scope, priv_key).into();
    let Some(gf) = make_native_fn(scope, cb_cdp_priv_get, "", 0, Some(pk_str)) else {
        return;
    };
    let Some(sf) = make_native_fn(scope, cb_cdp_priv_set_once, "", 1, Some(pk_str)) else {
        return;
    };
    cdp_ns_set_accessor(scope, global, prop, gf, sf);
}

/// Populate late/native CDP bridge entries, freeze the bridge object, and
/// install it on `globalThis.__diting_cdp` as a non-enumerable, read-only,
/// non-configurable own property.
pub(crate) fn finalize_cdp_ns(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(gl) = priv_get(scope, global, b"diting#g:getEventListeners") {
        cdp_ns_set(scope, global, "getEventListeners", gl);
    }
    cdp_ns_set_priv_accessor(scope, global, "hitTarget", b"diting#g:hitTarget");
    cdp_ns_set_priv_accessor(scope, global, "dom", b"diting#g:cdpDom");
    cdp_ns_set_priv_accessor(scope, global, "fcIntercept", b"diting#g:fcIntercept");
    cdp_ns_set_priv_accessor(scope, global, "fcQueue", b"diting#g:fcQueue");
    cdp_ns_set_priv_accessor(
        scope,
        global,
        "onStorageMutation",
        b"diting#g:onStorageMutation",
    );
    cdp_ns_set_priv_accessor(
        scope,
        global,
        "onBroadcastOpen",
        b"diting#g:onBroadcastOpen",
    );
    cdp_ns_set_priv_accessor(
        scope,
        global,
        "onBroadcastPost",
        b"diting#g:onBroadcastPost",
    );
    cdp_ns_set_priv_accessor(
        scope,
        global,
        "onBroadcastClose",
        b"diting#g:onBroadcastClose",
    );
    cdp_ns_set_priv_accessor(
        scope,
        global,
        "beforeEventListener",
        b"diting#g:beforeEventListener",
    );
    cdp_ns_set_priv_accessor(scope, global, "cdpCargs", b"diting#g:cdpCargs");
    cdp_ns_set_priv_accessor(scope, global, "wdReg", b"diting#g:wdReg");
    cdp_ns_set_priv_accessor(scope, global, "paTable", b"diting#g:paTable");
    cdp_ns_set_priv_accessor(scope, global, "isoBuiltins", b"diting#g:cdpIsoBuiltins");
    cdp_ns_set_priv_accessor(scope, global, "isoCleanWin", b"diting#g:cdpIsoCleanWin");
    cdp_ns_set_priv_accessor(
        scope,
        global,
        "isoCleanProtos",
        b"diting#g:cdpIsoCleanProtos",
    );
    cdp_ns_set_priv_accessor(
        scope,
        global,
        "isoCleanProtoGet",
        b"diting#g:cdpIsoCleanProtoGet",
    );
    cdp_ns_set_priv_accessor(scope, global, "hasOwn", b"diting#g:cdpHasOwn");
    cdp_ns_set_priv_accessor(scope, global, "fnCall", b"diting#g:cdpFnCall");
    cdp_ns_set_priv_accessor(scope, global, "getIsoProto", b"diting#g:cdpGetIsoProto");
    cdp_ns_set_write_once_priv_accessor(scope, global, "domInit", b"diting#g:cdpDomInit");
    for (name, len, cb) in [
        (
            "evalInFrame",
            2,
            crate::webidl::iframe::iframe_context::cb_cdp_eval_in_frame
                as crate::webidl::finalize::finalize_window::RawCb,
        ),
        (
            "callInFrame",
            4,
            crate::webidl::iframe::iframe_context::cb_cdp_call_in_frame,
        ),
        (
            "evalIsolatedWorld",
            4,
            crate::webidl::iframe::iframe_context::cb_cdp_eval_isolated_world,
        ),
        (
            "callIsolatedWorld",
            6,
            crate::webidl::iframe::iframe_context::cb_cdp_call_isolated_world,
        ),
        (
            "disposeIsolatedWorld",
            1,
            crate::webidl::iframe::iframe_context::cb_cdp_dispose_isolated_world,
        ),
        (
            "wrapForIsoWorld",
            2,
            crate::webidl::core::world_membrane::cb_cdp_wrap_for_iso_world,
        ),
        ("iframeHandles", 1, cb_cdp_iframe_handles),
        ("wrapNodeById", 1, cb_cdp_wrap_node_by_id),
        ("backendIdForNode", 2, cb_cdp_backend_id_for_node),
        ("wrapNodeByBackendId", 1, cb_cdp_wrap_node_by_backend_id),
        ("resetBackendIds", 1, cb_cdp_reset_backend_ids),
        ("objectsTable", 0, cb_cdp_objects_table),
        ("mintCargsControl", 0, cb_cdp_mint_cargs_control),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            cdp_ns_set(scope, global, name, f.into());
        }
    }

    let ns = ensure_cdp_ns(scope, global);
    let _ = ns.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
    if let (Some(k), Some(gf)) = (
        v8::String::new(scope, "__diting_cdp"),
        make_native_fn(scope, cb_cdp_ns_get, "get __diting_cdp", 0, None),
    ) {
        let mut desc =
            v8::PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
        desc.set_enumerable(false);
        desc.set_configurable(false);
        let _ = global.define_property(scope, k.into(), &desc);
    }
    crate::webidl::core::value_families::push_hide_list(scope, global, "__diting_cdp");
    snapshot_input_natives(scope, global);
}

/// Snapshot pristine event constructors, `EventTarget.prototype.dispatchEvent`,
/// and native `<input>`/`<textarea>` `value` setters into a hidden `v8::Private`
/// table before any author script runs so native input synthesis is immune to
/// author constructor poisoning (Wave L3, replaces `TEXT_INPUT_NATIVES_JS`).
pub(crate) fn snapshot_input_natives(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let nat = v8::Object::new(tc);
    for name in [
        "UIEvent",
        "InputEvent",
        "KeyboardEvent",
        "Event",
        "PointerEvent",
        "MouseEvent",
        "WheelEvent",
        "FocusEvent",
        "Touch",
        "TouchEvent",
        "DragEvent",
        "DataTransfer",
        "File",
    ] {
        if let Some(v) = super::get_prop(tc, global, name)
            && !v.is_undefined()
        {
            super::set_prop(tc, nat, name, v);
        }
    }
    let te_proto = super::prop_obj(tc, global, "TextEvent")
        .and_then(|c| super::get_prop(tc, c, "prototype"))
        .filter(|v| v.is_object())
        .or_else(|| {
            let doc = super::prop_obj(tc, global, "document")?;
            let arg = super::v8_str(tc, "TextEvent");
            let ev = super::call_method(tc, doc, "createEvent", &[arg.into()]).and_then(as_obj)?;
            ev.get_prototype(tc).filter(|v| v.is_object())
        });
    if let Some(p) = te_proto {
        super::set_prop(tc, nat, "TextEventProto", p);
    }
    if let Some(de) = super::prop_obj(tc, global, "EventTarget")
        .and_then(|c| super::prop_obj(tc, c, "prototype"))
        .and_then(|p| super::get_prop(tc, p, "dispatchEvent"))
        .filter(|v| v.is_function())
    {
        super::set_prop(tc, nat, "dispatchEvent", de);
    }
    if let Some(obj_ctor) = super::prop_obj(tc, global, "Object") {
        let vk = super::v8_str(tc, "value");
        for (iface, slot) in [
            ("HTMLInputElement", "inputValSet"),
            ("HTMLTextAreaElement", "textareaValSet"),
        ] {
            if let Some(proto) =
                super::prop_obj(tc, global, iface).and_then(|c| super::prop_obj(tc, c, "prototype"))
                && let Some(setter) = super::call_method(
                    tc,
                    obj_ctor,
                    "getOwnPropertyDescriptor",
                    &[proto.into(), vk.into()],
                )
                .and_then(as_obj)
                .and_then(|d| super::get_prop(tc, d, "set"))
                .filter(|v| v.is_function())
            {
                super::set_prop(tc, nat, slot, setter);
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    priv_set(tc, global, b"diting#g:inputNatives", nat.into());
}

#[cfg(test)]
pub(crate) static TEST_INTL_GEN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::vm::Vm;

    #[test]
    fn hot_priv_key_slots_unique_and_cold_keys_none() {
        let hot_keys: [&[u8]; HOT_PRIV_KEY_COUNT] = [
            b"diting#g:patchSlots",
            b"diting#s:native_sr_slot",
            b"diting#g:ops",
            b"diting#owner_doc",
            b"diting#g:markNative",
            b"diting#g:focused",
            b"diting#g:tiFocused",
            b"diting#g:clickTarget",
            b"diting#g:inMoveBefore",
            b"diting#g:activeNodeIters",
            b"diting#g:openCloseables",
            b"diting#g:modalDialogs",
            b"diting#d:fullscreenEl",
            b"diting#g:hasForeignDoc",
            b"diting#g:touchEnabled",
            b"diting#g:tz",
            b"diting#g:lang",
            b"diting#g:locale",
            b"diting#iframeEl",
            b"diting#iframeWin",
            b"diting#iframeDoc",
            b"diting#iframeCsp",
            b"diting#tt_cached_head",
            b"diting#tt_script_tainted",
            b"diting#tt_script_text",
            b"diting#g:nextSpvTarget",
            b"diting#evx",
            b"diting#ev-dp",
            b"diting#ev-itdesc",
            b"diting#ev-ctx-itget",
            b"diting#et-order",
            b"diting#incumbent",
            b"diting#frameOn",
            b"diting#dom-exception",
            b"diting#s:ptr_caps",
            b"diting:from_el_click",
            b"diting:ev_dispatch_stack",
            b"diting#c2d_id",
            b"diting#c2d_st",
            b"diting#c2d_font",
            b"diting#c2d_attr",
            b"diting#c2d_style",
            b"diting#img_state",
            b"diting#ib_rgba",
            b"diting#static-nl-len",
            b"diting#static-nl-items",
            b"diting#g:mkNodeList",
            b"diting#s:raf_ctx",
            b"diting#trans_last",
            b"diting#children",
            b"diting#cs_ctx",
            b"diting#cs_shared_handler",
            b"diting#cs_default_proto",
            b"diting#g:cssNames",
            b"diting#g:staticNlAllocFn",
            b"diting#g:dtlAllocFn",
            b"diting#coll_store",
            b"diting#s:coll_ctx",
            b"diting#g:domExcAlloc",
            b"diting#g:mkCollection",
            b"diting#nl-owner",
            b"diting#ctrl-labels",
            b"diting#anim_last_ins",
            b"diting:ains",
        ];
        let mut seen = [false; HOT_PRIV_KEY_COUNT];
        for (expected, &k) in hot_keys.iter().enumerate() {
            let slot = hot_priv_key_slot(k).expect("expected hot slot");
            assert_eq!(slot, expected);
            assert!(!seen[slot]);
            seen[slot] = true;
        }
        assert_eq!(hot_priv_key_slot(b"diting#g:someColdCustomKey"), None);
    }

    #[test]
    fn hot_priv_key_cache_and_intl_persona_gen_invalidation() {
        let _guard = TEST_INTL_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        crate::set_dom_tree(&mut vm, Some(diting_dom::DomTree::new()));
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let global = scope.get_current_context().global(scope);
            // Hot key round-trip hits direct-indexed cache on second lookup.
            let v1 = v8::Integer::new(scope, 42);
            let g0 = intl_persona_gen();
            priv_set(scope, global, b"diting#g:focused", v1.into());
            assert_eq!(intl_persona_gen(), g0, "non-persona key must not bump gen");
            assert_eq!(priv_get_i32(scope, global, b"diting#g:focused"), Some(42));
            // Verify hot key did NOT consume an entry in the cold `entries` table.
            let fp = crate::dom_wrapper::fast_ptrs_from_iso(scope).expect("fast ptrs active");
            let map_ptr = fp.priv_keys.get();
            assert!(!map_ptr.is_null());
            let map_cell = unsafe { &*map_ptr };
            {
                let m = map_cell.borrow();
                assert!(m.hot[hot_priv_key_slot(b"diting#g:focused").unwrap()].is_some());
                assert_eq!(m.len(), 0);
            }
            // Cold key still works and populates `entries`.
            let v2 = v8::Integer::new(scope, 99);
            priv_set(scope, global, b"diting#g:cold_test_key", v2.into());
            assert_eq!(
                priv_get_i32(scope, global, b"diting#g:cold_test_key"),
                Some(99)
            );
            {
                let m = map_cell.borrow();
                assert_eq!(m.len(), 1);
            }
            // Persona keys bump `INTL_PERSONA_GEN` on both set and delete.
            for key in [
                &b"diting#g:tz"[..],
                &b"diting#g:lang"[..],
                &b"diting#g:locale"[..],
            ] {
                let before = intl_persona_gen();
                let sv = v8::String::new(scope, "UTC").unwrap();
                priv_set(scope, global, key, sv.into());
                let after_set = intl_persona_gen();
                assert!(after_set > before, "priv_set must bump gen for {key:?}");
                priv_delete(scope, global, key);
                let after_del = intl_persona_gen();
                assert!(
                    after_del > after_set,
                    "priv_delete must bump gen for {key:?}"
                );
            }
        });
    }
}
