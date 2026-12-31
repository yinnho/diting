//! Hidden `v8::Private` per-object & per-global slot helpers (invisible to JS,
//! V8 152 snapshot-serializable, zero ephemeron `WeakMap` overhead, zero
//! `globalThis.__diting_*` property pollution).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use v8::{self, Local};

use super::{as_arr, as_fn, as_map, as_obj, as_set, istr};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, make_native_fn, read_patch_slot,
};

/// Global monotonic generation counter bumped whenever any realm writes or
/// deletes `diting#g:tz`, `diting#g:lang`, or `diting#g:locale` (or tears down
/// a cached Intl/Date realm/isolate). Lets `intl_date::cb_proxy_trap` validate
/// its per-thread persona cache with a single atomic load on the hot path.
static INTL_PERSONA_GEN: AtomicU64 = AtomicU64::new(1);

#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn intl_persona_gen() -> u64 {
    INTL_PERSONA_GEN.load(Ordering::Acquire)
}

#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn bump_intl_persona_gen() {
    INTL_PERSONA_GEN.fetch_add(1, Ordering::AcqRel);
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn is_intl_persona_key(name: &[u8]) -> bool {
    matches!(name, b"diting#g:tz" | b"diting#g:lang" | b"diting#g:locale")
}

#[path = "v8_util/hot_keys.rs"]
mod hot_keys;
pub(crate) use hot_keys::{
    FxByteHasher, HOT_ISTR_COUNT, HOT_PRIV_KEY_COUNT, hot_istr_slot, hot_priv_key_slot,
    priv_key_hash,
};

const PRIV_KEY_CACHE_CAP: usize = 2048;
const PRIV_CACHE_SETS: usize = 512;
const PRIV_INLINE_CAP: usize = 32;
const PRIV_EMPTY: u16 = u16::MAX;

enum PrivKeyBytes {
    Inline([u8; PRIV_INLINE_CAP], u8),
    Heap(Box<[u8]>),
}

impl PrivKeyBytes {
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn from_slice(s: &[u8]) -> Self {
        if s.len() <= PRIV_INLINE_CAP {
            let mut buf = [0u8; PRIV_INLINE_CAP];
            buf[..s.len()].copy_from_slice(s);
            Self::Inline(buf, s.len() as u8)
        } else {
            Self::Heap(Box::<[u8]>::from(s))
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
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

/// Direct-indexed L1-hot slot arrays for the 96 hottest private keys and 96
/// hottest internalized ASCII strings (zero hashing) + 512-set × 2-way direct
/// cache (2 KB) with inline ≤32-byte keys + lazy overflow `HashMap`.
pub(crate) struct PrivKeyMap {
    hot: [Option<v8::Global<v8::Private>>; HOT_PRIV_KEY_COUNT],
    hot_istr: [Option<v8::Global<v8::String>>; HOT_ISTR_COUNT],
    sets: [(u16, u16); PRIV_CACHE_SETS],
    entries: Vec<PrivKeyEntry>,
    overflow: HashMap<Box<[u8]>, u16, BuildHasherDefault<FxByteHasher>>,
}

impl Default for PrivKeyMap {
    fn default() -> Self {
        Self {
            hot: [const { None }; HOT_PRIV_KEY_COUNT],
            hot_istr: [const { None }; HOT_ISTR_COUNT],
            sets: [(PRIV_EMPTY, PRIV_EMPTY); PRIV_CACHE_SETS],
            entries: Vec::new(),
            overflow: HashMap::default(),
        }
    }
}

impl PrivKeyMap {
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn contains_key(&self, name: &[u8]) -> bool {
        self.get(name).is_some()
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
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

#[cold]
#[inline(never)]
fn istr_hot_slot_cold<'s>(
    scope: &v8::PinScope<'s, '_>,
    bytes: &[u8],
    slot: usize,
) -> Local<'s, v8::String> {
    let s = v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap();
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.priv_keys.get();
        if !ptr.is_null() {
            // SAFETY: `ptr` is owned by `PrivKeyCacheOwner` on this live Isolate.
            let map_cell = unsafe { &*ptr };
            let need = map_cell
                .try_borrow()
                .is_ok_and(|m| m.hot_istr[slot].is_none());
            if need {
                let g = v8::Global::new(scope, s);
                if let Ok(mut m) = map_cell.try_borrow_mut()
                    && m.hot_istr[slot].is_none()
                {
                    m.hot_istr[slot] = Some(g);
                }
            }
        }
    }
    s
}

#[inline]
pub(crate) fn istr_hot_slot<'s>(
    scope: &v8::PinScope<'s, '_>,
    bytes: &[u8],
    slot: usize,
) -> Local<'s, v8::String> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.priv_keys.get();
        if !ptr.is_null() {
            // SAFETY: `ptr` is nulled by `PrivKeyCacheOwner::drop` and
            // `IsolateFastPtrs::invalidate`.
            let map_cell = unsafe { &*ptr };
            if let Ok(map) = map_cell.try_borrow()
                && let Some(g) = map.hot_istr[slot].as_ref()
            {
                return Local::new(scope, g);
            }
        }
    }
    istr_hot_slot_cold(scope, bytes, slot)
}

