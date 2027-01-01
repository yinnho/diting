//! Native `v8::cppgc` (Oilpan) `EventTarget` listener store (`ListenerStoreCppObj`).
//!
//! Replaces V8 JS-heap listener storage (`{ type -> [entry_arr, ...] }`,
//! 9-element entry JS `Array`s, and the `diting#et-order` `v8::Map`) with an
//! Oilpan-managed intrusive linked graph:
//!
//!   `ListenerStoreCppObj` -> `TypeBucketCppObj` (list) -> `ListenerEntryCppObj` (list)
//!
//! # Attachment Strategy
//! - Packed native DOM nodes (`!target.is_proxy() && dom_node_brand_fast(target).is_some()`):
//!   attached directly via `v8::Object::wrap::<TAG_EVENT_TARGET_LISTENERS, _>`
//!   (empirically orthogonal to `InternalField(0/1)` in V8 158) — zero
//!   `v8::Private` lookup on `addEventListener`, `removeEventListener`, and
//!   `dispatchEvent`.
//! - All other targets (`Window`, `WindowProxy`, `MessagePort`, `BroadcastChannel`,
//!   `EventTarget`, `AbortSignal`, `XHR`, `Object.create(EventTarget.prototype)`,
//!   etc.): wrapped in a cached `ObjectTemplate(1)` holder stored under
//!   `diting#et-listeners`, preserving external `priv_delete` cleanup
//!   (`clear_window_proxy_listeners`, `iframe_cleanup_extra.rs`) and guaranteeing
//!   no `EventTarget` subclass can have another `CppHeapPointerTag` clobbered.
//!
//! # Concurrent-Marking & Re-entrancy Safety
//! V8 158's default `CppHeap` uses `MarkingType::kIncrementalAndConcurrent`.
//! `GarbageCollected::trace` touches ONLY `MemberSlot` (`cppgc::Member` with
//! atomic reads + write barriers) and `TracedSlot` (`v8::TracedReference` with
//! thread-safe trace + write barriers) — never a reallocatable Rust `Vec`.
//!
//! During active `dispatchEvent` (`dispatch_depth > 0`), removed entries are
//! marked `F_REMOVED` and left linked in their `TypeBucketCppObj` until
//! `dispatch_depth` returns to `0`. Every snapshot entry pointer stays strongly
//! reachable from `ListenerStoreHandle::root` (a stack-rooted `Local<v8::Object>`)
//! even if user JS removes listeners and triggers a full GC mid-dispatch.

use std::cell::Cell;
use std::ffi::CStr;
use std::marker::PhantomData;
use std::ptr::NonNull;

use diting_runtime::vm::cppgc_bridge::{
    self, MemberSlot, TAG_DOM_NODE, TAG_EVENT_TARGET_LISTENERS, TracedSlot,
};
use v8::Local;

use super::ev_priv_fast;
use crate::webidl::dom::event_hooks::PathTargetKind;

// ---- packed listener flags -----------------------------------------------

pub(in crate::native) const F_CAPTURE: u16 = 1 << 0;
pub(in crate::native) const F_PASSIVE: u16 = 1 << 1;
pub(in crate::native) const F_ONCE: u16 = 1 << 2;
pub(in crate::native) const F_REMOVED: u16 = 1 << 3;
pub(in crate::native) const F_HAS_INC: u16 = 1 << 4;
pub(in crate::native) const F_ON_PROP: u16 = 1 << 5;

pub(in crate::native) use crate::realm_state::{bump_listener_mut_epoch, listener_mut_epoch};

#[inline]
fn sync_dom_listener_bit(
    scope: &mut v8::PinScope<'_, '_>,
    store_root: Local<'_, v8::Object>,
    has_any: bool,
) {
    if !store_root.is_proxy()
        && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, store_root)
    {
        crate::dom_wrapper::set_node_listener_bit(scope, nid, has_any);
    }
}

#[inline(always)]
fn dup_ptr<T: v8::cppgc::GarbageCollected>(p: &v8::cppgc::UnsafePtr<T>) -> v8::cppgc::UnsafePtr<T> {
    // SAFETY: `p` is already a non-null stack-pinned `UnsafePtr<T>`.
    unsafe { v8::cppgc::UnsafePtr::new(p).unwrap_unchecked() }
}

// ---- lossless DOMString event-type key -----------------------------------

/// Immutable event type key owned by a [`TypeBucketCppObj`].
/// Not accessed by `GarbageCollected::trace`.
pub(in crate::native) enum EventTypeKey {
    /// Lossless UTF-8 (all ASCII, Latin-1, and well-formed UTF-16 strings).
    Utf8(String),
    /// Exact UTF-16 code units (allocated only when the JS string contains lone surrogates).
    Utf16(Vec<u16>),
}

impl EventTypeKey {
    #[inline]
    pub(in crate::native) fn matches(&self, other: EventTypeRef<'_>) -> bool {
        match (self, other) {
            (Self::Utf8(a), EventTypeRef::Utf8(b)) => a == b,
            (Self::Utf16(a), EventTypeRef::Utf16(b)) => a.as_slice() == b,
            _ => false,
        }
    }

    #[inline]
    pub(in crate::native) fn to_v8_string<'a>(
        &self,
        scope: &mut v8::PinScope<'a, '_>,
    ) -> Local<'a, v8::String> {
        match self {
            Self::Utf8(s) => v8::String::new(scope, s).unwrap(),
            Self::Utf16(u) => {
                v8::String::new_from_two_byte(scope, u, v8::NewStringType::Normal).unwrap()
            }
        }
    }
}

/// Borrowed zero-allocation lookup key for bucket queries.
#[derive(Clone, Copy)]
pub(in crate::native) enum EventTypeRef<'a> {
    Utf8(&'a str),
    Utf16(&'a [u16]),
}

impl<'a> EventTypeRef<'a> {
    #[inline]
    fn to_owned_key(self) -> EventTypeKey {
        match self {
            Self::Utf8(s) => EventTypeKey::Utf8(s.to_owned()),
            Self::Utf16(u) => EventTypeKey::Utf16(u.to_vec()),
        }
    }

    #[inline]
    pub(in crate::native) fn as_str(self) -> Option<&'a str> {
        match self {
            Self::Utf8(s) => Some(s),
            Self::Utf16(_) => None,
        }
    }

    #[inline]
    pub(in crate::native) fn to_v8_string<'s>(
        self,
        scope: &mut v8::PinScope<'s, '_>,
    ) -> Local<'s, v8::String> {
        match self {
            Self::Utf8(s) => v8::String::new(scope, s).unwrap(),
            Self::Utf16(u) => {
                v8::String::new_from_two_byte(scope, u, v8::NewStringType::Normal).unwrap()
            }
        }
    }
}

/// Stack-backed event-type decoder (zero heap allocations for <= 64-byte ASCII).
pub(in crate::native) enum EventTypeBuf {
    Ascii([u8; 64], usize),
    Utf8(String),
    Utf16(Vec<u16>),
}

impl EventTypeBuf {
    /// Decode a V8 one-byte (Latin-1) slice from `FastApiOneByteString`.
    #[inline]
    pub(in crate::native) fn from_one_byte(bytes: &[u8]) -> Self {
        if bytes.is_ascii() {
            if bytes.len() <= 64 {
                let mut buf = [0u8; 64];
                buf[..bytes.len()].copy_from_slice(bytes);
                return Self::Ascii(buf, bytes.len());
            }
            // SAFETY: `bytes.is_ascii()` guarantees valid UTF-8.
            let s = unsafe { std::str::from_utf8_unchecked(bytes) };
            return Self::Utf8(s.to_owned());
        }
        let s: String = bytes.iter().map(|&b| b as char).collect();
        Self::Utf8(s)
    }

