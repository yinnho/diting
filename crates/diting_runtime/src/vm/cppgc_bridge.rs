//! Safe, reusable bridge to V8 158's unified `v8::cppgc` (Oilpan) heap.
//!
//! V8 158 attaches a default `v8::CppHeap` to every `v8::Isolate` created by
//! `Vm::new()`, `Vm::from_snapshot()`, and `SharedIsolate::from_snapshot()` —
//! no separate `cppgc::initialize_process` call or custom `CreateParams::cpp_heap`
//! is required. Objects allocated on `isolate.get_cpp_heap()` via
//! [`alloc_and_wrap`] and attached to JS API wrappers (`FunctionTemplate` /
//! `ObjectTemplate` instances, including `class Sub extends NativeCtor`) are
//! traced jointly with the V8 JS heap:
//! - JS <-> Rust reference cycles through [`TracedSlot`] (`v8::TracedReference`)
//!   are collected natively by V8's unified mark-sweep GC.
//! - Sub-objects linked through [`MemberSlot`] (`v8::cppgc::Member`) stay alive
//!   for the parent's lifetime with Oilpan's concurrent write barriers.
//! - [`unwrap`] checks `wrapper.is_api_wrapper()` before calling
//!   `v8::Object::unwrap::<TAG, T>`, making it safe and O(1) on arbitrary
//!   receivers (plain objects, Proxies, revoked Proxies, wrong-tag wrappers)
//!   including inside V8 Fast API callbacks.
//!
//! # Tag Registry
//! Every wrapped `GarbageCollected` Rust type MUST use a unique non-zero `u16`
//! tag below `v8::LAST_TAG` (`0x7fff`). Tags are allocated centrally here so
//! sibling crates never collide on the same `CppHeap`.

use std::cell::UnsafeCell;

/// Unified native `Event` / `CustomEvent` / `UIEvent` family CppHeap tag.
pub const TAG_EVENT: u16 = 1;

/// Native `EventTarget` Oilpan listener store (`ListenerStoreCppObj`) tag.
pub const TAG_EVENT_TARGET_LISTENERS: u16 = 2;

/// Native live `HTMLCollection` metadata (`HcMetaCppObj`) tag.
pub const TAG_HC_META: u16 = 3;

/// Unified Oilpan DOM node wrapper (`DomNodeCppObj`) tag.
pub const TAG_DOM_NODE: u16 = 4;

/// Interior-mutable `v8::TracedReference<T>` slot for `cppgc::GarbageCollected`
/// structs.
///
/// Implements [`v8::cppgc::Traced`] so the owning `GarbageCollected::trace`
/// simply calls `visitor.trace(&self.field)`. Reads and writes require an
/// active V8 `PinScope`, proving main-thread isolate access while V8's C++
/// `TracedReference::Reset` write barrier keeps concurrent Oilpan marking safe.
pub struct TracedSlot<T = v8::Value> {
    inner: UnsafeCell<v8::TracedReference<T>>,
}

impl<T> TracedSlot<T> {
    /// Create an empty `TracedSlot` holding no V8 reference.
    #[inline]
    pub fn empty() -> Self {
        Self {
            inner: UnsafeCell::new(v8::TracedReference::empty()),
        }
    }

    /// Create a `TracedSlot` initialized with `val`.
    #[inline]
    pub fn new<'s>(scope: &v8::PinScope<'s, '_, ()>, val: v8::Local<'s, T>) -> Self {
        Self {
            inner: UnsafeCell::new(v8::TracedReference::new(scope, val)),
        }
    }

    /// Read the stored V8 handle if non-empty.
    #[inline]
    pub fn get<'s>(&self, scope: &v8::PinScope<'s, '_, ()>) -> Option<v8::Local<'s, T>> {
        // SAFETY: Caller holds a `PinScope` on this isolate's thread.
        unsafe { (*self.inner.get()).get(scope) }
    }

    /// Overwrite or clear (`None`) the stored V8 handle.
    #[inline]
    pub fn set<'s>(&self, scope: &v8::PinScope<'s, '_, ()>, val: Option<v8::Local<'s, T>>) {
        // SAFETY: Caller holds a `PinScope` on this isolate's thread; V8's
        // `TracedReference::Reset` executes Oilpan's concurrent write barrier.
        unsafe { (*self.inner.get()).reset(scope, val) }
    }

    /// Clear the stored V8 handle back to empty.
    #[inline]
    pub fn clear<'s>(&self, scope: &v8::PinScope<'s, '_, ()>) {
        self.set(scope, None);
    }
}

impl<T> v8::cppgc::Traced for TracedSlot<T> {
    #[inline]
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        // SAFETY: Invoked by Oilpan's GC visitor; `TracedReference` uses
        // atomic slot access internally for concurrent marking.
        unsafe {
            visitor.trace(&*self.inner.get());
        }
    }
}

/// Interior-mutable `v8::cppgc::Member<T>` slot for `cppgc::GarbageCollected`
/// structs (e.g. `EventCppObj` -> optional `UiEventCppObj`).
pub struct MemberSlot<T: v8::cppgc::GarbageCollected> {
    inner: UnsafeCell<v8::cppgc::Member<T>>,
}

impl<T: v8::cppgc::GarbageCollected> MemberSlot<T> {
    /// Create an empty `MemberSlot` (`null`).
    #[inline]
    pub fn empty() -> Self {
        Self {
            inner: UnsafeCell::new(v8::cppgc::Member::empty()),
        }
    }

    /// Assign a newly allocated or stack-pinned cppgc object with Oilpan's
    /// write barrier.
    #[inline]
    pub fn set(&self, _isolate: &v8::Isolate, other: &impl v8::cppgc::GetRustObj<T>) {
        // SAFETY: Caller holds `&v8::Isolate` on the isolate thread; C++
        // `cppgc::Member::operator=` executes Oilpan's write barrier.
        unsafe {
            (*self.inner.get()).set(other);
        }
    }

    /// Clear the stored `Member<T>` back to `null` with Oilpan's write barrier.
    #[inline]
    pub fn clear(&self, _isolate: &v8::Isolate) {
        let null_member = v8::cppgc::Member::<T>::empty();
        // SAFETY: Caller holds `&v8::Isolate` on the isolate thread; C++
        // `cppgc::Member::operator=(nullptr)` executes Oilpan's write barrier.
        unsafe {
            (*self.inner.get()).set(&null_member);
        }
    }

    /// Assign `Some(other)` or clear (`None`) with Oilpan's write barrier.
    #[inline]
    pub fn set_opt(&self, isolate: &v8::Isolate, other: Option<&impl v8::cppgc::GetRustObj<T>>) {
        match other {
            Some(o) => self.set(isolate, o),
            None => self.clear(isolate),
        }
    }

    /// Read the stored `Member<T>` as a stack-pinned `UnsafePtr<T>`.
    ///
    /// # Safety
    /// The caller must keep the returned `UnsafePtr<T>` strictly on the stack
    /// (never store it in heap containers) and ensure `self` is traced by its
    /// owning `GarbageCollected::trace`.
    #[inline]
    pub unsafe fn get_ptr(&self) -> Option<v8::cppgc::UnsafePtr<T>> {
        // SAFETY: `cppgc::Member::Get` reads the stored pointer; caller pins
        // the returned `UnsafePtr` on the stack.
        unsafe { v8::cppgc::UnsafePtr::new(&*self.inner.get()) }
    }
}