#[cfg_attr(not(debug_assertions), inline(always))]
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

#[inline(never)]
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
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_key_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &[u8],
) -> Local<'s, v8::Private> {
    match hot_priv_key_slot(name) {
        Some(slot) => priv_key_hot_slot(scope, name, slot),
        None => priv_key_dynamic(scope, name),
    }
}

#[cold]
#[inline(never)]
fn priv_unwrap_proxy_cold<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj)
}

#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn priv_unwrapped<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if obj.is_proxy() {
        priv_unwrap_proxy_cold(scope, obj)
    } else {
        None
    }
}

#[inline]
fn priv_get_with_pk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    pk: Local<'_, v8::Private>,
) -> Option<Local<'s, v8::Value>> {
    let v = if obj.is_proxy() {
        if let Some(t) = priv_unwrap_proxy_cold(scope, obj) {
            t.get_private(scope, pk)
        } else {
            obj.get_private(scope, pk)
        }
    } else {
        obj.get_private(scope, pk)
    };
    v.filter(|v| !v.is_undefined())
}

fn priv_get_hot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    slot: usize,
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key_hot_slot(scope, name, slot);
    priv_get_with_pk(scope, obj, pk)
}

fn priv_get_cold_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key_dynamic(scope, name);
    priv_get_with_pk(scope, obj, pk)
}

/// Read hidden `v8::Private` slot `name` on `obj` (`None` if absent or `undefined`).
/// `#[cfg_attr(not(debug_assertions), inline(always))]` lets `hot_priv_key_slot(name)` constant-fold at call sites
/// so literal keys pass a constant slot index directly to `priv_get_hot`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    match hot_priv_key_slot(name) {
        Some(slot) => priv_get_hot(scope, obj, name, slot),
        None => priv_get_cold_key(scope, obj, name),
    }
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Object`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Object>> {
    priv_get(scope, obj, name).and_then(as_obj)
}

/// Read hidden `v8::Private` slot `name` on an arbitrary JS value (`None` for primitives/null).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_get_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    priv_get(scope, obj, name)
}

/// Read hidden `v8::Private` slot `name` on an arbitrary JS value as a `v8::Object`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_get_val_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> Option<Local<'s, v8::Object>> {
    priv_get_val(scope, val, name).and_then(as_obj)
}

fn priv_set_hot(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    slot: usize,
    val: Local<'_, v8::Value>,
) {
    let pk = priv_key_hot_slot(scope, name, slot);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.set_private(scope, pk, val);
    } else {
        let _ = obj.set_private(scope, pk, val);
    }
}

fn priv_set_cold_key(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: Local<'_, v8::Value>,
) {
    let pk = priv_key_dynamic(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.set_private(scope, pk, val);
    } else {
        let _ = obj.set_private(scope, pk, val);
    }
}

/// Set hidden `v8::Private` slot `name` on `obj`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_set(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: Local<'_, v8::Value>,
) {
    match hot_priv_key_slot(name) {
        Some(slot) => priv_set_hot(scope, obj, name, slot, val),
        None => priv_set_cold_key(scope, obj, name, val),
    }
    if is_intl_persona_key(name) {
        bump_intl_persona_gen();
    }
}

/// Set hidden `v8::Private` slot `name` on an arbitrary JS value (no-op for primitives/null).
#[cfg_attr(not(debug_assertions), inline(always))]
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
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_get_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Array>> {
    priv_get(scope, obj, name).and_then(as_arr)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Function`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_get_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Function>> {
    priv_get(scope, obj, name).and_then(as_fn)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `bool` (`false` if absent).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_get_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    priv_get(scope, obj, name).is_some_and(|v| v.boolean_value(scope))
}

/// Read hidden `v8::Private` slot `name` on `obj` as an `i32`.
#[cfg_attr(not(debug_assertions), inline(always))]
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

fn priv_delete_hot(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    slot: usize,
) {
    let pk = priv_key_hot_slot(scope, name, slot);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.delete_private(scope, pk);
    } else {
        let _ = obj.delete_private(scope, pk);
    }
}

fn priv_delete_cold_key(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, name: &[u8]) {
    let pk = priv_key_dynamic(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.delete_private(scope, pk);
    } else {
        let _ = obj.delete_private(scope, pk);
    }
}