    /// Decode any `v8::String` losslessly (ASCII fast path uses zero heap allocs).
    #[inline]
    pub(in crate::native) fn from_v8_str(isolate: &v8::Isolate, s: Local<'_, v8::String>) -> Self {
        let len = s.length();
        if s.is_onebyte() {
            if len <= 64 {
                let mut buf = [0u8; 64];
                if len > 0 {
                    s.write_one_byte_v2(isolate, 0, &mut buf[..len], v8::WriteFlags::empty());
                }
                if buf[..len].is_ascii() {
                    return Self::Ascii(buf, len);
                }
                let st: String = buf[..len].iter().map(|&b| b as char).collect();
                return Self::Utf8(st);
            }
            let mut raw = vec![0u8; len];
            s.write_one_byte_v2(isolate, 0, &mut raw, v8::WriteFlags::empty());
            if raw.is_ascii() {
                // SAFETY: `raw.is_ascii()` guarantees valid UTF-8.
                return Self::Utf8(unsafe { String::from_utf8_unchecked(raw) });
            }
            return Self::Utf8(raw.into_iter().map(|b| b as char).collect());
        }
        let mut u16s = vec![0u16; len];
        if len > 0 {
            s.write_v2(isolate, 0, &mut u16s, v8::WriteFlags::empty());
        }
        match String::from_utf16(&u16s) {
            Ok(st) => Self::Utf8(st),
            Err(_) => Self::Utf16(u16s),
        }
    }

    #[inline]
    pub(in crate::native) fn as_ref(&self) -> EventTypeRef<'_> {
        match self {
            Self::Ascii(buf, len) => {
                // SAFETY: `Self::Ascii` only stores ASCII bytes.
                EventTypeRef::Utf8(unsafe { std::str::from_utf8_unchecked(&buf[..*len]) })
            }
            Self::Utf8(s) => EventTypeRef::Utf8(s.as_str()),
            Self::Utf16(u) => EventTypeRef::Utf16(u.as_slice()),
        }
    }

    #[inline]
    pub(in crate::native) fn as_str(&self) -> Option<&str> {
        self.as_ref().as_str()
    }
}

// ---- Oilpan CppHeap graph types ------------------------------------------

pub(in crate::native) struct ListenerEntryCppObj {
    cb: TracedSlot<v8::Value>,
    incumbent: TracedSlot<v8::Value>,
    flags: Cell<u16>,
    iso_world: Cell<i32>,
    id: u64,
    next: MemberSlot<ListenerEntryCppObj>,
}

// SAFETY: Every `TracedSlot` and `MemberSlot` is traced; no non-atomic
// container is read during `trace`.
unsafe impl v8::cppgc::GarbageCollected for ListenerEntryCppObj {
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        visitor.trace(&self.cb);
        visitor.trace(&self.incumbent);
        visitor.trace(&self.next);
    }

    fn get_name(&self) -> &'static CStr {
        c"DitingEventListenerEntry"
    }
}

pub(in crate::native) struct TypeBucketCppObj {
    ty: EventTypeKey,
    live_count: Cell<u32>,
    order_seq: Cell<u64>,
    head: MemberSlot<ListenerEntryCppObj>,
    tail: MemberSlot<ListenerEntryCppObj>,
    next: MemberSlot<TypeBucketCppObj>,
}

// SAFETY: Every `MemberSlot` is traced; immutable `ty` holds no GC pointers.
unsafe impl v8::cppgc::GarbageCollected for TypeBucketCppObj {
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        visitor.trace(&self.head);
        visitor.trace(&self.tail);
        visitor.trace(&self.next);
    }

    fn get_name(&self) -> &'static CStr {
        c"DitingEventTypeBucket"
    }
}

pub(in crate::native) struct ListenerStoreCppObj {
    head: MemberSlot<TypeBucketCppObj>,
    tail: MemberSlot<TypeBucketCppObj>,
    total_live: Cell<u32>,
    dispatch_depth: Cell<u32>,
    needs_compact: Cell<bool>,
    next_order: Cell<u64>,
    next_entry_id: Cell<u64>,
}

// SAFETY: Every `MemberSlot` is traced; scalar counters hold no GC pointers.
unsafe impl v8::cppgc::GarbageCollected for ListenerStoreCppObj {
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        visitor.trace(&self.head);
        visitor.trace(&self.tail);
    }

    fn get_name(&self) -> &'static CStr {
        c"DitingEventListenerStore"
    }
}

impl ListenerStoreCppObj {
    #[inline]
    fn new() -> Self {
        Self {
            head: MemberSlot::empty(),
            tail: MemberSlot::empty(),
            total_live: Cell::new(0),
            dispatch_depth: Cell::new(0),
            needs_compact: Cell::new(false),
            next_order: Cell::new(1),
            next_entry_id: Cell::new(1),
        }
    }

    #[inline]
    fn alloc_order(&self) -> u64 {
        let seq = self.next_order.get();
        self.next_order.set(seq.wrapping_add(1));
        seq
    }

    #[inline]
    fn alloc_entry_id(&self) -> u64 {
        let id = self.next_entry_id.get();
        self.next_entry_id.set(id.wrapping_add(1));
        id
    }

    /// Unlink all `F_REMOVED` entries and empty buckets when no dispatch is
    /// active on this store.
    fn compact(&self, isolate: &v8::Isolate) {
        if self.dispatch_depth.get() != 0 || !self.needs_compact.get() {
            return;
        }
        self.needs_compact.set(false);
        let mut new_b_head: Option<v8::cppgc::UnsafePtr<TypeBucketCppObj>> = None;
        let mut new_b_tail: Option<v8::cppgc::UnsafePtr<TypeBucketCppObj>> = None;

        // SAFETY: `self` is rooted while caller holds a live `ListenerStoreHandle`;
        // all `UnsafePtr`s remain strictly on the stack.
        let mut cur_b = unsafe { self.head.get_ptr() };
        while let Some(b_ptr) = cur_b {
            let b = unsafe { b_ptr.as_ref() };
            let next_b = unsafe { b.next.get_ptr() };

            let mut new_e_head: Option<v8::cppgc::UnsafePtr<ListenerEntryCppObj>> = None;
            let mut new_e_tail: Option<v8::cppgc::UnsafePtr<ListenerEntryCppObj>> = None;
            let mut cur_e = unsafe { b.head.get_ptr() };
            while let Some(e_ptr) = cur_e {
                let e = unsafe { e_ptr.as_ref() };
                let next_e = unsafe { e.next.get_ptr() };
                if (e.flags.get() & F_REMOVED) == 0 {
                    if let Some(ref t) = new_e_tail {
                        unsafe { t.as_ref() }.next.set(isolate, &e_ptr);
                    } else {
                        new_e_head = Some(dup_ptr(&e_ptr));
                    }
                    new_e_tail = Some(e_ptr);
                }
                cur_e = next_e;
            }
            if let Some(ref t) = new_e_tail {
                unsafe { t.as_ref() }.next.clear(isolate);
                b.head.set_opt(isolate, new_e_head.as_ref());
                b.tail.set(isolate, t);
                if let Some(ref bt) = new_b_tail {
                    unsafe { bt.as_ref() }.next.set(isolate, &b_ptr);
                } else {
                    new_b_head = Some(dup_ptr(&b_ptr));
                }
                new_b_tail = Some(b_ptr);
            } else {
                b.head.clear(isolate);
                b.tail.clear(isolate);
            }
            cur_b = next_b;
        }
        if let Some(ref bt) = new_b_tail {
            unsafe { bt.as_ref() }.next.clear(isolate);
        }
        self.head.set_opt(isolate, new_b_head.as_ref());
        self.tail.set_opt(isolate, new_b_tail.as_ref());
    }
}

// ---- stack-pinned handles ------------------------------------------------

/// Stack-pinned handle to a `ListenerEntryCppObj`.
/// Valid while its owning [`ListenerStoreHandle::root`] is rooted in `'a` and
/// either no compaction runs or a [`DispatchDepthGuard`] is held.
pub(in crate::native) struct ListenerEntryHandle<'a> {
    ptr: NonNull<ListenerEntryCppObj>,
    _scope: PhantomData<&'a ()>,
}

impl Clone for ListenerEntryHandle<'_> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for ListenerEntryHandle<'_> {}

impl<'a> ListenerEntryHandle<'a> {
    #[inline]
    fn from_ptr(ptr: v8::cppgc::UnsafePtr<ListenerEntryCppObj>) -> Self {
        // SAFETY: Oilpan objects are non-moving; lifetime `'a` binds to active HandleScope.
        Self {
            ptr: NonNull::from(unsafe { ptr.as_ref() }),
            _scope: PhantomData,
        }
    }