impl<T: v8::cppgc::GarbageCollected> v8::cppgc::Traced for MemberSlot<T> {
    #[inline]
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        // SAFETY: Invoked by Oilpan's GC visitor; C++ `cppgc::Member` supports
        // concurrent marking with write barriers.
        unsafe {
            visitor.trace(&*self.inner.get());
        }
    }
}

/// Interior-mutable `v8::cppgc::WeakMember<T>` slot for `cppgc::GarbageCollected`
/// structs (e.g. `DomWrapperStoreCppObj` -> `DomNodeCppObj`).
///
/// # Pinning Invariant
/// Oilpan records the memory address of every traced `WeakMember` so it can
/// automatically zero dead entries during the atomic GC pause. A `WeakMemberSlot`
/// MUST reside at a fixed heap address (inside a `GarbageCollected` object or a
/// heap-pinned chunk owned by one) and MUST NEVER move in memory once traced.
pub struct WeakMemberSlot<T: v8::cppgc::GarbageCollected> {
    inner: UnsafeCell<v8::cppgc::WeakMember<T>>,
}

impl<T: v8::cppgc::GarbageCollected> WeakMemberSlot<T> {
    /// Create an empty `WeakMemberSlot` (`null`).
    #[inline]
    pub fn empty() -> Self {
        Self {
            inner: UnsafeCell::new(v8::cppgc::WeakMember::empty()),
        }
    }

    /// Assign a newly allocated or stack-pinned cppgc object with Oilpan's
    /// write barrier.
    #[inline]
    pub fn set(&self, _isolate: &v8::Isolate, other: &impl v8::cppgc::GetRustObj<T>) {
        // SAFETY: Caller holds `&v8::Isolate` on the isolate thread; C++
        // `cppgc::WeakMember::operator=` executes Oilpan's write barrier.
        unsafe {
            (*self.inner.get()).set(other);
        }
    }

    /// Clear the stored `WeakMember<T>` back to `null` with Oilpan's write barrier.
    #[inline]
    pub fn clear(&self, _isolate: &v8::Isolate) {
        let null_member = v8::cppgc::WeakMember::<T>::empty();
        // SAFETY: Caller holds `&v8::Isolate` on the isolate thread; C++
        // `cppgc::WeakMember::operator=(nullptr)` executes Oilpan's write barrier.
        unsafe {
            (*self.inner.get()).set(&null_member);
        }
    }

    /// Read the stored `WeakMember<T>` as a stack-pinned `UnsafePtr<T>`,
    /// returning `None` if empty or already cleared by Oilpan GC.
    ///
    /// # Safety
    /// The caller must keep the returned `UnsafePtr<T>` strictly on the stack
    /// (never store it in heap containers) and ensure `self` is traced by its
    /// owning `GarbageCollected::trace` at a pinned address.
    #[inline]
    pub unsafe fn get_ptr(&self) -> Option<v8::cppgc::UnsafePtr<T>> {
        // SAFETY: `cppgc::WeakMember::Get` reads the stored pointer; Oilpan
        // zeroes dead weak pointers during atomic pause before mutator resumes.
        unsafe { v8::cppgc::UnsafePtr::new(&*self.inner.get()) }
    }

    /// True when the stored `WeakMember<T>` is `null` (empty or cleared by GC).
    ///
    /// # Safety
    /// Same tracing and isolate-thread contract as [`Self::get_ptr`].
    #[inline]
    pub unsafe fn is_empty(&self) -> bool {
        // SAFETY: `GetRustObj::get_rust_obj` calls `cppgc__WeakMember__Get`.
        unsafe { v8::cppgc::GetRustObj::get_rust_obj(&*self.inner.get()).is_null() }
    }
}

impl<T: v8::cppgc::GarbageCollected> v8::cppgc::Traced for WeakMemberSlot<T> {
    #[inline]
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        // SAFETY: Invoked by Oilpan's GC visitor; C++ `cppgc::WeakMember`
        // registers this fixed address for weak clearing during atomic pause.
        unsafe {
            visitor.trace(&*self.inner.get());
        }
    }
}

/// Uninstantiated marker type for [`TaggedMemberSlot`].
///
/// V8's `cppgc::Member<RustObj>` has identical layout and tracing semantics for
/// every Rust `GarbageCollected` type because Oilpan dispatches `trace` and
/// `drop` dynamically through `RustObjConcrete::dynamic`.
#[doc(hidden)]
pub struct OpaqueGcObj(());

// SAFETY: Marker type is never allocated; tracing dispatches via dynamic pointer.
unsafe impl v8::cppgc::GarbageCollected for OpaqueGcObj {
    fn trace(&self, _visitor: &mut v8::cppgc::Visitor) {}

    fn get_name(&self) -> &'static std::ffi::CStr {
        c"DitingOpaqueGcObj"
    }
}

/// Tag-branded interior-mutable `v8::cppgc::Member` slot allowing a parent
/// `GarbageCollected` object (e.g. `DomNodeCppObj`) to trace and store a
/// `TAG`-branded Oilpan sub-object (e.g. `ListenerStoreCppObj`) across module
/// boundaries without widening private module visibility.
pub struct TaggedMemberSlot<const TAG: u16> {
    inner: UnsafeCell<v8::cppgc::Member<OpaqueGcObj>>,
}

impl<const TAG: u16> TaggedMemberSlot<TAG> {
    /// Create an empty `TaggedMemberSlot` (`null`).
    #[inline]
    pub fn empty() -> Self {
        Self {
            inner: UnsafeCell::new(v8::cppgc::Member::empty()),
        }
    }

    /// Assign a `TAG`-matching cppgc object with Oilpan's write barrier.
    ///
    /// # Safety
    /// `TAG` MUST uniquely correspond to concrete type `T` across all callers.
    #[inline]
    pub unsafe fn set<T: v8::cppgc::GarbageCollected>(
        &self,
        _isolate: &v8::Isolate,
        other: &impl v8::cppgc::GetRustObj<T>,
    ) {
        let raw = other.get_rust_obj();
        // SAFETY: Caller holds `&v8::Isolate`; `Member::set` executes Oilpan's
        // write barrier and stores the underlying `*mut RustObj`.
        unsafe {
            (*self.inner.get()).set(&raw);
        }
    }

    /// Clear the stored `Member` back to `null` with Oilpan's write barrier.
    #[inline]
    pub fn clear(&self, _isolate: &v8::Isolate) {
        let null_member = v8::cppgc::Member::<OpaqueGcObj>::empty();
        // SAFETY: Caller holds `&v8::Isolate`; `Member::set` runs write barrier.
        unsafe {
            (*self.inner.get()).set(&null_member);
        }
    }