/// Delete hidden `v8::Private` slot `name` on `obj`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_delete(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) {
    match hot_priv_key_slot(name) {
        Some(slot) => priv_delete_hot(scope, obj, name, slot),
        None => priv_delete_cold_key(scope, obj, name),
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

fn priv_has_hot(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    slot: usize,
) -> bool {
    let pk = priv_key_hot_slot(scope, name, slot);
    if let Some(t) = priv_unwrapped(scope, obj) {
        t.has_private(scope, pk).unwrap_or(false)
    } else {
        obj.has_private(scope, pk).unwrap_or(false)
    }
}

fn priv_has_cold_key(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    let pk = priv_key_dynamic(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        t.has_private(scope, pk).unwrap_or(false)
    } else {
        obj.has_private(scope, pk).unwrap_or(false)
    }
}

/// Test whether `obj` carries hidden `v8::Private` slot `name`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_has(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    match hot_priv_key_slot(name) {
        Some(slot) => priv_has_hot(scope, obj, name, slot),
        None => priv_has_cold_key(scope, obj, name),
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
    if !name.starts_with('_') {
        return None;
    }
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
            b"diting#g:incumbentWindow",
            b"diting#g:beforeEventListener",
            b"diting#g:domNative",
            b"diting#g:ceDefsMap",
            b"diting#g:inflightIframes",
            b"diting#iframeUrl",
            b"diting#g:cdataNids",
            b"diting#g:io_ctx",
            b"diting#g:writePendingHtml",
            b"diting#g:slotChangeArmed",
            b"diting#g:pendingSlotChange",
            b"diting#classList",
            b"diting#ev-ctor",
            b"diting#ev-proto",
            b"diting#g:frameEvent",
            b"diting#g:inputNatives",
            b"diting#g:dom_deferred",
            b"diting#rawLiveVal",
            b"diting#xoLen",
            b"diting#g:hide_list",
            b"diting#g:renderBlockers",
            b"diting#g:rectAlloc",
            b"diting#g:cssDeclAllocFn",
            b"diting#g:cssPageDeclAllocFn",
            b"diting#lift_slot",
            b"diting#s:htctx",
            b"diting#svg_bag",
            b"diting#s:attr_ctx",
            b"diting#nativeFn",
            b"diting#nativeAlias",
            b"diting#iframeName",
            b"diting#iframeLoc",
            b"diting:timerBeltSlot",
        ];
        let mut seen = [false; HOT_PRIV_KEY_COUNT];
        for (expected, &k) in hot_keys.iter().enumerate() {
            let slot = hot_priv_key_slot(k).expect("expected hot slot");
            assert_eq!(slot, expected);
            assert!(!seen[slot]);
            seen[slot] = true;
        }
        assert_eq!(hot_priv_key_slot(b"diting#g:someColdCustomKey"), None);

        let hot_istrs: [&[u8]; HOT_ISTR_COUNT] = [
            b"prototype",
            b"value",
            b"length",
            b"document",
            b"get",
            b"nodeType",
            b"set",
            b"configurable",
            b"type",
            b"name",
            b"parentNode",
            b"localName",
            b"body",
            b"kind",
            b"enumerable",
            b"error",
            b"data",
            b"status",
            b"owner",
            b"getAttribute",
            b"constructor",
            b"location",
            b"src",
            b"ownerDocument",
            b"id",
            b"Event",
            b"setAttribute",
            b"Reflect",
            b"namespaceURI",
            b"href",
            b"done",
            b"writable",
            b"URL",
            b"stream",
            b"resolve",
            b"origin",
            b"open",
            b"mode",
            b"loaded",
            b"composite",
            b"auto",
            b"_ownerDoc",
            b"style",
            b"started",
            b"rec",
            b"ready",
            b"ownerElement",
            b"override",
            b"Object",
            b"isConnected",
            b"aborted",
            b"setTimeout",
            b"reason",
            b"readyState",
            b"props",
            b"list",
            b"headers",
            b"h",
            b"childNodes",
            b"Promise",
            b"documentElement",
            b"performance",
            b"tagName",
            b"defaultView",
            b"baseURI",
            b"_root",
            b"el",
            b"stack",
            b"DOMException",
            b"EventTarget",
            b"textContent",
            b"url",
            b"_sc",
            b"width",
            b"height",
            b"children",
            b"firstChild",
            b"nextSibling",
            b"className",
            b"class",
            b"target",
            b"currentTarget",
            b"bubbles",
            b"cancelable",
            b"composed",
            b"fillStyle",
            b"strokeStyle",
            b"font",
            b"globalAlpha",
            b"lineWidth",
            b"call",
            b"apply",
            b"toString",
            b"Array",
            b"Function",
            b"Symbol",
        ];
        let mut seen_i = [false; HOT_ISTR_COUNT];
        for (expected, &k) in hot_istrs.iter().enumerate() {
            let slot = hot_istr_slot(k).expect("expected hot istr slot");
            assert_eq!(slot, expected);
            assert!(!seen_i[slot]);
            seen_i[slot] = true;
        }
        assert_eq!(hot_istr_slot(b"someColdPropName"), None);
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