    #[inline]
    fn as_ref(self) -> &'a ListenerEntryCppObj {
        // SAFETY: Owning store root is pinned in `'a` and entry stays linked
        // while any `DispatchDepthGuard` is active.
        unsafe { self.ptr.as_ref() }
    }

    #[inline]
    pub(in crate::native) fn flags(self) -> u16 {
        self.as_ref().flags.get()
    }

    #[inline]
    pub(in crate::native) fn is_removed(self) -> bool {
        (self.flags() & F_REMOVED) != 0
    }

    #[inline]
    pub(in crate::native) fn is_capture(self) -> bool {
        (self.flags() & F_CAPTURE) != 0
    }

    #[inline]
    pub(in crate::native) fn is_passive(self) -> bool {
        (self.flags() & F_PASSIVE) != 0
    }

    #[inline]
    pub(in crate::native) fn is_once(self) -> bool {
        (self.flags() & F_ONCE) != 0
    }

    #[inline]
    pub(in crate::native) fn has_incumbent(self) -> bool {
        (self.flags() & F_HAS_INC) != 0
    }

    #[inline]
    pub(in crate::native) fn is_on_prop(self) -> bool {
        (self.flags() & F_ON_PROP) != 0
    }

    #[inline]
    pub(in crate::native) fn iso_world(self) -> i32 {
        self.as_ref().iso_world.get()
    }

    #[inline]
    pub(in crate::native) fn cb<'s>(
        self,
        scope: &v8::PinScope<'s, '_>,
    ) -> Option<Local<'s, v8::Value>> {
        self.as_ref().cb.get(scope)
    }

    #[inline]
    pub(in crate::native) fn incumbent<'s>(
        self,
        scope: &v8::PinScope<'s, '_>,
    ) -> Option<Local<'s, v8::Value>> {
        if self.has_incumbent() {
            self.as_ref().incumbent.get(scope)
        } else {
            None
        }
    }
}

/// Stack-pinned handle to a `ListenerStoreCppObj` together with the rooted V8
/// wrapper (`target` for direct-wrapped DOM nodes or the `ObjectTemplate(1)`
/// holder for non-DOM targets) that keeps the Oilpan graph alive across GC.
pub(in crate::native) struct ListenerStoreHandle<'a> {
    /// Intentionally held to root the V8 API wrapper in HandleScope `'a` so
    /// Oilpan keeps `ptr` and all linked buckets/entries alive across GC.
    _root: Local<'a, v8::Object>,
    ptr: NonNull<ListenerStoreCppObj>,
}

impl Clone for ListenerStoreHandle<'_> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for ListenerStoreHandle<'_> {}

impl<'a> ListenerStoreHandle<'a> {
    #[inline]
    fn from_ptr(
        root: Local<'a, v8::Object>,
        ptr: v8::cppgc::UnsafePtr<ListenerStoreCppObj>,
    ) -> Self {
        // SAFETY: Oilpan objects are non-moving; `root` pins the wrapper in `'a`.
        Self {
            _root: root,
            ptr: NonNull::from(unsafe { ptr.as_ref() }),
        }
    }

    #[inline]
    fn as_ref(self) -> &'a ListenerStoreCppObj {
        // SAFETY: `self.root` is a live `Local<'a, v8::Object>` in the current HandleScope.
        unsafe { self.ptr.as_ref() }
    }

    #[inline]
    pub(in crate::native) fn total_live(self) -> u32 {
        self.as_ref().total_live.get()
    }

    #[inline]
    pub(in crate::native) fn find_bucket(
        self,
        ty: EventTypeRef<'_>,
    ) -> Option<TypeBucketHandle<'a>> {
        let store = self.as_ref();
        // SAFETY: `self.root` pins `store`; `cur` stays strictly on the stack.
        let mut cur = unsafe { store.head.get_ptr() };
        while let Some(b_ptr) = cur {
            let b = unsafe { b_ptr.as_ref() };
            if b.ty.matches(ty) {
                return Some(TypeBucketHandle {
                    store: self,
                    ptr: NonNull::from(b),
                });
            }
            cur = unsafe { b.next.get_ptr() };
        }
        None
    }

    fn get_or_create_bucket(
        self,
        scope: &mut v8::PinScope<'a, '_>,
        ty: EventTypeRef<'_>,
    ) -> Option<TypeBucketHandle<'a>> {
        if let Some(b) = self.find_bucket(ty) {
            return Some(b);
        }
        let store = self.as_ref();
        let order_seq = store.alloc_order();
        let b_ptr = cppgc_bridge::alloc(
            scope,
            TypeBucketCppObj {
                ty: ty.to_owned_key(),
                live_count: Cell::new(0),
                order_seq: Cell::new(order_seq),
                head: MemberSlot::empty(),
                tail: MemberSlot::empty(),
                next: MemberSlot::empty(),
            },
        )?;
        // SAFETY: `store` and `b_ptr` are valid Oilpan objects on this isolate.
        if let Some(tail) = unsafe { store.tail.get_ptr() } {
            unsafe { tail.as_ref() }.next.set(scope, &b_ptr);
        } else {
            store.head.set(scope, &b_ptr);
        }
        store.tail.set(scope, &b_ptr);
        Some(TypeBucketHandle {
            store: self,
            ptr: NonNull::from(unsafe { b_ptr.as_ref() }),
        })
    }

    /// Return all buckets with `live_count > 0` sorted by Blink `order_seq`.
    pub(in crate::native) fn ordered_live_buckets(self) -> Vec<TypeBucketHandle<'a>> {
        let store = self.as_ref();
        let mut out: Vec<TypeBucketHandle<'a>> = Vec::new();
        let mut prev_seq = 0u64;
        let mut need_sort = false;
        // SAFETY: `self.root` pins `store`; `cur` stays strictly on the stack.
        let mut cur = unsafe { store.head.get_ptr() };
        while let Some(b_ptr) = cur {
            let b = unsafe { b_ptr.as_ref() };
            if b.live_count.get() > 0 {
                let seq = b.order_seq.get();
                if seq < prev_seq {
                    need_sort = true;
                }
                prev_seq = seq;
                out.push(TypeBucketHandle {
                    store: self,
                    ptr: NonNull::from(b),
                });
            }
            cur = unsafe { b.next.get_ptr() };
        }
        if need_sort {
            out.sort_by_key(|b| b.as_ref().order_seq.get());
        }
        out
    }

    fn unlink_empty_bucket(self, isolate: &v8::Isolate, target_ptr: NonNull<TypeBucketCppObj>) {
        let store = self.as_ref();
        let mut prev: Option<v8::cppgc::UnsafePtr<TypeBucketCppObj>> = None;
        // SAFETY: `self.root` pins `store`; pointers remain strictly on the stack.
        let mut cur = unsafe { store.head.get_ptr() };
        while let Some(b_ptr) = cur {
            let b = unsafe { b_ptr.as_ref() };
            let next = unsafe { b.next.get_ptr() };
            if std::ptr::eq(b, target_ptr.as_ptr()) {
                match (prev.as_ref(), next.as_ref()) {
                    (None, None) => {
                        store.head.clear(isolate);
                        store.tail.clear(isolate);
                    }
                    (None, Some(n)) => {
                        store.head.set(isolate, n);
                    }
                    (Some(p), None) => {
                        unsafe { p.as_ref() }.next.clear(isolate);
                        store.tail.set(isolate, p);
                    }
                    (Some(p), Some(n)) => {
                        unsafe { p.as_ref() }.next.set(isolate, n);
                    }
                }
                return;
            }
            prev = Some(b_ptr);
            cur = next;
        }
    }
}

/// Stack-pinned handle to a `TypeBucketCppObj`.
pub(in crate::native) struct TypeBucketHandle<'a> {
    pub(in crate::native) store: ListenerStoreHandle<'a>,
    ptr: NonNull<TypeBucketCppObj>,
}

impl Clone for TypeBucketHandle<'_> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for TypeBucketHandle<'_> {}

