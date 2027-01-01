//! Unified Blink Oilpan (`v8::cppgc`) DOM wrapper store (`DomNodeCppObj` +
//! `DomWrapperStoreCppObj`) for [`super::DomWrapperTable`].
//!
//! # Architecture & Safety Invariants
//! 1. **Unified Wrapper Object (`DomNodeCppObj`, `TAG_DOM_NODE = 4`)**:
//!    Every API-wrapper DOM node (`is_api_wrapper() == true`, i.e. 3-field
//!    packed `ObjectTemplate` / `FunctionTemplate` and legacy 2-field DOM
//!    wrappers) wraps a single `DomNodeCppObj` on V8's `CppHeap` holding:
//!    - `nid: Cell<i32>` (generational `NodeId` raw value)
//!    - `wrapper: TracedSlot<v8::Object>` (`v8::TracedReference<v8::Object>`
//!      initialized in place on `CppHeap` and always traced in `trace()`)
//!    - `listeners: MemberSlot<ListenerStoreCppObj>` (coexisting cleanly with
//!      `event_target_listeners.rs` on the single `v8::Object::wrap` slot!)
//!    - `sink: Rc<DomGcSink>` (non-owning liveness flag + `PendingGcQueue` so
//!      `Drop::drop` pushes dead `nid`s for detached `DomTree` reclamation and
//!      becomes a safe no-op after `DomWrapperTable::clear()` / teardown)
//! 2. **Pinned Chunk Storage (`DomWrapperStoreCppObj`)**:
//!    Oilpan's `Visitor::Trace(WeakMember&)` records each `WeakMember`'s exact
//!    memory address for atomic-pause zeroing. Slots live in heap-pinned
//!    `Box<DomCppChunk>` chunks (256 slots/chunk, initialized in place via
//!    `Box::new_uninit`) that NEVER move in memory and are freed only in
//!    `DomWrapperStoreCppObj::drop`.
//! 3. **Concurrent-Marking Safety**:
//!    V8 158's default `CppHeap` runs `MarkingType::IncrementalAndConcurrent`.
//!    `DomWrapperStoreCppObj::trace()` reads ONLY `head_chunk` (`Acquire`),
//!    immutable `chunk.next`, `chunk.live_bits` / `chunk.connected_bits`
//!    (`Acquire`), and atomic `WeakMemberSlot` / `MemberSlot` fields — NEVER a
//!    reallocatable Rust `Vec` or `RefCell`.
//!    - On insert: slot pointers are written BEFORE setting bitset bits with
//!      `Ordering::Release`; newly allocated `DomNodeCppObj`s are allocated
//!      black during active marking so they survive the current GC cycle.
//!    - On demote: `connected_bits` is cleared with `Ordering::Release` BEFORE
//!      `slot.strong.clear(scope)` — O(1) pointer write, ZERO `GlobalHandles`!
//!    - On promote: `slot.strong.set(scope, &node)` executes Oilpan's Dijkstra
//!      strong marking write barrier BEFORE setting `connected_bits` (`Release`).

use std::cell::Cell;
use std::ffi::CStr;
use std::rc::Rc;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use diting_runtime::vm::cppgc_bridge::{
    self, MemberSlot, OpaqueGcObj, TAG_DOM_NODE, TAG_EVENT_TARGET_LISTENERS, TaggedMemberSlot,
    TracedSlot, WeakMemberSlot,
};
use v8::Local;

use super::gc_epochs::arm_weak_finalizer;
use super::{DENSE_SLOT_CAP, DomWrapperTable, WrapperSlot};

pub(in super::super) const CPP_CHUNK_SHIFT: usize = 8;
pub(in super::super) const CPP_CHUNK_SIZE: usize = 1 << CPP_CHUNK_SHIFT; // 256
pub(in super::super) const CPP_CHUNK_MASK: usize = CPP_CHUNK_SIZE - 1; // 255
pub(in super::super) const CPP_CHUNK_WORDS: usize = CPP_CHUNK_SIZE / 64; // 4

/// Unified Oilpan (`cppgc`) peer object attached to native DOM wrappers via
/// `v8::Object::wrap::<TAG_DOM_NODE, DomNodeCppObj>`.
///
/// Intentionally carries NO `Rc<DomGcSink>` and NO custom `Drop` impl:
/// `sweep_dead_cppgc_slots` already reclaims every zeroed detached `WeakMember`
/// synchronously after Major GC epilogues, avoiding per-wrapper `Rc` churn and
/// duplicate `pending_gc` pushes during Oilpan lazy sweeping.
pub(crate) struct DomNodeCppObj {
    pub(crate) nid: Cell<i32>,
    pub(crate) wrapper: TracedSlot<v8::Object>,
    pub(crate) listeners: TaggedMemberSlot<TAG_EVENT_TARGET_LISTENERS>,
}

// SAFETY: Every `TracedSlot` and `TaggedMemberSlot` is traced; `nid` holds
// no GC pointers and is never accessed by concurrent marking.
unsafe impl v8::cppgc::GarbageCollected for DomNodeCppObj {
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        visitor.trace(&self.wrapper);
        visitor.trace(&self.listeners);
    }

    fn get_name(&self) -> &'static CStr {
        c"DitingDomNode"
    }
}

pub(super) struct DomCppSlot {
    pub(super) nid: Cell<i32>,
    /// Weak edge kept for the full occupied lifetime of the slot; Oilpan zeroes
    /// it automatically during the atomic GC pause when unreachable.
    pub(super) weak: WeakMemberSlot<DomNodeCppObj>,
    /// Strong edge kept while connected to a live document/iframe root; cleared
    /// in O(1) on detach/demote with zero `GlobalHandles` churn.
    pub(super) strong: MemberSlot<DomNodeCppObj>,
}

impl DomCppSlot {
    #[inline]
    fn empty() -> Self {
        Self {
            nid: Cell::new(-1),
            weak: WeakMemberSlot::empty(),
            strong: MemberSlot::empty(),
        }
    }
}

pub(in super::super) struct DomCppChunk {
    pub(super) base_idx: usize,
    pub(super) live_bits: [AtomicU64; CPP_CHUNK_WORDS],
    pub(super) connected_bits: [AtomicU64; CPP_CHUNK_WORDS],
    pub(super) slots: [DomCppSlot; CPP_CHUNK_SIZE],
    /// Immutable intrusive linked-list link published via `head_chunk` Release.
    next: *mut DomCppChunk,
}

impl DomCppChunk {
    fn new_boxed(base_idx: usize, next: *mut DomCppChunk) -> *mut DomCppChunk {
        let mut b: Box<std::mem::MaybeUninit<Self>> = Box::new_uninit();
        let ptr = b.as_mut_ptr();
        // SAFETY: Initialize every field of `DomCppChunk` directly at its
        // permanent heap address so `WeakMemberSlot`/`MemberSlot` never move.
        unsafe {
            std::ptr::addr_of_mut!((*ptr).base_idx).write(base_idx);
            for w in 0..CPP_CHUNK_WORDS {
                std::ptr::addr_of_mut!((*ptr).live_bits[w]).write(AtomicU64::new(0));
                std::ptr::addr_of_mut!((*ptr).connected_bits[w]).write(AtomicU64::new(0));
            }
            let slots_ptr = std::ptr::addr_of_mut!((*ptr).slots) as *mut DomCppSlot;
            for i in 0..CPP_CHUNK_SIZE {
                slots_ptr.add(i).write(DomCppSlot::empty());
            }
            std::ptr::addr_of_mut!((*ptr).next).write(next);
            Box::into_raw(b.assume_init())
        }
    }
}

/// Oilpan-managed root container owning all heap-pinned `DomCppChunk`s for a
/// realm's [`DomWrapperTable`], pinned by `v8::cppgc::Persistent`.
pub(in super::super) struct DomWrapperStoreCppObj {
    head_chunk: AtomicPtr<DomCppChunk>,
}

