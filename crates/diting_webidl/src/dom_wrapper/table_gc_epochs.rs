//! Synchronous V8 GC epilogue epoch tracking (`IsolateGcEpochs`),
//! direct-mapped 16,384-bit `WatchRootBloom`, and generational
//! `PendingGcQueue` (Scavenge vs Major GC split) for [`super::DomWrapperTable`].
//!
//! # Why generational GC-epoch tracking instead of a Young-Gen `gc_sentinel`?
//! 1. V8's `Weak::with_guaranteed_finalizer` runs its Rust closure as a
//!    **second-pass** foreground task — not synchronously inside GC — leaving
//!    tens of thousands of dead `v8::Weak` handles and detached `DomTree` nodes
//!    unreclaimed across multiple iterations after a Major GC and triggering
//!    false `severe_dom -> low_memory_notification()` JIT wipes.
//! 2. A Young-Gen sentinel dies on every Minor Scavenge while Old-Gen detached
//!    wrappers are still alive, prematurely upgrading them to `WeakArmed`
//!    (`Box::new` + `GlobalHandles::Create/Release` + `CollectPhantomCallbackData`).
//! 3. `IsolateGcEpochs` receives V8's synchronous `GCEpilogueCallback` right
//!    inside GC: Minor GC drains Young-Gen dead subtrees immediately while
//!    moving surviving watches to `old_gen_*` with zero `WeakArmed` upgrades,
//!    and Major GC drains both `unarmed_*` and `old_gen_*` immediately with
//!    `arm_survivors = true`.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use super::PENDING_GC_AUTO_BATCH;

pub(in super::super) struct PooledNodeIds<'a> {
    pub(in super::super) vec: Vec<diting_dom::NodeId>,
    pool: &'a RefCell<Vec<diting_dom::NodeId>>,
}

impl<'a> PooledNodeIds<'a> {
    #[inline]
    pub(in super::super) fn take(pool: &'a RefCell<Vec<diting_dom::NodeId>>, hint: usize) -> Self {
        let mut vec = pool
            .try_borrow_mut()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default();
        if vec.capacity() < hint {
            vec.reserve(hint);
        }
        Self { vec, pool }
    }
}

impl Drop for PooledNodeIds<'_> {
    fn drop(&mut self) {
        self.vec.clear();
        if self.vec.capacity() > 8192 {
            self.vec.shrink_to(2048);
        }
        let buf = std::mem::take(&mut self.vec);
        if let Ok(mut b) = self.pool.try_borrow_mut()
            && b.capacity() < buf.capacity()
        {
            *b = buf;
        }
    }
}

#[inline]
pub(in super::super) fn arm_weak_finalizer(
    pg: &Rc<PendingGcQueue>,
    nid: i32,
    w: &v8::Weak<v8::Object>,
) -> v8::Weak<v8::Object> {
    let pg = Rc::clone(pg);
    w.clone_with_guaranteed_finalizer(Box::new(move || {
        diting_runtime::op_reg::guard_v8_boundary((), || pg.push_from_finalizer(nid));
    }))
}

/// Direct-mapped 32,768-bit (`4 KiB`) zero-false-negative slot bitset over
/// active `UnarmedRootWatch` roots (`unarmed`, `old_gen`, `queued`).
///
/// Indexed directly by `(root as usize) & WATCH_BLOOM_MASK` (since `NodeId`
/// low 24 bits are dense sequential arena slots), avoiding saturation even
/// across >10,000 detached `<li>` watches in `TodoMVC-jQuery`.
const WATCH_BLOOM_WORDS: usize = 512; // 512 * 64 = 32,768 bits = 4 KiB
const WATCH_BLOOM_MASK: usize = (WATCH_BLOOM_WORDS * 64) - 1;

pub(in super::super) struct WatchRootBloom {
    unarmed: Box<[Cell<u64>; WATCH_BLOOM_WORDS]>,
    old_gen: Box<[Cell<u64>; WATCH_BLOOM_WORDS]>,
    queued: Box<[Cell<u64>; WATCH_BLOOM_WORDS]>,
    /// 64-bit dirty-chunk summaries (1 bit per 8 words = 512 words total) so
    /// flush/clear/sync only visit populated chunks instead of scanning all 4 KiB.
    unarmed_chunks: Cell<u64>,
    old_gen_chunks: Cell<u64>,
    queued_chunks: Cell<u64>,
}

fn alloc_zero_words() -> Box<[Cell<u64>; WATCH_BLOOM_WORDS]> {
    let v: Vec<Cell<u64>> = (0..WATCH_BLOOM_WORDS).map(|_| Cell::new(0)).collect();
    v.into_boxed_slice().try_into().ok().unwrap()
}

impl WatchRootBloom {
    pub(in super::super) fn new() -> Self {
        Self {
            unarmed: alloc_zero_words(),
            old_gen: alloc_zero_words(),
            queued: alloc_zero_words(),
            unarmed_chunks: Cell::new(0),
            old_gen_chunks: Cell::new(0),
            queued_chunks: Cell::new(0),
        }
    }

    #[inline(always)]
    fn word_and_bit(root: i32) -> (usize, u64) {
        let idx = (root as usize) & WATCH_BLOOM_MASK;
        (idx >> 6, 1u64 << (idx & 63))
    }

    #[inline(always)]
    pub(in super::super) fn note_unarmed(&self, root: i32) {
        let (w, b) = Self::word_and_bit(root);
        let c = &self.unarmed[w];
        c.set(c.get() | b);
        self.unarmed_chunks
            .set(self.unarmed_chunks.get() | (1u64 << (w >> 3)));
    }