impl<'a> TypeBucketHandle<'a> {
    #[inline]
    fn as_ref(self) -> &'a TypeBucketCppObj {
        // SAFETY: `self.store.root` keeps the owning store and bucket alive in `'a`.
        unsafe { self.ptr.as_ref() }
    }

    #[inline]
    pub(in crate::native) fn live_count(self) -> u32 {
        self.as_ref().live_count.get()
    }

    #[inline]
    pub(in crate::native) fn ty_v8_string<'s>(
        self,
        scope: &mut v8::PinScope<'s, '_>,
    ) -> Local<'s, v8::String> {
        self.as_ref().ty.to_v8_string(scope)
    }

    /// Iterate all currently linked entries in this bucket (including removed
    /// entries if a dispatch is active — callers check `e.is_removed()`).
    #[inline]
    pub(in crate::native) fn for_each_entry(self, mut f: impl FnMut(ListenerEntryHandle<'a>)) {
        // SAFETY: `self.store.root` pins the bucket; `cur` stays strictly on the stack.
        let mut cur = unsafe { self.as_ref().head.get_ptr() };
        while let Some(e_ptr) = cur {
            let next = unsafe { e_ptr.as_ref().next.get_ptr() };
            f(ListenerEntryHandle::from_ptr(e_ptr));
            cur = next;
        }
    }

    /// Mark an entry removed during an active dispatch (`once` auto-removal).
    /// O(1), zero scan, zero V8 FFI. Compaction runs when `DispatchDepthGuard`
    /// finishes.
    #[inline]
    pub(in crate::native) fn mark_entry_removed_in_dispatch(
        self,
        scope: &v8::Isolate,
        entry: ListenerEntryHandle<'a>,
    ) -> bool {
        let e = entry.as_ref();
        let f = e.flags.get();
        if (f & F_REMOVED) != 0 {
            return false;
        }
        e.flags.set(f | F_REMOVED);
        let b = self.as_ref();
        b.live_count.set(b.live_count.get().saturating_sub(1));
        let st = self.store.as_ref();
        st.total_live.set(st.total_live.get().saturating_sub(1));
        st.needs_compact.set(true);
        bump_listener_mut_epoch(scope);
        true
    }
}

/// RAII dispatch-depth guard keeping all snapshot [`ListenerEntryHandle`]s
/// strongly rooted in Oilpan for the duration of `invoke_for_type`.
pub(in crate::native) struct DispatchDepthGuard<'a> {
    store: ListenerStoreHandle<'a>,
    active: bool,
}

impl<'a> DispatchDepthGuard<'a> {
    #[inline]
    pub(in crate::native) fn enter(store: ListenerStoreHandle<'a>) -> Self {
        let st = store.as_ref();
        st.dispatch_depth.set(st.dispatch_depth.get() + 1);
        Self {
            store,
            active: true,
        }
    }

    #[inline]
    pub(in crate::native) fn finish(mut self, isolate: &v8::Isolate) {
        if self.active {
            self.active = false;
            let st = self.store.as_ref();
            let next = st.dispatch_depth.get().saturating_sub(1);
            st.dispatch_depth.set(next);
            if next == 0 && st.needs_compact.get() {
                st.compact(isolate);
            }
        }
    }
}

impl Drop for DispatchDepthGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let st = self.store.as_ref();
            st.dispatch_depth
                .set(st.dispatch_depth.get().saturating_sub(1));
        }
    }
}

// ---- zero-V8-FFI dispatch snapshot ---------------------------------------

pub(in crate::native) enum ListenerSnap<'a> {
    Empty,
    Inline([ListenerEntryHandle<'a>; 8], usize),
    Heap(Vec<ListenerEntryHandle<'a>>),
}

impl<'a> ListenerSnap<'a> {
    #[inline]
    pub(in crate::native) fn as_slice(&self) -> &[ListenerEntryHandle<'a>] {
        match self {
            Self::Empty => &[],
            Self::Inline(arr, len) => &arr[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    /// Snapshot all non-removed entries in `bucket` matching `capture` in pure
    /// Rust (zero V8 FFI crossings).
    #[inline]
    pub(in crate::native) fn collect(bucket: TypeBucketHandle<'a>, capture: bool) -> Self {
        let b = bucket.as_ref();
        if b.live_count.get() == 0 {
            return Self::Empty;
        }
        let mut inline: Option<[ListenerEntryHandle<'a>; 8]> = None;
        let mut count = 0usize;
        let mut heap: Option<Vec<ListenerEntryHandle<'a>>> = None;

        // SAFETY: `bucket.store.root` pins the Oilpan graph; `cur` stays on stack.
        let mut cur = unsafe { b.head.get_ptr() };
        while let Some(e_ptr) = cur {
            let e = unsafe { e_ptr.as_ref() };
            let next = unsafe { e.next.get_ptr() };
            let f = e.flags.get();
            if (f & F_REMOVED) == 0 && ((f & F_CAPTURE) != 0) == capture {
                let h = ListenerEntryHandle::from_ptr(e_ptr);
                if let Some(v) = heap.as_mut() {
                    v.push(h);
                } else if count < 8 {
                    let arr = inline.get_or_insert([h; 8]);
                    arr[count] = h;
                    count += 1;
                } else {
                    let mut v = Vec::with_capacity(16);
                    if let Some(arr) = inline {
                        v.extend_from_slice(&arr[..8]);
                    }
                    v.push(h);
                    heap = Some(v);
                }
            }
            cur = next;
        }
        if let Some(v) = heap {
            Self::Heap(v)
        } else if let Some(arr) = inline {
            Self::Inline(arr, count)
        } else {
            Self::Empty
        }
    }
}

// ---- target attachment & lookup ------------------------------------------

/// Single invariant predicate governing direct `v8::Object::wrap` vs
/// `diting#et-listeners` private-slot holder attachment.
///
/// Only packed native DOM nodes (`internal_field_count() == 3`, `DOM_PACKED_MAGIC`)
/// wrap `ListenerStoreCppObj` directly — they never carry another `CppHeapPointerTag`
/// and never receive external `priv_delete(diting#et-listeners)` calls.
#[inline(always)]
fn can_direct_wrap(target: Local<'_, v8::Object>) -> bool {
    !target.is_proxy() && crate::dom_wrapper::dom_node_brand_fast(target).is_some()
}

#[inline]
fn normalize_store_target<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
) -> Local<'a, v8::Object> {
    if can_direct_wrap(target) {
        return target;
    }
    let target =
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, target).unwrap_or(target);
    if let Some(win) = crate::webidl::iframe::iframe_context::win_for_child_global(scope, target) {
        let top_global =
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, target)
                .unwrap_or_else(|| scope.get_current_context().global(scope));
        crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(scope, top_global, win)
    } else {
        target
    }
}

#[inline]
fn unwrap_direct<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    obj: Local<'a, v8::Object>,
) -> Option<ListenerStoreHandle<'a>> {
    // Unified Oilpan DOM nodes wrap `DomNodeCppObj` (`TAG_DOM_NODE`) and store
    // their `ListenerStoreCppObj` inside `dom_node.listeners` (`MemberSlot`).
    // SAFETY: `TAG_DOM_NODE` is exclusively bound to `DomNodeCppObj`.
    if let Some(dom_ptr) = unsafe {
        cppgc_bridge::unwrap::<TAG_DOM_NODE, crate::dom_wrapper::DomNodeCppObj>(scope, obj)
    } {
        // SAFETY: `obj` pins `dom_ptr` in HandleScope `'a` and
        // `TAG_EVENT_TARGET_LISTENERS` is exclusively bound to `ListenerStoreCppObj`.
        let ls_ptr = unsafe {
            dom_ptr
                .as_ref()
                .listeners
                .get_ptr::<ListenerStoreCppObj>()?
        };
        return Some(ListenerStoreHandle::from_ptr(obj, ls_ptr));
    }
    // Standalone packed DOM nodes (not yet registered in `DomWrapperTable`,
    // e.g. pre-insert `addEventListener` or isolated unit tests) wrap
    // `ListenerStoreCppObj` directly under `TAG_EVENT_TARGET_LISTENERS`.
    // SAFETY: `TAG_EVENT_TARGET_LISTENERS` is exclusively bound to `ListenerStoreCppObj`.
    let ptr = unsafe {
        cppgc_bridge::unwrap::<TAG_EVENT_TARGET_LISTENERS, ListenerStoreCppObj>(scope, obj)?
    };
    Some(ListenerStoreHandle::from_ptr(obj, ptr))
}

#[inline]
fn unwrap_private_holder<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    key: Local<'a, v8::Private>,
) -> Option<ListenerStoreHandle<'a>> {
    let holder = target
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    // SAFETY: `TAG_EVENT_TARGET_LISTENERS` is exclusively bound to `ListenerStoreCppObj`.
    let ptr = unsafe {
        cppgc_bridge::unwrap::<TAG_EVENT_TARGET_LISTENERS, ListenerStoreCppObj>(scope, holder)?
    };
    Some(ListenerStoreHandle::from_ptr(holder, ptr))
}