impl DomWrapperStoreCppObj {
    fn new() -> Self {
        Self {
            head_chunk: AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    fn push_chunk(&self, base_idx: usize) -> *mut DomCppChunk {
        let prev = self.head_chunk.load(Ordering::Relaxed);
        let chunk = DomCppChunk::new_boxed(base_idx, prev);
        // Release pairs with Acquire load in `GarbageCollected::trace`.
        self.head_chunk.store(chunk, Ordering::Release);
        chunk
    }
}

// SAFETY: Concurrent-marking safe — traverses only immutable chunk links
// published via Acquire/Release and atomic `live_bits`/`connected_bits` +
// pinned `WeakMemberSlot`/`MemberSlot` slots.
unsafe impl v8::cppgc::GarbageCollected for DomWrapperStoreCppObj {
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        let mut cur = self.head_chunk.load(Ordering::Acquire);
        while !cur.is_null() {
            // SAFETY: Every chunk in `head_chunk` stays alive until
            // `DomWrapperStoreCppObj::drop`, which only runs after tracing.
            let chunk = unsafe { &*cur };
            for w in 0..CPP_CHUNK_WORDS {
                let live = chunk.live_bits[w].load(Ordering::Acquire);
                if live == 0 {
                    continue;
                }
                let conn = chunk.connected_bits[w].load(Ordering::Acquire);
                let base = w << 6;
                // Connected slots trace ONLY `strong` (0 weak callbacks registered!).
                let mut strong_mask = live & conn;
                while strong_mask != 0 {
                    let b = strong_mask.trailing_zeros() as usize;
                    strong_mask &= strong_mask - 1;
                    visitor.trace(&chunk.slots[base + b].strong);
                }
                // Detached slots trace ONLY `weak`.
                let mut weak_mask = live & !conn;
                while weak_mask != 0 {
                    let b = weak_mask.trailing_zeros() as usize;
                    weak_mask &= weak_mask - 1;
                    visitor.trace(&chunk.slots[base + b].weak);
                }
            }
            cur = chunk.next;
        }
    }

    fn get_name(&self) -> &'static CStr {
        c"DitingDomWrapperStore"
    }
}

impl Drop for DomWrapperStoreCppObj {
    fn drop(&mut self) {
        let mut cur = *self.head_chunk.get_mut();
        *self.head_chunk.get_mut() = std::ptr::null_mut();
        while !cur.is_null() {
            // SAFETY: Every chunk was created by `DomCppChunk::new_boxed` via
            // `Box::into_raw` and is owned exclusively by `self`.
            let boxed = unsafe { Box::from_raw(cur) };
            cur = boxed.next;
            drop(boxed);
        }
    }
}

/// O(1) Oilpan demotion of a single dense `cppgc` slot in a hoisted hot loop
/// (ZERO `v8::Weak::new`, ZERO `GlobalHandles`, ZERO `UnarmedRootWatch`).
///
/// Returns `true` iff the slot holds a live `DomNodeCppObj` for `n`.
#[inline(always)]
pub(in super::super) fn demote_cpp_slot_inline(
    scope: &v8::Isolate,
    chunk: &DomCppChunk,
    flat_live_bits: &mut [u64],
    detached_cpp_count: &mut usize,
    idx: usize,
    n: i32,
) -> bool {
    let local_idx = idx & CPP_CHUNK_MASK;
    let cw = local_idx >> 6;
    let cbit = 1u64 << (local_idx & 63);
    let live_w = chunk.live_bits[cw].load(Ordering::Relaxed);
    if (live_w & cbit) == 0 {
        return false;
    }
    let slot = &chunk.slots[local_idx];
    if slot.nid.get() != n {
        return false;
    }
    let conn_w = chunk.connected_bits[cw].load(Ordering::Relaxed);
    if (conn_w & cbit) != 0 {
        // Connected -> detached: populate `weak`, run Dijkstra strong marking
        // barrier via `strong.set` so concurrent marking never drops `node_ptr`
        // if it raced with `connected_bits` clearing, then clear `connected_bits`
        // (`Release`) BEFORE `slot.strong.clear`.
        if let Some(node_ptr) = unsafe { slot.strong.get_ptr() } {
            slot.weak.set(scope, &node_ptr);
            slot.strong.set(scope, &node_ptr);
            chunk.connected_bits[cw].store(conn_w & !cbit, Ordering::Release);
            slot.strong.clear(scope);
            *detached_cpp_count += 1;
            return true;
        }
        chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
        chunk.connected_bits[cw].store(conn_w & !cbit, Ordering::Release);
        slot.nid.set(-1);
        // SAFETY: `idx` came from a set bit in `flat_live_bits`.
        unsafe {
            *flat_live_bits.get_unchecked_mut(idx >> 6) &= !(1u64 << (idx & 63));
        }
        return false;
    }
    // Already detached (`conn == 0`): check if Oilpan already zeroed `slot.weak`.
    if unsafe { slot.weak.is_empty() } {
        chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
        *detached_cpp_count = detached_cpp_count.saturating_sub(1);
        slot.nid.set(-1);
        // SAFETY: `idx` came from a set bit in `flat_live_bits`.
        unsafe {
            *flat_live_bits.get_unchecked_mut(idx >> 6) &= !(1u64 << (idx & 63));
        }
        return false;
    }
    true
}

impl DomWrapperTable {
    #[inline(always)]
    pub(in super::super) fn sync_has_detached_cpp(&self) {
        self.pending_gc
            .has_detached_cpp
            .set(self.detached_cpp_count > 0 || !self.orphan_unwrapped_roots.is_empty());
    }

    #[inline(always)]
    pub(in super::super) fn cpp_chunk_ref(&self, idx: usize) -> Option<&DomCppChunk> {
        let ptr = *self.cpp_chunks.get(idx >> CPP_CHUNK_SHIFT)?;
        if ptr.is_null() {
            None
        } else {
            // SAFETY: Non-null entries in `self.cpp_chunks` are heap-pinned chunks
            // owned by `self.cpp_store` (`Persistent<DomWrapperStoreCppObj>`).
            Some(unsafe { &*ptr })
        }
    }

    #[inline(always)]
    pub(in super::super) fn cpp_slot_has_live_bit(&self, idx: usize) -> bool {
        let Some(chunk) = self.cpp_chunk_ref(idx) else {
            return false;
        };
        let local_idx = idx & CPP_CHUNK_MASK;
        (chunk.live_bits[local_idx >> 6].load(Ordering::Relaxed) & (1u64 << (local_idx & 63))) != 0
    }

