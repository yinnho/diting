//! The op driver — async op futures pumping completions into the settle
//! queue.
//!
//! Batch 3 of the crate's roadmap. deno_core drives ops through a
//! FuturesUnordered pumped by tokio; this is the same law in the shape we
//! need: every loop pass polls every in-flight op future once, completions
//! enter the [`SettleQueue`] in completion order, and the settle pipeline
//! takes it from there. The loop cadence belongs to the embedder (the
//! diting runtime pumps us per command / per pump tick; a reactor host
//! hands the futures its own waker through [`OpDriver::drive_with`] and is
//! woken by the op body itself).
//!
//! Scope verdict (2026-10-17 recon): diting uses NONE of deno_core's other
//! loop phases — no setImmediate anywhere in the tree, no close callbacks;
//! page timers are op_sleep-driven, which is phase 2 like every other op.
//! So this driver implements phase 2 only. Immediates/close faces get
//! built when a real consumer exists, not before.

use crate::settle::SettleQueue;
use crate::vm::Triplet;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

/// The sync face's waker: every wake only sets a flag, and nothing in
/// production reads it — the poll-driven sync loop re-drives every pass,
/// so a wake has nothing to schedule. The flag buys a cheap, cloneable
/// sink that satisfies `Future::poll`; [`OpDriver::take_wake`] reads it
/// for tests.
pub(crate) struct WakeFlag(AtomicBool);

impl Wake for WakeFlag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

/// Per-slot waker backing wake-indexed `O(ready)` polling in [`OpDriver`].
/// When an async op future's reactor fires (on any thread), it enqueues only
/// its own `(slot_idx, generation)` into `ready` (deduplicated via `queued`),
/// raises the advisory flag, and wakes the host's `loop_waker`.
struct SlotWake {
    slot_idx: usize,
    generation: u64,
    queued: AtomicBool,
    ready: Arc<Mutex<VecDeque<(usize, u64)>>>,
    loop_waker: Arc<Mutex<Option<Waker>>>,
    woken: Arc<WakeFlag>,
}

impl SlotWake {
    #[inline]
    fn enqueue_and_wake(&self) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            self.ready
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back((self.slot_idx, self.generation));
        }
        self.woken.0.store(true, Ordering::Release);
        let w = self
            .loop_waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(w) = w {
            w.wake();
        }
    }
}

impl Wake for SlotWake {
    fn wake(self: Arc<Self>) {
        self.enqueue_and_wake();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.enqueue_and_wake();
    }
}

struct OpSlot {
    generation: u64,
    future: Pin<Box<dyn Future<Output = Triplet>>>,
    waker: Waker,
    wake_state: Arc<SlotWake>,
}

/// In-flight async ops driven via a wake-indexed slab (`O(ready)` per tick
/// instead of polling every dormant future on every event-loop pass).
///
/// The isolate slot owns this (behind `Rc<RefCell>`): V8 function callbacks
/// reach it with no closure capture.
pub struct OpDriver {
    slots: Vec<Option<OpSlot>>,
    free: Vec<usize>,
    live: usize,
    next_gen: u64,
    ready: Arc<Mutex<VecDeque<(usize, u64)>>>,
    woken: Arc<WakeFlag>,
    /// The loop task's waker — deno_core's `state.waker` cell law. Every
    /// [`OpDriver::spawn`] and every per-slot [`SlotWake`] wakes this waker
    /// so newborn and woken futures are polled on the next pass.
    loop_waker: Arc<Mutex<Option<Waker>>>,
}