/// Fast read-only store lookup for `dispatchEvent` (`invoke_for_type`), using
/// the caller's pre-resolved `PathTargetKind` and cached `et_listeners_priv`.
#[inline]
pub(in crate::native) fn get_store_for_dispatch<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    kind: PathTargetKind<'a>,
    et_listeners_priv: Local<'a, v8::Private>,
    has_membrane: bool,
) -> Option<ListenerStoreHandle<'a>> {
    if can_direct_wrap(target) {
        return unwrap_direct(scope, target);
    }
    if (!target.is_proxy()
        && matches!(
            kind,
            PathTargetKind::MainWin | PathTargetKind::MainDoc | PathTargetKind::IframeDoc
        ))
        || (!has_membrane && matches!(kind, PathTargetKind::IframeWin(_)))
    {
        return unwrap_private_holder(scope, target, et_listeners_priv);
    }
    get_store_with_key(scope, target, et_listeners_priv)
}

/// Read-only store lookup for any normalized or proxy-wrapped `EventTarget`.
#[inline]
pub(in crate::native) fn get_store<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
) -> Option<ListenerStoreHandle<'a>> {
    let norm = normalize_store_target(scope, target);
    if can_direct_wrap(norm) {
        return unwrap_direct(scope, norm);
    }
    let key = ev_priv_fast(scope, 1, b"diting#et-listeners");
    unwrap_private_holder(scope, norm, key)
}

#[inline]
fn get_store_with_key<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    key: Local<'a, v8::Private>,
) -> Option<ListenerStoreHandle<'a>> {
    let norm = normalize_store_target(scope, target);
    if can_direct_wrap(norm) {
        return unwrap_direct(scope, norm);
    }
    unwrap_private_holder(scope, norm, key)
}

/// Get or lazily allocate the Oilpan `ListenerStoreCppObj` for `target`.
#[inline]
pub(in crate::native) fn get_or_create_store<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
) -> Option<ListenerStoreHandle<'a>> {
    let norm = normalize_store_target(scope, target);
    if can_direct_wrap(norm) {
        // 1. Unified Oilpan DOM wrapper (`TAG_DOM_NODE`): allocate
        //    `ListenerStoreCppObj` via `cppgc_bridge::alloc` (NOT `alloc_and_wrap`)
        //    and link it into `dom_node.listeners`.
        // SAFETY: `TAG_DOM_NODE` is exclusively bound to `DomNodeCppObj`.
        if let Some(dom_ptr) = unsafe {
            cppgc_bridge::unwrap::<TAG_DOM_NODE, crate::dom_wrapper::DomNodeCppObj>(scope, norm)
        } {
            let dom_node = unsafe { dom_ptr.as_ref() };
            if let Some(ls_ptr) = unsafe { dom_node.listeners.get_ptr::<ListenerStoreCppObj>() } {
                return Some(ListenerStoreHandle::from_ptr(norm, ls_ptr));
            }
            let ls_ptr = cppgc_bridge::alloc(scope, ListenerStoreCppObj::new())?;
            // SAFETY: `TAG_EVENT_TARGET_LISTENERS` is exclusively bound to `ListenerStoreCppObj`.
            unsafe {
                dom_node.listeners.set(scope, &ls_ptr);
            }
            return Some(ListenerStoreHandle::from_ptr(norm, ls_ptr));
        }
        // 2. Fallback for packed DOM nodes not yet registered in `DomWrapperTable`
        //    (migrated automatically into `DomNodeCppObj::listeners` if inserted later).
        if let Some(ptr) = unsafe {
            cppgc_bridge::unwrap::<TAG_EVENT_TARGET_LISTENERS, ListenerStoreCppObj>(scope, norm)
        } {
            return Some(ListenerStoreHandle::from_ptr(norm, ptr));
        }
        let ptr = cppgc_bridge::alloc_and_wrap::<TAG_EVENT_TARGET_LISTENERS, ListenerStoreCppObj>(
            scope,
            norm,
            ListenerStoreCppObj::new(),
        )?;
        return Some(ListenerStoreHandle::from_ptr(norm, ptr));
    }
    let key = ev_priv_fast(scope, 1, b"diting#et-listeners");
    if let Some(h) = unwrap_private_holder(scope, norm, key) {
        return Some(h);
    }
    let nul: Local<v8::Value> = v8::null(scope).into();
    let holder = crate::native::event::new_event_wrapper(scope, nul)?;
    let ptr = cppgc_bridge::alloc_and_wrap::<TAG_EVENT_TARGET_LISTENERS, ListenerStoreCppObj>(
        scope,
        holder,
        ListenerStoreCppObj::new(),
    )?;
    norm.set_private(scope, key, holder.into());
    Some(ListenerStoreHandle::from_ptr(holder, ptr))
}

// ---- high-level listener mutations & queries -----------------------------

#[inline]
fn unlink_entry_node(
    isolate: &v8::Isolate,
    b: &TypeBucketCppObj,
    prev: Option<&v8::cppgc::UnsafePtr<ListenerEntryCppObj>>,
    next: Option<&v8::cppgc::UnsafePtr<ListenerEntryCppObj>>,
) {
    match (prev, next) {
        (None, None) => {
            b.head.clear(isolate);
            b.tail.clear(isolate);
        }
        (None, Some(n)) => {
            b.head.set(isolate, n);
        }
        (Some(p), None) => {
            unsafe { p.as_ref() }.next.clear(isolate);
            b.tail.set(isolate, p);
        }
        (Some(p), Some(n)) => {
            unsafe { p.as_ref() }.next.set(isolate, n);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn append_entry<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    st: &ListenerStoreCppObj,
    b: &TypeBucketCppObj,
    cb: Local<'a, v8::Value>,
    incumbent: Local<'a, v8::Value>,
    flags: u16,
    iso_world: i32,
) -> Option<u64> {
    let has_inc = (flags & F_HAS_INC) != 0;
    let entry_id = st.alloc_entry_id();
    let cb_slot = TracedSlot::new(scope, cb);
    let inc_slot = if has_inc {
        TracedSlot::new(scope, incumbent)
    } else {
        TracedSlot::empty()
    };
    let e_ptr = cppgc_bridge::alloc(
        scope,
        ListenerEntryCppObj {
            cb: cb_slot,
            incumbent: inc_slot,
            flags: Cell::new(flags),
            iso_world: Cell::new(iso_world),
            id: entry_id,
            next: MemberSlot::empty(),
        },
    )?;

    let prev_live = b.live_count.get();
    if prev_live == 0 {
        b.order_seq.set(st.alloc_order());
    }
    // SAFETY: `b` is rooted by caller's `ListenerStoreHandle`; `tail` stays on stack.
    if let Some(tail) = unsafe { b.tail.get_ptr() } {
        unsafe { tail.as_ref() }.next.set(scope, &e_ptr);
    } else {
        b.head.set(scope, &e_ptr);
    }
    b.tail.set(scope, &e_ptr);
    b.live_count.set(prev_live + 1);
    st.total_live.set(st.total_live.get() + 1);
    Some(entry_id)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::native) fn add_listener<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: EventTypeRef<'_>,
    cb: Local<'a, v8::Value>,
    capture: bool,
    passive: bool,
    once: bool,
    incumbent: Local<'a, v8::Value>,
    iso_world: i32,
) -> Option<u64> {
    let store = get_or_create_store(scope, target)?;
    let st = store.as_ref();
    if st.dispatch_depth.get() == 0 && st.needs_compact.get() {
        st.compact(scope);
    }
    let bucket = store.get_or_create_bucket(scope, ty)?;
    let b = bucket.as_ref();

    // Dedup scan against active non-`on*` listeners with matching `(cb, capture)`.
    // SAFETY: `store._root` pins the Oilpan graph; `cur` stays strictly on the stack.
    let mut cur = unsafe { b.head.get_ptr() };
    while let Some(e_ptr) = cur {
        let e = unsafe { e_ptr.as_ref() };
        let f = e.flags.get();
        if (f & (F_REMOVED | F_ON_PROP)) == 0
            && ((f & F_CAPTURE) != 0) == capture
            && e.cb.get(scope).is_some_and(|c| c.strict_equals(cb))
        {
            return None;
        }
        cur = unsafe { e.next.get_ptr() };
    }

    let mut flags: u16 = 0;
    if capture {
        flags |= F_CAPTURE;
    }
    if passive {
        flags |= F_PASSIVE;
    }
    if once {
        flags |= F_ONCE;
    }
    if !incumbent.is_undefined() {
        flags |= F_HAS_INC;
    }
    let res = append_entry(scope, st, b, cb, incumbent, flags, iso_world);
    if res.is_some() {
        bump_listener_mut_epoch(scope);
        if st.total_live.get() == 1 {
            sync_dom_listener_bit(scope, store._root, true);
        }
    }
    res
}

fn remove_matching<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: EventTypeRef<'_>,
    mut pred: impl FnMut(&mut v8::PinScope<'a, '_>, &ListenerEntryCppObj, u16) -> bool,
) -> bool {
    let Some(store) = get_store(scope, target) else {
        return false;
    };
    let Some(bucket) = store.find_bucket(ty) else {
        return false;
    };
    let b = bucket.as_ref();
    let st = store.as_ref();
    let mut prev: Option<v8::cppgc::UnsafePtr<ListenerEntryCppObj>> = None;
    // SAFETY: `store._root` pins the Oilpan graph; `cur`/`prev`/`next` stay on stack.
    let mut cur = unsafe { b.head.get_ptr() };
    while let Some(e_ptr) = cur {
        let e = unsafe { e_ptr.as_ref() };
        let next = unsafe { e.next.get_ptr() };
        let f = e.flags.get();
        if (f & (F_REMOVED | F_ON_PROP)) == 0 && pred(scope, e, f) {
            e.flags.set(f | F_REMOVED);
            let new_live = b.live_count.get().saturating_sub(1);
            b.live_count.set(new_live);
            let new_total = st.total_live.get().saturating_sub(1);
            st.total_live.set(new_total);
            if st.dispatch_depth.get() == 0 {
                e.cb.clear(scope);
                if (f & F_HAS_INC) != 0 {
                    e.incumbent.clear(scope);
                }
                unlink_entry_node(scope, b, prev.as_ref(), next.as_ref());
                if new_live == 0 {
                    store.unlink_empty_bucket(scope, bucket.ptr);
                }
            } else {
                st.needs_compact.set(true);
            }
            bump_listener_mut_epoch(scope);
            if new_total == 0 {
                sync_dom_listener_bit(scope, store._root, false);
            }
            return true;
        }
        prev = Some(e_ptr);
        cur = next;
    }
    false
}