    #[inline(always)]
    pub(in super::super) fn set_flat_live_bit(&mut self, idx: usize) {
        let w = idx >> 6;
        if w >= self.live_bits.len() {
            self.grow_flat_live_bits_cold(w);
        }
        // SAFETY: `w < self.live_bits.len()`.
        unsafe {
            *self.live_bits.get_unchecked_mut(w) |= 1u64 << (idx & 63);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_flat_live_bits_cold(&mut self, w: usize) {
        let min_words = w + 1;
        let new_words = if min_words < 64 {
            min_words.next_power_of_two().max(4)
        } else {
            ((min_words + 15) & !15).min((super::DENSE_SLOT_CAP + 63) >> 6)
        };
        self.live_bits.resize(new_words, 0);
    }

    #[inline(always)]
    pub(in super::super) fn maybe_clear_flat_live_bit(&mut self, idx: usize) {
        if self.cpp_slot_has_live_bit(idx) {
            return;
        }
        if !self.overflow.is_empty()
            && self
                .overflow
                .keys()
                .any(|&k| Self::dense_index(k) == Some(idx))
        {
            return;
        }
        self.clear_live_bit(idx);
    }

    #[inline]
    fn ensure_cpp_store(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
    ) -> Option<*const DomWrapperStoreCppObj> {
        if let Some(ref p) = self.cpp_store {
            return p.get().map(|r| r as *const DomWrapperStoreCppObj);
        }
        self.init_cpp_store_cold(scope)
    }

    #[cold]
    #[inline(never)]
    fn init_cpp_store_cold(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
    ) -> Option<*const DomWrapperStoreCppObj> {
        let ptr = cppgc_bridge::alloc(scope, DomWrapperStoreCppObj::new())?;
        let persistent = v8::cppgc::Persistent::new(&ptr);
        let raw = persistent.get().map(|r| r as *const DomWrapperStoreCppObj);
        self.cpp_store = Some(persistent);
        raw
    }

    #[inline(always)]
    fn ensure_cpp_chunk(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        chunk_idx: usize,
    ) -> Option<*mut DomCppChunk> {
        if chunk_idx < self.cpp_chunks.len() {
            // SAFETY: `chunk_idx < self.cpp_chunks.len()`.
            let p = unsafe { *self.cpp_chunks.get_unchecked(chunk_idx) };
            if !p.is_null() {
                return Some(p);
            }
        }
        self.alloc_cpp_chunk_cold(scope, chunk_idx)
    }

    #[cold]
    #[inline(never)]
    fn alloc_cpp_chunk_cold(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        chunk_idx: usize,
    ) -> Option<*mut DomCppChunk> {
        let store_ptr = self.ensure_cpp_store(scope)?;
        if self.cpp_chunks.len() <= chunk_idx {
            self.cpp_chunks.resize(chunk_idx + 1, std::ptr::null_mut());
        }
        let need_words = (chunk_idx + 1) * CPP_CHUNK_WORDS;
        if self.live_bits.len() < need_words {
            self.live_bits.resize(need_words, 0);
        }
        // SAFETY: `store_ptr` is rooted by `self.cpp_store`.
        let chunk_ptr = unsafe { (*store_ptr).push_chunk(chunk_idx << CPP_CHUNK_SHIFT) };
        self.cpp_chunks[chunk_idx] = chunk_ptr;
        Some(chunk_ptr)
    }

    /// Insert an API-wrapper JS object into the Oilpan `cppgc` dense store.
    ///
    /// Returns `false` if `obj` is not an API wrapper (`!obj.is_api_wrapper()`,
    /// e.g. `<form>`/`<select>` Proxy or plain `v8::Object::new()` in tests) or
    /// if the isolate has no `CppHeap`, so the caller falls back cleanly to
    /// `self.overflow`.
    #[inline]
    pub(super) fn insert_cppgc_dense(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        idx: usize,
        obj: Local<'_, v8::Object>,
        strong: bool,
        fresh_wrapper: bool,
    ) -> bool {
        if !obj.is_api_wrapper() {
            return false;
        }
        let mut has_migrated_listeners = false;
        let node_ptr = if fresh_wrapper {
            debug_assert!(
                unsafe { cppgc_bridge::unwrap::<TAG_DOM_NODE, DomNodeCppObj>(scope, obj) }
                    .is_none()
            );
            debug_assert!(
                unsafe {
                    cppgc_bridge::unwrap::<TAG_EVENT_TARGET_LISTENERS, OpaqueGcObj>(scope, obj)
                }
                .is_none()
            );
            let node = DomNodeCppObj {
                nid: Cell::new(nid),
                wrapper: TracedSlot::empty(),
                listeners: TaggedMemberSlot::empty(),
            };
            let Some(ptr) =
                cppgc_bridge::alloc_and_wrap::<TAG_DOM_NODE, DomNodeCppObj>(scope, obj, node)
            else {
                return false;
            };
            // Initialize `TracedReference` in place on `CppHeap` (never moved).
            unsafe { ptr.as_ref() }.wrapper.set(scope, Some(obj));
            ptr
        } else if let Some(existing) =
            // SAFETY: `TAG_DOM_NODE` is exclusively bound to `DomNodeCppObj`.
            unsafe { cppgc_bridge::unwrap::<TAG_DOM_NODE, DomNodeCppObj>(scope, obj) }
        {
            let existing_ref = unsafe { existing.as_ref() };
            existing_ref.nid.set(nid);
            has_migrated_listeners =
                unsafe { existing_ref.listeners.get_ptr::<OpaqueGcObj>() }.is_some();
            existing
        } else {
            // Preserve any listener store attached before `wrapper_insert`!
            // SAFETY: `TAG_EVENT_TARGET_LISTENERS` is exclusively bound to
            // `ListenerStoreCppObj`; we only forward its `*mut RustObj` pointer
            // into `TaggedMemberSlot<TAG_EVENT_TARGET_LISTENERS>`.
            let migrated_listeners = unsafe {
                cppgc_bridge::unwrap::<TAG_EVENT_TARGET_LISTENERS, OpaqueGcObj>(scope, obj)
            };
            let node = DomNodeCppObj {
                nid: Cell::new(nid),
                wrapper: TracedSlot::empty(),
                listeners: TaggedMemberSlot::empty(),
            };
            let Some(ptr) =
                cppgc_bridge::alloc_and_wrap::<TAG_DOM_NODE, DomNodeCppObj>(scope, obj, node)
            else {
                return false;
            };
            let node_ref = unsafe { ptr.as_ref() };
            node_ref.wrapper.set(scope, Some(obj));
            if let Some(ref ls) = migrated_listeners {
                // SAFETY: `ls` came directly from `TAG_EVENT_TARGET_LISTENERS`.
                unsafe {
                    node_ref.listeners.set(scope, ls);
                }
                has_migrated_listeners = true;
            }
            ptr
        };

        let Some(chunk_ptr) = self.ensure_cpp_chunk(scope, idx >> CPP_CHUNK_SHIFT) else {
            return false;
        };
        // SAFETY: `chunk_ptr` is heap-pinned and owned by `self.cpp_store`.
        let chunk = unsafe { &*chunk_ptr };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        let live_w = chunk.live_bits[cw].load(Ordering::Relaxed);
        let conn_w = chunk.connected_bits[cw].load(Ordering::Relaxed);
        let was_live = (live_w & cbit) != 0;
        let was_conn = (conn_w & cbit) != 0;
        let slot = &chunk.slots[local_idx];
        let same_nid = was_live && slot.nid.get() == nid;
        if !same_nid {
            if has_migrated_listeners {
                self.set_listener_bit(idx);
            } else {
                self.clear_listener_bit_if_set(idx);
            }
        }
        if was_live && !was_conn {
            self.detached_cpp_count = self.detached_cpp_count.saturating_sub(1);
        }
        if !self.overflow.is_empty() {
            self.overflow
                .retain(|&k, _| Self::dense_index(k) != Some(idx));
        }

        // Write slot pointer BEFORE publishing bitset bits (`Release`).
        // Connected slots keep ONLY `slot.strong` (0 weak write barrier, 0 GC weak callback);
        // detached slots keep ONLY `slot.weak`. Single-writer `store(Release)` avoids
        // expensive ARM64 atomic RMWs (`ldsetal`).
        slot.nid.set(nid);
        if strong {
            slot.strong.set(scope, &node_ptr);
            chunk.connected_bits[cw].store(conn_w | cbit, Ordering::Release);
            chunk.live_bits[cw].store(live_w | cbit, Ordering::Release);
            if was_live && !was_conn {
                slot.weak.clear(scope);
            }
        } else {
            slot.weak.set(scope, &node_ptr);
            if was_conn {
                slot.strong.set(scope, &node_ptr);
                chunk.connected_bits[cw].store(conn_w & !cbit, Ordering::Release);
                slot.strong.clear(scope);
            }
            chunk.live_bits[cw].store(live_w | cbit, Ordering::Release);
            self.detached_cpp_count += 1;
        }
        self.sync_has_detached_cpp();
        // SAFETY: `ensure_cpp_chunk` guarantees `(idx >> 6) < self.live_bits.len()`.
        unsafe {
            *self.live_bits.get_unchecked_mut(idx >> 6) |= 1u64 << (idx & 63);
        }
        true
    }

    /// Store a fallback (`!is_api_wrapper()` or out-of-range `nid`) wrapper in
    /// `self.overflow`, clearing any stale `cppgc` entry at the same slot index.
    #[cold]
    #[inline(never)]
    pub(super) fn store_overflow_slot(&mut self, scope: &v8::Isolate, nid: i32, slot: WrapperSlot) {
        if let Some(idx) = Self::dense_index(nid) {
            if let Some(chunk_ptr) = self.cpp_chunks.get(idx >> CPP_CHUNK_SHIFT).copied()
                && !chunk_ptr.is_null()
            {
                let chunk = unsafe { &*chunk_ptr };
                let local_idx = idx & CPP_CHUNK_MASK;
                let cw = local_idx >> 6;
                let cbit = 1u64 << (local_idx & 63);
                let live_w = chunk.live_bits[cw].load(Ordering::Relaxed);
                if (live_w & cbit) != 0 {
                    let cs = &chunk.slots[local_idx];
                    if cs.nid.get() == nid {
                        let conn_w = chunk.connected_bits[cw].load(Ordering::Relaxed);
                        let was_conn = (conn_w & cbit) != 0;
                        chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
                        if was_conn {
                            chunk.connected_bits[cw].store(conn_w & !cbit, Ordering::Release);
                            cs.strong.clear(scope);
                        } else {
                            cs.weak.clear(scope);
                            self.detached_cpp_count = self.detached_cpp_count.saturating_sub(1);
                            self.sync_has_detached_cpp();
                        }
                        cs.nid.set(-1);
                    }
                }
            }
            if !self.overflow.is_empty() && self.has_live_bit(idx) {
                self.overflow
                    .retain(|&k, _| k == nid || Self::dense_index(k) != Some(idx));
            }
            if !self.overflow.contains_key(&nid) {
                self.clear_listener_bit_if_set(idx);
            }
            self.overflow.insert(nid, slot);
            self.set_flat_live_bit(idx);
        } else {
            self.overflow.insert(nid, slot);
        }
    }

    #[inline(always)]
    pub(super) fn get_cpp_ref<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        idx: usize,
        nid: i32,
    ) -> Result<Option<Local<'s, v8::Object>>, ()> {
        let Some(chunk) = self.cpp_chunk_ref(idx) else {
            return Ok(None);
        };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        if (chunk.live_bits[cw].load(Ordering::Relaxed) & cbit) == 0 {
            return Ok(None);
        }
        let slot = &chunk.slots[local_idx];
        if slot.nid.get() != nid {
            return Ok(None);
        }
        // Connected slots read directly from `slot.strong`; detached slots from `slot.weak`.
        let node_ptr = if (chunk.connected_bits[cw].load(Ordering::Relaxed) & cbit) != 0 {
            unsafe { slot.strong.get_ptr() }
        } else {
            unsafe { slot.weak.get_ptr() }
        };
        if let Some(node_ptr) = node_ptr
            && let Some(local) = unsafe { node_ptr.as_ref() }.wrapper.get(scope)
        {
            return Ok(Some(local));
        }
        Err(())
    }