impl Default for OpDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl OpDriver {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            live: 0,
            next_gen: 1,
            ready: Arc::new(Mutex::new(VecDeque::new())),
            woken: Arc::new(WakeFlag(AtomicBool::new(false))),
            loop_waker: Arc::new(Mutex::new(None)),
        }
    }

    /// An async op starts. Its eventual output is exactly one settle
    /// triplet: the promise id it must settle, the outcome, the payload.
    pub fn spawn(&mut self, fut: impl Future<Output = Triplet> + 'static) {
        let generation = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let slot_idx = match self.free.pop() {
            Some(idx) => idx,
            None => {
                let idx = self.slots.len();
                self.slots.push(None);
                idx
            }
        };
        let wake_state = Arc::new(SlotWake {
            slot_idx,
            generation,
            queued: AtomicBool::new(true),
            ready: Arc::clone(&self.ready),
            loop_waker: Arc::clone(&self.loop_waker),
            woken: Arc::clone(&self.woken),
        });
        let waker = Waker::from(Arc::clone(&wake_state));
        self.slots[slot_idx] = Some(OpSlot {
            generation,
            future: Box::pin(fut),
            waker,
            wake_state,
        });
        self.live += 1;
        self.ready
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back((slot_idx, generation));
        // The push-wake law (see `loop_waker`): a newborn future needs a
        // first poll from the NEXT pass — this wake is what guarantees that
        // pass runs at all. Also sets the flag for poll-driven embedders.
        self.woken.0.store(true, Ordering::Release);
        let w = self
            .loop_waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(w) = w {
            w.wake();
        }
    }

    /// The loop face registers its waker at every pass — fresh, never stale.
    pub fn register_loop_waker(&self, waker: &Waker) {
        let mut slot = self
            .loop_waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref().is_none_or(|cur| !cur.will_wake(waker)) {
            *slot = Some(waker.clone());
        }
    }

    /// Wake the registered loop waker directly (used by native task queues
    /// without allocating an `op_sleep(0)` future).
    pub fn wake_loop(&self) {
        self.woken.0.store(true, Ordering::Release);
        let w = self
            .loop_waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(w) = w {
            w.wake();
        }
    }

    /// The advisory flag as a Waker — the sync loop face's registration.
    pub(crate) fn flag_waker(&self) -> Waker {
        Waker::from(self.woken.clone())
    }

    /// Ops in flight (no completion yet).
    pub fn pending_ops(&self) -> usize {
        self.live
    }

    /// True if any future called wake since the last take. Advisory only —
    /// a poll-driven loop never needs it.
    pub fn take_wake(&mut self) -> bool {
        self.woken.0.swap(false, Ordering::AcqRel)
    }

    /// One drive pass: poll only newly spawned or woken futures once each;
    /// completions enter the queue in completion order. Returns how many
    /// completed.
    pub fn drive(&mut self, queue: &mut SettleQueue<Triplet>) -> usize {
        let waker = Waker::from(self.woken.clone());
        self.drive_with(queue, &waker)
    }

    /// The reactor face (10d): registers the caller's waker as `loop_waker`
    /// and polls ONLY slots whose per-slot waker fired (or that were freshly
    /// spawned) since the previous pass — `O(ready)` instead of `O(N)`.
    ///
    /// Draining only the snapshot ready at pass entry guarantees a future that
    /// re-wakes synchronously inside `poll` (e.g. [`AfterTicks`]) runs at most
    /// once per pass and stays queued for the next pass.
    pub fn drive_with(&mut self, queue: &mut SettleQueue<Triplet>, waker: &Waker) -> usize {
        self.register_loop_waker(waker);
        let batch: VecDeque<(usize, u64)> = {
            let mut q = self
                .ready
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if q.is_empty() {
                return 0;
            }
            std::mem::take(&mut *q)
        };
        let mut completed = 0;
        for (idx, generation) in batch {
            let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
                continue;
            };
            if slot.generation != generation {
                continue;
            }
            slot.wake_state.queued.swap(false, Ordering::AcqRel);
            let mut cx = Context::from_waker(&slot.waker);
            if let Poll::Ready(triplet) = slot.future.as_mut().poll(&mut cx) {
                queue.push(triplet);
                self.slots[idx] = None;
                self.free.push(idx);
                self.live = self.live.saturating_sub(1);
                completed += 1;
            }
        }
        if self.live == 0 && self.slots.len() > 256 {
            self.slots.clear();
            self.slots.shrink_to_fit();
            self.free.clear();
            self.free.shrink_to_fit();
        }
        completed
    }
}