    #[inline(always)]
    pub(in super::super) fn note_old_gen(&self, root: i32) {
        let (w, b) = Self::word_and_bit(root);
        let c = &self.old_gen[w];
        c.set(c.get() | b);
        self.old_gen_chunks
            .set(self.old_gen_chunks.get() | (1u64 << (w >> 3)));
    }

    #[inline]
    pub(in super::super) fn flush_unarmed_to_queued(&self) {
        let mut mask = self.unarmed_chunks.replace(0);
        if mask == 0 {
            return;
        }
        self.queued_chunks.set(self.queued_chunks.get() | mask);
        while mask != 0 {
            let chunk = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let base = chunk << 3;
            for i in base..base + 8 {
                let v = self.unarmed[i].replace(0);
                if v != 0 {
                    self.queued[i].set(self.queued[i].get() | v);
                }
            }
        }
    }

    #[inline]
    pub(in super::super) fn flush_all_to_queued(&self) {
        let mut mask = self.unarmed_chunks.replace(0) | self.old_gen_chunks.replace(0);
        if mask == 0 {
            return;
        }
        self.queued_chunks.set(self.queued_chunks.get() | mask);
        while mask != 0 {
            let chunk = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let base = chunk << 3;
            for i in base..base + 8 {
                let v = self.unarmed[i].replace(0) | self.old_gen[i].replace(0);
                if v != 0 {
                    self.queued[i].set(self.queued[i].get() | v);
                }
            }
        }
    }

    #[inline]
    pub(in super::super) fn clear_queued(&self) {
        let mut mask = self.queued_chunks.replace(0);
        while mask != 0 {
            let chunk = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let base = chunk << 3;
            for i in base..base + 8 {
                if self.queued[i].get() != 0 {
                    self.queued[i].set(0);
                }
            }
        }
    }

    pub(in super::super) fn clear_all(&self) {
        let mut mask = self.unarmed_chunks.replace(0)
            | self.old_gen_chunks.replace(0)
            | self.queued_chunks.replace(0);
        while mask != 0 {
            let chunk = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let base = chunk << 3;
            for i in base..base + 8 {
                self.unarmed[i].set(0);
                self.old_gen[i].set(0);
                self.queued[i].set(0);
            }
        }
    }

    #[inline(always)]
    pub(in super::super) fn may_contain(&self, root: i32) -> bool {
        let all = self.unarmed_chunks.get() | self.old_gen_chunks.get() | self.queued_chunks.get();
        if all == 0 {
            return false;
        }
        let (w, b) = Self::word_and_bit(root);
        if (all & (1u64 << (w >> 3))) == 0 {
            return false;
        }
        ((self.unarmed[w].get() | self.old_gen[w].get() | self.queued[w].get()) & b) != 0
    }

    /// Synchronize the union of all active watch roots (`unarmed | old_gen | queued`)
    /// into [`diting_dom::DomReadView`]'s watched-root bitset so orphan attaches
    /// inside unwatched detached fragments do not invalidate live watch epochs.
    #[inline]
    pub(in super::super) fn sync_to_dom_view(&self, view: &diting_dom::DomReadView<'_>) {
        let mut mask =
            self.unarmed_chunks.get() | self.old_gen_chunks.get() | self.queued_chunks.get();
        if mask == 0 {
            view.clear_watched_roots();
            return;
        }
        let mut combined = [0u64; WATCH_BLOOM_WORDS];
        let mut any = 0u64;
        while mask != 0 {
            let chunk = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let base = chunk << 3;
            for i in base..base + 8 {
                let v = self.unarmed[i].get() | self.old_gen[i].get() | self.queued[i].get();
                combined[i] = v;
                any |= v;
            }
        }
        if any == 0 {
            view.clear_watched_roots();
        } else {
            view.sync_watched_roots(&combined);
        }
    }
}

/// Per-isolate synchronous V8 GC epoch counters updated from V8's GC epilogue.
#[derive(Default)]
pub(in super::super) struct IsolateGcEpochs {
    pub(in super::super) scavenge_gen: Cell<u64>,
    pub(in super::super) major_gen: Cell<u64>,
}

struct IsolateGcEpochsSlot {
    iso: v8::UnsafeRawIsolatePtr,
    data: *mut std::ffi::c_void,
    epochs: Rc<IsolateGcEpochs>,
}

impl Drop for IsolateGcEpochsSlot {
    fn drop(&mut self) {
        // SAFETY: `v8::OwnedIsolate::drop` drops annex slots inside
        // `prepare_annex_for_dispose` BEFORE `self.dispose()` tears down V8,
        // so `self.iso` is valid for `RemoveGCEpilogueCallback`. We unregister
        // before `self.epochs` drops at the end of this method.
        unsafe {
            v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut self.iso)
                .remove_gc_epilogue_callback(gc_epochs_epilogue_cb, self.data);
        }
    }
}