    #[inline(always)]
    pub(super) fn is_cpp_strong_ref(&self, idx: usize, nid: i32) -> bool {
        let Some(chunk) = self.cpp_chunk_ref(idx) else {
            return false;
        };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        (chunk.connected_bits[cw].load(Ordering::Relaxed) & cbit) != 0
            && (chunk.live_bits[cw].load(Ordering::Relaxed) & cbit) != 0
            && chunk.slots[local_idx].nid.get() == nid
    }

    #[inline(always)]
    pub(super) fn is_cpp_live_ref(&self, idx: usize, nid: i32) -> bool {
        let Some(chunk) = self.cpp_chunk_ref(idx) else {
            return false;
        };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        if (chunk.live_bits[cw].load(Ordering::Relaxed) & cbit) == 0 {
            return false;
        }
        let slot = &chunk.slots[local_idx];
        if slot.nid.get() != nid {
            return false;
        }
        if (chunk.connected_bits[cw].load(Ordering::Relaxed) & cbit) != 0 {
            return true;
        }
        // SAFETY: `slot` is traced by `DomWrapperStoreCppObj`.
        !unsafe { slot.weak.is_empty() }
    }

    /// Clear a dead `cppgc` weak slot at `(idx, nid)` if Oilpan already zeroed
    /// its `WeakMember`. Returns `true` iff a dead slot was cleared.
    #[inline]
    pub(in super::super) fn clear_dead_cpp_slot(&mut self, idx: usize, nid: i32) -> bool {
        let Some(chunk_ptr) = self.cpp_chunks.get(idx >> CPP_CHUNK_SHIFT).copied() else {
            return false;
        };
        if chunk_ptr.is_null() {
            return false;
        }
        // SAFETY: `chunk_ptr` is owned by `self.cpp_store`.
        let chunk = unsafe { &*chunk_ptr };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        let live_w = chunk.live_bits[cw].load(Ordering::Relaxed);
        if (live_w & cbit) == 0 {
            return false;
        }
        let slot = &chunk.slots[local_idx];
        if slot.nid.get() != nid {
            return false;
        }
        if (chunk.connected_bits[cw].load(Ordering::Relaxed) & cbit) != 0 {
            return false;
        }
        if !unsafe { slot.weak.is_empty() } {
            return false;
        }
        chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
        slot.nid.set(-1);
        self.detached_cpp_count = self.detached_cpp_count.saturating_sub(1);
        self.sync_has_detached_cpp();
        self.maybe_clear_flat_live_bit(idx);
        true
    }

    /// Check whether `cpp_chunks` holds `nid` at `idx`:
    /// - `Some(true)`: live Oilpan `DomNodeCppObj`
    /// - `Some(false)`: dead Oilpan weak slot (cleared in place)
    /// - `None`: slot does not hold `nid`
    #[inline(always)]
    pub(in super::super) fn check_cpp_slot_live(&mut self, idx: usize, nid: i32) -> Option<bool> {
        let chunk_ptr = *self.cpp_chunks.get(idx >> CPP_CHUNK_SHIFT)?;
        if chunk_ptr.is_null() {
            return None;
        }
        // SAFETY: `chunk_ptr` is owned by `self.cpp_store`.
        let chunk = unsafe { &*chunk_ptr };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        let live_w = chunk.live_bits[cw].load(Ordering::Relaxed);
        if (live_w & cbit) == 0 {
            return None;
        }
        let slot = &chunk.slots[local_idx];
        if slot.nid.get() != nid {
            return None;
        }
        if (chunk.connected_bits[cw].load(Ordering::Relaxed) & cbit) != 0 {
            return Some(true);
        }
        if !unsafe { slot.weak.is_empty() } {
            return Some(true);
        }
        chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
        slot.nid.set(-1);
        self.detached_cpp_count = self.detached_cpp_count.saturating_sub(1);
        self.sync_has_detached_cpp();
        self.maybe_clear_flat_live_bit(idx);
        Some(false)
    }

    /// O(1) Oilpan promotion (`weak -> strong`) with ZERO `v8::Global::new`.
    #[inline(always)]
    pub(super) fn promote_cpp_dense_slot(
        &mut self,
        scope: &v8::Isolate,
        idx: usize,
        nid: i32,
        promoted_cpp: &mut usize,
    ) -> Option<bool> {
        let chunk_ptr = *self.cpp_chunks.get(idx >> CPP_CHUNK_SHIFT)?;
        if chunk_ptr.is_null() {
            return None;
        }
        // SAFETY: `chunk_ptr` is owned by `self.cpp_store`.
        let chunk = unsafe { &*chunk_ptr };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        let live_w = chunk.live_bits[cw].load(Ordering::Relaxed);
        if (live_w & cbit) == 0 {
            return None;
        }
        let slot = &chunk.slots[local_idx];
        if slot.nid.get() != nid {
            return None;
        }
        let conn_w = chunk.connected_bits[cw].load(Ordering::Relaxed);
        if (conn_w & cbit) != 0 {
            return Some(true);
        }
        // SAFETY: `slot` is traced by `DomWrapperStoreCppObj`; `node_ptr` stays on stack.
        if let Some(node_ptr) = unsafe { slot.weak.get_ptr() } {
            // Execute strong Dijkstra write barrier BEFORE setting `connected_bits`,
            // then clear `slot.weak` so connected slots carry 0 GC weak callbacks.
            slot.strong.set(scope, &node_ptr);
            chunk.connected_bits[cw].store(conn_w | cbit, Ordering::Release);
            slot.weak.clear(scope);
            *promoted_cpp += 1;
            return Some(true);
        }
        // Already swept by Oilpan.
        chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
        slot.nid.set(-1);
        *promoted_cpp += 1;
        self.maybe_clear_flat_live_bit(idx);
        Some(true)
    }

    /// O(1) Oilpan demotion (`strong -> weak`) for a single `(idx, nid)`.
    /// Returns `Some(true)` if live (now weak), `Some(false)` if already dead
    /// (cleared in place), or `None` if `cpp_chunks` does not hold `nid`.
    #[inline(always)]
    pub(in super::super) fn demote_cpp_dense_slot(
        &mut self,
        scope: &v8::Isolate,
        idx: usize,
        nid: i32,
    ) -> Option<bool> {
        let chunk_ptr = *self.cpp_chunks.get(idx >> CPP_CHUNK_SHIFT)?;
        if chunk_ptr.is_null() {
            return None;
        }
        // SAFETY: `chunk_ptr` is owned by `self.cpp_store`.
        let chunk = unsafe { &*chunk_ptr };
        let local_idx = idx & CPP_CHUNK_MASK;
        let cw = local_idx >> 6;
        let cbit = 1u64 << (local_idx & 63);
        let live_w = chunk.live_bits[cw].load(Ordering::Relaxed);
        if (live_w & cbit) == 0 {
            return None;
        }
        let slot = &chunk.slots[local_idx];
        if slot.nid.get() != nid {
            return None;
        }
        let conn_w = chunk.connected_bits[cw].load(Ordering::Relaxed);
        if (conn_w & cbit) != 0 {
            if let Some(node_ptr) = unsafe { slot.strong.get_ptr() } {
                slot.weak.set(scope, &node_ptr);
                slot.strong.set(scope, &node_ptr);
                chunk.connected_bits[cw].store(conn_w & !cbit, Ordering::Release);
                slot.strong.clear(scope);
                self.detached_cpp_count += 1;
                self.sync_has_detached_cpp();
                return Some(true);
            }
            chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
            chunk.connected_bits[cw].store(conn_w & !cbit, Ordering::Release);
            slot.nid.set(-1);
            self.maybe_clear_flat_live_bit(idx);
            return Some(false);
        }
        if unsafe { slot.weak.is_empty() } {
            chunk.live_bits[cw].store(live_w & !cbit, Ordering::Release);
            self.detached_cpp_count = self.detached_cpp_count.saturating_sub(1);
            self.sync_has_detached_cpp();
            slot.nid.set(-1);
            self.maybe_clear_flat_live_bit(idx);
            return Some(false);
        }
        Some(true)
    }