pub(in crate::native) fn remove_listener<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: EventTypeRef<'_>,
    cb: Local<'a, v8::Value>,
    capture: bool,
) -> bool {
    remove_matching(scope, target, ty, |sc, e, f| {
        ((f & F_CAPTURE) != 0) == capture && e.cb.get(sc).is_some_and(|c| c.strict_equals(cb))
    })
}

pub(in crate::native) fn remove_listener_by_id<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: EventTypeRef<'_>,
    id: u64,
) -> bool {
    remove_matching(scope, target, ty, |_sc, e, _f| e.id == id)
}

/// Synchronize an `on<event>` IDL property handler into `target`'s Oilpan
/// listener store while preserving Blink's first-assignment handler position.
pub(in crate::native) fn sync_on_handler<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ev_name: &str,
    stored: Local<'a, v8::Value>,
    incumbent: Local<'a, v8::Value>,
    iso_world: i32,
) {
    let ty = EventTypeRef::Utf8(ev_name);
    if stored.is_function() {
        let Some(store) = get_or_create_store(scope, target) else {
            return;
        };
        let st = store.as_ref();
        if st.dispatch_depth.get() == 0 && st.needs_compact.get() {
            st.compact(scope);
        }
        let Some(bucket) = store.get_or_create_bucket(scope, ty) else {
            return;
        };
        let b = bucket.as_ref();
        let has_inc = !incumbent.is_undefined();

        // Update existing live `F_ON_PROP` entry in place to preserve ordering.
        // SAFETY: `store._root` pins the Oilpan graph; `cur` stays on stack.
        let mut cur = unsafe { b.head.get_ptr() };
        while let Some(e_ptr) = cur {
            let e = unsafe { e_ptr.as_ref() };
            let f = e.flags.get();
            if (f & F_ON_PROP) != 0 && (f & F_REMOVED) == 0 {
                e.cb.set(scope, Some(stored));
                e.iso_world.set(iso_world);
                if has_inc {
                    e.incumbent.set(scope, Some(incumbent));
                    e.flags.set(f | F_HAS_INC);
                } else if (f & F_HAS_INC) != 0 {
                    e.incumbent.clear(scope);
                    e.flags.set(f & !F_HAS_INC);
                }
                bump_listener_mut_epoch(scope);
                return;
            }
            cur = unsafe { e.next.get_ptr() };
        }

        let flags = F_ON_PROP | if has_inc { F_HAS_INC } else { 0 };
        if append_entry(scope, st, b, stored, incumbent, flags, iso_world).is_some() {
            bump_listener_mut_epoch(scope);
            if st.total_live.get() == 1 {
                sync_dom_listener_bit(scope, store._root, true);
            }
        }
    } else {
        let Some(store) = get_store(scope, target) else {
            return;
        };
        let Some(bucket) = store.find_bucket(ty) else {
            return;
        };
        let b = bucket.as_ref();
        let st = store.as_ref();
        let mut removed_any = false;
        let mut prev: Option<v8::cppgc::UnsafePtr<ListenerEntryCppObj>> = None;
        // SAFETY: `store._root` pins the Oilpan graph; pointers stay on stack.
        let mut cur = unsafe { b.head.get_ptr() };
        while let Some(e_ptr) = cur {
            let e = unsafe { e_ptr.as_ref() };
            let next = unsafe { e.next.get_ptr() };
            let f = e.flags.get();
            if (f & F_ON_PROP) != 0 && (f & F_REMOVED) == 0 {
                e.flags.set(f | F_REMOVED);
                let new_live = b.live_count.get().saturating_sub(1);
                b.live_count.set(new_live);
                st.total_live.set(st.total_live.get().saturating_sub(1));
                removed_any = true;
                if st.dispatch_depth.get() == 0 {
                    e.cb.clear(scope);
                    if (f & F_HAS_INC) != 0 {
                        e.incumbent.clear(scope);
                    }
                    unlink_entry_node(scope, b, prev.as_ref(), next.as_ref());
                    cur = next;
                    continue;
                } else {
                    st.needs_compact.set(true);
                }
            }
            prev = Some(e_ptr);
            cur = next;
        }
        if removed_any {
            if st.dispatch_depth.get() == 0 && b.live_count.get() == 0 {
                store.unlink_empty_bucket(scope, bucket.ptr);
            }
            bump_listener_mut_epoch(scope);
            if st.total_live.get() == 0 {
                sync_dom_listener_bit(scope, store._root, false);
            }
        }
    }
}

/// True if `target` currently has at least one active non-passive listener for `ty`.
pub(in crate::native) fn target_has_non_passive<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    ty: EventTypeRef<'_>,
) -> bool {
    let Some(store) = get_store(scope, target) else {
        return false;
    };
    let Some(bucket) = store.find_bucket(ty) else {
        return false;
    };
    if bucket.live_count() == 0 {
        return false;
    }
    let mut found = false;
    bucket.for_each_entry(|e| {
        if !e.is_removed() && !e.is_passive() {
            found = true;
        }
    });
    found
}