    /// Read the stored `Member` as a stack-pinned `UnsafePtr<T>`.
    ///
    /// # Safety
    /// `TAG` MUST match the exact concrete type `T` stored via [`Self::set`],
    /// and the returned `UnsafePtr<T>` must stay strictly on the stack.
    #[inline]
    pub unsafe fn get_ptr<T: v8::cppgc::GarbageCollected>(
        &self,
    ) -> Option<v8::cppgc::UnsafePtr<T>> {
        // SAFETY: Reads the stored `*mut RustObj` pointer from `cppgc::Member`.
        let raw = unsafe { v8::cppgc::GetRustObj::get_rust_obj(&*self.inner.get()) };
        unsafe { v8::cppgc::UnsafePtr::new(&raw) }
    }
}

impl<const TAG: u16> v8::cppgc::Traced for TaggedMemberSlot<TAG> {
    #[inline]
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        // SAFETY: Oilpan traces the underlying `*mut RustObj` via dynamic vtable.
        unsafe {
            visitor.trace(&*self.inner.get());
        }
    }
}

/// True when `isolate` has an attached `v8::cppgc::Heap`.
#[inline]
pub fn has_cpp_heap(isolate: &mut v8::Isolate) -> bool {
    isolate.get_cpp_heap().is_some()
}

/// Allocate `value` on `isolate`'s `CppHeap` without wrapping a JS object
/// (used for sub-objects referenced via [`MemberSlot`]).
///
/// The caller must immediately root or store the returned `UnsafePtr<T>` in a
/// traced `Member` / `MemberSlot` or wrap a JS object with it.
#[inline]
pub fn alloc<T: v8::cppgc::GarbageCollected + 'static>(
    isolate: &mut v8::Isolate,
    value: T,
) -> Option<v8::cppgc::UnsafePtr<T>> {
    let heap = isolate.get_cpp_heap()?;
    // SAFETY: `heap` belongs to `isolate`; caller roots/stores the returned
    // stack-pinned `UnsafePtr<T>`.
    Some(unsafe { v8::cppgc::make_garbage_collected(heap, value) })
}

/// Allocate `value` on `isolate`'s `CppHeap` and attach it to JS API wrapper
/// `wrapper` under `TAG`.
///
/// Returns `None` if `wrapper` is not an API wrapper (`!wrapper.is_api_wrapper()`)
/// or if `isolate` has no `CppHeap`.
#[inline]
pub fn alloc_and_wrap<const TAG: u16, T: v8::cppgc::GarbageCollected + 'static>(
    isolate: &mut v8::Isolate,
    wrapper: v8::Local<'_, v8::Object>,
    value: T,
) -> Option<v8::cppgc::UnsafePtr<T>> {
    if !wrapper.is_api_wrapper() {
        return None;
    }
    let heap = isolate.get_cpp_heap()?;
    // SAFETY: `heap` belongs to `isolate`, `wrapper.is_api_wrapper()` is true,
    // and `TAG` uniquely identifies `T` on this `CppHeap`.
    let ptr = unsafe { v8::cppgc::make_garbage_collected(heap, value) };
    unsafe {
        v8::Object::wrap::<TAG, T>(isolate, wrapper, &ptr);
    }
    Some(ptr)
}

/// Safely unwrap a `TAG`-branded `CppHeap` object from `wrapper`.
///
/// Checks `wrapper.is_api_wrapper()` before calling `v8::Object::unwrap`,
/// returning `None` cleanly on plain JS objects, Proxies, revoked Proxies,
/// unwrapped API objects, or objects wrapped with a different tag.
///
/// # Safety
/// - `TAG` MUST match the exact concrete type `T` used in `alloc_and_wrap::<TAG, T>`.
/// - The returned `UnsafePtr<T>` MUST stay strictly on the stack and MUST NOT
///   outlive a GC safepoint without `wrapper` remaining rooted.
#[inline]
pub unsafe fn unwrap<const TAG: u16, T: v8::cppgc::GarbageCollected>(
    isolate: &mut v8::Isolate,
    wrapper: v8::Local<'_, v8::Object>,
) -> Option<v8::cppgc::UnsafePtr<T>> {
    if !wrapper.is_api_wrapper() {
        return None;
    }
    // SAFETY: `wrapper.is_api_wrapper()` is true and caller guarantees `TAG` <-> `T`.
    unsafe { v8::Object::unwrap::<TAG, T>(isolate, wrapper) }
}