unsafe extern "C" fn gc_epochs_epilogue_cb(
    _: v8::UnsafeRawIsolatePtr,
    ty: v8::GCType,
    _: v8::GCCallbackFlags,
    data: *mut std::ffi::c_void,
) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` points to `IsolateGcEpochs` kept alive by
    // `IsolateGcEpochsSlot` until `Drop` unregisters this callback.
    let ep = unsafe { &*(data as *const IsolateGcEpochs) };
    if (ty & v8::GCType::kGCTypeMarkSweepCompact).0 != 0 {
        ep.major_gen.set(ep.major_gen.get().wrapping_add(1));
    } else if (ty & (v8::GCType::kGCTypeScavenge | v8::GCType::kGCTypeMinorMarkSweep)).0 != 0 {
        ep.scavenge_gen.set(ep.scavenge_gen.get().wrapping_add(1));
    }
}

pub(super) fn get_or_install_isolate_gc_epochs(
    scope: &mut v8::PinScope<'_, '_>,
) -> Rc<IsolateGcEpochs> {
    if let Some(slot) = scope.get_slot::<IsolateGcEpochsSlot>() {
        return Rc::clone(&slot.epochs);
    }
    let epochs = Rc::new(IsolateGcEpochs::default());
    let data = Rc::as_ptr(&epochs) as *mut std::ffi::c_void;
    // SAFETY: `scope` borrows a live `v8::Isolate`.
    let iso = unsafe { scope.as_raw_isolate_ptr() };
    let gc_mask = v8::GCType::kGCTypeScavenge
        | v8::GCType::kGCTypeMinorMarkSweep
        | v8::GCType::kGCTypeMarkSweepCompact;
    scope.add_gc_epilogue_callback(gc_epochs_epilogue_cb, data, gc_mask);
    scope.set_slot(IsolateGcEpochsSlot {
        iso,
        data,
        epochs: Rc::clone(&epochs),
    });
    epochs
}

/// Detached plain-subtree root whose exact live-wrapper NIDs were recorded
/// during `wrapper_demote_subtrees_inner`, letting `drain_pending_gc_for_state`
/// check O(wrapped) slots directly without re-walking the DOM subtree.
pub(in super::super) struct UnarmedRootWatch {
    pub(in super::super) root: i32,
    pub(in super::super) start: u32,
    pub(in super::super) len: u32,
    /// Number of Minor Scavenges this watch survived (fits in struct padding):
    /// V8 promotes Nursery -> To-Space (Scavenge 1) -> Old Space (Scavenge 2),
    /// so we keep `scav_age == 0` in `unarmed` for one more Scavenge and
    /// promote to `old_gen` once `scav_age >= 1`.
    pub(in super::super) scav_age: u8,
    /// Number of Major GCs this watch survived (fits in existing struct padding):
    /// requiring 2 Major GCs before upgrading to `WeakArmed` lets concurrent-
    /// marking floating garbage die cleanly with zero `Box::new` /
    /// `GlobalHandles::Create` / `CollectPhantomCallbackData` churn.
    pub(in super::super) major_age: u8,
    pub(in super::super) wrap_epoch: u64,
    pub(in super::super) attach_epoch: u64,
}

#[derive(Clone, Copy)]
pub(in super::super) struct DrainEpochPlan {
    pub(in super::super) major_delta: u8,
    pub(in super::super) arm_old_survivors: bool,
    pub(in super::super) on_scavenge: bool,
    pub(in super::super) queue_arm_end: usize,
}

/// Hoisted `RefCell` guards for requeuing surviving watches during
/// `drain_pending_gc_for_state` without per-watch `try_borrow_mut()` churn.
pub(in super::super) struct WatchRequeueGuards<'a> {
    pg: &'a PendingGcQueue,
    uw: Option<std::cell::RefMut<'a, Vec<UnarmedRootWatch>>>,
    uwn: Option<std::cell::RefMut<'a, Vec<i32>>>,
    ow: Option<std::cell::RefMut<'a, Vec<UnarmedRootWatch>>>,
    own: Option<std::cell::RefMut<'a, Vec<i32>>>,
    unarmed_added: usize,
    old_gen_added: bool,
    any_added: bool,
}

impl<'a> WatchRequeueGuards<'a> {
    #[inline]
    pub(in super::super) fn new(pg: &'a PendingGcQueue) -> Self {
        Self {
            pg,
            uw: pg.unarmed_watches.try_borrow_mut().ok(),
            uwn: pg.unarmed_watch_nids.try_borrow_mut().ok(),
            ow: pg.old_gen_watches.try_borrow_mut().ok(),
            own: pg.old_gen_watch_nids.try_borrow_mut().ok(),
            unarmed_added: 0,
            old_gen_added: false,
            any_added: false,
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn push(
        &mut self,
        root: i32,
        nids: &[i32],
        wrap_epoch: u64,
        attach_epoch: u64,
        prev_scav_age: u8,
        next_major_age: u8,
        on_scavenge: bool,
    ) {
        let promote_old = next_major_age >= 1 || (on_scavenge && prev_scav_age >= 1);
        let next_scav = if on_scavenge {
            prev_scav_age.saturating_add(1)
        } else {
            prev_scav_age
        };
        if promote_old {
            if let (Some(ow), Some(own)) = (self.ow.as_deref_mut(), self.own.as_deref_mut()) {
                let start = own.len() as u32;
                own.extend_from_slice(nids);
                ow.push(UnarmedRootWatch {
                    root,
                    start,
                    len: nids.len() as u32,
                    scav_age: next_scav,
                    major_age: next_major_age,
                    wrap_epoch,
                    attach_epoch,
                });
                self.pg.watch_bloom.note_old_gen(root);
                self.old_gen_added = true;
                self.any_added = true;
            }
        } else if let (Some(uw), Some(uwn)) = (self.uw.as_deref_mut(), self.uwn.as_deref_mut()) {
            let start = uwn.len() as u32;
            uwn.extend_from_slice(nids);
            uw.push(UnarmedRootWatch {
                root,
                start,
                len: nids.len() as u32,
                scav_age: next_scav,
                major_age: next_major_age,
                wrap_epoch,
                attach_epoch,
            });
            self.pg.watch_bloom.note_unarmed(root);
            self.unarmed_added += 1;
            self.any_added = true;
        }
    }

    #[inline]
    pub(in super::super) fn finish(self) {
        let unarmed_added = self.unarmed_added;
        let old_gen_added = self.old_gen_added;
        let any_added = self.any_added;
        let pg = self.pg;
        drop((self.uw, self.uwn, self.ow, self.own));
        if unarmed_added > 0 {
            pg.note_unarmed_pushed(unarmed_added);
        }
        if old_gen_added {
            pg.has_old_gen.set(true);
        }
        if any_added {
            pg.has_watches.set(true);
        }
    }
}

pub(in super::super) struct PendingGcQueue {
    pub(in super::super) flag: Cell<bool>,
    pub(in super::super) auto_drain_ready: Cell<bool>,
    pub(in super::super) needs_arm: Cell<bool>,
    pub(in super::super) has_watches: Cell<bool>,
    pub(in super::super) has_unarmed: Cell<bool>,
    pub(in super::super) has_old_gen: Cell<bool>,
    pub(in super::super) unarmed_count: Cell<usize>,
    pub(in super::super) epochs: OnceCell<Rc<IsolateGcEpochs>>,
    pub(super) last_scavenge_gen: Cell<u64>,
    pub(in super::super) last_major_gen: Cell<u64>,
    pub(in super::super) queue: RefCell<Vec<i32>>,
    /// Detached `nid`s demoted or inserted as unarmed `WrapperSlot::Weak`
    /// waiting for the next Scavenge or Major GC.
    pub(in super::super) unarmed_roots: RefCell<Vec<i32>>,
    /// Detached `nid`s whose wrappers survived a Minor Scavenge (promoted to
    /// V8 Old Space, `major_age == 0`) — held unarmed until Major GC runs.
    pub(in super::super) old_gen_roots: RefCell<Vec<i32>>,
    /// Detached `nid`s whose wrappers survived 1 Major GC (`major_age == 1`) —
    /// still unarmed until Major GC #2 confirms they are not floating garbage.
    pub(in super::super) major1_roots: RefCell<Vec<i32>>,
    pub(in super::super) unarmed_watches: RefCell<Vec<UnarmedRootWatch>>,
    pub(in super::super) unarmed_watch_nids: RefCell<Vec<i32>>,
    pub(in super::super) old_gen_watches: RefCell<Vec<UnarmedRootWatch>>,
    pub(in super::super) old_gen_watch_nids: RefCell<Vec<i32>>,
    pub(in super::super) watch_queue: RefCell<Vec<UnarmedRootWatch>>,
    pub(in super::super) watch_nids_queue: RefCell<Vec<i32>>,
    pub(in super::super) watch_bloom: WatchRootBloom,
}

impl PendingGcQueue {
    pub(super) fn new() -> Self {
        Self {
            flag: Cell::new(false),
            auto_drain_ready: Cell::new(false),
            needs_arm: Cell::new(false),
            has_watches: Cell::new(false),
            has_unarmed: Cell::new(false),
            has_old_gen: Cell::new(false),
            unarmed_count: Cell::new(0),
            epochs: OnceCell::new(),
            last_scavenge_gen: Cell::new(0),
            last_major_gen: Cell::new(0),
            queue: RefCell::new(Vec::new()),
            unarmed_roots: RefCell::new(Vec::new()),
            old_gen_roots: RefCell::new(Vec::new()),
            major1_roots: RefCell::new(Vec::new()),
            unarmed_watches: RefCell::new(Vec::new()),
            unarmed_watch_nids: RefCell::new(Vec::new()),
            old_gen_watches: RefCell::new(Vec::new()),
            old_gen_watch_nids: RefCell::new(Vec::new()),
            watch_queue: RefCell::new(Vec::new()),
            watch_nids_queue: RefCell::new(Vec::new()),
            watch_bloom: WatchRootBloom::new(),
        }
    }

    #[inline]
    pub(super) fn ensure_epochs_hooked(&self, scope: &mut v8::PinScope<'_, '_>) {
        if self.epochs.get().is_some() {
            return;
        }
        let ep = get_or_install_isolate_gc_epochs(scope);
        self.last_scavenge_gen.set(ep.scavenge_gen.get());
        self.last_major_gen.set(ep.major_gen.get());
        let _ = self.epochs.set(ep);
    }

    #[inline(always)]
    pub(in super::super) fn is_epochs_hooked(&self) -> bool {
        self.epochs.get().is_some()
    }

    #[inline(always)]
    pub(in super::super) fn note_unarmed_pushed(&self, delta: usize) {
        if delta > 0 {
            self.has_unarmed.set(true);
            self.unarmed_count
                .set(self.unarmed_count.get().saturating_add(delta));
        }
    }

    #[inline(always)]
    pub(in super::super) fn has_pending_work(&self) -> bool {
        if self.flag.get() {
            return true;
        }
        let Some(ep) = self.epochs.get() else {
            return false;
        };
        if ep.major_gen.get() != self.last_major_gen.get()
            && (self.has_unarmed.get() || self.has_old_gen.get())
        {
            return true;
        }
        ep.scavenge_gen.get() != self.last_scavenge_gen.get() && self.has_unarmed.get()
    }

    #[inline(always)]
    pub(in super::super) fn has_auto_drain_work(&self) -> bool {
        self.has_auto_drain_work_with_incoming(0)
    }

    #[inline(always)]
    pub(in super::super) fn has_auto_drain_work_with_incoming(&self, incoming: usize) -> bool {
        if self.auto_drain_ready.get() {
            return true;
        }
        let Some(ep) = self.epochs.get() else {
            return false;
        };
        if ep.major_gen.get() != self.last_major_gen.get()
            && (self.has_unarmed.get() || self.has_old_gen.get())
        {
            return true;
        }
        ep.scavenge_gen.get() != self.last_scavenge_gen.get()
            && self.has_unarmed.get()
            && self.unarmed_count.get().saturating_add(incoming) >= PENDING_GC_AUTO_BATCH
    }

    #[inline(always)]
    pub(in super::super) fn push_from_finalizer(&self, nid: i32) {
        if let Ok(mut q) = self.queue.try_borrow_mut() {
            q.push(nid);
            self.flag.set(true);
            // When `IsolateGcEpochs` is hooked, Major GC progress is tracked
            // exactly via `major_gen` / `major_age` — setting `needs_arm` here
            // would poison the next Minor Scavenge into prematurely arming
            // brand-new Young-Gen watches into `WeakArmed` in a self-sustaining
            // `GlobalHandles::Create` + `CollectPhantomCallbackData` storm.
            if !self.is_epochs_hooked() {
                self.needs_arm.set(true);
            }
            let wlen = self.watch_queue.try_borrow().map_or(0, |w| w.len());
            if q.len().saturating_add(wlen) >= PENDING_GC_AUTO_BATCH {
                self.auto_drain_ready.set(true);
            }
        }
    }

    /// Synchronously flush unarmed (and on Major GC, old-gen + major1) queues
    /// when V8's GC epilogue counters moved. Returns a [`DrainEpochPlan`] so
    /// callers require 2 Major GCs before upgrading unarmed `Weak` -> `WeakArmed`.
    pub(in super::super) fn sync_epochs_for_drain(&self) -> DrainEpochPlan {
        let mut major_delta: u8 = 0;
        let mut scav_moved = false;
        if let Some(ep) = self.epochs.get() {
            let cur_major = ep.major_gen.get();
            let cur_scav = ep.scavenge_gen.get();
            let prev_major = self.last_major_gen.get();
            if cur_major != prev_major {
                let d = cur_major.wrapping_sub(prev_major);
                major_delta = d.min(255) as u8;
                self.last_major_gen.set(cur_major);
                self.last_scavenge_gen.set(cur_scav);
            } else if cur_scav != self.last_scavenge_gen.get() {
                scav_moved = true;
                self.last_scavenge_gen.set(cur_scav);
            }
        }
        if major_delta > 0 {
            let queue_arm_end = self.flush_unarmed_and_old_to_queued(true);
            let _ = self.needs_arm.replace(false);
            return DrainEpochPlan {
                major_delta,
                arm_old_survivors: true,
                on_scavenge: false,
                queue_arm_end,
            };
        }
        if scav_moved {
            let queue_arm_end = self.flush_unarmed_and_old_to_queued(false);
            let arm = self.needs_arm.replace(false);
            return DrainEpochPlan {
                major_delta: 0,
                arm_old_survivors: arm,
                on_scavenge: true,
                queue_arm_end,
            };
        }
        let queue_arm_end = self.queue.try_borrow().map_or(0, |q| q.len());
        DrainEpochPlan {
            major_delta: 0,
            arm_old_survivors: self.needs_arm.replace(false),
            on_scavenge: false,
            queue_arm_end,
        }
    }

    /// Flush unarmed (and on Major GC, `major1_roots` + old-gen) queues into
    /// `queue` / `watch_queue`. Returns `queue_arm_end`: indices `< queue_arm_end`
    /// came from pre-existing `queue` entries or `major1_roots` (already survived
    /// >= 1 Major GC); indices `>= queue_arm_end` have `major_age == 0`.
    fn flush_unarmed_and_old_to_queued(&self, include_old: bool) -> usize {
        let mut flushed = false;
        let mut queue_arm_end = 0usize;
        if let (Ok(mut u), Ok(mut q)) = (
            self.unarmed_roots.try_borrow_mut(),
            self.queue.try_borrow_mut(),
        ) {
            if include_old
                && let Ok(mut m1) = self.major1_roots.try_borrow_mut()
                && !m1.is_empty()
            {
                if q.is_empty() {
                    std::mem::swap(&mut *q, &mut *m1);
                } else {
                    q.extend(m1.drain(..));
                }
                flushed = true;
            }
            queue_arm_end = q.len();
            if !u.is_empty() {
                if q.is_empty() {
                    std::mem::swap(&mut *q, &mut *u);
                } else {
                    q.extend(u.drain(..));
                }
                flushed = true;
            }
            if include_old
                && let Ok(mut old) = self.old_gen_roots.try_borrow_mut()
                && !old.is_empty()
            {
                if q.is_empty() {
                    std::mem::swap(&mut *q, &mut *old);
                } else {
                    q.extend(old.drain(..));
                }
                flushed = true;
            }
        }
        if let (Ok(mut uw), Ok(mut uwn), Ok(mut wq), Ok(mut wnq)) = (
            self.unarmed_watches.try_borrow_mut(),
            self.unarmed_watch_nids.try_borrow_mut(),
            self.watch_queue.try_borrow_mut(),
            self.watch_nids_queue.try_borrow_mut(),
        ) {
            if !uw.is_empty() {
                if wq.is_empty() && wnq.is_empty() {
                    std::mem::swap(&mut *wq, &mut *uw);
                    std::mem::swap(&mut *wnq, &mut *uwn);
                } else {
                    let base = wnq.len() as u32;
                    wnq.extend(uwn.drain(..));
                    if uwn.capacity() > 16_384 {
                        uwn.shrink_to(2048);
                    }
                    for mut w in uw.drain(..) {
                        w.start = w.start.saturating_add(base);
                        wq.push(w);
                    }
                }
                flushed = true;
            }
            if include_old
                && let (Ok(mut ow), Ok(mut own)) = (
                    self.old_gen_watches.try_borrow_mut(),
                    self.old_gen_watch_nids.try_borrow_mut(),
                )
                && !ow.is_empty()
            {
                if wq.is_empty() && wnq.is_empty() {
                    std::mem::swap(&mut *wq, &mut *ow);
                    std::mem::swap(&mut *wnq, &mut *own);
                } else {
                    let base = wnq.len() as u32;
                    wnq.extend(own.drain(..));
                    if own.capacity() > 16_384 {
                        own.shrink_to(2048);
                    }
                    for mut w in ow.drain(..) {
                        w.start = w.start.saturating_add(base);
                        wq.push(w);
                    }
                }
                flushed = true;
            }
        }
        if include_old {
            self.watch_bloom.flush_all_to_queued();
            self.has_old_gen.set(false);
        } else {
            self.watch_bloom.flush_unarmed_to_queued();
        }
        self.has_unarmed.set(false);
        self.unarmed_count.set(0);
        if flushed {
            self.flag.set(true);
        }
        queue_arm_end
    }

    pub(in super::super) fn requeue_surviving_roots(&self, roots: &[i32], to_old_gen: bool) {
        if roots.is_empty() {
            return;
        }
        if to_old_gen {
            if let Ok(mut old) = self.old_gen_roots.try_borrow_mut() {
                old.extend_from_slice(roots);
                self.has_old_gen.set(true);
            }
        } else if let Ok(mut u) = self.unarmed_roots.try_borrow_mut() {
            u.extend_from_slice(roots);
            self.note_unarmed_pushed(roots.len());
        }
    }

    pub(in super::super) fn requeue_major1_roots(&self, roots: &[i32]) {
        if roots.is_empty() {
            return;
        }
        if let Ok(mut m1) = self.major1_roots.try_borrow_mut() {
            m1.extend_from_slice(roots);
            self.has_old_gen.set(true);
        }
    }

    #[cold]
    #[inline(never)]
    pub(in super::super) fn restore_mo_aborted(
        &self,
        pending: Vec<i32>,
        watches: Vec<UnarmedRootWatch>,
        watch_nids: Vec<i32>,
        major_delta: u8,
        arm_old_survivors: bool,
    ) {
        if let Ok(mut q) = self.queue.try_borrow_mut() {
            q.extend(pending);
        }
        if !watches.is_empty()
            && let (Ok(mut wq), Ok(mut wnq)) = (
                self.watch_queue.try_borrow_mut(),
                self.watch_nids_queue.try_borrow_mut(),
            )
        {
            let base = wnq.len() as u32;
            wnq.extend(watch_nids);
            wq.extend(watches.into_iter().map(|mut w| {
                w.start = w.start.saturating_add(base);
                w.major_age = w.major_age.saturating_add(major_delta);
                self.watch_bloom.note_old_gen(w.root);
                w
            }));
            self.has_watches.set(true);
        }
        self.flag.set(true);
        if arm_old_survivors {
            self.needs_arm.set(true);
            self.auto_drain_ready.set(true);
        }
    }

    #[inline]
    pub(in super::super) fn return_drained_bufs(
        &self,
        mut q: Vec<i32>,
        mut w: Vec<UnarmedRootWatch>,
        mut wn: Vec<i32>,
    ) {
        if q.capacity() > 0 {
            q.clear();
            if q.capacity() > 16_384 {
                q.shrink_to(2048);
            }
            if let Ok(mut dst) = self.queue.try_borrow_mut()
                && dst.is_empty()
                && dst.capacity() < q.capacity()
            {
                *dst = q;
            }
        }
        if w.capacity() > 0 {
            w.clear();
            if w.capacity() > 8_192 {
                w.shrink_to(1024);
            }
            if let Ok(mut dst) = self.watch_queue.try_borrow_mut()
                && dst.is_empty()
                && dst.capacity() < w.capacity()
            {
                *dst = w;
            }
        }
        if wn.capacity() > 0 {
            wn.clear();
            if wn.capacity() > 16_384 {
                wn.shrink_to(2048);
            }
            if let Ok(mut dst) = self.watch_nids_queue.try_borrow_mut()
                && dst.is_empty()
                && dst.capacity() < wn.capacity()
            {
                *dst = wn;
            }
        }
    }

    pub(in super::super) fn refresh_has_watches(&self) {
        let u_nonempty = self
            .unarmed_watches
            .try_borrow()
            .is_ok_and(|u| !u.is_empty());
        let o_nonempty = self
            .old_gen_watches
            .try_borrow()
            .is_ok_and(|o| !o.is_empty());
        let q_nonempty = self.watch_queue.try_borrow().is_ok_and(|q| !q.is_empty());
        self.has_watches.set(u_nonempty || o_nonempty || q_nonempty);
    }

    pub(super) fn clear(&self) {
        self.has_watches.set(false);
        self.has_unarmed.set(false);
        self.has_old_gen.set(false);
        self.unarmed_count.set(0);
        self.flag.set(false);
        self.auto_drain_ready.set(false);
        self.needs_arm.set(false);
        if let Some(ep) = self.epochs.get() {
            self.last_scavenge_gen.set(ep.scavenge_gen.get());
            self.last_major_gen.set(ep.major_gen.get());
        }
        self.watch_bloom.clear_all();
        for q in [
            &self.unarmed_roots,
            &self.old_gen_roots,
            &self.major1_roots,
            &self.unarmed_watch_nids,
            &self.old_gen_watch_nids,
            &self.watch_nids_queue,
            &self.queue,
        ] {
            if let Ok(mut v) = q.try_borrow_mut() {
                v.clear();
            }
        }
        for q in [
            &self.unarmed_watches,
            &self.old_gen_watches,
            &self.watch_queue,
        ] {
            if let Ok(mut v) = q.try_borrow_mut() {
                v.clear();
            }
        }
    }
}

thread_local! {
    static V8_STR_UTF8_POOL: RefCell<String> = const { RefCell::new(String::new()) };
    static ACTIVE_HTML_POOL_CTX: Cell<(u64, *const crate::realm_state::WebidlRealmState)> =
        const { Cell::new((0, std::ptr::null())) };
}

#[inline(always)]
pub(in super::super) fn active_html_pool_state(
    tree_id: u64,
) -> Option<*const crate::realm_state::WebidlRealmState> {
    ACTIVE_HTML_POOL_CTX
        .try_with(|c| {
            let (tid, ptr) = c.get();
            (tid == tree_id && !ptr.is_null()).then_some(ptr)
        })
        .ok()
        .flatten()
}

/// RAII guard binding `(tree_id, WebidlRealmState)` on the current thread so
/// `mutate_html::set_inner_html_impl` can pre-drain ready GC and immediately
/// recycle wrapperless old children into `DomTree`'s buffer pool before parsing.
#[cfg(test)]
pub(crate) struct ActiveHtmlPoolGuard {
    prev: Option<(u64, *const crate::realm_state::WebidlRealmState)>,
}

#[cfg(test)]
impl ActiveHtmlPoolGuard {
    pub(crate) fn enter(scope: &v8::PinScope<'_, '_>) -> Self {
        let mut prev = None;
        if let Some(fp) = super::fast_ptrs_from_iso(scope) {
            let st_ptr = fp.realm_state.get();
            if !st_ptr.is_null() && fp.alive.get() {
                // SAFETY: `fp.alive.get()` and active V8 scope guarantee `st_ptr` is live.
                let st = unsafe { &*st_ptr };
                if let Ok(dom_g) = st.dom_tree.try_borrow()
                    && let Some(dom) = dom_g.as_ref()
                {
                    let tree_id = dom.tree_id();
                    prev = ACTIVE_HTML_POOL_CTX
                        .try_with(|c| c.replace((tree_id, st_ptr)))
                        .ok();
                }
            }
        }
        Self { prev }
    }
}

#[cfg(test)]
impl Drop for ActiveHtmlPoolGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            let _ = ACTIVE_HTML_POOL_CTX.try_with(|c| c.set(prev));
        }
    }
}

/// Re-entrancy-safe pooled `String` for large V8 strings (e.g. `innerHTML`),
/// eliminating repeated heap allocations across 20 KB+ template writes via
/// `v8::String::write_utf8_into` (zero TLS via `IsolateFastPtrs::utf8_str_pool`).
pub(crate) struct PooledV8Str {
    buf: String,
    pool: Option<Rc<super::IsolateFastPtrs>>,
    prev_ctx: Option<(u64, *const crate::realm_state::WebidlRealmState)>,
}

impl PooledV8Str {
    #[inline]
    pub(crate) fn read(scope: &mut v8::PinScope<'_, '_>, s: v8::Local<'_, v8::String>) -> Self {
        let (mut buf, pool) = if let Some(fp) = super::fast_ptrs_from_iso(scope) {
            let b = fp
                .utf8_str_pool
                .try_borrow_mut()
                .map(|mut v| std::mem::take(&mut *v))
                .unwrap_or_default();
            // SAFETY: `fp` came from `Rc::as_ptr(&fp)` stored in `ISO_FAST_PTRS_SLOT`
            // and `fp.alive.get()` guarantees the `Rc<IsolateFastPtrs>` is still live.
            let rc = unsafe {
                let raw = fp as *const super::IsolateFastPtrs;
                Rc::increment_strong_count(raw);
                Rc::from_raw(raw)
            };
            (b, Some(rc))
        } else {
            (
                V8_STR_UTF8_POOL
                    .try_with(|c| {
                        c.try_borrow_mut()
                            .map(|mut v| std::mem::take(&mut *v))
                            .unwrap_or_default()
                    })
                    .unwrap_or_default(),
                None,
            )
        };
        s.write_utf8_into(scope, &mut buf);
        let mut prev_ctx = None;
        if let Some(ref fp) = pool {
            let st_ptr = fp.realm_state.get();
            if !st_ptr.is_null() && fp.alive.get() {
                // SAFETY: `fp.alive.get()` and active V8 scope guarantee `st_ptr` is live.
                let st = unsafe { &*st_ptr };
                let tree_id_opt = st
                    .dom_tree
                    .try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|d| d.tree_id()));
                if let Some(tree_id) = tree_id_opt {
                    prev_ctx = ACTIVE_HTML_POOL_CTX
                        .try_with(|c| c.replace((tree_id, st_ptr)))
                        .ok();
                }
                // Pre-drain ready GC roots into `DomTree`'s buffer pool BEFORE HTML
                // parsing runs so Scavenge/Major-GC-freed `String`/`Vec<Attribute>`
                // buffers are hot when `parse_into_scratch_fast` takes the pool.
                if buf.len() >= 4 && buf.as_bytes()[..buf.len().min(256)].contains(&b'<') {
                    super::super::table_gc::pre_drain_gc_for_html_parse(st);
                }
            }
        }
        Self {
            buf,
            pool,
            prev_ctx,
        }
    }
}

impl std::ops::Deref for PooledV8Str {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        &self.buf
    }
}

impl Drop for PooledV8Str {
    fn drop(&mut self) {
        if let Some(prev) = self.prev_ctx.take() {
            let _ = ACTIVE_HTML_POOL_CTX.try_with(|c| c.set(prev));
        }
        if self.buf.capacity() <= 262_144 {
            let mut s = std::mem::take(&mut self.buf);
            s.clear();
            if let Some(fp) = self.pool.take() {
                if let Ok(mut slot) = fp.utf8_str_pool.try_borrow_mut() {
                    *slot = s;
                }
            } else {
                let _ = V8_STR_UTF8_POOL.try_with(|c| {
                    if let Ok(mut slot) = c.try_borrow_mut() {
                        *slot = s;
                    }
                });
            }
        }
    }
}

impl super::DomWrapperTable {
    #[inline(always)]
    pub(in super::super) fn all_registered_docs_html(&self) -> bool {
        self.iframe_fast.docs.iter().all(|d| d.is_html)
    }

    #[inline(always)]
    pub(super) fn clear_listener_bit_if_set(&mut self, idx: usize) {
        let w = idx >> 6;
        if w < self.listener_bits.len() {
            let bit = 1u64 << (idx & 63);
            // SAFETY: `w < self.listener_bits.len()`.
            let word = unsafe { self.listener_bits.get_unchecked_mut(w) };
            if (*word & bit) != 0 {
                *word &= !bit;
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn grow_dense_cold(&mut self, idx: usize) {
        let min_len = idx + 1;
        let new_len = if min_len < 4096 {
            min_len.next_power_of_two().max(256)
        } else {
            ((min_len + 1023) & !1023).min(super::DENSE_SLOT_CAP)
        };
        self.dense.resize_with(new_len, || None);
        let need_words = (new_len + 63) >> 6;
        if self.live_bits.len() < need_words {
            self.live_bits.resize(need_words, 0);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn store_overflow_cold(&mut self, nid: i32, slot: super::WrapperSlot) {
        self.overflow.insert(nid, slot);
    }

    #[inline(always)]
    pub(crate) fn node_creation_realm_override(&self, nid: i32) -> u32 {
        self.creation_realms.node_realm(nid)
    }

    #[inline(always)]
    pub(crate) fn iframe_root_realm_cached(&self, root_nid: i32) -> Option<u32> {
        self.iframe_root_realms.get(&root_nid).copied()
    }

    /// Fast-path immutable dense lookup when the caller already verified
    /// `self.has_live_bit(idx)` (which guarantees `idx < self.dense.len()`).
    #[inline(always)]
    pub(crate) fn get_ref_dense_live<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        idx: usize,
        nid: i32,
    ) -> Result<Option<v8::Local<'s, v8::Object>>, ()> {
        debug_assert!(idx < self.dense.len());
        // SAFETY: `live_bits` bits are only ever set for `idx < self.dense.len()`.
        let Some((stored_nid, slot)) = (unsafe { self.dense.get_unchecked(idx) }).as_ref() else {
            return Ok(None);
        };
        if *stored_nid != nid {
            return Ok(None);
        }
        match slot {
            super::WrapperSlot::Strong(g) => Ok(Some(v8::Local::new(scope, g))),
            super::WrapperSlot::Weak(w) | super::WrapperSlot::WeakArmed(w) => {
                match w.to_local(scope) {
                    Some(local) => Ok(Some(local)),
                    None => Err(()),
                }
            }
        }
    }

    #[inline(always)]
    pub(crate) fn insert_strong_absent_dense(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        idx: usize,
        obj: v8::Local<'_, v8::Object>,
    ) {
        let g = v8::Global::new(scope, obj);
        if idx >= self.dense.len() {
            self.grow_dense_cold(idx);
        }
        self.clear_listener_bit_if_set(idx);
        // SAFETY: `idx < self.dense.len()` and `(idx >> 6) < self.live_bits.len()`.
        unsafe {
            *self.dense.get_unchecked_mut(idx) = Some((nid, super::WrapperSlot::Strong(g)));
            *self.live_bits.get_unchecked_mut(idx >> 6) |= 1u64 << (idx & 63);
        }
    }

    /// Faster variant of [`Self::insert_strong_absent_dense`] when caller proved
    /// `!self.has_live_bit(idx)` (so `self.dense[idx]` is guaranteed `None`),
    /// writing the slot directly without emitting `drop_in_place` on `WrapperSlot`.
    #[inline(always)]
    pub(crate) fn insert_strong_unoccupied_dense(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        idx: usize,
        obj: v8::Local<'_, v8::Object>,
    ) {
        debug_assert!(!self.has_live_bit(idx));
        let g = v8::Global::new(scope, obj);
        if idx >= self.dense.len() {
            self.grow_dense_cold(idx);
        }
        self.clear_listener_bit_if_set(idx);
        // SAFETY: `idx < self.dense.len()`, `(idx >> 6) < self.live_bits.len()`, and
        // `!self.has_live_bit(idx)` guarantees `self.dense[idx]` is `None`.
        unsafe {
            let slot = self.dense.get_unchecked_mut(idx);
            debug_assert!(slot.is_none());
            std::ptr::write(slot, Some((nid, super::WrapperSlot::Strong(g))));
            *self.live_bits.get_unchecked_mut(idx >> 6) |= 1u64 << (idx & 63);
        }
    }
}