    /// Scan ONLY detached `cppgc` slots (`live_bits & !connected_bits`) after a
    /// Major GC epilogue, clearing any `WeakMember`s that Oilpan nulled during
    /// the atomic pause (even before lazy sweeping runs `DomNodeCppObj::drop`)
    /// and pushing their `nid`s into `out_dead` for synchronous `DomTree`
    /// reclamation.
    pub(in super::super) fn sweep_dead_cppgc_slots(&mut self, out_dead: &mut Vec<i32>) {
        if self.detached_cpp_count == 0 && self.orphan_unwrapped_roots.is_empty() {
            return;
        }
        let overflow_empty = self.overflow.is_empty();
        for ci in 0..self.cpp_chunks.len() {
            let chunk_ptr = self.cpp_chunks[ci];
            if chunk_ptr.is_null() {
                continue;
            }
            // SAFETY: `chunk_ptr` is heap-pinned and owned by `self.cpp_store`.
            let chunk = unsafe { &*chunk_ptr };
            for w in 0..CPP_CHUNK_WORDS {
                let live = chunk.live_bits[w].load(Ordering::Relaxed);
                let conn = chunk.connected_bits[w].load(Ordering::Relaxed);
                let mut detached = live & !conn;
                if detached == 0 {
                    continue;
                }
                let mut clear_mask = 0u64;
                let base = w << 6;
                while detached != 0 {
                    let b = detached.trailing_zeros() as usize;
                    detached &= detached - 1;
                    let slot = &chunk.slots[base + b];
                    if unsafe { slot.weak.is_empty() } {
                        let nid = slot.nid.replace(-1);
                        if nid >= 0 {
                            out_dead.push(nid);
                        }
                        clear_mask |= 1u64 << b;
                        self.detached_cpp_count = self.detached_cpp_count.saturating_sub(1);
                    }
                }
                if clear_mask != 0 {
                    chunk.live_bits[w].store(live & !clear_mask, Ordering::Release);
                    let flat_w = (chunk.base_idx >> 6) + w;
                    if overflow_empty {
                        if let Some(word) = self.live_bits.get_mut(flat_w) {
                            *word &= !clear_mask;
                        }
                    } else {
                        let mut m = clear_mask;
                        let word_base = flat_w << 6;
                        while m != 0 {
                            let b = m.trailing_zeros() as usize;
                            m &= m - 1;
                            self.maybe_clear_flat_live_bit(word_base + b);
                        }
                    }
                }
            }
        }
        if !self.orphan_unwrapped_roots.is_empty() {
            out_dead.append(&mut self.orphan_unwrapped_roots);
        }
        self.sync_has_detached_cpp();
    }

    pub(in super::super) fn collect_strong_cpp_nids(&self, out: &mut Vec<i32>) {
        for &chunk_ptr in &self.cpp_chunks {
            if chunk_ptr.is_null() {
                continue;
            }
            let chunk = unsafe { &*chunk_ptr };
            for w in 0..CPP_CHUNK_WORDS {
                let mut conn = chunk.connected_bits[w].load(Ordering::Relaxed)
                    & chunk.live_bits[w].load(Ordering::Relaxed);
                let base = w << 6;
                while conn != 0 {
                    let b = conn.trailing_zeros() as usize;
                    conn &= conn - 1;
                    let nid = chunk.slots[base + b].nid.get();
                    if nid >= 0 {
                        out.push(nid);
                    }
                }
            }
        }
    }

    pub(crate) fn promote_nids(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nids: &[i32],
        hint: Option<(i32, Local<'_, v8::Object>)>,
    ) {
        let mut promoted_cpp = 0usize;
        for &nid in nids {
            if let Some(idx) = Self::dense_index(nid) {
                if !self.has_live_bit(idx) {
                    continue;
                }
                if self
                    .promote_cpp_dense_slot(scope, idx, nid, &mut promoted_cpp)
                    .is_some()
                {
                    continue;
                }
            }
            if !self.overflow.is_empty() {
                let hint_obj = hint.and_then(|(hnid, hobj)| (hnid == nid).then_some(hobj));
                let local_opt = match self.overflow.get(&nid) {
                    Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) => {
                        hint_obj.or_else(|| w.to_local(scope))
                    }
                    _ => continue,
                };
                if let Some(local) = local_opt {
                    self.overflow
                        .insert(nid, WrapperSlot::Strong(v8::Global::new(scope, local)));
                } else {
                    self.overflow.remove(&nid);
                    if let Some(idx) = Self::dense_index(nid) {
                        self.maybe_clear_flat_live_bit(idx);
                    }
                }
            }
        }
        if promoted_cpp > 0 {
            self.detached_cpp_count = self.detached_cpp_count.saturating_sub(promoted_cpp);
            self.sync_has_detached_cpp();
        }
    }

    pub(crate) fn demote_nids(&mut self, scope: &mut v8::PinScope<'_, '_>, nids: &[i32]) {
        if nids.is_empty() || (self.cpp_chunks.is_empty() && self.overflow.is_empty()) {
            return;
        }
        let mut demoted_cpp = false;
        let mut demoted_overflow = 0usize;
        let pg = Rc::clone(&self.pending_gc);
        let mut u_guard = if self.overflow.is_empty() {
            None
        } else {
            pg.unarmed_roots.try_borrow_mut().ok()
        };
        for &nid in nids {
            if let Some(idx) = Self::dense_index(nid) {
                if !self.has_live_bit(idx) {
                    continue;
                }
                if let Some(live) = self.demote_cpp_dense_slot(scope, idx, nid) {
                    if live {
                        demoted_cpp = true;
                    }
                    continue;
                }
            }
            if !self.overflow.is_empty() {
                let weak_opt = match self.overflow.get(&nid) {
                    Some(WrapperSlot::Strong(g)) => Some(v8::Weak::new(scope, g)),
                    _ => None,
                };
                if let Some(weak) = weak_opt {
                    self.overflow.insert(nid, WrapperSlot::Weak(weak));
                    demoted_overflow += 1;
                    if nid >= 0
                        && let Some(ref mut u) = u_guard
                    {
                        u.push(nid);
                    }
                }
            }
        }
        drop(u_guard);
        if demoted_overflow > 0 {
            self.pending_gc.note_unarmed_pushed(demoted_overflow);
        }
        if demoted_cpp || demoted_overflow > 0 {
            self.ensure_gc_sentinel(scope);
        }
    }