/// Reference op: completes after N drive passes, settling its promise with
/// the payload it was spawned with. The deterministic stand-in for
/// op_sleep while the real op table still lives in deno_core.
pub struct AfterTicks {
    pub ticks: u32,
    pub triplet: Triplet,
}

impl Future for AfterTicks {
    type Output = Triplet;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Triplet> {
        let this = self.get_mut();
        if this.ticks == 0 {
            return Poll::Ready(std::mem::take(&mut this.triplet));
        }
        this.ticks -= 1;
        if this.ticks == 0 {
            Poll::Ready(std::mem::take(&mut this.triplet))
        } else {
            // Future etiquette: a future that returns Pending must have
            // registered a wake, or a strict executor may never poll it
            // again. Our driver re-polls unconditionally, but keep the
            // contract so real futures behave here too.
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_gate_completion_and_wake_registers() {
        let mut d = OpDriver::new();
        let mut q = SettleQueue::new();
        d.spawn(AfterTicks {
            ticks: 2,
            triplet: Triplet::new(1, true, "x".into()),
        });

        assert_eq!(d.drive(&mut q), 0, "first pass: one tick short");
        assert_eq!(q.pending(), 0);
        assert!(d.take_wake(), "Pending registered a wake");
        assert!(!d.take_wake(), "the wake is consumed by the take");

        assert_eq!(
            d.drive(&mut q),
            1,
            "second pass completes (ticks=N → Nth pass)"
        );
        assert_eq!(q.pending(), 1);
        assert_eq!(
            q.stats().delivered,
            0,
            "queued only — delivery is the queue's job"
        );
        assert_eq!(d.pending_ops(), 0);
    }

    #[test]
    fn completions_keep_completion_order_not_spawn_order() {
        let mut d = OpDriver::new();
        let mut q = SettleQueue::new();
        d.spawn(AfterTicks {
            ticks: 3,
            triplet: Triplet::new(20, true, "slow".into()),
        });
        d.spawn(AfterTicks {
            ticks: 1,
            triplet: Triplet::new(10, true, "fast".into()),
        });

        d.drive(&mut q);
        assert_eq!(q.pending(), 1, "only the fast one completed");
        d.drive(&mut q);
        d.drive(&mut q);
        assert_eq!(q.pending(), 2);

        let mut seen = Vec::new();
        q.deliver(16, |batch| {
            seen.extend(batch.iter().map(|t| t.promise_id));
            Ok::<(), ()>(())
        })
        .unwrap();
        assert_eq!(seen, vec![10, 20], "completion order wins over spawn order");
    }

    #[test]
    fn wake_indexed_driver_skips_unwoken_dormant_futures() {
        use std::sync::atomic::AtomicUsize;

        struct CountDormant {
            polls: Arc<AtomicUsize>,
        }
        impl Future for CountDormant {
            type Output = Triplet;
            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Triplet> {
                self.polls.fetch_add(1, Ordering::Relaxed);
                Poll::Pending
            }
        }

        let mut d = OpDriver::new();
        let mut q = SettleQueue::new();
        let dormant_polls = Arc::new(AtomicUsize::new(0));
        for _ in 0..64 {
            d.spawn(CountDormant {
                polls: Arc::clone(&dormant_polls),
            });
        }
        // First drive first-polls all 64 newborn futures once.
        assert_eq!(d.drive(&mut q), 0);
        assert_eq!(dormant_polls.load(Ordering::Relaxed), 64);

        // Now drive a 5-tick active future 5 times: NONE of the 64 dormant
        // futures may be re-polled (O(ready) instead of O(N)).
        d.spawn(AfterTicks {
            ticks: 5,
            triplet: Triplet::new(99, true, "done".into()),
        });
        for _ in 0..5 {
            d.drive(&mut q);
        }
        assert_eq!(q.pending(), 1);
        assert_eq!(d.pending_ops(), 64);
        assert_eq!(
            dormant_polls.load(Ordering::Relaxed),
            64,
            "dormant futures must never be re-polled while unwoken"
        );
    }
}