/// True if `target` has at least one active `addEventListener` (non-`on*`)
/// listener registered for `ty` (O(1) Oilpan replacement for `PRIV_ET_LIVE_TYPES`).
pub(in crate::native) fn has_live_non_onprop_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    ty: &str,
) -> bool {
    let Some(store) = get_store(scope, target) else {
        return false;
    };
    let Some(bucket) = store.find_bucket(EventTypeRef::Utf8(ty)) else {
        return false;
    };
    if bucket.live_count() == 0 {
        return false;
    }
    let mut found = false;
    bucket.for_each_entry(|e| {
        if !e.is_removed() && !e.is_on_prop() {
            found = true;
        }
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_packed_dom_node<'a>(
        scope: &mut v8::PinScope<'a, '_>,
        nid: i32,
    ) -> Local<'a, v8::Object> {
        let global = scope.get_current_context().global(scope);
        let et_k = v8::String::new(scope, "EventTarget").unwrap();
        let et_ctor =
            Local::<v8::Object>::try_from(global.get(scope, et_k.into()).unwrap()).unwrap();
        let pk = v8::String::new(scope, "prototype").unwrap();
        let et_proto = et_ctor.get(scope, pk.into()).unwrap();

        let ot = v8::ObjectTemplate::new(scope);
        ot.set_internal_field_count(crate::dom_wrapper::DOM_PACKED_FIELD_COUNT);
        let obj = ot.new_instance(scope).unwrap();
        let _ = obj.set_prototype(scope, et_proto);
        crate::dom_wrapper::stamp_dom_packed(
            obj,
            Some(nid),
            crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
        );
        obj
    }

    #[test]
    fn oilpan_event_target_turbofan_15k_dom_direct_wrap_and_holder_paths() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::native::install(scope, global);
            let dom_el = make_packed_dom_node(scope, 4242);
            assert!(can_direct_wrap(dom_el));
            let k_el = v8::String::new(scope, "domEl").unwrap();
            global.set(scope, k_el.into(), dom_el.into());
        });

        let res = vm
            .eval_string(
                r#"
                (() => {
                    class SubET extends EventTarget {}
                    const et = new EventTarget();
                    const sub = new SubET();
                    const plain = Object.create(EventTarget.prototype);
                    const targets = [domEl, et, sub, plain];
                    let hits = 0;
                    const fnA = () => { hits += 1; };
                    const fnB = () => { hits += 2; };

                    // 15,000-iter TurboFan Fast API add/remove + dispatch on BOTH
                    // direct-wrapped packed DOM nodes and holder-wrapped EventTargets.
                    for (let i = 0; i < 15000; i++) {
                        const t = targets[i & 3];
                        t.addEventListener('tick', fnA);
                        t.addEventListener('tick', fnB, true);
                        t.dispatchEvent(new Event('tick'));
                        t.removeEventListener('tick', fnA);
                        t.removeEventListener('tick', fnB, true);
                    }
                    if (hits !== 15000 * 3) throw new Error('hits=' + hits);

                    // Also exercise bare-global (`undefined` / `globalThis`) receiver path.
                    const addFn = EventTarget.prototype.addEventListener;
                    const remFn = EventTarget.prototype.removeEventListener;
                    const dspFn = EventTarget.prototype.dispatchEvent;
                    addFn.call(undefined, 'gtick', fnA);
                    dspFn.call(globalThis, new Event('gtick'));
                    remFn.call(globalThis, 'gtick', fnA);
                    if (hits !== 15000 * 3 + 1) throw new Error('global hits=' + hits);

                    // Leave one listener on domEl and one on et to verify direct-wrap vs holder.
                    domEl.addEventListener('keep', fnA);
                    et.addEventListener('keep', fnB);
                    globalThis.__etKeep = et;
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "ok");

        // Verify packed DOM node used DIRECT Object::wrap (zero `diting#et-listeners`
        // private slot!) AND InternalField(0) `(nid, brand)` survived 15k TurboFan ops + GC!
        for _ in 0..3 {
            vm.shrink_heap();
        }
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let priv_k = ev_priv_fast(scope, 1, b"diting#et-listeners");

            let dom_k = v8::String::new(scope, "domEl").unwrap();
            let dom_el =
                Local::<v8::Object>::try_from(global.get(scope, dom_k.into()).unwrap()).unwrap();
            assert_eq!(
                crate::dom_wrapper::dom_node_nid_and_brand_fast(dom_el).map(|(n, _)| n),
                Some(4242),
                "InternalField(0) nid must survive direct CppHeap wrap + 15k TurboFan + GC"
            );
            assert!(
                dom_el
                    .get_private(scope, priv_k)
                    .is_none_or(|v| v.is_undefined()),
                "packed DOM node must NOT allocate a diting#et-listeners private slot"
            );
            let dom_st = unwrap_direct(scope, dom_el).expect("domEl directly wraps ListenerStore");
            assert_eq!(dom_st.total_live(), 1);

            let et_k = v8::String::new(scope, "__etKeep").unwrap();
            let et =
                Local::<v8::Object>::try_from(global.get(scope, et_k.into()).unwrap()).unwrap();
            assert!(
                unwrap_direct(scope, et).is_none(),
                "non-DOM EventTarget must NOT direct-wrap (preserves subclass CppHeap tags)"
            );
            let et_st = get_store(scope, et).expect("EventTarget resolves via holder private slot");
            assert_eq!(et_st.total_live(), 1);
        });
    }

    #[test]
    fn oilpan_event_target_once_abort_reentrant_gc_onprop_cdp_and_unicode() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::native::install(scope, global);
            let dom_el = make_packed_dom_node(scope, 77);
            let k_el = v8::String::new(scope, "domEl").unwrap();
            global.set(scope, k_el.into(), dom_el.into());

            // Expose Rust helpers for on* sync, CDP getEventListeners, custom hooks, and GC.
            let sync_fn = v8::Function::new(
                scope,
                |scope: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments<'_>,
                 _rv: v8::ReturnValue<'_, v8::Value>| {
                    let obj = Local::<v8::Object>::try_from(args.get(0)).unwrap();
                    let obj = Local::new(scope, obj);
                    let stored = Local::new(scope, args.get(2));
                    let name = args.get(1).to_rust_string_lossy(scope);
                    crate::native::event_target::sync_on_handler_listener(
                        scope, obj, &name, stored,
                    );
                },
            )
            .unwrap();
            let k_sync = v8::String::new(scope, "__syncOn").unwrap();
            global.set(scope, k_sync.into(), sync_fn.into());

            let gl_priv = crate::native::event_target::private(scope, "diting#g:getEventListeners");
            let gl_fn = global.get_private(scope, gl_priv).unwrap();
            let k_gl = v8::String::new(scope, "__getListeners").unwrap();
            global.set(scope, k_gl.into(), gl_fn);

            let hs_priv = crate::native::event_target::private(scope, "diting#g:event_hooks_set");
            let hs_fn = global.get_private(scope, hs_priv).unwrap();
            let k_hs = v8::String::new(scope, "__setHooks").unwrap();
            global.set(scope, k_hs.into(), hs_fn);

            let gc_fn = v8::Function::new(
                scope,
                |scope: &mut v8::PinScope<'_, '_>,
                 _args: v8::FunctionCallbackArguments<'_>,
                 _rv: v8::ReturnValue<'_, v8::Value>| {
                    scope.low_memory_notification();
                },
            )
            .unwrap();
            let k_gc = v8::String::new(scope, "__gc").unwrap();
            global.set(scope, k_gc.into(), gc_fn.into());
        });

        let out = vm
            .eval_string(
                r#"
                (() => {
                    // 0. Custom hooks (`registered` / `unregistered`) fire faithfully.
                    const hookLog = [];
                    __setHooks({
                        registered(_t, ty) { hookLog.push('+' + ty); },
                        unregistered(_t, ty) { hookLog.push('-' + ty); },
                    });

                    // 1. Duplicate dedup (cb, capture) & once auto-removal before invoking
                    //    (including re-adding exact same callback inside once callback).
                    const log = [];
                    function onceReadd() {
                        log.push('once');
                        domEl.addEventListener('ping', onceReadd);
                    }
                    domEl.addEventListener('ping', onceReadd, { once: true });
                    domEl.addEventListener('ping', onceReadd, { once: true }); // deduped!
                    domEl.dispatchEvent(new Event('ping'));
                    domEl.dispatchEvent(new Event('ping'));
                    domEl.removeEventListener('ping', onceReadd);
                    if (log.join(',') !== 'once,once') throw new Error('once+readd: ' + log);

                    // 2. AbortSignal cleanup: already-aborted, active abort, and
                    //    remove + re-add without signal + abort must NOT remove re-added cb!
                    function mkSignal() {
                        const s = new EventTarget();
                        s.aborted = false;
                        s.fireAbort = () => { s.aborted = true; s.dispatchEvent(new Event('abort')); };
                        return s;
                    }
                    const abortedSig = mkSignal();
                    abortedSig.aborted = true;
                    let sigHits = 0;
                    domEl.addEventListener('sig', () => { sigHits += 100; }, { signal: abortedSig });

                    const sig1 = mkSignal();
                    const cbSig = () => { sigHits += 1; };
                    domEl.addEventListener('sig', cbSig, { signal: sig1 });
                    domEl.dispatchEvent(new Event('sig'));
                    sig1.fireAbort();
                    domEl.dispatchEvent(new Event('sig'));
                    if (sigHits !== 1) throw new Error('sig1 hits=' + sigHits);

                    const sig2 = mkSignal();
                    domEl.addEventListener('sig', cbSig, { signal: sig2 });
                    domEl.removeEventListener('sig', cbSig);
                    domEl.addEventListener('sig', cbSig); // re-added WITHOUT sig2
                    sig2.fireAbort(); // must NOT remove the new registration!
                    domEl.dispatchEvent(new Event('sig'));
                    domEl.removeEventListener('sig', cbSig);
                    if (sigHits !== 2) throw new Error('sig2 readd hits=' + sigHits);

                    // 3. Re-entrant add/remove during dispatch with 12 listeners (Heap snapshot),
                    //    nested re-entrant dispatchEvent, AND mid-dispatch GC!
                    const rlog = [];
                    const fns = [];
                    for (let i = 0; i < 12; i++) {
                        fns.push(() => {
                            rlog.push(i);
                            if (i === 1) {
                                // Remove later entries 4, 5, 6 and trigger full GC mid-dispatch!
                                domEl.removeEventListener('reent', fns[4]);
                                domEl.removeEventListener('reent', fns[5]);
                                domEl.removeEventListener('reent', fns[6]);
                                // Re-add fns[4] (must NOT run in this outer dispatch!)
                                domEl.addEventListener('reent', fns[4]);
                                // Add brand new listener (must NOT run in this outer dispatch!)
                                domEl.addEventListener('reent', () => rlog.push('late'), { once: true });
                                __gc();
                            }
                            if (i === 2) {
                                // Nested re-entrant dispatch on the SAME target (dispatch_depth = 2)!
                                domEl.dispatchEvent(new Event('inner'));
                            }
                        });
                        domEl.addEventListener('reent', fns[i]);
                    }
                    domEl.addEventListener('inner', () => rlog.push('IN'), { once: true });
                    domEl.dispatchEvent(new Event('reent'));
                    const expectedOuter = '0,1,2,IN,3,7,8,9,10,11';
                    if (rlog.join(',') !== expectedOuter) {
                        throw new Error('reent outer=' + rlog.join(',') + ' want=' + expectedOuter);
                    }
                    // Cleanup all remaining 'reent' listeners
                    for (const f of fns) domEl.removeEventListener('reent', f);
                    domEl.dispatchEvent(new Event('reent')); // drains 'late' once listener
                    if (rlog[rlog.length - 1] !== 'late') throw new Error('late did not run on 2nd dispatch');

                    // 4. on* property sync ordering + reassignment in-place + clear & re-add at end.
                    const olog = [];
                    const a1 = () => olog.push('a1');
                    const on1 = () => olog.push('on1');
                    const on2 = () => olog.push('on2');
                    const a2 = () => olog.push('a2');
                    domEl.addEventListener('click', a1);
                    __syncOn(domEl, 'click', on1);
                    domEl.addEventListener('click', a2);
                    __syncOn(domEl, 'click', on2); // must stay BETWEEN a1 and a2!
                    domEl.dispatchEvent(new Event('click'));
                    if (olog.join(',') !== 'a1,on2,a2') throw new Error('on* replace order=' + olog);
                    olog.length = 0;
                    __syncOn(domEl, 'click', null);
                    __syncOn(domEl, 'click', on1); // now moves to END after a2!
                    domEl.dispatchEvent(new Event('click'));
                    if (olog.join(',') !== 'a1,a2,on1') throw new Error('on* clear+add order=' + olog);
                    // Also check CDP getEventListeners type order (remove-all + re-add moves type to end).
                    const etOrd = new EventTarget();
                    const noop = () => {};
                    etOrd.addEventListener('first', noop);
                    etOrd.addEventListener('second', noop);
                    etOrd.removeEventListener('first', noop);
                    etOrd.addEventListener('first', noop);
                    const cdpTypes = __getListeners(etOrd, false).map(x => x.type);
                    if (cdpTypes.join(',') !== 'second,first') throw new Error('cdp order=' + cdpTypes);

                    // 5. Non-ASCII Latin-1 & UTF-16 lone-surrogate exact key fidelity.
                    const ulog = [];
                    etOrd.addEventListener('caf\u00e9', () => ulog.push('cafe'));
                    etOrd.addEventListener('\uD800', () => ulog.push('d800'));
                    etOrd.addEventListener('\uD801', () => ulog.push('d801'));
                    etOrd.dispatchEvent(new Event('caf\u00e9'));
                    etOrd.dispatchEvent(new Event('\uD800'));
                    etOrd.dispatchEvent(new Event('\uD801'));
                    if (ulog.join(',') !== 'cafe,d800,d801') throw new Error('unicode=' + ulog);

                    if (!hookLog.includes('+ping') || !hookLog.includes('-ping')) {
                        throw new Error('custom hooks missed: ' + hookLog.join(','));
                    }
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "ok");

        // Verify deferred compaction drained `reent` and `inner` buckets cleanly!
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let dom_k = v8::String::new(scope, "domEl").unwrap();
            let dom_el =
                Local::<v8::Object>::try_from(global.get(scope, dom_k.into()).unwrap()).unwrap();
            let st = get_store(scope, dom_el).expect("domEl still has click listeners");
            assert_eq!(st.as_ref().dispatch_depth.get(), 0);
            assert!(!st.as_ref().needs_compact.get());
            assert!(st.find_bucket(EventTypeRef::Utf8("reent")).is_none());
            assert!(st.find_bucket(EventTypeRef::Utf8("inner")).is_none());
            assert_eq!(st.total_live(), 3); // a1, a2, on1 on 'click'
        });
    }

    #[test]
    fn oilpan_event_target_gc_cycle_reclamation_dom_and_holder() {
        let dom_collected = Arc::new(AtomicUsize::new(0));
        let et_collected = Arc::new(AtomicUsize::new(0));
        let mut weaks: Vec<v8::Weak<v8::Object>> = Vec::new();

        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::native::install(scope, global);

            let et_k = v8::String::new(scope, "EventTarget").unwrap();
            let et_ctor =
                Local::<v8::Function>::try_from(global.get(scope, et_k.into()).unwrap()).unwrap();
            let mk_cycle_src = v8::String::new(
                scope,
                "(t) => { const big = { back: t, pad: 'x'.repeat(64) }; t.addEventListener('ping', () => big.back); }",
            )
            .unwrap();
            let mk_cycle = Local::<v8::Function>::try_from(
                v8::Script::compile(scope, mk_cycle_src, None)
                    .unwrap()
                    .run(scope)
                    .unwrap(),
            )
            .unwrap();
            let undef: Local<v8::Value> = v8::undefined(scope).into();

            // 32 cyclic packed DOM nodes (direct Object::wrap -> ListenerStoreCppObj -> TracedSlot -> DOM node)
            for i in 0..32 {
                let dom_el = make_packed_dom_node(scope, 1000 + i);
                mk_cycle.call(scope, undef, &[dom_el.into()]).unwrap();
                assert!(unwrap_direct(scope, dom_el).is_some());
                let c = Arc::clone(&dom_collected);
                weaks.push(v8::Weak::with_guaranteed_finalizer(
                    scope,
                    dom_el,
                    Box::new(move || {
                        c.fetch_add(1, Ordering::SeqCst);
                    }),
                ));
            }
            // 32 cyclic EventTarget instances (holder private slot -> ListenerStoreCppObj -> TracedSlot -> EventTarget)
            for _ in 0..32 {
                let et = et_ctor.new_instance(scope, &[]).unwrap();
                mk_cycle.call(scope, undef, &[et.into()]).unwrap();
                assert!(get_store(scope, et).is_some());
                let c = Arc::clone(&et_collected);
                weaks.push(v8::Weak::with_guaranteed_finalizer(
                    scope,
                    et,
                    Box::new(move || {
                        c.fetch_add(1, Ordering::SeqCst);
                    }),
                ));
            }
        });

        for _ in 0..6 {
            vm.shrink_heap();
        }
        assert_eq!(
            dom_collected.load(Ordering::SeqCst),
            32,
            "all 32 direct-wrapped cyclic DOM EventTargets must be collected by unified Oilpan+V8 GC"
        );
        assert_eq!(
            et_collected.load(Ordering::SeqCst),
            32,
            "all 32 holder-wrapped cyclic EventTargets must be collected by unified Oilpan+V8 GC"
        );
        drop(weaks);
    }
}
