//! Generational, leak-free Rust object arena (`NativeArena<T>`) backed by
//! V8 `Weak` finalizers and `v8::Private` Smi handles.
//!
//! Designed for WebIDL platform objects (`Headers`, `URL`, `CSSStyleDeclaration`,
//! etc.) that need native Rust backing storage instead of V8 property bags or
//! `WeakMap`s:
//! - **Zero GC cycles**: `NativeArena<T>` stores pure Rust data (`T`) plus a
//!   `v8::Weak<v8::Object>` back-reference; never strong `v8::Global`s.
//! - **Zero leaks on transient objects**: when V8 GCs a JS wrapper, the
//!   finalizer pushes its packed handle into a pending-free queue (never
//!   touching V8 inside the finalizer). `alloc()` and `RealmAttachment::drain_gc`
//!   reclaim dead slots and recycle them with a bumped generation.
//! - **Zero UAF on teardown**: `clear()` drops all `v8::Weak` handles (canceling
//!   their finalizers) before the V8 Context/Isolate is disposed.
//! - **Subclass-compatible**: handles live in a `v8::Private` Smi slot on `this`,
//!   so `class Sub extends Base` works identically to direct construction.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use v8::Local;

const SLOT_BITS: u32 = 23;
const SLOT_MASK: u32 = (1 << SLOT_BITS) - 1;
const GEN_MASK: u8 = 0x3F; // 6 bits (1..=63), keeps handle positive 29-bit Smi

/// Generational handle packed into a positive 29-bit V8 Smi (`> 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ArenaHandle(i32);

impl ArenaHandle {
    #[inline]
    fn pack(slot: u32, generation: u8) -> Self {
        debug_assert!(slot <= SLOT_MASK);
        debug_assert!((1..=GEN_MASK).contains(&generation));
        Self((((generation as u32) << SLOT_BITS) | (slot & SLOT_MASK)) as i32)
    }

    #[inline]
    pub(crate) fn from_raw(raw: i32) -> Option<Self> {
        if raw <= 0 {
            return None;
        }
        let g = ((raw as u32) >> SLOT_BITS) as u8;
        if g == 0 || g > GEN_MASK {
            return None;
        }
        Some(Self(raw))
    }

    #[inline]
    pub(crate) fn raw(self) -> i32 {
        self.0
    }

    #[inline]
    fn slot(self) -> usize {
        ((self.0 as u32) & SLOT_MASK) as usize
    }

    #[inline]
    fn generation(self) -> u8 {
        ((self.0 as u32) >> SLOT_BITS) as u8
    }
}

struct ArenaEntry<T> {
    generation: u8,
    val: T,
    _weak: v8::Weak<v8::Object>,
}

/// Per-realm generational Rust arena with automatic V8 weak-GC reclamation.
pub(crate) struct NativeArena<T> {
    slots: Vec<Option<ArenaEntry<T>>>,
    generations: Vec<u8>,
    free_list: Vec<u32>,
    pending_free: Rc<RefCell<Vec<i32>>>,
    pending_flag: Rc<Cell<bool>>,
}

impl<T> Default for NativeArena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> NativeArena<T> {
    pub(crate) fn new() -> Self {
        Self {
            slots: Vec::new(),
            generations: Vec::new(),
            free_list: Vec::new(),
            pending_free: Rc::new(RefCell::new(Vec::new())),
            pending_flag: Rc::new(Cell::new(false)),
        }
    }