    /// Remove a dead weak slot for an already-freed DOM node without ever arming.
    #[inline]
    pub(in super::super) fn clear_dead_weak(&mut self, nid: i32) {
        if let Some(idx) = Self::dense_index(nid) {
            if self.has_live_bit(idx) && self.clear_dead_cpp_slot(idx, nid) {
                return;
            }
            if self.overflow.is_empty() {
                return;
            }
        }
        if matches!(
            self.overflow.get(&nid),
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) if w.is_empty()
        ) {
            self.overflow.remove(&nid);
            if let Some(idx) = Self::dense_index(nid) {
                self.maybe_clear_flat_live_bit(idx);
            }
        }
    }

    #[inline(never)]
    pub(in super::super) fn is_live_or_arm_overflow(
        &mut self,
        nid: i32,
        arm_survivors: bool,
    ) -> bool {
        let upgrade_armed = match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => return true,
            Some(WrapperSlot::Weak(w) | WrapperSlot::WeakArmed(w)) if w.is_empty() => {
                self.overflow.remove(&nid);
                if let Some(idx) = Self::dense_index(nid) {
                    self.maybe_clear_flat_live_bit(idx);
                }
                return false;
            }
            Some(WrapperSlot::WeakArmed(_)) => return true,
            Some(WrapperSlot::Weak(w)) => {
                if !arm_survivors {
                    return true;
                }
                Some(arm_weak_finalizer(&self.pending_gc, nid, w))
            }
            None => return false,
        };
        if let Some(armed) = upgrade_armed {
            self.overflow.insert(nid, WrapperSlot::WeakArmed(armed));
            return true;
        }
        false
    }

    #[inline(always)]
    pub(in super::super) fn check_dense_slot(
        &mut self,
        idx: usize,
        nid: i32,
        arm_survivors: bool,
    ) -> bool {
        if let Some(live) = self.check_cpp_slot_live(idx, nid) {
            return live;
        }
        if !self.overflow.is_empty() {
            return self.is_live_or_arm_overflow(nid, arm_survivors);
        }
        false
    }

    /// Check liveness for a pending-GC queue entry, returning
    /// `(is_live, needs_overflow_requeue)`: Oilpan `cppgc` slots never need
    /// unarmed requeueing or `WeakArmed` upgrades.
    #[inline(always)]
    pub(in super::super) fn check_pending_live_or_arm(
        &mut self,
        nid: i32,
        arm_survivors: bool,
    ) -> (bool, bool) {
        if let Some(idx) = Self::dense_index(nid) {
            if !self.has_live_bit(idx) {
                return (false, false);
            }
            if let Some(live) = self.check_cpp_slot_live(idx, nid) {
                return (live, false);
            }
            if self.overflow.is_empty() {
                return (false, false);
            }
        }
        let live = self.is_live_or_arm_overflow(nid, arm_survivors);
        (live, live && !arm_survivors)
    }

    /// True if `nid` currently maps to a live wrapper. Cleans up dead weak
    /// slots in place; upgrades surviving unarmed `Weak` to `WeakArmed` ONLY
    /// when `arm_survivors` is true (a GC cycle actually fired since last drain).
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(in super::super) fn is_live_or_arm(&mut self, nid: i32, arm_survivors: bool) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            return self.has_live_bit(idx) && self.check_dense_slot(idx, nid, arm_survivors);
        }
        self.is_live_or_arm_overflow(nid, arm_survivors)
    }

    #[inline(always)]
    fn demote_slot_action(
        scope: &mut v8::PinScope<'_, '_>,
        slot: &WrapperSlot,
    ) -> (u8, Option<v8::Weak<v8::Object>>) {
        match slot {
            WrapperSlot::Strong(g) => (1, Some(v8::Weak::new(scope, g))),
            WrapperSlot::Weak(w) => (if w.is_empty() { 0 } else { 2 }, None),
            WrapperSlot::WeakArmed(w) => (if w.is_empty() { 0 } else { 3 }, None),
        }
    }

    /// Demote `Strong` -> `Weak` for a single node `n` in place. Returns
    /// `(is_live, needs_unarmed_sentinel)` — Oilpan `cppgc` slots NEVER need
    /// an unarmed `GlobalHandles` sentinel watch (`needs_unarmed_sentinel == false`).
    #[inline(always)]
    pub(in super::super) fn demote_one_slot(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        idx: usize,
        n: i32,
        has_overflow: bool,
    ) -> (bool, bool) {
        if idx < DENSE_SLOT_CAP {
            if !self.has_live_bit(idx) {
                return (false, false);
            }
            if let Some(live) = self.demote_cpp_dense_slot(scope, idx, n) {
                return (live, false);
            }
            if !has_overflow {
                return (false, false);
            }
        }
        if has_overflow {
            let Some(slot) = self.overflow.get(&n) else {
                return (false, false);
            };
            return match Self::demote_slot_action(scope, slot) {
                (1, Some(w)) => {
                    self.overflow.insert(n, WrapperSlot::Weak(w));
                    (true, true)
                }
                (2, _) => (true, true),
                (3, _) => (true, false),
                _ => {
                    self.overflow.remove(&n);
                    if idx < DENSE_SLOT_CAP {
                        self.maybe_clear_flat_live_bit(idx);
                    }
                    (false, false)
                }
            };
        }
        (false, false)
    }

    pub(in super::super) fn strong_cpp_count(&self) -> usize {
        let mut total = 0usize;
        for &chunk_ptr in &self.cpp_chunks {
            if chunk_ptr.is_null() {
                continue;
            }
            let chunk = unsafe { &*chunk_ptr };
            for w in 0..CPP_CHUNK_WORDS {
                let m = chunk.connected_bits[w].load(Ordering::Relaxed)
                    & chunk.live_bits[w].load(Ordering::Relaxed);
                total += m.count_ones() as usize;
            }
        }
        total
    }

    #[cfg(test)]
    pub(super) fn diag_cpp_counts(&self) -> (usize, usize, usize, usize) {
        let mut strong = 0usize;
        let mut weak_live = 0usize;
        let mut weak_dead = 0usize;
        for &chunk_ptr in &self.cpp_chunks {
            if chunk_ptr.is_null() {
                continue;
            }
            let chunk = unsafe { &*chunk_ptr };
            for w in 0..CPP_CHUNK_WORDS {
                let mut live = chunk.live_bits[w].load(Ordering::Relaxed);
                let conn = chunk.connected_bits[w].load(Ordering::Relaxed);
                let base = w << 6;
                while live != 0 {
                    let b = live.trailing_zeros() as usize;
                    let bit = 1u64 << b;
                    live &= live - 1;
                    if (conn & bit) != 0 {
                        strong += 1;
                    } else if unsafe { chunk.slots[base + b].weak.is_empty() } {
                        weak_dead += 1;
                    } else {
                        weak_live += 1;
                    }
                }
            }
        }
        (
            self.cpp_chunks.len() * CPP_CHUNK_SIZE,
            strong,
            weak_live,
            weak_dead,
        )
    }

    #[cfg(test)]
    pub(super) fn diag_cpp_live_slots(
        &self,
        rv: &diting_dom::DomReadView<'_>,
        info: &mut Vec<String>,
    ) {
        for &chunk_ptr in &self.cpp_chunks {
            if chunk_ptr.is_null() || info.len() >= 16 {
                continue;
            }
            let chunk = unsafe { &*chunk_ptr };
            for w in 0..CPP_CHUNK_WORDS {
                let mut live = chunk.live_bits[w].load(Ordering::Relaxed);
                let conn = chunk.connected_bits[w].load(Ordering::Relaxed);
                let base = w << 6;
                while live != 0 && info.len() < 16 {
                    let b = live.trailing_zeros() as usize;
                    let bit = 1u64 << b;
                    live &= live - 1;
                    let slot = &chunk.slots[base + b];
                    let nid = slot.nid.get();
                    let idx = chunk.base_idx + base + b;
                    let tag = rv
                        .get(diting_dom::NodeId::new(nid as u32))
                        .map(|n| format!("{:?}(p={:?})", n.data, n.parent))
                        .unwrap_or_else(|| "FREED".to_string());
                    let kind = if (conn & bit) != 0 {
                        "S"
                    } else if unsafe { slot.weak.is_empty() } {
                        "Wd"
                    } else {
                        "Wl"
                    };
                    info.push(format!("{idx}:{nid}:{kind}:{tag}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod oilpan_dom_wrapper_tests {
    use super::*;
    use crate::dom_wrapper::{
        DOM_BRAND_ELEMENT, DOM_BRAND_HTML, build_dom_obj_template, drain_pending_gc,
        with_fast_realm, wrapper_demote_and_reclaim_subtrees, wrapper_get, wrapper_insert_strong,
    };
    use diting_dom::diting_html5ever::LocalName;
    use diting_dom::{DomTree, NodeData};
    use diting_runtime::vm::{SharedIsolate, Vm};

    fn boot_full_dom_vm() -> (Vm, DomTree) {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom.new_plain_html_element(LocalName::from("html"), false);
        let head = dom.new_plain_html_element(LocalName::from("head"), false);
        let body = dom.new_plain_html_element(LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        let doc = crate::Document::new();
        doc.set_url("https://oilpan.test/index.html");
        crate::set_document_ref(&vm, doc);
        crate::set_dom_tree(&mut vm, Some(dom.clone()));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        (vm, dom)
    }

    fn force_gc_and_drain(vm: &mut Vm, rounds: usize) {
        for _ in 0..rounds {
            vm.with_scope(|scope| {
                diting_runtime::vm::perform_current_microtask_checkpoint(scope);
                scope.low_memory_notification();
                let _ = drain_pending_gc(scope);
            });
        }
    }

    #[test]
    fn oilpan_detached_dom_identity_and_expando_survive_gc() {
        let (mut vm, dom) = boot_full_dom_vm();
        let baseline = dom.len();

        let res = vm
            .eval_string(
                r#"
                (() => {
                    const p = document.createElement('div');
                    document.body.appendChild(p);
                    p.innerHTML = '<section><span id="s"><b>hello</b></span></section>';
                    const sec = p.firstChild;
                    const sp = sec.firstChild;
                    const b = sp.firstChild;
                    sec.expando = 42;
                    sp.expando = 'keep-me';
                    b.marker = { v: 99 };
                    globalThis.__p = p;
                    globalThis.__heldSpan = sp;
                    globalThis.__heldB = b;
                    // Detach entire subtree from connected document.
                    p.innerHTML = '';
                    return sec.childNodes.length === 1 && sp.parentNode === sec;
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "true");

        // Verify zero WeakArmed handles and that held detached wrapper carries TAG_DOM_NODE.
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, "__heldSpan").unwrap();
            let sp = Local::<v8::Object>::try_from(g.get(scope, k.into()).unwrap()).unwrap();
            assert!(
                unsafe { cppgc_bridge::unwrap::<TAG_DOM_NODE, DomNodeCppObj>(scope, sp) }.is_some(),
                "DOM element must wrap TAG_DOM_NODE on CppHeap"
            );
            let diag =
                with_fast_realm(scope, |st| st.dom_wrappers.borrow().diag_summary()).unwrap();
            assert_eq!(diag.4, 0, "Oilpan demotion must never create WeakArmed");
        });

        // Full GC while `__heldSpan` & `__heldB` are rooted in JS.
        force_gc_and_drain(&mut vm, 4);

        let after_gc = vm
            .eval_string(
                r#"
                (() => {
                    const sp = globalThis.__heldSpan;
                    const b = globalThis.__heldB;
                    if (sp.expando !== 'keep-me') return 'lost-sp-expando';
                    if (b.marker.v !== 99) return 'lost-b-marker';
                    if (sp.firstChild !== b) return 'identity-mismatch-firstChild';
                    if (b.parentNode !== sp) return 'identity-mismatch-parentNode';
                    if (sp.parentNode === null) return 'detached-parent-freed-prematurely';
                    if (sp.parentNode.tagName !== 'SECTION') return 'wrong-parent-tag';
                    if (sp.parentNode.parentNode !== null) return 'parent-still-connected';
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(after_gc, "ok");

        // Drop JS references to detached subtree -> Oilpan sweep must reclaim every detached node!
        vm.eval_string("globalThis.__heldSpan = null; globalThis.__heldB = null;")
            .unwrap();
        force_gc_and_drain(&mut vm, 4);
        // Only `p` (1 node) remains added to `document.body`.
        assert_eq!(
            dom.len(),
            baseline + 1,
            "detached subtree must fully reclaim once JS drops all references"
        );
    }

    #[test]
    fn oilpan_detached_dom_listener_cycle_reclamation_bounded_nodes() {
        let (mut vm, dom) = boot_full_dom_vm();
        let baseline = dom.len();

        vm.eval_string(
            r#"
            globalThis.__container = document.createElement('div');
            document.body.appendChild(globalThis.__container);
            globalThis.__clicks = 0;
            "#,
        )
        .unwrap();

        let mut peak_nodes = 0usize;
        for round in 0..40 {
            let ok = vm
                .eval_string(
                    r#"
                    (() => {
                        const c = globalThis.__container;
                        let html = '<ul>';
                        for (let i = 0; i < 15; i++) {
                            html += '<li data-id="' + i + '"><div class="view"><input type="checkbox"><label>Item ' + i + '</label><button class="destroy"></button></div></li>';
                        }
                        html += '</ul>';
                        c.innerHTML = html;
                        const ul = c.firstChild;
                        const btns = ul.getElementsByTagName('button');
                        const lis = ul.getElementsByTagName('li');
                        for (let i = 0; i < btns.length; i++) {
                            const btn = btns[i];
                            const li = lis[i];
                            // Self-referential JS <-> DomNodeCppObj <-> ListenerStoreCppObj <-> closure cycle!
                            btn.addEventListener('click', () => {
                                globalThis.__clicks += 1;
                                return btn.parentNode === li.firstChild;
                            });
                            li.addEventListener('custom', () => ({ li, btn, ul }));
                        }
                        btns[0].dispatchEvent(new Event('click'));
                        c.innerHTML = '';
                        return true;
                    })()
                    "#,
                )
                .unwrap();
            assert_eq!(ok, "true");
            if round % 5 == 4 {
                force_gc_and_drain(&mut vm, 2);
            }
            peak_nodes = peak_nodes.max(dom.len());
        }

        let clicks = vm.eval_string("String(globalThis.__clicks)").unwrap();
        assert_eq!(clicks, "40", "listeners on Oilpan DOM nodes must fire");

        force_gc_and_drain(&mut vm, 4);
        let (diag, final_nodes) = vm.with_scope(|scope| {
            let d = with_fast_realm(scope, |st| st.dom_wrappers.borrow().diag_summary()).unwrap();
            (d, dom.len())
        });
        assert_eq!(
            diag.4, 0,
            "zero WeakArmed across 40 cyclic innerHTML rounds"
        );
        assert_eq!(diag.3, 0, "zero dead weak slots after GC drain");
        assert!(
            peak_nodes < baseline + 2500,
            "live DomTree nodes must stay bounded across cyclic listener churn (peak={peak_nodes})"
        );
        assert_eq!(
            final_nodes,
            baseline + 1,
            "all cyclic detached DOM nodes + listeners must reclaim cleanly (baseline={baseline}, final={final_nodes})"
        );
    }

    #[test]
    fn oilpan_repromotion_connected_detached_gc_reattached_gc_preserves_identity() {
        let (mut vm, _dom) = boot_full_dom_vm();

        let setup = vm
            .eval_string(
                r#"
                (() => {
                    const el = document.createElement('div');
                    const child = document.createElement('span');
                    el.appendChild(child);
                    document.body.appendChild(el);
                    el.expando = 'survived-repromote';
                    child.expando = 'child-survived';
                    globalThis.__hits = 0;
                    el.addEventListener('ping', () => { globalThis.__hits += 1; });
                    globalThis.__held = el;
                    globalThis.__heldChild = child;
                    // Connected -> Detached
                    el.remove();
                    return 'detached';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup, "detached");

        // Full GC while detached (held in JS).
        force_gc_and_drain(&mut vm, 4);

        // Re-attach into connected document (`promote_nids` via Oilpan `Member::set`!)
        // and drop ALL JS references so ONLY `DomWrapperStoreCppObj::strong` keeps them alive!
        let reattached = vm
            .eval_string(
                r#"
                (() => {
                    const el = globalThis.__held;
                    const ch = globalThis.__heldChild;
                    if (el.expando !== 'survived-repromote' || ch.expando !== 'child-survived') {
                        return 'lost-while-detached';
                    }
                    document.body.appendChild(el);
                    globalThis.__held = null;
                    globalThis.__heldChild = null;
                    return 'reattached';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(reattached, "reattached");

        // Full GC while connected with ZERO JS references!
        force_gc_and_drain(&mut vm, 4);

        let verify = vm
            .eval_string(
                r#"
                (() => {
                    const el = document.body.lastChild;
                    if (!el || el.expando !== 'survived-repromote') return 'lost-el-after-repromote';
                    if (!el.firstChild || el.firstChild.expando !== 'child-survived') return 'lost-child-after-repromote';
                    el.dispatchEvent(new Event('ping'));
                    if (globalThis.__hits !== 1) return 'lost-listener-hits=' + globalThis.__hits;
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(verify, "ok");
    }

    #[test]
    fn oilpan_multiple_listeners_non_dom_event_targets_and_pre_insert_migration() {
        let (mut vm, dom) = boot_full_dom_vm();

        // 1. Multiple listeners on Oilpan-wrapped DOM node + Window + EventTarget + AbortController.
        let out = vm
            .eval_string(
                r#"
                (() => {
                    const log = [];
                    const el = document.createElement('button');
                    document.body.appendChild(el);
                    const ac = new AbortController();
                    el.addEventListener('tap', () => log.push('cap'), true);
                    el.addEventListener('tap', () => log.push('once'), { once: true });
                    el.addEventListener('tap', () => log.push('sig'), { signal: ac.signal });
                    el.onclick = () => log.push('onclick');

                    el.dispatchEvent(new Event('tap'));
                    ac.abort();
                    el.dispatchEvent(new Event('tap'));
                    el.dispatchEvent(new Event('click'));

                    // Non-DOM EventTargets: Window, EventTarget, AbortSignal
                    let winHits = 0;
                    const onWin = () => { winHits++; };
                    window.addEventListener('w-ev', onWin);
                    window.dispatchEvent(new Event('w-ev'));
                    window.removeEventListener('w-ev', onWin);
                    window.dispatchEvent(new Event('w-ev'));

                    const et = new EventTarget();
                    let etHits = 0;
                    et.addEventListener('e', () => { etHits++; });
                    et.dispatchEvent(new Event('e'));

                    const ac2 = new AbortController();
                    let abHits = 0;
                    ac2.signal.addEventListener('abort', () => { abHits++; });
                    ac2.abort();

                    if (log.join(',') !== 'cap,once,sig,cap,onclick') return 'dom-log=' + log.join(',');
                    if (winHits !== 1 || etHits !== 1 || abHits !== 1) {
                        return 'nondom=' + winHits + ',' + etHits + ',' + abHits;
                    }
                    globalThis.__domBtn = el;
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "ok");

        // Verify DOM node used `TAG_DOM_NODE` + `dom_node.listeners` with ZERO `diting#et-listeners` private slot!
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, "__domBtn").unwrap();
            let btn = Local::<v8::Object>::try_from(g.get(scope, k.into()).unwrap()).unwrap();
            let dom_node =
                unsafe { cppgc_bridge::unwrap::<TAG_DOM_NODE, DomNodeCppObj>(scope, btn) }
                    .expect("DOM button wraps TAG_DOM_NODE");
            assert!(
                unsafe { dom_node.as_ref().listeners.get_ptr::<OpaqueGcObj>() }.is_some(),
                "listeners must be stored inside DomNodeCppObj::listeners"
            );
            let priv_k_str = v8::String::new(scope, "diting#et-listeners").unwrap();
            let priv_k = v8::Private::for_api(scope, Some(priv_k_str));
            assert!(
                btn.get_private(scope, priv_k)
                    .is_none_or(|v| v.is_undefined()),
                "Oilpan DOM node must not allocate diting#et-listeners private slot"
            );
        });

        // 2. Pre-insert listener migration: addEventListener BEFORE wrapper_insert_strong.
        let extra_node = dom.new_plain_html_element(LocalName::from("div"), false);
        dom.append_child(dom.document(), extra_node);
        let extra_nid = extra_node.raw() as i32;
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let et_k = v8::String::new(scope, "EventTarget").unwrap();
            let et_ctor =
                Local::<v8::Object>::try_from(g.get(scope, et_k.into()).unwrap()).unwrap();
            let pk = v8::String::new(scope, "prototype").unwrap();
            let et_proto =
                Local::<v8::Object>::try_from(et_ctor.get(scope, pk.into()).unwrap()).unwrap();
            let (tmpl, _af) = build_dom_obj_template(scope, et_proto).unwrap();
            let pre_el = crate::dom_wrapper::alloc_dom_node_from_template(
                scope,
                tmpl,
                extra_nid,
                DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
            )
            .unwrap();
            let kp = v8::String::new(scope, "__preEl").unwrap();
            g.set(scope, kp.into(), pre_el.into());
        });
        // Register listener BEFORE `pre_el` is in `DomWrapperTable` (uses TAG_EVENT_TARGET_LISTENERS).
        vm.eval_string(
            "globalThis.__preHits = 0; __preEl.addEventListener('pre', () => { globalThis.__preHits += 1; });",
        )
        .unwrap();
        // Now insert into `DomWrapperTable` -> migrates TAG_EVENT_TARGET_LISTENERS into DomNodeCppObj::listeners!
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let kp = v8::String::new(scope, "__preEl").unwrap();
            let pre_el = Local::<v8::Object>::try_from(g.get(scope, kp.into()).unwrap()).unwrap();
            wrapper_insert_strong(scope, extra_nid, pre_el);
            assert!(
                unsafe { cppgc_bridge::unwrap::<TAG_DOM_NODE, DomNodeCppObj>(scope, pre_el) }
                    .is_some()
            );
            assert!(wrapper_get(scope, extra_nid).is_some_and(|w| w.strict_equals(pre_el.into())));
        });
        force_gc_and_drain(&mut vm, 3);
        assert_eq!(
            vm.eval_string("__preEl.dispatchEvent(new Event('pre')); String(globalThis.__preHits)")
                .unwrap(),
            "1",
            "pre-insert listeners must survive migration into DomNodeCppObj::listeners + GC"
        );
    }

    #[test]
    fn oilpan_mixed_cppgc_and_form_proxy_subtree_and_shared_isolate_teardown() {
        // 1. Mixed cppgc (`<div>`) + overflow Proxy (`<form>`) detached subtree.
        let (mut vm, dom) = boot_full_dom_vm();
        let baseline = dom.len();
        let setup = vm
            .eval_string(
                r#"
                (() => {
                    const host = document.createElement('div');
                    document.body.appendChild(host);
                    host.innerHTML = '<div><form id="f"><input name="q"></form></div>';
                    const wrapDiv = host.firstChild;
                    const form = wrapDiv.firstChild;
                    form.expando = 'form-alive';
                    globalThis.__host = host;
                    globalThis.__heldForm = form;
                    host.innerHTML = '';
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup, "ok");
        force_gc_and_drain(&mut vm, 4);
        assert_eq!(
            vm.eval_string(
                "globalThis.__heldForm.expando + ':' + globalThis.__heldForm.parentNode.tagName"
            )
            .unwrap(),
            "form-alive:DIV"
        );
        vm.eval_string("globalThis.__heldForm = null;").unwrap();
        force_gc_and_drain(&mut vm, 4);
        assert_eq!(
            dom.len(),
            baseline + 1,
            "mixed cppgc + form-proxy detached subtree must reclaim completely"
        );

        // 2. SharedIsolate multi-context disposal with live + detached DomNodeCppObjs (zero UAF!).
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(Rc::clone(&shared));
        let mut vm_b = Vm::new_in_shared_isolate(Rc::clone(&shared));
        let dom_a = DomTree::new();
        let dom_b = DomTree::new();
        crate::set_dom_tree(&mut vm_a, Some(dom_a.clone()));
        crate::set_dom_tree(&mut vm_b, Some(dom_b.clone()));

        vm_a.with_scope(|scope| {
            let proto = v8::Object::new(scope);
            let (tmpl, _af) = build_dom_obj_template(scope, proto).unwrap();
            let mut nids = Vec::new();
            for _ in 0..32 {
                let id = dom_a.new_node(NodeData::DocumentFragment);
                let nid = id.raw() as i32;
                let obj = crate::dom_wrapper::alloc_dom_node_from_template(
                    scope,
                    tmpl,
                    nid,
                    DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
                )
                .unwrap();
                wrapper_insert_strong(scope, nid, obj);
                nids.push(nid);
            }
            // Demote half, leave half connected, then drop `vm_a` BEFORE GC!
            wrapper_demote_and_reclaim_subtrees(scope, &nids[..16]);
        });
        drop(vm_a);

        // Context B populates its own Oilpan DOM wrappers and forces full GCs
        // sweeping Context A's orphaned `DomWrapperStoreCppObj` & `DomNodeCppObj`s.
        vm_b.with_scope(|scope| {
            let proto = v8::Object::new(scope);
            let (tmpl, _af) = build_dom_obj_template(scope, proto).unwrap();
            let id = dom_b.new_node(NodeData::DocumentFragment);
            let nid = id.raw() as i32;
            let obj = crate::dom_wrapper::alloc_dom_node_from_template(
                scope,
                tmpl,
                nid,
                DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
            )
            .unwrap();
            wrapper_insert_strong(scope, nid, obj);
            for _ in 0..4 {
                scope.low_memory_notification();
            }
            assert!(
                wrapper_get(scope, nid).is_some(),
                "Context B Oilpan wrapper must survive Context A teardown + GC"
            );
        });
        assert_eq!(vm_b.eval_string("21 * 2").unwrap(), "42");
        drop(vm_b);
        drop(shared);
    }
}