/// Unwrap `wrapper` under `TAG` and invoke `f(&T)` with the stack-pinned
/// `UnsafePtr<T>` kept alive across the closure.
///
/// # Safety
/// `TAG` MUST match the exact concrete type `T` used in `alloc_and_wrap::<TAG, T>`.
#[inline]
pub unsafe fn with_unwrapped<const TAG: u16, T: v8::cppgc::GarbageCollected, R>(
    isolate: &mut v8::Isolate,
    wrapper: v8::Local<'_, v8::Object>,
    f: impl FnOnce(&T) -> R,
) -> Option<R> {
    // SAFETY: Caller guarantees `TAG` <-> `T`; `ptr` stays on the stack for `f`.
    let ptr = unsafe { unwrap::<TAG, T>(isolate, wrapper)? };
    Some(f(unsafe { ptr.as_ref() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::{SharedIsolate, Vm};
    use std::cell::Cell;
    use std::ffi::CStr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TAG_A: u16 = 1001;
    const TAG_B: u16 = 1002;

    struct ChildNode {
        score: Cell<i32>,
        extra: TracedSlot<v8::Value>,
        drops: Arc<AtomicUsize>,
    }

    unsafe impl v8::cppgc::GarbageCollected for ChildNode {
        fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
            visitor.trace(&self.extra);
        }

        fn get_name(&self) -> &'static CStr {
            c"TestChildNode"
        }
    }

    impl Drop for ChildNode {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct ParentNode {
        id: Cell<i32>,
        peer: TracedSlot<v8::Value>,
        child: MemberSlot<ChildNode>,
        traces: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }

    unsafe impl v8::cppgc::GarbageCollected for ParentNode {
        fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
            self.traces.fetch_add(1, Ordering::SeqCst);
            visitor.trace(&self.peer);
            visitor.trace(&self.child);
        }

        fn get_name(&self) -> &'static CStr {
            c"TestParentNode"
        }
    }

    impl Drop for ParentNode {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct OtherTagNode {
        _val: i32,
    }

    unsafe impl v8::cppgc::GarbageCollected for OtherTagNode {
        fn trace(&self, _visitor: &mut v8::cppgc::Visitor) {}

        fn get_name(&self) -> &'static CStr {
            c"TestOtherTagNode"
        }
    }

    struct TestCounters {
        parent_traces: Arc<AtomicUsize>,
        parent_drops: Arc<AtomicUsize>,
        child_drops: Arc<AtomicUsize>,
    }

    fn install_test_native_ctor(
        scope: &mut v8::PinScope<'_, '_>,
        internal_fields: i32,
        counters: &TestCounters,
    ) {
        let global = scope.get_current_context().global(scope);
        let data = v8::External::new(
            scope,
            Box::into_raw(Box::new(TestCounters {
                parent_traces: Arc::clone(&counters.parent_traces),
                parent_drops: Arc::clone(&counters.parent_drops),
                child_drops: Arc::clone(&counters.child_drops),
            })) as *mut std::ffi::c_void,
        );

        let ctor_tmpl = v8::FunctionTemplate::builder(
            |scope: &mut v8::PinScope<'_, '_>,
             args: v8::FunctionCallbackArguments,
             _rv: v8::ReturnValue| {
                let ext = v8::Local::<v8::External>::try_from(args.data()).unwrap();
                let c = unsafe { &*(ext.value() as *const TestCounters) };
                let this = args.this();
                assert!(
                    this.is_api_wrapper(),
                    "FunctionTemplate constructed `this` must be an API wrapper"
                );
                let id = args.get(0).int32_value(scope).unwrap_or(0);
                let peer = args.get(1);
                let child_score = args.get(2).int32_value(scope).unwrap_or(0);
                let child_node = ChildNode {
                    score: Cell::new(child_score),
                    extra: if peer.is_undefined() {
                        TracedSlot::empty()
                    } else {
                        TracedSlot::new(scope, peer)
                    },
                    drops: Arc::clone(&c.child_drops),
                };
                let child = alloc(scope, child_node).expect("CppHeap must be present");
                let node = ParentNode {
                    id: Cell::new(id),
                    peer: if peer.is_undefined() {
                        TracedSlot::empty()
                    } else {
                        TracedSlot::new(scope, peer)
                    },
                    child: MemberSlot::empty(),
                    traces: Arc::clone(&c.parent_traces),
                    drops: Arc::clone(&c.parent_drops),
                };
                let wrapped =
                    alloc_and_wrap::<TAG_A, ParentNode>(scope, this, node).expect("wrap succeeds");
                unsafe { wrapped.as_ref() }.child.set(scope, &child);
            },
        )
        .data(data.into())
        .build(scope);

        if internal_fields > 0 {
            ctor_tmpl
                .instance_template(scope)
                .set_internal_field_count(internal_fields as usize);
        }

        let proto = ctor_tmpl.prototype_template(scope);
        let get_id = v8::FunctionTemplate::new(
            scope,
            |scope: &mut v8::PinScope<'_, '_>,
             args: v8::FunctionCallbackArguments,
             mut rv: v8::ReturnValue| {
                let Some(val) = (unsafe {
                    with_unwrapped::<TAG_A, ParentNode, i32>(scope, args.this(), |n| n.id.get())
                }) else {
                    let msg = v8::String::new(scope, "Illegal invocation").unwrap();
                    let err = v8::Exception::type_error(scope, msg);
                    scope.throw_exception(err);
                    return;
                };
                rv.set_int32(val);
            },
        );
        let get_peer = v8::FunctionTemplate::new(
            scope,
            |scope: &mut v8::PinScope<'_, '_>,
             args: v8::FunctionCallbackArguments,
             mut rv: v8::ReturnValue| {
                let Some(ptr) = (unsafe { unwrap::<TAG_A, ParentNode>(scope, args.this()) }) else {
                    let msg = v8::String::new(scope, "Illegal invocation").unwrap();
                    let err = v8::Exception::type_error(scope, msg);
                    scope.throw_exception(err);
                    return;
                };
                let node = unsafe { ptr.as_ref() };
                if let Some(v) = node.peer.get(scope) {
                    rv.set(v);
                } else {
                    rv.set_null();
                }
            },
        );
        let set_peer = v8::FunctionTemplate::new(
            scope,
            |scope: &mut v8::PinScope<'_, '_>,
             args: v8::FunctionCallbackArguments,
             _rv: v8::ReturnValue| {
                let Some(ptr) = (unsafe { unwrap::<TAG_A, ParentNode>(scope, args.this()) }) else {
                    let msg = v8::String::new(scope, "Illegal invocation").unwrap();
                    let err = v8::Exception::type_error(scope, msg);
                    scope.throw_exception(err);
                    return;
                };
                let node = unsafe { ptr.as_ref() };
                let v = args.get(0);
                if v.is_null_or_undefined() {
                    node.peer.clear(scope);
                } else {
                    node.peer.set(scope, Some(v));
                }
            },
        );
        let get_child_score = v8::FunctionTemplate::new(
            scope,
            |scope: &mut v8::PinScope<'_, '_>,
             args: v8::FunctionCallbackArguments,
             mut rv: v8::ReturnValue| {
                let Some(ptr) = (unsafe { unwrap::<TAG_A, ParentNode>(scope, args.this()) }) else {
                    let msg = v8::String::new(scope, "Illegal invocation").unwrap();
                    let err = v8::Exception::type_error(scope, msg);
                    scope.throw_exception(err);
                    return;
                };
                let score = unsafe {
                    ptr.as_ref()
                        .child
                        .get_ptr()
                        .map_or(-1, |c| c.as_ref().score.get())
                };
                rv.set_int32(score);
            },
        );

        let k_id = v8::String::new(scope, "id").unwrap();
        let k_peer = v8::String::new(scope, "peer").unwrap();
        let k_score = v8::String::new(scope, "childScore").unwrap();
        proto.set_accessor_property(k_id.into(), Some(get_id), None, v8::PropertyAttribute::NONE);
        proto.set_accessor_property(
            k_peer.into(),
            Some(get_peer),
            Some(set_peer),
            v8::PropertyAttribute::NONE,
        );
        proto.set_accessor_property(
            k_score.into(),
            Some(get_child_score),
            None,
            v8::PropertyAttribute::NONE,
        );

        let ctor_fn = ctor_tmpl.get_function(scope).unwrap();
        let name = v8::String::new(scope, "NativeBox").unwrap();
        global.set(scope, name.into(), ctor_fn.into());

        // Also install a differently tagged constructor to verify tag isolation.
        let other_tmpl = v8::FunctionTemplate::new(
            scope,
            |scope: &mut v8::PinScope<'_, '_>,
             args: v8::FunctionCallbackArguments,
             _rv: v8::ReturnValue| {
                alloc_and_wrap::<TAG_B, OtherTagNode>(
                    scope,
                    args.this(),
                    OtherTagNode { _val: 77 },
                )
                .expect("other tag wrap succeeds");
            },
        );
        let other_fn = other_tmpl.get_function(scope).unwrap();
        let other_name = v8::String::new(scope, "OtherTagBox").unwrap();
        global.set(scope, other_name.into(), other_fn.into());

        // Also verify ObjectTemplate API wrapper rules:
        // - bare `ObjectTemplate::new(scope)` with 0 internal fields is a plain JSObject (`!is_api_wrapper()`)
        // - `ObjectTemplate::new(scope)` with `set_internal_field_count(>= 1)` IS an API wrapper (`is_api_wrapper()`)
        // - `FunctionTemplate::instance_template()` (even with 0 internal fields) IS an API wrapper!
        let make_ot = v8::Function::new(
            scope,
            |scope: &mut v8::PinScope<'_, '_>,
             _args: v8::FunctionCallbackArguments,
             mut rv: v8::ReturnValue| {
                let ot_bare = v8::ObjectTemplate::new(scope);
                let obj_bare = ot_bare.new_instance(scope).unwrap();
                assert!(
                    !obj_bare.is_api_wrapper(),
                    "bare ObjectTemplate(0 fields) is not an API wrapper"
                );
                let ot_if = v8::ObjectTemplate::new(scope);
                ot_if.set_internal_field_count(1);
                let obj_if = ot_if.new_instance(scope).unwrap();
                let proto = v8::Object::new(scope);
                assert_eq!(obj_if.set_prototype(scope, proto.into()), Some(true));
                assert!(
                    obj_if.is_api_wrapper(),
                    "ObjectTemplate with internal_field_count(1) must remain an API wrapper after set_prototype"
                );
                let wrapped_if = alloc_and_wrap::<TAG_B, OtherTagNode>(
                    scope,
                    obj_if,
                    OtherTagNode { _val: 55 },
                );
                assert!(wrapped_if.is_some(), "alloc_and_wrap on ObjectTemplate(1) succeeds");
                assert!(
                    unsafe { unwrap::<TAG_B, OtherTagNode>(scope, obj_if) }.is_some(),
                    "unwrap on ObjectTemplate(1) succeeds"
                );
                let ft = v8::FunctionTemplate::new(
                    scope,
                    |_: &mut v8::PinScope<'_, '_>,
                     _: v8::FunctionCallbackArguments,
                     _: v8::ReturnValue| {},
                );
                let obj_ft = ft.instance_template(scope).new_instance(scope).unwrap();
                assert!(
                    obj_ft.is_api_wrapper(),
                    "FunctionTemplate::instance_template must be an API wrapper"
                );
                rv.set_bool(true);
            },
        )
        .unwrap();
        let ot_name = v8::String::new(scope, "checkObjectTemplate").unwrap();
        global.set(scope, ot_name.into(), make_ot.into());
    }

    #[test]
    fn cppgc_available_on_fresh_and_shared_isolates() {
        // 1. Fresh Vm::new()
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            assert!(has_cpp_heap(scope), "Vm::new() must have default CppHeap");
        });
        drop(vm);

        // 2. SharedIsolate::new() with multiple contexts
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared);
        vm_a.with_scope(|scope| {
            assert!(
                has_cpp_heap(scope),
                "SharedIsolate context A must have CppHeap"
            );
        });
        vm_b.with_scope(|scope| {
            assert!(
                has_cpp_heap(scope),
                "SharedIsolate context B must have CppHeap"
            );
        });
    }

    #[test]
    fn cppgc_wrap_unwrap_subclasses_cycles_and_tag_isolation() {
        // Test BOTH internal_field_count = 0 and internal_field_count = 2.
        for internal_fields in [0, 2] {
            let counters = TestCounters {
                parent_traces: Arc::new(AtomicUsize::new(0)),
                parent_drops: Arc::new(AtomicUsize::new(0)),
                child_drops: Arc::new(AtomicUsize::new(0)),
            };
            let mut vm = Vm::new();
            vm.with_scope(|scope| {
                install_test_native_ctor(scope, internal_fields, &counters);
            });

            let out = vm
                .eval_string(
                    r#"
                    (() => {
                        if (!checkObjectTemplate()) throw new Error('ObjectTemplate failed');

                        // Direct construction + Member<ChildNode> + TracedReference
                        const payload = { tag: 'live' };
                        globalThis.kept = new NativeBox(42, payload, 99);
                        if (globalThis.kept.id !== 42) throw new Error('id mismatch');
                        if (globalThis.kept.peer !== payload) throw new Error('peer mismatch');
                        if (globalThis.kept.childScore !== 99) throw new Error('childScore mismatch');

                        // ES6 class subclassing (single & multi-level) + Reflect.construct
                        class SubBox extends NativeBox {
                            constructor(id, peer, score) {
                                super(id, peer, score);
                                this.extraProp = 'sub';
                            }
                        }
                        class DeepSubBox extends SubBox {}
                        const sub = new SubBox(7, { from: 'sub' }, 123);
                        if (sub.id !== 7 || sub.peer.from !== 'sub' || sub.childScore !== 123) {
                            throw new Error('SubBox failed');
                        }
                        const deep = new DeepSubBox(8, { from: 'deep' }, 456);
                        if (deep.id !== 8 || deep.peer.from !== 'deep' || deep.childScore !== 456) {
                            throw new Error('DeepSubBox failed');
                        }
                        function CustomNewTarget() {}
                        const reflected = Reflect.construct(NativeBox, [9, { from: 'reflect' }, 789], CustomNewTarget);
                        if (Object.getPrototypeOf(reflected) !== CustomNewTarget.prototype) {
                            throw new Error('Reflect.construct proto mismatch');
                        }
                        const idGetter = Object.getOwnPropertyDescriptor(NativeBox.prototype, 'id').get;
                        if (idGetter.call(reflected) !== 9) throw new Error('Reflect.construct unwrap failed');

                        // Create JS <-> CppHeap reference cycles that must be collected on GC!
                        for (let i = 0; i < 64; i++) {
                            const box = new SubBox(i, null, i * 2);
                            const ring = { back: box, payload: 'x'.repeat(64) };
                            box.peer = ring; // JS(box) -> CppHeap(ParentNode) -> TracedRef(ring) -> JS(box)
                        }

                        // Adversarial receivers: plain {}, wrong tag, Proxy, revoked Proxy
                        let proxyTraps = 0;
                        const proxy = new Proxy(globalThis.kept, {
                            get() { proxyTraps++; return 0; },
                            getPrototypeOf() { proxyTraps++; return NativeBox.prototype; },
                        });
                        const rev = Proxy.revocable(globalThis.kept, {});
                        rev.revoke();
                        const other = new OtherTagBox();
                        for (const bad of [{}, Object.create(NativeBox.prototype), other, proxy, rev.proxy]) {
                            let threw = false;
                            try {
                                idGetter.call(bad);
                            } catch (e) {
                                threw = e instanceof TypeError;
                            }
                            if (!threw) throw new Error('expected TypeError on bad receiver');
                        }
                        if (proxyTraps !== 0) throw new Error('proxy traps fired: ' + proxyTraps);
                        return 'ok';
                    })()
                "#,
                )
                .unwrap();
            assert_eq!(out, "ok");

            // Force full GC cycles — cycles (64) + sub/deep/reflected (3) = 67 transient nodes
            // should be collected while `globalThis.kept` stays alive and intact!
            for _ in 0..4 {
                vm.shrink_heap();
            }
            assert!(
                counters.parent_traces.load(Ordering::SeqCst) > 0,
                "cppgc must trace ParentNode (internal_fields={internal_fields})"
            );
            assert!(
                counters.parent_drops.load(Ordering::SeqCst) >= 64,
                "JS<->CppHeap cycles must be collected: parent_drops={} (internal_fields={internal_fields})",
                counters.parent_drops.load(Ordering::SeqCst)
            );
            assert!(
                counters.child_drops.load(Ordering::SeqCst) >= 64,
                "Member<ChildNode> targets must be collected: child_drops={}",
                counters.child_drops.load(Ordering::SeqCst)
            );

            // `globalThis.kept` and its TracedReference `peer` + `Member<ChildNode>` MUST survive GC!
            assert_eq!(
                vm.eval_string("globalThis.kept.id + ':' + globalThis.kept.peer.tag + ':' + globalThis.kept.childScore")
                    .unwrap(),
                "42:live:99"
            );

            // Release root and collect remaining node.
            vm.eval_string("globalThis.kept = null;").unwrap();
            for _ in 0..4 {
                vm.shrink_heap();
            }
            assert_eq!(
                counters.parent_drops.load(Ordering::SeqCst),
                68,
                "all 68 ParentNodes must drop once unrooted"
            );
            assert_eq!(
                counters.child_drops.load(Ordering::SeqCst),
                68,
                "all 68 ChildNodes must drop once unrooted"
            );
        }
    }

    #[test]
    fn cppgc_shared_isolate_multi_context_disposal_zero_uaf() {
        let shared = SharedIsolate::new();

        let counters_a = TestCounters {
            parent_traces: Arc::new(AtomicUsize::new(0)),
            parent_drops: Arc::new(AtomicUsize::new(0)),
            child_drops: Arc::new(AtomicUsize::new(0)),
        };
        let counters_b = TestCounters {
            parent_traces: Arc::new(AtomicUsize::new(0)),
            parent_drops: Arc::new(AtomicUsize::new(0)),
            child_drops: Arc::new(AtomicUsize::new(0)),
        };

        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared.clone());
        vm_a.with_scope(|scope| install_test_native_ctor(scope, 0, &counters_a));
        vm_b.with_scope(|scope| install_test_native_ctor(scope, 0, &counters_b));

        // Context A roots cyclic CppHeap objects on its globalThis (never cleared before drop!).
        vm_a.eval_string(
            r#"
            globalThis.roots = [];
            for (let i = 0; i < 32; i++) {
                const b = new NativeBox(i, null, i + 100);
                b.peer = { selfRef: b, idx: i };
                globalThis.roots.push(b);
            }
            "#,
        )
        .unwrap();

        // Context B roots its own CppHeap object.
        vm_b.eval_string(
            r#"
            globalThis.bRoot = new NativeBox(999, { label: 'ctx-B' }, 777);
            "#,
        )
        .unwrap();

        // Drop Context A while Context B stays alive on the same SharedIsolate.
        drop(vm_a);
        for _ in 0..4 {
            shared.borrow_mut().shrink_heap();
        }
        assert_eq!(
            counters_a.parent_drops.load(Ordering::SeqCst),
            32,
            "all 32 Context A CppHeap nodes must be collected after Context A disposal"
        );
        assert_eq!(
            counters_a.child_drops.load(Ordering::SeqCst),
            32,
            "all 32 Context A ChildNodes must be collected after Context A disposal"
        );

        // Context B must remain 100% healthy after Context A's CppHeap nodes swept.
        assert_eq!(
            vm_b.eval_string("globalThis.bRoot.id + ':' + globalThis.bRoot.peer.label + ':' + globalThis.bRoot.childScore")
                .unwrap(),
            "999:ctx-B:777"
        );
        assert_eq!(counters_b.parent_drops.load(Ordering::SeqCst), 0);

        // Drop Context B and SharedIsolate while `bRoot` is STILL rooted on B's globalThis:
        // Isolate teardown must cleanly destroy CppHeap + TracedReference with zero crash/UAF.
        drop(vm_b);
        drop(shared);
        assert_eq!(
            counters_b.parent_drops.load(Ordering::SeqCst),
            1,
            "Context B's CppHeap node must drop cleanly on SharedIsolate teardown"
        );
        assert_eq!(
            counters_b.child_drops.load(Ordering::SeqCst),
            1,
            "Context B's ChildNode must drop cleanly on SharedIsolate teardown"
        );
    }

    #[test]
    fn cppgc_fast_api_turbofan_15k_unwrap() {
        unsafe extern "C" fn fast_get_id(
            recv: v8::Local<v8::Value>,
            options: *mut v8::fast_api::FastApiCallbackOptions,
        ) -> i32 {
            let opts = unsafe { &*options };
            v8::callback_scope!(unsafe scope, opts);
            let Ok(obj) = v8::Local::<v8::Object>::try_from(recv) else {
                let msg = v8::String::new(scope, "Illegal invocation").unwrap();
                let err = v8::Exception::type_error(scope, msg);
                scope.throw_exception(err);
                return 0;
            };
            let Some(val) =
                (unsafe { with_unwrapped::<TAG_A, ParentNode, i32>(scope, obj, |n| n.id.get()) })
            else {
                let msg = v8::String::new(scope, "Illegal invocation").unwrap();
                let err = v8::Exception::type_error(scope, msg);
                scope.throw_exception(err);
                return 0;
            };
            val
        }

        #[repr(transparent)]
        struct SyncInfo(v8::fast_api::CFunctionInfo);
        unsafe impl Sync for SyncInfo {}
        #[repr(transparent)]
        struct SyncFn([v8::fast_api::CFunction; 1]);
        unsafe impl Sync for SyncFn {}

        const ARGS: &[v8::fast_api::CTypeInfo] = &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ];
        static INFO: SyncInfo = SyncInfo(v8::fast_api::CFunctionInfo::new(
            v8::fast_api::Type::Int32.as_info(),
            ARGS,
            v8::fast_api::Int64Representation::Number,
        ));
        static CFUNC: SyncFn = SyncFn([v8::fast_api::CFunction::new(
            fast_get_id as *const std::ffi::c_void,
            &INFO.0,
        )]);

        let counters = TestCounters {
            parent_traces: Arc::new(AtomicUsize::new(0)),
            parent_drops: Arc::new(AtomicUsize::new(0)),
            child_drops: Arc::new(AtomicUsize::new(0)),
        };
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            install_test_native_ctor(scope, 0, &counters);
            let global = scope.get_current_context().global(scope);
            let k_nb = v8::String::new(scope, "NativeBox").unwrap();
            let nb =
                v8::Local::<v8::Object>::try_from(global.get(scope, k_nb.into()).unwrap()).unwrap();
            let k_proto = v8::String::new(scope, "prototype").unwrap();
            let proto =
                v8::Local::<v8::Object>::try_from(nb.get(scope, k_proto.into()).unwrap()).unwrap();
            let fast_tmpl = v8::FunctionTemplate::builder(
                |scope: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments,
                 mut rv: v8::ReturnValue| {
                    let Some(val) = (unsafe {
                        with_unwrapped::<TAG_A, ParentNode, i32>(scope, args.this(), |n| n.id.get())
                    }) else {
                        let msg = v8::String::new(scope, "Illegal invocation").unwrap();
                        let err = v8::Exception::type_error(scope, msg);
                        scope.throw_exception(err);
                        return;
                    };
                    rv.set_int32(val);
                },
            )
            .build_fast(scope, &CFUNC.0);
            let gf = fast_tmpl.get_function(scope).unwrap();
            let mut desc =
                v8::PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k_fid = v8::String::new(scope, "fastId").unwrap();
            proto.define_property(scope, k_fid.into(), &desc);
        });

        let out = vm
            .eval_string(
                r#"
                (() => {
                    class Sub extends NativeBox {}
                    const a = new NativeBox(11, null, 0);
                    const b = new Sub(13, null, 0);
                    function hot(n) {
                        let s = 0;
                        for (let i = 0; i < n; i++) {
                            s += a.fastId + b.fastId;
                        }
                        return s;
                    }
                    const sum = hot(15000);
                    if (sum !== 15000 * 24) throw new Error('sum=' + sum);

                    const g = Object.getOwnPropertyDescriptor(NativeBox.prototype, 'fastId').get;
                    const bads = [{}, null, undefined, 42, new OtherTagBox(), new Proxy(a, {})];
                    for (let i = 0; i < 15000; i++) {
                        let threw = false;
                        try { g.call(bads[i % bads.length]); } catch (e) { threw = e instanceof TypeError; }
                        if (!threw) throw new Error('expected TypeError at ' + i);
                    }
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "ok");
    }

    #[test]
    fn cppgc_wrap_coexists_with_internal_fields_0_and_1() {
        // Empirically verify V8 158 `Object::wrap::<TAG_EVENT_TARGET_LISTENERS, _>`
        // is 100% orthogonal to `InternalField(0)` and `InternalField(1)` aligned
        // pointers (exact `DomWrapperTable` layout, field counts 2 and 3), across
        // writes before/after wrap, full GC cycles, `MemberSlot::clear`, and
        // `SharedIsolate` multi-context teardown.
        const DOM_PTR_TAG: u16 = 0;
        let p0: usize = (0b101usize << 45) | (1usize << 44) | (1234usize << 1);
        let p1: usize = (0b101usize << 45) | (5678usize << 1);
        let p0_after: usize = (0b101usize << 45) | (1usize << 44) | (4321usize << 1);
        let p1_after: usize = (0b101usize << 45) | (8765usize << 1);

        for field_count in [2usize, 3usize] {
            let parent_traces = Arc::new(AtomicUsize::new(0));
            let parent_drops = Arc::new(AtomicUsize::new(0));
            let child_drops = Arc::new(AtomicUsize::new(0));

            let shared = SharedIsolate::new();
            let mut vm = Vm::new_in_shared_isolate(shared.clone());

            vm.with_scope(|scope| {
                let ot = v8::ObjectTemplate::new(scope);
                ot.set_internal_field_count(field_count);
                let obj = ot.new_instance(scope).expect("ObjectTemplate instance");
                assert!(obj.is_api_wrapper());
                assert_eq!(obj.internal_field_count(), field_count);

                // Stamp InternalField(0) and InternalField(1) BEFORE Object::wrap.
                obj.set_aligned_pointer_in_internal_field(
                    0,
                    p0 as *const std::ffi::c_void,
                    DOM_PTR_TAG,
                );
                obj.set_aligned_pointer_in_internal_field(
                    1,
                    p1 as *const std::ffi::c_void,
                    DOM_PTR_TAG,
                );

                // Wrap CppHeap object under TAG_EVENT_TARGET_LISTENERS.
                let ring = v8::Object::new(scope);
                let k_back = v8::String::new(scope, "back").unwrap();
                ring.set(scope, k_back.into(), obj.into());
                let child_node = ChildNode {
                    score: Cell::new(321),
                    extra: TracedSlot::new(scope, ring.into()),
                    drops: Arc::clone(&child_drops),
                };
                let child = alloc(scope, child_node).expect("CppHeap present");
                let parent_node = ParentNode {
                    id: Cell::new(777),
                    peer: TracedSlot::new(scope, ring.into()),
                    child: MemberSlot::empty(),
                    traces: Arc::clone(&parent_traces),
                    drops: Arc::clone(&parent_drops),
                };
                let wrapped = alloc_and_wrap::<TAG_EVENT_TARGET_LISTENERS, ParentNode>(
                    scope,
                    obj,
                    parent_node,
                )
                .expect("alloc_and_wrap succeeds on internal-field ObjectTemplate");
                unsafe { wrapped.as_ref() }.child.set(scope, &child);

                // Verify InternalField(0/1) AND unwrap are completely intact!
                let got_p0 =
                    unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
                let got_p1 =
                    unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) } as usize;
                assert_eq!(
                    got_p0, p0,
                    "field 0 corrupted by Object::wrap (count={field_count})"
                );
                assert_eq!(
                    got_p1, p1,
                    "field 1 corrupted by Object::wrap (count={field_count})"
                );
                let unwrapped_id = unsafe {
                    with_unwrapped::<TAG_EVENT_TARGET_LISTENERS, ParentNode, i32>(scope, obj, |n| {
                        n.id.get()
                    })
                };
                assert_eq!(unwrapped_id, Some(777));

                // Mutate InternalField(0/1) AFTER Object::wrap and re-verify unwrap!
                obj.set_aligned_pointer_in_internal_field(
                    0,
                    p0_after as *const std::ffi::c_void,
                    DOM_PTR_TAG,
                );
                obj.set_aligned_pointer_in_internal_field(
                    1,
                    p1_after as *const std::ffi::c_void,
                    DOM_PTR_TAG,
                );
                assert_eq!(
                    unsafe {
                        with_unwrapped::<TAG_EVENT_TARGET_LISTENERS, ParentNode, i32>(
                            scope,
                            obj,
                            |n| n.id.get(),
                        )
                    },
                    Some(777),
                    "Object::wrap corrupted by InternalField(0/1) writes (count={field_count})"
                );

                // Root `obj` on globalThis across GC cycles.
                let global = scope.get_current_context().global(scope);
                let k_obj = v8::String::new(scope, "__coexistObj").unwrap();
                global.set(scope, k_obj.into(), obj.into());

                // Also create 16 unrooted cyclic objects with both internal fields + CppHeap wrap.
                for i in 0..16 {
                    let cyc = ot.new_instance(scope).unwrap();
                    cyc.set_aligned_pointer_in_internal_field(
                        0,
                        p0 as *const std::ffi::c_void,
                        DOM_PTR_TAG,
                    );
                    cyc.set_aligned_pointer_in_internal_field(
                        1,
                        p1 as *const std::ffi::c_void,
                        DOM_PTR_TAG,
                    );
                    let back = v8::Object::new(scope);
                    back.set(scope, k_back.into(), cyc.into());
                    let cyc_node = ParentNode {
                        id: Cell::new(i),
                        peer: TracedSlot::new(scope, back.into()),
                        child: MemberSlot::empty(),
                        traces: Arc::clone(&parent_traces),
                        drops: Arc::clone(&parent_drops),
                    };
                    let _ = alloc_and_wrap::<TAG_EVENT_TARGET_LISTENERS, ParentNode>(
                        scope, cyc, cyc_node,
                    )
                    .unwrap();
                }
            });

            // Run full GC cycles.
            for _ in 0..4 {
                vm.shrink_heap();
            }
            assert!(
                parent_drops.load(Ordering::SeqCst) >= 16,
                "cyclic wrapped internal-field objects must be collected (count={field_count})"
            );
            assert_eq!(
                child_drops.load(Ordering::SeqCst),
                0,
                "live MemberSlot child must survive GC"
            );

            // Re-check rooted object's InternalField(0/1), unwrap, and test MemberSlot::clear().
            vm.with_scope(|scope| {
                let global = scope.get_current_context().global(scope);
                let k_obj = v8::String::new(scope, "__coexistObj").unwrap();
                let obj =
                    v8::Local::<v8::Object>::try_from(global.get(scope, k_obj.into()).unwrap())
                        .unwrap();
                assert_eq!(
                    unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize,
                    p0_after
                );
                assert_eq!(
                    unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) } as usize,
                    p1_after
                );
                let ptr = unsafe { unwrap::<TAG_EVENT_TARGET_LISTENERS, ParentNode>(scope, obj) }
                    .expect("wrapped survives GC");
                let node = unsafe { ptr.as_ref() };
                assert_eq!(node.id.get(), 777);
                assert_eq!(
                    unsafe { node.child.get_ptr().map(|c| c.as_ref().score.get()) },
                    Some(321)
                );
                // Clear MemberSlot and verify child drops on next GC while parent stays alive.
                node.child.clear(scope);
                assert!(unsafe { node.child.get_ptr() }.is_none());
            });

            for _ in 0..4 {
                vm.shrink_heap();
            }
            assert_eq!(
                child_drops.load(Ordering::SeqCst),
                1,
                "cleared MemberSlot child must drop on GC"
            );

            // Unroot parent and verify clean drop.
            vm.eval_string("globalThis.__coexistObj = null;").unwrap();
            for _ in 0..4 {
                vm.shrink_heap();
            }
            assert_eq!(parent_drops.load(Ordering::SeqCst), 17);
            drop(vm);
            drop(shared);
        }
    }

    #[test]
    fn cppgc_weak_member_slot_persistent_pinned_chunk_and_demote_promote() {
        use std::sync::atomic::{AtomicPtr, AtomicU64};

        struct DomLeaf {
            nid: Cell<i32>,
            wrapper: TracedSlot<v8::Object>,
            drops: Arc<AtomicUsize>,
        }
        unsafe impl v8::cppgc::GarbageCollected for DomLeaf {
            fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
                visitor.trace(&self.wrapper);
            }
            fn get_name(&self) -> &'static CStr {
                c"TestDomLeaf"
            }
        }
        impl Drop for DomLeaf {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }

        struct Slot {
            weak: WeakMemberSlot<DomLeaf>,
            strong: MemberSlot<DomLeaf>,
        }
        struct Chunk {
            live: AtomicU64,
            conn: AtomicU64,
            slots: [Slot; 4],
            next: *mut Chunk,
        }
        struct Store {
            head: AtomicPtr<Chunk>,
        }
        unsafe impl v8::cppgc::GarbageCollected for Store {
            fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
                let mut cur = self.head.load(Ordering::Acquire);
                while !cur.is_null() {
                    let c = unsafe { &*cur };
                    let mut l = c.live.load(Ordering::Acquire);
                    while l != 0 {
                        let b = l.trailing_zeros() as usize;
                        l &= l - 1;
                        visitor.trace(&c.slots[b].weak);
                    }
                    let mut k = c.conn.load(Ordering::Acquire);
                    while k != 0 {
                        let b = k.trailing_zeros() as usize;
                        k &= k - 1;
                        visitor.trace(&c.slots[b].strong);
                    }
                    cur = c.next;
                }
            }
            fn get_name(&self) -> &'static CStr {
                c"TestWeakStore"
            }
        }
        impl Drop for Store {
            fn drop(&mut self) {
                let mut cur = *self.head.get_mut();
                while !cur.is_null() {
                    let b = unsafe { Box::from_raw(cur) };
                    cur = b.next;
                    drop(b);
                }
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let mut vm = Vm::new();
        let (store_p, chunk_ptr) = vm.with_scope(|scope| {
            let store_u = alloc(
                scope,
                Store {
                    head: AtomicPtr::new(std::ptr::null_mut()),
                },
            )
            .expect("CppHeap present");
            let store_p = v8::cppgc::Persistent::new(&store_u);
            let chunk_ptr = Box::into_raw(Box::new(Chunk {
                live: AtomicU64::new(0),
                conn: AtomicU64::new(0),
                slots: std::array::from_fn(|_| Slot {
                    weak: WeakMemberSlot::empty(),
                    strong: MemberSlot::empty(),
                }),
                next: std::ptr::null_mut(),
            }));
            store_p
                .get()
                .unwrap()
                .head
                .store(chunk_ptr, Ordering::Release);

            let ot = v8::ObjectTemplate::new(scope);
            ot.set_internal_field_count(3);
            let global = scope.get_current_context().global(scope);
            let chunk = unsafe { &*chunk_ptr };

            // Slot 0: strongly rooted via Store::strong (stays alive without JS root).
            // Slot 1: demoted to weak, held in JS `globalThis.held` (survives GC!).
            // Slot 2: demoted to weak, unrooted in JS (auto-zeroed + dropped on GC!).
            for i in 0..3usize {
                let obj = ot.new_instance(scope).unwrap();
                let leaf = alloc_and_wrap::<TAG_DOM_NODE, DomLeaf>(
                    scope,
                    obj,
                    DomLeaf {
                        nid: Cell::new(i as i32),
                        wrapper: TracedSlot::empty(),
                        drops: Arc::clone(&drops),
                    },
                )
                .unwrap();
                unsafe { leaf.as_ref() }.wrapper.set(scope, Some(obj));
                chunk.slots[i].weak.set(scope, &leaf);
                chunk.slots[i].strong.set(scope, &leaf);
                chunk.live.fetch_or(1u64 << i, Ordering::Release);
                chunk.conn.fetch_or(1u64 << i, Ordering::Release);
                if i == 1 {
                    let k = v8::String::new(scope, "held").unwrap();
                    global.set(scope, k.into(), obj.into());
                }
            }
            // Demote slots 1 and 2 (clear conn + strong).
            for i in [1usize, 2usize] {
                chunk.conn.fetch_and(!(1u64 << i), Ordering::Release);
                chunk.slots[i].strong.clear(scope);
            }
            (store_p, chunk_ptr)
        });

        for _ in 0..4 {
            vm.shrink_heap();
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1, "only slot 2 must drop");

        vm.with_scope(|scope| {
            let chunk = unsafe { &*chunk_ptr };
            assert!(!unsafe { chunk.slots[0].weak.is_empty() });
            assert!(!unsafe { chunk.slots[1].weak.is_empty() });
            assert!(
                unsafe { chunk.slots[2].weak.is_empty() },
                "Oilpan must auto-zero dead WeakMember in pinned chunk"
            );
            // Re-promote slot 1 back to strong, clear JS root, and verify survival.
            let p1 = unsafe { chunk.slots[1].weak.get_ptr() }.expect("slot 1 alive");
            assert_eq!(unsafe { p1.as_ref() }.nid.get(), 1);
            chunk.slots[1].strong.set(scope, &p1);
            chunk.conn.fetch_or(1u64 << 1, Ordering::Release);
            let global = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, "held").unwrap();
            let nul: v8::Local<v8::Value> = v8::null(scope).into();
            global.set(scope, k.into(), nul);
        });

        for _ in 0..4 {
            vm.shrink_heap();
        }
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "re-promoted slot 1 must stay alive after JS root cleared"
        );

        // Drop Persistent while isolate is still alive, then shrink heap to collect store & leaves.
        drop(store_p);
        for _ in 0..4 {
            vm.shrink_heap();
        }
        assert_eq!(
            drops.load(Ordering::SeqCst),
            3,
            "all 3 leaves must drop cleanly"
        );
        drop(vm);
    }
}