    /// Reclaim all entries whose JS wrappers have been collected by V8 GC.
    pub(crate) fn drain_gc(&mut self) {
        if !self.pending_flag.get() {
            return;
        }
        self.pending_flag.set(false);
        let dead = match self.pending_free.try_borrow_mut() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => return,
        };
        for raw in dead {
            let Some(h) = ArenaHandle::from_raw(raw) else {
                continue;
            };
            let idx = h.slot();
            if let Some(slot) = self.slots.get_mut(idx)
                && slot
                    .as_ref()
                    .is_some_and(|e| e.generation == h.generation())
            {
                *slot = None;
                let next_gen = if h.generation() >= GEN_MASK {
                    1
                } else {
                    h.generation() + 1
                };
                self.generations[idx] = next_gen;
                self.free_list.push(idx as u32);
            }
        }
    }

    /// Allocate a slot for `val`, tied to the GC lifetime of JS object `obj`.
    pub(crate) fn alloc(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        obj: Local<'_, v8::Object>,
        val: T,
    ) -> ArenaHandle {
        self.drain_gc();
        let (idx, generation) = if let Some(slot) = self.free_list.pop() {
            let i = slot as usize;
            (i, self.generations[i])
        } else {
            let i = self.slots.len();
            if i > SLOT_MASK as usize {
                if let Some(msg) = v8::String::new(scope, "NativeArena capacity exceeded") {
                    let err = v8::Exception::range_error(scope, msg);
                    scope.throw_exception(err);
                }
                return ArenaHandle(0);
            }
            self.slots.push(None);
            self.generations.push(1);
            (i, 1)
        };
        let handle = ArenaHandle::pack(idx as u32, generation);
        let raw = handle.raw();
        let q = Rc::clone(&self.pending_free);
        let flag = Rc::clone(&self.pending_flag);
        let weak = v8::Weak::with_finalizer(
            scope,
            obj,
            Box::new(move |_iso: &mut v8::Isolate| {
                diting_runtime::op_reg::guard_v8_boundary((), || {
                    flag.set(true);
                    if let Ok(mut pending) = q.try_borrow_mut() {
                        pending.push(raw);
                    }
                });
            }),
        );
        self.slots[idx] = Some(ArenaEntry {
            generation,
            val,
            _weak: weak,
        });
        handle
    }

    #[inline]
    pub(crate) fn get(&self, h: ArenaHandle) -> Option<&T> {
        if h.0 <= 0 {
            return None;
        }
        let entry = self.slots.get(h.slot())?.as_ref()?;
        (entry.generation == h.generation()).then_some(&entry.val)
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, h: ArenaHandle) -> Option<&mut T> {
        if h.0 <= 0 {
            return None;
        }
        let entry = self.slots.get_mut(h.slot())?.as_mut()?;
        (entry.generation == h.generation()).then_some(&mut entry.val)
    }

    /// Cancel all pending `v8::Weak` finalizers and release all Rust backing
    /// state (called on realm teardown before V8 Context/Isolate disposal).
    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        self.generations.clear();
        self.free_list.clear();
        self.pending_flag.set(false);
        if let Ok(mut q) = self.pending_free.try_borrow_mut() {
            q.clear();
        }
    }

    #[cfg(test)]
    fn live_count(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }
}

/// Store `handle` as a `v8::Private` Smi slot on `obj`.
#[inline]
pub(crate) fn set_arena_handle(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    priv_key: Local<'_, v8::Private>,
    handle: ArenaHandle,
) {
    if handle.raw() <= 0 {
        return;
    }
    let smi = v8::Integer::new(scope, handle.raw());
    let _ = obj.set_private(scope, priv_key, smi.into());
}

/// Read an [`ArenaHandle`] from `obj`'s `v8::Private` Smi slot.
#[inline]
pub(crate) fn get_arena_handle(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    priv_key: Local<'_, v8::Private>,
) -> Option<ArenaHandle> {
    let raw = obj.get_private(scope, priv_key)?.int32_value(scope)?;
    ArenaHandle::from_raw(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::vm::{SharedIsolate, Vm};

    #[test]
    fn arena_alloc_gc_reclaim_and_generational_safety() {
        let mut vm = Vm::new();
        let mut arena: NativeArena<String> = NativeArena::new();

        let h1 = vm.with_scope(|scope| {
            let o1 = v8::Object::new(scope);
            let h = arena.alloc(scope, o1, "hello".to_string());
            let pk = v8::Private::for_api(scope, v8::String::new(scope, "test#h"));
            set_arena_handle(scope, o1, pk, h);
            assert_eq!(get_arena_handle(scope, o1, pk), Some(h));
            assert_eq!(arena.get(h).map(String::as_str), Some("hello"));
            h
        });
        assert_eq!(arena.live_count(), 1);

        // Drop JS object and force GC -> finalizer queues h1 -> drain_gc frees slot 0.
        for _ in 0..4 {
            vm.shrink_heap();
            arena.drain_gc();
            if arena.live_count() == 0 {
                break;
            }
        }
        assert_eq!(arena.live_count(), 0);
        assert_eq!(arena.get(h1), None);

        // Reallocate into slot 0 -> generation bumps -> stale h1 must NOT alias h2.
        let h2 = vm.with_scope(|scope| {
            let o2 = v8::Object::new(scope);
            arena.alloc(scope, o2, "world".to_string())
        });
        assert_eq!(h2.slot(), h1.slot());
        assert_ne!(h2.generation(), h1.generation());
        assert_eq!(arena.get(h1), None);
        assert_eq!(arena.get(h2).map(String::as_str), Some("world"));
        arena.clear();
    }

    #[test]
    fn arena_clear_before_shared_isolate_gc_has_no_uaf() {
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared);
        let mut arena_a: NativeArena<u64> = NativeArena::new();

        vm_a.with_scope(|scope| {
            for i in 0..64u64 {
                let o = v8::Object::new(scope);
                let _ = arena_a.alloc(scope, o, i);
            }
        });
        assert_eq!(arena_a.live_count(), 64);

        arena_a.clear();
        drop(vm_a);
        vm_b.shrink_heap();
        assert_eq!(vm_b.eval_string("2 + 2").unwrap(), "4");
    }
}
