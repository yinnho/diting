//! V8 execution watchdogs: the armed-token family behind
//! [`JsRuntime::arm_watchdog`](super::JsRuntime::arm_watchdog) — the cancel
//! channel + join handle, the debug stack-dump sampler
//! (DITING_WATCHDOG_STACK_DUMP=1), the arm/disarm accessors on
//! JsRuntime, and `spawn_watchdog` for callers holding a bare isolate
//! handle. Split from the module root (god-file ratchet); #66's
//! sustained-duty busy accounting lives here too — same family, the
//! defenses against a realm burning a core. The one-shot thread that
//! kills a single `execute_script` past its timeout lives here too.
use diting_webidl::VmWebidlExt;
use v8::{self, IsolateHandle};

#[path = "watchdog_diag.rs"]
mod diag;
pub(super) use diag::watchdog_terminate;
use diag::{
    LAST_STACK_SAMPLE_REQ_MS, STACK_DUMP_SAMPLE_TAG, dump_spin_stack, stack_dump_enabled,
    stack_dump_now_ms,
};

/// Handle to an armed V8 execution watchdog (see [`JsRuntime::arm_watchdog`]).
/// Registered with the lazily-started shared watchdog scheduler; pass it back to
/// `disarm_watchdog` to cancel the watchdog and learn whether it fired.
pub struct WatchdogToken {
    id: u64,
    fired: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set at the top of cancel_and_join, BEFORE cancelling or joining: any
    /// fired watchdog's post-fire grace loop reads this without touching the
    /// fire thread's pair mutex.
    resurfaced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Debug knob (DITING_WATCHDOG_STACK_DUMP=1): a sampler thread that
    /// requests a stack-dump interrupt every 250ms while this watchdog is
    /// armed, so the FIRST sample lands mid-spin — long before any terminate
    /// (and its subsequent recovery scripts) destroys the stack we want.
    /// `None` when the knob is off.
    sampler_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// #332: the realm's wedge flag, shared from the owning JsRuntime at arm
    /// time (like `stale_termination` flows into the armed entry). Set by
    /// [`WatchdogToken::cancel_and_join`] when the cancel ceremony blew the
    /// [`WATCHDOG_CANCEL_GRACE`] wall; the runtime's Drop reads it to skip
    /// the isolate teardown (the wedged thread holds the same rusty_v8
    /// handle mutex `IsolateHandle::dispose()` needs). Living in the token —
    /// not written back through a runtime pointer — is what lets the
    /// ORPHANED-arm Drop path (tokio preemption between arm and disarm)
    /// report the wedge too.
    wedge_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The isolate's own thread (every arm site runs on it). The post-fire
    /// grace registers `(owner, realm_id)` in [`ZOMBIE_THREADS`]; a late
    /// resurface clears its own mark.
    owner: std::thread::ThreadId,
    /// Realm ID on a `SharedIsolate` (`0` for standalone/isolate-wide watchdogs).
    realm_id: u64,
    /// Set true only when this watchdog actually inserted a zombie verdict.
    marked_zombie: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// [`WatchdogToken::push_deadline`]: a later deadline, as nanos past
    /// `base` (0 = never pushed). The scheduler re-reads it when the current
    /// deadline expires, so a push costs one atomic op — no re-arm ceremony.
    pushed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    base: std::time::Instant,
    /// Isolate handle retained so an orphaned `Drop` on a shared isolate can
    /// clear V8's isolate-wide termination flag before yielding to `LocalSet`.
    handle: IsolateHandle,
    /// Shared stale-termination flag paired with `handle`.
    stale_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Per-realm unwind flag forwarded on orphaned shared-isolate drop.
    termination_unwound: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// When true (shared-isolate realms), an orphaned `Drop` that observes a
    /// fired or stale termination cancels V8's termination flag immediately so
    /// sibling contexts on the same `SharedIsolate` never inherit it.
    auto_revive_on_drop: bool,
    /// Set by `stop()` so `Drop` does not repeat `cancel_and_join()`.
    stopped: bool,
}

/// `(thread, realm_id)` verdicts whose isolate swallowed a terminate
/// (rusty_v8 #2088 shape). `realm_id == 0` denotes a standalone/isolate-wide
/// verdict; non-zero identifies the exact culprit realm on a `SharedIsolate`
/// so innocent sibling sessions are neither falsely blamed nor instantly killed.
static ZOMBIE_THREADS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(std::thread::ThreadId, u64), usize>>,
> = std::sync::LazyLock::new(Default::default);

/// Whether ANY realm on `thread` is currently declared a zombie.
pub fn is_zombie_thread(thread: std::thread::ThreadId) -> bool {
    zombies()
        .iter()
        .any(|(&(t, _), &cnt)| t == thread && cnt > 0)
}

/// Whether `realm_id` on `thread` is itself the culprit of an active zombie
/// verdict (or the isolate has a standalone `realm_id == 0` verdict).
pub fn is_zombie_realm(thread: std::thread::ThreadId, realm_id: u64) -> bool {
    if realm_id == 0 {
        return is_zombie_thread(thread);
    }
    let z = zombies();
    z.get(&(thread, realm_id)).copied().unwrap_or(0) > 0
        || z.get(&(thread, 0)).copied().unwrap_or(0) > 0
}

fn zombies()
-> std::sync::MutexGuard<'static, std::collections::HashMap<(std::thread::ThreadId, u64), usize>> {
    ZOMBIE_THREADS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const MAX_ZOMBIE_ENTRIES: usize = 512;

fn mark_zombie_realm(thread: std::thread::ThreadId, realm_id: u64) {
    let mut z = zombies();
    if z.len() >= MAX_ZOMBIE_ENTRIES && !z.contains_key(&(thread, realm_id)) {
        z.retain(|_, cnt| *cnt > 0);
        while z.len() >= MAX_ZOMBIE_ENTRIES {
            let Some(victim) = z.keys().copied().min_by_key(|&(_, rid)| (rid == 0, rid)) else {
                break;
            };
            z.remove(&victim);
        }
    }
    *z.entry((thread, realm_id)).or_insert(0) += 1;
}

fn unmark_zombie_realm(thread: std::thread::ThreadId, realm_id: u64) -> bool {
    let mut z = zombies();
    if let Some(cnt) = z.get_mut(&(thread, realm_id)) {
        if *cnt > 1 {
            *cnt -= 1;
            return false;
        }
        z.remove(&(thread, realm_id));
        return true;
    }
    false
}

/// Test seam for the product's session layer: declare or lift an isolate-wide
/// verdict on `thread` without driving a real spin.
#[doc(hidden)]
pub fn set_zombie_thread_for_test(thread: std::thread::ThreadId, zombie: bool) {
    let mut z = zombies();
    if zombie {
        z.insert((thread, 0), 1);
    } else {
        z.retain(|&(t, _), _| t != thread);
    }
}

/// Test seam for per-realm zombie attribution on a `SharedIsolate`.
#[doc(hidden)]
pub fn set_zombie_realm_for_test(thread: std::thread::ThreadId, realm_id: u64, zombie: bool) {
    let mut z = zombies();
    if zombie {
        z.insert((thread, realm_id), 1);
    } else {
        z.remove(&(thread, realm_id));
    }
}

/// Fire → zombie verdict. A terminate cannot land inside a Rust op either:
/// page JS that forces a seconds-long layout (#109: a 13s gBCR) leaves the
/// owner unreachable but ALIVE, and a verdict there would fail a request
/// that was about to succeed and drop a working session. 20s clears every
/// legitimate op seen in the wild; only a true hole waits that long. The
/// 3s mark below stays as an early warning in the log.
const ZOMBIE_VERDICT_AFTER: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_secs(3)
} else {
    std::time::Duration::from_secs(20)
};

/// #332: the wall for the whole cancel ceremony in
/// [`WatchdogToken::cancel_and_join`] — acquiring the pair mutex AND
/// joining the thread. The mutex belongs to the watchdog thread from its
/// first lock until it returns (the cvar park releases it only while
/// parked; post-fire it stays in its hands across the grace and
/// keep-knocking loops, both of which poll `resurfaced` every 100ms, so a
/// healthy watchdog completes the ceremony within ~150ms of a cancel).
/// The hang this bounds: a watchdog wedged INSIDE
/// `terminate_execution()` — rusty_v8's `with_isolate_ptr` holds the
/// handle's `isolate_mutex` across the FFI call — never releases the pair
/// mutex and never exits, and the owner's blocking `lock()`/`join()` then
/// pinned every session of a loaded server forever. Past the grace the
/// token leaks the thread on purpose and marks the realm wedged (see
/// `wedge_flag`) so its isolate teardown is skipped too: the same handle
/// mutex blocks `IsolateHandle::dispose()`. One thread + one heap leak
/// per incident, loudly logged, instead of a hang.
const WATCHDOG_CANCEL_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Poll quantum for the bounded cancel ceremony. This is not the watchdog's
/// fire cadence: it runs only while stopping an armed watchdog, and almost
/// every stop is healthy. A 5ms quantum used to make every healthy eval pay
/// one or more scheduler-sized ticks just to notice that its watchdog thread
/// had already exited (measured as a ~15ms fixed Runtime.evaluate cost).
/// 100µs keeps the healthy cancel prompt without meaningfully busy-spinning
/// the pathological #332 wedge path, which is still bounded by the grace
/// above either way.
const WATCHDOG_CANCEL_POLL: std::time::Duration = std::time::Duration::from_micros(100);

/// Arm a V8 termination watchdog directly from an isolate handle, with no
/// runtime borrow. The CDP dispatcher uses this to bound every command so a
/// hung page cannot hold the process-wide V8 lock forever. Pair with
/// [`WatchdogToken::stop`]; if `stop` returns true, clear the termination flag
/// via [`JsRuntime::cancel_termination`] before reusing the isolate.
///
/// `stale` (the runtime's `stale_termination` flag) is set at the instant of
/// firing — BEFORE `terminate_execution()` — so `run_event_loop`'s poll-boundary
/// heal can tell a pending termination from V8 internals it cannot observe.
const MAX_WATCHDOG_DURATION: std::time::Duration = std::time::Duration::from_secs(86_400);

fn safe_deadline(base: std::time::Instant, dur: std::time::Duration) -> std::time::Instant {
    let clamped = dur.min(MAX_WATCHDOG_DURATION);
    base.checked_add(clamped).unwrap_or(base)
}

struct ArmedEntry {
    handle: IsolateHandle,
    stale: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    fired: std::sync::Arc<std::sync::atomic::AtomicBool>,
    resurfaced: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pushed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    base: std::time::Instant,
    owner: std::thread::ThreadId,
    marked_zombie: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// When armed on a `SharedIsolate`, `(gate, owner_realm_id)` restricts
    /// `terminate_execution()` to turns where `owner_realm_id` is actually
    /// inside V8, preventing cross-await timers from terminating sibling realms.
    realm_gate: Option<(std::sync::Arc<std::sync::Mutex<u64>>, u64)>,
}

fn try_terminate_if_owner_active(entry: &ArmedEntry, initial: bool) -> bool {
    match &entry.realm_gate {
        None => {
            if let Some(stale) = entry.stale.as_ref() {
                stale.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if initial {
                watchdog_terminate(&entry.handle);
            } else {
                entry.handle.terminate_execution();
            }
            true
        }
        Some((gate, my_realm_id)) => {
            let current = gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *current != *my_realm_id && *current != diting_runtime::vm::FOREGROUND_DRAIN_REALM_ID
            {
                return false;
            }
            if *current == *my_realm_id
                && let Some(stale) = entry.stale.as_ref()
            {
                stale.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            entry.handle.terminate_execution();
            true
        }
    }
}

enum FiringHandle {
    Spawning,
    Running {
        pair: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        resurface_wake: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        join: Option<std::thread::JoinHandle<()>>,
    },
}

struct SchedulerState {
    entries: std::collections::HashMap<u64, ArmedEntry>,
    heap: std::collections::BinaryHeap<std::cmp::Reverse<(std::time::Instant, u64)>>,
    /// Only populated for watchdogs that actually expired (rare synchronous
    /// overruns), isolating V8 `terminate_execution` / `#332` wedges and the
    /// 20s post-fire grace loop away from the single shared scheduler thread.
    firing: std::collections::HashMap<u64, FiringHandle>,
}

struct WatchdogScheduler {
    state: std::sync::Mutex<SchedulerState>,
    wake_sched: std::sync::Condvar,
    fire_ready: std::sync::Condvar,
}

static SCHEDULER: std::sync::OnceLock<&'static WatchdogScheduler> = std::sync::OnceLock::new();
static NEXT_WATCHDOG_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn shared_scheduler() -> &'static WatchdogScheduler {
    SCHEDULER.get_or_init(|| {
        let sched: &'static WatchdogScheduler = Box::leak(Box::new(WatchdogScheduler {
            state: std::sync::Mutex::new(SchedulerState {
                entries: std::collections::HashMap::new(),
                heap: std::collections::BinaryHeap::new(),
                firing: std::collections::HashMap::new(),
            }),
            wake_sched: std::sync::Condvar::new(),
            fire_ready: std::sync::Condvar::new(),
        }));
        std::thread::Builder::new()
            .name("diting-watchdog".to_string())
            .stack_size(256 * 1024)
            .spawn(move || run_scheduler_loop(sched))
            .expect("failed to spawn shared watchdog scheduler thread");
        sched
    })
}

fn run_scheduler_loop(sched: &'static WatchdogScheduler) {
    loop {
        let expired: (u64, ArmedEntry) = {
            let mut state = sched
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                // Discard cancelled heap tops without waking or allocating.
                while let Some(&std::cmp::Reverse((_, id))) = state.heap.peek() {
                    if !state.entries.contains_key(&id) {
                        state.heap.pop();
                    } else {
                        break;
                    }
                }
                let Some(&std::cmp::Reverse((deadline, id))) = state.heap.peek() else {
                    // Heap empty: park cleanly with 0% idle CPU until a new arm arrives.
                    state = sched
                        .wake_sched
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    continue;
                };
                let now = std::time::Instant::now();
                if now < deadline {
                    let remaining = deadline.saturating_duration_since(now);
                    let (guard, _) = sched
                        .wake_sched
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state = guard;
                    continue;
                }
                state.heap.pop();
                let Some(entry) = state.entries.remove(&id) else {
                    continue;
                };
                if entry.resurfaced.load(std::sync::atomic::Ordering::Acquire) {
                    continue;
                }
                // Re-check lock-free `push_deadline` before firing.
                let p = entry.pushed.load(std::sync::atomic::Ordering::SeqCst);
                if p != 0 {
                    let later = safe_deadline(entry.base, std::time::Duration::from_nanos(p));
                    if later > now {
                        state.entries.insert(id, entry);
                        state.heap.push(std::cmp::Reverse((later, id)));
                        continue;
                    }
                }
                // Reserve the firing slot before dropping `sched.state` so a
                // concurrent `cancel_and_join` waits for handoff completion.
                state.firing.insert(id, FiringHandle::Spawning);
                break (id, entry);
            }
        };

        let (id, entry) = expired;
        if entry.resurfaced.load(std::sync::atomic::Ordering::SeqCst) {
            let mut state = sched
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.firing.remove(&id);
            sched.fire_ready.notify_all();
            continue;
        }
        let pair = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let resurface_wake =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let pair_c = pair.clone();
        let wake_c = resurface_wake.clone();
        let spawned =
            match ThreadBudgetGuard::try_acquire(&ACTIVE_FIRE_THREADS, MAX_ACTIVE_FIRE_THREADS) {
                Some(budget) => std::thread::Builder::new()
                    .name("diting-wd-fire".to_string())
                    .stack_size(512 * 1024)
                    .spawn(move || run_fired_watchdog(sched, id, budget, pair_c, wake_c, entry))
                    .ok(),
                None => {
                    // Fire budget saturated: issue best-effort immediate termination
                    // inline without spawning an unbounded number of OS threads.
                    entry.fired.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = try_terminate_if_owner_active(&entry, true);
                    None
                }
            };
        match spawned {
            Some(join) => {
                let mut state = sched
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if matches!(state.firing.get(&id), Some(FiringHandle::Spawning)) {
                    state.firing.insert(
                        id,
                        FiringHandle::Running {
                            pair,
                            resurface_wake,
                            join: Some(join),
                        },
                    );
                }
                sched.fire_ready.notify_all();
            }
            None => {
                let mut state = sched
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.firing.remove(&id);
                sched.fire_ready.notify_all();
            }
        }
    }
}

/// Cap on concurrent watchdog fire threads (`diting-wd-fire`) so runaway
/// timeout storms cannot exhaust OS thread limits.
const MAX_ACTIVE_FIRE_THREADS: usize = 64;
/// Cap on concurrent debug stack-dump sampler threads (`DITING_WATCHDOG_STACK_DUMP`).
const MAX_ACTIVE_SAMPLER_THREADS: usize = 16;

static ACTIVE_FIRE_THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ACTIVE_SAMPLER_THREADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct ThreadBudgetGuard(&'static std::sync::atomic::AtomicUsize);

impl ThreadBudgetGuard {
    fn try_acquire(counter: &'static std::sync::atomic::AtomicUsize, cap: usize) -> Option<Self> {
        let mut cur = counter.load(std::sync::atomic::Ordering::Acquire);
        loop {
            if cur >= cap {
                return None;
            }
            match counter.compare_exchange_weak(
                cur,
                cur + 1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(counter)),
                Err(next) => cur = next,
            }
        }
    }
}

impl Drop for ThreadBudgetGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Ensures every fired watchdog removes its `state.firing` entry upon thread
/// exit even when `cancel_and_join` timed out or never ran.
struct FireSlotCleanup {
    sched: &'static WatchdogScheduler,
    id: u64,
    _budget: ThreadBudgetGuard,
}

impl Drop for FireSlotCleanup {
    fn drop(&mut self) {
        let mut state = self
            .sched
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.firing.remove(&self.id);
        self.sched.fire_ready.notify_all();
    }
}

fn run_fired_watchdog(
    sched: &'static WatchdogScheduler,
    id: u64,
    budget: ThreadBudgetGuard,
    pair: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    resurface_wake: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    entry: ArmedEntry,
) {
    let _cleanup = FireSlotCleanup {
        sched,
        id,
        _budget: budget,
    };
    let (lock, _cvar) = &*pair;
    let cancelled = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *cancelled || entry.resurfaced.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    entry.fired.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut active_fire_since: Option<std::time::Instant> = None;
    let mut next_hammer = std::time::Instant::now();
    if try_terminate_if_owner_active(&entry, true) {
        let now = std::time::Instant::now();
        active_fire_since = Some(now);
        next_hammer = now + std::time::Duration::from_millis(500);
    }
    // Post-fire grace: did the shot land? A terminate only takes effect at a
    // V8 stack check; a TurboFan-optimized loop that calls a builtin (e.g.
    // Array.prototype.fill) has none — rusty_v8 #2088, re-hammering every
    // 10ms for 10s still never lands. The resurface signal is the owner
    // calling stop()/dropping the token (resurfaced is set before the mutex);
    // if that never comes, the isolate is spinning forever and nothing at our
    // layer can reach it. Say so loudly instead of dying silent — wake
    // immediately via `resurface_wake` on normal recovery, polling at 100ms
    // otherwise.
    //
    // On a SharedIsolate (`realm_gate.is_some()`), an expired watchdog whose
    // owning realm is yielded at `.await` (so `*gate != my_realm_id`) must NOT
    // terminate sibling realms or start the zombie clock: `entry.fired` is
    // already `true` so the owner exits cleanly on its next poll, and if it
    // re-enters V8 while still overdue we terminate only while `*gate == my_realm_id`.
    //
    // Re-hammer from 500ms on: a single shot is not enough when the owner's
    // poll-boundary heal (#50) cancels the landed terminate and the event loop
    // moves on to the NEXT macrotask still inside the same pump — that task
    // then runs with no wall at all. github.com/settings (2026-11-06): each
    // link `load` reached a window listener that re-registers itself
    // (web-vitals whenReady), listeners doubled per link, and the pump spun
    // ~100s past one fire. The budget is spent the moment we fire; JS the
    // owner runs before stop() is overrun by contract (the 500ms lets its
    // short cleanup scripts pass).
    let mut warned = false;
    let wait_resurface = |dur: std::time::Duration| {
        let (wlock, wcvar) = &*resurface_wake;
        let g = wlock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *g || entry.resurfaced.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let _ = wcvar.wait_timeout(g, dur);
    };
    loop {
        if entry.resurfaced.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let now = std::time::Instant::now();
        let Some(fired_at) = active_fire_since else {
            if try_terminate_if_owner_active(&entry, false) {
                active_fire_since = Some(now);
                next_hammer = now + std::time::Duration::from_millis(500);
                warned = false;
            }
            wait_resurface(std::time::Duration::from_millis(100));
            continue;
        };
        if now >= next_hammer {
            if try_terminate_if_owner_active(&entry, false) {
                next_hammer = now + std::time::Duration::from_millis(250);
            } else {
                // On a SharedIsolate the owner already exited V8 (not wedged in
                // V8 — merely awaiting its next LocalSet poll to disarm). Reset
                // the zombie clock instead of falsely indicting sibling realms.
                active_fire_since = None;
                warned = false;
                wait_resurface(std::time::Duration::from_millis(100));
                continue;
            }
        }
        let since = now - fired_at;
        if !warned && since >= std::time::Duration::from_secs(3) {
            warned = true;
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "[watchdog] terminate fired (and re-issued) but the isolate has not \
                     resurfaced within 3s — a long Rust op, or the optimized-loop \
                     termination hole (rusty_v8 #2088 shape); zombie verdict at {}s\n",
                    ZOMBIE_VERDICT_AFTER.as_secs()
                ),
            );
        }
        if since >= ZOMBIE_VERDICT_AFTER {
            break;
        }
        wait_resurface(std::time::Duration::from_millis(100));
    }
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!(
            "[watchdog] isolate never resurfaced within {}s of the fire — marking the \
             thread a zombie so its waiters fail instead of hanging (the verdict lifts \
             if it ever resurfaces)\n",
            ZOMBIE_VERDICT_AFTER.as_secs()
        ),
    );
    // An owner resurfacing right after this is fine: its
    // cancel_and_join clears its own mark only after joining us.
    let zombie_realm_id = entry.realm_gate.as_ref().map(|(_, id)| *id).unwrap_or(0);
    if !entry
        .marked_zombie
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        mark_zombie_realm(entry.owner, zombie_realm_id);
    }
    // Keep knocking (1s cadence) until the owner is back: free
    // for a true #2088 spin, and a heal-and-continue spin that
    // outlived the grace still gets cut at its next JS entry.
    let mut ticks = 0u32;
    while !entry.resurfaced.load(std::sync::atomic::Ordering::Acquire) {
        ticks += 1;
        if ticks.is_multiple_of(10) {
            let _ = try_terminate_if_owner_active(&entry, false);
        }
        wait_resurface(std::time::Duration::from_millis(100));
    }
    drop(cancelled);
}

pub fn spawn_watchdog(
    handle: IsolateHandle,
    budget: std::time::Duration,
    stale: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    wedge_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> WatchdogToken {
    spawn_watchdog_with_gate(handle, budget, stale, wedge_flag, None)
}

fn spawn_watchdog_with_gate(
    handle: IsolateHandle,
    budget: std::time::Duration,
    stale: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    wedge_flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    realm_gate: Option<(std::sync::Arc<std::sync::Mutex<u64>>, u64)>,
) -> WatchdogToken {
    let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Debug sampler (DITING_WATCHDOG_STACK_DUMP=1): while this watchdog
    // is armed, poke a stack-dump interrupt every 250ms. For a spin that V8
    // can see (JS loop, or a loop of op calls), samples land mid-spin —
    // before terminate_execution and the recovery scripts destroy the
    // evidence. A lag >>250ms on every sample means the thread was parked
    // inside a single Rust op — the one fact fire-time dumps can't show.
    let sampler_stop = if stack_dump_enabled() {
        if let Some(budget) =
            ThreadBudgetGuard::try_acquire(&ACTIVE_SAMPLER_THREADS, MAX_ACTIVE_SAMPLER_THREADS)
        {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let sampler_handle = handle.clone();
            let sampler_stop = stop.clone();
            if std::thread::Builder::new()
                .name("diting-wd-sample".to_string())
                .stack_size(256 * 1024)
                .spawn(move || {
                    let _budget = budget;
                    while !sampler_stop.load(std::sync::atomic::Ordering::Relaxed) {
                        LAST_STACK_SAMPLE_REQ_MS
                            .store(stack_dump_now_ms(), std::sync::atomic::Ordering::Relaxed);
                        sampler_handle.request_interrupt(
                            dump_spin_stack,
                            std::ptr::without_provenance_mut(STACK_DUMP_SAMPLE_TAG),
                        );
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                })
                .is_ok()
            {
                Some(stop)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let token_handle = handle.clone();
    let stale_flag = stale.clone();
    let resurfaced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let owner = std::thread::current().id();
    let realm_id = realm_gate.as_ref().map(|(_, id)| *id).unwrap_or(0);
    let marked_zombie = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let base = std::time::Instant::now();
    let pushed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let id = NEXT_WATCHDOG_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let deadline = safe_deadline(base, budget);
    let entry = ArmedEntry {
        handle,
        stale,
        fired: fired.clone(),
        resurfaced: resurfaced.clone(),
        pushed: pushed.clone(),
        base,
        owner,
        marked_zombie: marked_zombie.clone(),
        realm_gate,
    };

    let sched = shared_scheduler();
    {
        let mut state = sched
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let should_wake = state
            .heap
            .peek()
            .is_none_or(|&std::cmp::Reverse((top_dl, _))| deadline < top_dl);
        state.entries.insert(id, entry);
        state.heap.push(std::cmp::Reverse((deadline, id)));
        if state.heap.len() > state.entries.len().saturating_mul(4).saturating_add(64) {
            let SchedulerState { entries, heap, .. } = &mut *state;
            heap.retain(|std::cmp::Reverse((_, eid))| entries.contains_key(eid));
        }
        if should_wake {
            sched.wake_sched.notify_one();
        }
    }

    WatchdogToken {
        id,
        fired,
        resurfaced,
        sampler_stop,
        wedge_flag,
        owner,
        realm_id,
        marked_zombie,
        pushed,
        base,
        handle: token_handle,
        stale_flag,
        termination_unwound: None,
        auto_revive_on_drop: false,
        stopped: false,
    }
}

/// The bounded half of the #332 cancel ceremony, factored out so the wedge
/// test can drive it without a live isolate: signal the pair (try_lock — the
/// mutex may be held for the wedge's lifetime by a watchdog stuck inside
/// `terminate_execution`, and a blocking `lock()` is exactly the loaded-server
/// hang), then join (poll [`std::thread::JoinHandle::is_finished`] — a
/// blocking join pins the owner on the same wedge). Returns
/// `(signalled, joined)`; `false` in either slot is the wedge verdict.
fn bounded_cancel_and_join(
    pair: &(std::sync::Mutex<bool>, std::sync::Condvar),
    mut join: Option<std::thread::JoinHandle<()>>,
    deadline: std::time::Instant,
) -> (bool, bool) {
    let mut signalled = false;
    {
        let (lock, cvar) = pair;
        loop {
            // A poisoned pair (the watchdog thread panicked) is still ours
            // to signal; skipping it would read as a wedge and leak the
            // isolate (#336).
            let acquired = match lock.try_lock() {
                Ok(guard) => Some(guard),
                Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            if let Some(mut cancelled) = acquired {
                *cancelled = true;
                drop(cancelled);
                cvar.notify_one();
                signalled = true;
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(WATCHDOG_CANCEL_POLL);
        }
    }
    let joined = match join.take() {
        None => true,
        Some(j) => {
            while !j.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(WATCHDOG_CANCEL_POLL);
            }
            if j.is_finished() {
                let _ = j.join();
                true
            } else {
                // Leak on purpose: the thread is stuck inside a V8 call or in
                // its own exit. Dropping a JoinHandle detaches the thread
                // (it never joins), so this is the leak. If the call ever
                // returns, the loops in the thread see the resurface flag
                // and it exits on its own — merely unjoined.
                drop(j);
                false
            }
        }
    };
    (signalled, joined)
}

impl Drop for WatchdogToken {
    /// Cancellation safety for armed watchdogs. Async callers (the session
    /// idle pump, settle futures) can be dropped between `arm_watchdog` and
    /// `disarm_watchdog` — `tokio::select!` preempts the pump the moment a
    /// command arrives. Without this the orphaned thread later fires
    /// `terminate_execution()` into whatever runs next and bricks the
    /// isolate (no `cancel_terminate_execution` ever follows; measured as
    /// every subsequent eval failing with "Uncaught Error: execution
    /// terminated"). Dropping the token cancels the thread instead: it
    /// sleeps in `wait_timeout` while holding the mutex, so once we acquire
    /// the lock the thread can only wake, see the cancel flag and exit — it
    /// cannot have terminated in between. The remaining sliver (it fired
    /// while we were blocked on the lock) is healed by the
    /// retry-on-terminated path in `evaluate`.
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        let wedged = self.cancel_and_join();
        if !wedged && self.auto_revive_on_drop {
            let fired = self.fired.load(std::sync::atomic::Ordering::SeqCst);
            let stale = self
                .stale_flag
                .as_ref()
                .is_some_and(|s| s.swap(false, std::sync::atomic::Ordering::SeqCst));
            if fired || stale {
                if let Some(unwound) = &self.termination_unwound {
                    unwound.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                self.handle.cancel_terminate_execution();
            }
        }
    }
}

impl WatchdogToken {
    /// Stop the watchdog. Returns true if it had already fired (terminated the
    /// isolate). The caller must then clear the termination flag via
    /// [`JsRuntime::cancel_termination`] before the next eval.
    pub fn stop(mut self) -> bool {
        self.stopped = true;
        let _ = self.cancel_and_join();
        self.fired.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Shared cancel path for Drop and stop(): flip the resurface flag, remove
    /// from the shared scheduler (O(1) fast path when un-fired) or run the
    /// #332-bounded ceremony against the isolated fire thread, then halt the
    /// stack-dump sampler. Joining before the sampler stops guarantees the
    /// sampler halts only AFTER the watchdog can no longer fire, so its last
    /// in-flight request can at worst dump a healthy stack once. Returns `true`
    /// if the cancel ceremony wedged (#332).
    fn cancel_and_join(&mut self) -> bool {
        // Before touching scheduler state or the fire thread's mutex: the
        // scheduler handoff and post-fire grace loop read this flag first.
        self.resurfaced
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let deadline = std::time::Instant::now() + WATCHDOG_CANCEL_GRACE;
        let firing = if let Some(&sched) = SCHEDULER.get() {
            let mut state = sched
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.entries.remove(&self.id).is_some() {
                if state.entries.is_empty() && state.heap.len() > 64 {
                    state.heap.clear();
                }
                None
            } else {
                while matches!(state.firing.get(&self.id), Some(FiringHandle::Spawning)) {
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let (guard, _) = sched
                        .fire_ready
                        .wait_timeout(state, rem)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state = guard;
                }
                state.firing.remove(&self.id)
            }
        } else {
            None
        };

        let wedged = match firing {
            None => false,
            Some(FiringHandle::Spawning) => true,
            Some(FiringHandle::Running {
                pair,
                resurface_wake,
                join,
            }) => {
                {
                    let (wlock, wcvar) = &*resurface_wake;
                    let mut g = wlock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *g = true;
                    wcvar.notify_all();
                }
                let (signalled, joined) = bounded_cancel_and_join(&pair, join, deadline);
                let is_wedged = !signalled || !joined;
                if is_wedged {
                    let _ = std::io::Write::write_fmt(
                        &mut std::io::stderr(),
                        format_args!(
                            "[watchdog] #332 wedge: the watchdog did not finish its cancel \
                             ceremony within {}ms (signalled={signalled}, joined={joined} — \
                             stuck inside terminate_execution or in thread exit) — leaking the \
                             thread; this realm's isolate teardown will be skipped (the same \
                             rusty_v8 handle mutex is wedged)\n",
                            WATCHDOG_CANCEL_GRACE.as_millis()
                        ),
                    );
                }
                is_wedged
            }
        };

        if wedged {
            if let Some(w) = &self.wedge_flag {
                w.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if std::thread::current().id() == self.owner {
                super::shared_scope::mark_current_shared_isolate_wedged();
            }
            // A zombie-verdict entry, if one landed, stays: without a join
            // there is no proof the thread is gone, and waiters must keep
            // failing fast on this realm instead of hanging behind it.
        } else if self
            .marked_zombie
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            // Late resurface after a zombie verdict (the spin did end on its
            // own): lift only this watchdog's `(owner, realm_id)` verdict.
            if unmark_zombie_realm(self.owner, self.realm_id) {
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr(),
                    b"[watchdog] zombie verdict lifted: the isolate resurfaced late\n",
                );
            }
        }
        if let Some(stop) = self.sampler_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        wedged
    }

    /// Whether this watchdog has already terminated the isolate, without
    /// stopping it. Lets a pump loop poll for termination between slices
    /// while keeping the token alive for the final `stop()`.
    pub fn fired(&self) -> bool {
        self.fired.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Move the deadline to `from_now` past now (never earlier). Turns a
    /// one-shot wall-clock budget into "this long of CONTINUOUS work": the
    /// eval patience watchdog is pushed at every pump tick (#69).
    pub fn push_deadline(&self, from_now: std::time::Duration) {
        let at =
            safe_deadline(std::time::Instant::now(), from_now).saturating_duration_since(self.base);
        let nanos = u64::try_from(at.as_nanos()).unwrap_or(u64::MAX).max(1);
        self.pushed
            .fetch_max(nanos, std::sync::atomic::Ordering::SeqCst);
    }
}

impl super::JsRuntime {
    /// Per-task patience for pump-family work. Termination is a scalpel for
    /// infinite spins — but react-dom 16's `performWorkOnRoot` sets its
    /// `executionContext` bits with no `finally` to clear them, so a terminate
    /// that lands mid-render or mid-commit poisons the realm permanently:
    /// every later scheduler tick throws minified #327 ("Should not already be
    /// working") and every `setState` dies silently — the Tmall publish page
    /// (#100) lost all input write-back and button clicks to exactly this.
    /// Commerce SPA commits legitimately sustain tens of seconds in this
    /// engine (82.65s measured cold in a release build on the Tmall publish
    /// page), so two minutes left too little headroom for slower hosts. One
    /// task gets five minutes: long enough that a legitimate commit is not
    /// treated as a spin, still finite enough that one never-ending task does
    /// not pin its session forever. The pump re-arms this budget at every
    /// event-loop task boundary: a chain of legitimate tasks may run
    /// indefinitely, while one true synchronous spin is still bounded. The
    /// #66 duty-cycle freeze remains the backstop for repeated under-budget
    /// burners.
    pub const PUMP_TASK_WATCHDOG_MS: u64 = 300_000;

    /// Watchdog duration for the meta_code half of an eval (#110): 10s floor,
    /// else the caller's own await budget — the settle half of the same eval
    /// already waits that long, so a legitimate long synchronous script must
    /// not be killed earlier than the budget its caller explicitly set.
    /// Unique non-zero `Vm` realm ID used for per-realm watchdog & zombie
    /// attribution on a `SharedIsolate`.
    pub fn vm_realm_id(&self) -> u64 {
        self.runtime.active_realm_gate().1
    }

    pub(crate) fn eval_watchdog_duration(await_budget_ms: u64) -> std::time::Duration {
        std::time::Duration::from_millis(await_budget_ms)
            .clamp(std::time::Duration::from_secs(10), MAX_WATCHDOG_DURATION)
    }

    /// Watchdog duration when the caller passed an explicit `timeout_ms`:
    /// honors sub-10s ceilings down to 50ms instead of enforcing the 10s
    /// default floor.
    pub(crate) fn eval_watchdog_duration_explicit(ms: u64) -> std::time::Duration {
        std::time::Duration::from_millis(ms)
            .clamp(std::time::Duration::from_millis(50), MAX_WATCHDOG_DURATION)
    }

    /// Arm a hard wall-clock backstop on synchronous V8 work. A page stuck in a
    /// synchronous loop or a microtask storm pins the OS thread inside V8, so
    /// `tokio::time::timeout` (which can only cancel at await points) never
    /// fires. This spawns a watchdog thread that terminates the isolate once
    /// `budget` elapses, forcing V8 to throw an uncatchable error and hand
    /// control back. Always balance with [`Self::disarm_watchdog`].
    pub fn arm_watchdog(&mut self, budget: std::time::Duration) -> WatchdogToken {
        let is_shared = self.runtime.is_shared_isolate();
        let realm_gate = if is_shared {
            Some(self.runtime.active_realm_gate())
        } else {
            None
        };
        let mut token = spawn_watchdog_with_gate(
            self.runtime.isolate_handle(),
            budget,
            Some(self.stale_termination.clone()),
            Some(self.watchdog_wedge.clone()),
            realm_gate,
        );
        if is_shared {
            token.auto_revive_on_drop = true;
            token.termination_unwound = Some(self.termination_unwound.clone());
        }
        token
    }

    /// #224/#100: the pump-family arm (`settle_pending_work`, netidle,
    /// `run_event_loop_bounded`, `run_event_loop_until_idle`). A pump fire is
    /// never a latency control: if it lands in page/framework code whose state
    /// reset is not `finally`-safe (react-dom's executionContext is the known
    /// case), the realm remains permanently poisoned even after every engine
    /// bracket is healed. The caller passes ONE task's patience and then
    /// pushes the deadline at each event-loop task boundary — the wall must
    /// never measure a whole initialization window, because legitimate SPA
    /// boots are chains of long synchronous tasks. NOT applied to
    /// eval/module/script watchdogs: those are API contracts with
    /// caller-visible timeouts.
    pub fn arm_watchdog_pump(&mut self, budget: std::time::Duration) -> WatchdogToken {
        self.arm_watchdog(budget)
    }

    /// Stop a watchdog armed by [`Self::arm_watchdog`]. If it had already fired
    /// (terminated the isolate), clear V8's termination flag so the isolate is
    /// usable again, and return `true`.
    pub fn disarm_watchdog(&mut self, token: WatchdogToken) -> bool {
        let fired = token.stop();
        if self
            .watchdog_wedge
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            // Flip `SharedIsolateScope::is_wedged()` immediately so the worker
            // pool cordons this worker without waiting for `JsRuntime::drop`.
            self.runtime.mark_isolate_wedged();
            if fired {
                self.watchdog_fired_total
                    .set(self.watchdog_fired_total.get() + 1);
            }
            return fired;
        }
        let stale_shared = if self.runtime.is_shared_isolate() {
            self.stale_termination
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        } else {
            false
        };
        if fired {
            // The heal in run_event_loop owns stale-clearing at poll
            // boundaries; this swap only covers the flag the watchdog set
            // between the last poll and this disarm.
            self.stale_termination
                .store(false, std::sync::atomic::Ordering::SeqCst);
            // #227 belt for the race that swap loses: a fire landing
            // inside the final poll of a pump that then exits on its
            // elapsed timeout is never re-polled, so no poll boundary
            // observes the stale flag. Forward the unwind instead — the
            // next loop entry (≤ one pump slice away) resets any trampoline
            // bracket the fire leaked.
            self.termination_unwound
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.runtime.revive();
            self.watchdog_fired_total
                .set(self.watchdog_fired_total.get() + 1);
            tracing::warn!(
                "V8 watchdog fired: terminated a synchronous overrun ({} fires this realm)",
                self.watchdog_fired_total.get()
            );
        } else if stale_shared {
            // Shared-isolate turn safety: cancel any pending isolate-wide
            // termination before returning/yielding to `LocalSet` so sibling
            // contexts on this `SharedIsolate` never inherit it.
            self.termination_unwound
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.runtime.revive();
        }
        fired
    }

    /// #39: run at every `run_event_loop` entry. A terminate_execution
    /// unwinds the JS stack without running finally blocks, so a trampoline
    /// bracket open at the fire leaks its depth counter forever and the
    /// drain chain defers into infinity while looking alive (fxg wedge:
    /// every later timer/fetch delivery rotted). At loop entry nothing JS
    /// is executing, so an unwind notification (set by the poll-boundary
    /// heal) or a stale flag still pending from a fire-while-parked means
    /// every bracket is leaked — clear the flag and reset the depth before
    /// this loop's pumps wake the chain.
    pub(crate) fn heal_termination_at_loop_entry(&mut self) {
        let unwound = self
            .termination_unwound
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        let stale_entry = self
            .stale_termination
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        if stale_entry {
            self.runtime.revive();
        }
        if unwound || stale_entry {
            self.runtime.recover_mt_termination();
            tracing::warn!("#39: reset macrotask depth after V8 termination");
        }
    }

    /// #227/#240: check for a severed macrotask chain, dead timer wheel, or
    /// stranded fetch continuation AFTER the first `poll_event_loop` pass.
    ///
    /// Running this post-first-poll (rather than pre-poll) lets any already-
    /// ready `op_sleep`, timer wake, or fetch settlement that accrued while
    /// the realm was parked (e.g. waiting on a `SharedIsolate` sibling, `#66`
    /// 25% throttle park, or between commands) deliver first and refresh
    /// `mtLastBeat` / `wheelWakes`, avoiding false-positive `#240` stall logs
    /// and spurious recoveries while still healing genuine corpses on pass 1.
    pub(crate) fn heal_stalled_event_loop(&mut self) -> bool {
        let stalled = self.runtime.is_event_loop_stalled();
        if stalled {
            // #71: the recover always runs; the post-mortem (a multi-KB line)
            // is written at most once a minute per realm, with the hits
            // folded in between — an unattended serve wrote 32MB of these.
            let now = std::time::Instant::now();
            let due = self
                .stall_log_at
                .get()
                .is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_secs(60));
            if due {
                if let Some(s) = self.runtime.mt_dump() {
                    tracing::warn!(
                        "#240 stall post-mortem (mt/wheel/fetch ring; {} more hits folded since the last): {}",
                        self.stall_log_folded.get(),
                        s
                    );
                }
                self.stall_log_at.set(Some(now));
                self.stall_log_folded.set(0);
            } else {
                self.stall_log_folded.set(self.stall_log_folded.get() + 1);
            }
            self.runtime.recover_mt_termination();
            if due {
                tracing::warn!("#227/#240: re-armed stalled macrotask chain / timer wheel");
            }
        }
        stalled
    }

    /// Total isolate terminations so far (see `watchdog_fired_total`).
    pub fn watchdog_fired_total(&self) -> u64 {
        self.watchdog_fired_total.get()
    }

    /// Cumulative wall time spent inside `poll_event_loop` over this realm's
    /// life (#66 busy accounting — see the field doc). Monotonic; callers
    /// diff it across a window.
    pub fn v8_active_ns(&self) -> u64 {
        self.v8_active_ns.get()
    }

    /// The realm's macrotask backlog depth (#66 work-conservation witness):
    /// the trampoline's queue length, 0 when the realm predates the
    /// diagnostic.
    pub fn realm_macrotask_backlog(&mut self) -> u64 {
        self.runtime.macrotask_backlog()
    }

    /// In-flight fetch count — the loading half of the #66 witness. A page
    /// with network in flight is loading, and real browsers never throttle
    /// loading; a pure CPU burner never touches the wire.
    pub fn realm_inflight_fetches(&mut self) -> u64 {
        self.runtime.inflight_fetches()
    }

    /// Queue a console entry from the Rust side (level, message), tagged
    /// with the current page URL like op_console does. The busy freeze uses
    /// this so session_console shows why a realm stopped pumping.
    pub fn push_console_entry(&self, level: &str, msg: &str) {
        let log_url = self.state.borrow().document.url();
        self.state.borrow_mut().pending_console_calls.push((
            level.to_string(),
            msg.to_string(),
            log_url,
        ));
    }
}

impl super::JsRuntime {
    /// One entry heal for every watchdog-bound JS entry (eval, remote eval,
    /// callFunctionOn, module evaluate): restore a heap limit a near-OOM
    /// raised, forward a stale watchdog fire as an unwind (#227) so the next
    /// loop entry resets leaked brackets, and clear any pending termination
    /// so this entry is not beheaded by an earlier fire.
    pub(crate) fn heal_before_entry(&mut self) {
        self.recover_heap_limit();
        if self
            .stale_termination
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.termination_unwound
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.runtime.revive();
    }

    pub fn execute_script_guarded(&mut self, name: &str, source: &str) -> Result<(), String> {
        // Every classic script, not only sources ≥10KB. A 1KB file can
        // still park the thread in a synchronous XHR (Nintendo
        // softPickup.js). Without this wall the phase budget is already
        // gone by the time the transport times out, and the footer
        // scripts after it never run.
        let script_name = if name.is_empty() || name == "<inline>" {
            "<script>"
        } else {
            name
        };
        self.execute_script_named_with_timeout(
            script_name,
            source,
            std::time::Duration::from_millis(self.script_timeout_ms.get()),
        )
    }

    /// Execute a host-registered preload / init script with CDP bridge
    /// privilege granted for its synchronous startup turn so internal CDP
    /// hooks (`POPUP_HOOK_JS`, `media_hook.js`, `dom_debugger_hook.js`) can
    /// claim private emitters and inspector handles before page scripts run.
    pub fn execute_privileged_script_guarded(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<(), String> {
        diting_runtime::vm::with_cdp_bridge_privileged(|| self.execute_script_guarded(name, source))
    }

    pub fn execute_script_with_timeout(
        &mut self,
        source: &str,
        timeout: std::time::Duration,
    ) -> Result<(), String> {
        self.execute_script_named_with_timeout("<script>", source, timeout)
    }

    fn execute_script_named_with_timeout(
        &mut self,
        name: &str,
        source: &str,
        timeout: std::time::Duration,
    ) -> Result<(), String> {
        self.recover_heap_limit();
        if timeout.is_zero() {
            self.runtime
                .execute_script(name, source)
                .map_err(|e| format!("JS error: {}", e))?;
            return Ok(());
        }

        // The token API, not a hand-rolled thread: its cancel is the #332
        // bounded ceremony (try_lock + polled join, wedge flag on a stuck
        // holder). A private thread holding the pair across
        // terminate_execution, followed by a blocking lock() + join() here,
        // pinned the V8 thread on exactly that wedge. `stop()` rather than
        // `disarm_watchdog`: the heal below is this guard's own (and a
        // classic-script kill is not a watchdog_fired_total pump fire).
        let timeout_ms = timeout.as_millis() as u64;
        let token = self.arm_watchdog(timeout);
        let result = self.runtime.execute_script(name, source);
        let token_fired = token.stop();
        if self
            .watchdog_wedge
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.runtime.mark_isolate_wedged();
            return match result {
                Ok(_) => Ok(()),
                Err(e) => {
                    let msg = e.to_string();
                    if token_fired || msg.contains("execution terminated") {
                        tracing::warn!(
                            "Script killed after {}ms timeout (watchdog wedged)",
                            timeout_ms
                        );
                        self.on_script_timeout(timeout_ms)
                    } else {
                        Err(format!("JS error: {}", msg))
                    }
                }
            };
        }
        // The script watchdog may have armed a termination the script's own
        // catch already absorbed (sync XHR throws, then the script
        // returns Ok). Clear it before the next script, or that script's
        // sync XHR aborts immediately — and on a shared isolate, clear before
        // returning so sibling contexts never inherit it.
        let stale_fired = self
            .stale_termination
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        if token_fired || stale_fired {
            self.runtime.revive();
            self.termination_unwound
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }

        match result {
            Ok(_) => {
                if token_fired && self.strict_script_timeout.get() {
                    self.on_script_timeout(timeout_ms)
                } else {
                    Ok(())
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("execution terminated") {
                    // Clear the termination NOW. The isolate was terminated by
                    // a watchdog (usually this guard's own one, possibly a
                    // phase watchdog that fired mid-script) — and V8 keeps
                    // the termination flag pending once the script unwinds.
                    // Left set, every subsequent execution on the isolate
                    // fails instantly: the next scripts "die in 5s" they never
                    // ran, unguarded ones error out, module evals come back
                    // "Uncaught null" (weixin article pages hit all three).
                    // Chrome semantics: a killed script ends the script,
                    // never the page — the page's remaining scripts keep
                    // running. cancel_terminate_execution is the same
                    // healing disarm_watchdog applies at its phase boundary.
                    self.runtime.revive();
                    // #227: forward the unwind for the next loop entry.
                    // A dispatch window beheaded here leaks _mtDepth and
                    // every later chain defer-spins on it forever. The
                    // stale flag was already cleared above so the next
                    // script's sync XHR is not aborted by this fire.
                    self.termination_unwound
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    tracing::warn!("Script killed after {}ms timeout", timeout_ms);
                    self.runtime.execute_script("<reset>", "undefined").ok();
                    self.on_script_timeout(timeout_ms)
                } else {
                    Err(format!("JS error: {}", msg))
                }
            }
        }
    }
}

#[cfg(test)]
mod cancel_grace_tests {
    use super::*;

    /// #332: a watchdog stuck holding the pair mutex (the post-fire state —
    /// a thread wedged inside terminate_execution never parks in the cvar
    /// again, so it never releases) must turn into a bounded leak, not a
    /// blocking lock + join. Healthy threads still signal and join.
    #[test]
    fn bounded_ceremony_leaks_a_stuck_holder_and_joins_a_healthy_one() {
        // Wedge: a thread that takes the pair mutex and stays parked on a
        // foreign condvar with the guard in hand — it never checks the
        // cancel flag and never exits.
        let pair = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let release =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let pair_c = pair.clone();
        let release_c = release.clone();
        let stuck = std::thread::spawn(move || {
            // Take the pair mutex IN this thread, then park on a foreign
            // condvar with the guard in hand — the exact posture of a
            // watchdog wedged past its fire (never parks in the pair's own
            // cvar again, so it never observes the cancel flag).
            let _hold = pair_c.0.lock().unwrap();
            let (rlock, rcvar) = &*release_c;
            let mut done = rlock.lock().unwrap();
            while !*done {
                done = rcvar.wait(done).unwrap();
            }
        });
        // Let the wedge take effect before the ceremony starts.
        std::thread::sleep(std::time::Duration::from_millis(100));

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        let t0 = std::time::Instant::now();
        let (signalled, joined) = bounded_cancel_and_join(&pair, Some(stuck), deadline);
        let took = t0.elapsed();
        assert!(
            !signalled && !joined,
            "a mutex-holding never-exiting thread must be declared wedged"
        );
        assert!(
            took < std::time::Duration::from_secs(2),
            "the ceremony must bound, took {took:?}"
        );

        // Healthy shape: a thread that parks in its OWN pair's cvar (the
        // normal watchdog posture) wakes on the notify and exits; both
        // slots true and fast. Fresh pair — the wedged one is still held.
        let healthy_pair =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let healthy = std::thread::spawn({
            let pair = healthy_pair.clone();
            move || {
                let (lock, cvar) = &*pair;
                let mut cancelled = lock.lock().unwrap();
                while !*cancelled {
                    cancelled = cvar.wait(cancelled).unwrap();
                }
            }
        });
        let (signalled, joined) = bounded_cancel_and_join(
            &healthy_pair,
            Some(healthy),
            std::time::Instant::now() + std::time::Duration::from_millis(300),
        );
        assert!(
            signalled && joined,
            "a parked, well-behaved watchdog must signal and join"
        );

        // Release the wedge so the leaked thread can die with the test.
        *release.0.lock().unwrap() = true;
        release.1.notify_one();
    }

    /// Healthy cancel is the hot path — every eval and bounded pump arms and
    /// disarms a watchdog. The ceremony must notice a promptly exiting
    /// watchdog in its sub-millisecond shape, not quantize each command to
    /// the wedge path's scheduler tick. Ten cancels at the retired 5ms
    /// quantum cost ~50ms even when every thread behaved.
    #[test]
    fn healthy_cancel_does_not_pay_a_scheduler_tick_per_watchdog() {
        let began = std::time::Instant::now();
        for _ in 0..10 {
            let pair =
                std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
            let healthy = std::thread::spawn({
                let pair = pair.clone();
                move || {
                    let (lock, cvar) = &*pair;
                    let mut cancelled = lock.lock().unwrap();
                    while !*cancelled {
                        cancelled = cvar.wait(cancelled).unwrap();
                    }
                }
            });
            let (signalled, joined) = bounded_cancel_and_join(
                &pair,
                Some(healthy),
                std::time::Instant::now() + std::time::Duration::from_millis(300),
            );
            assert!(signalled && joined);
        }
        assert!(
            began.elapsed() < std::time::Duration::from_millis(40),
            "ten healthy watchdog cancels took {:?}",
            began.elapsed()
        );
    }

    #[test]
    fn round33_watchdog_deadline_and_eval_duration_clamp_u64_max() {
        let now = std::time::Instant::now();
        let d = safe_deadline(now, std::time::Duration::MAX);
        assert!(d >= now);
        assert!(d.duration_since(now) <= MAX_WATCHDOG_DURATION);
        assert_eq!(
            super::super::JsRuntime::eval_watchdog_duration(u64::MAX),
            MAX_WATCHDOG_DURATION
        );
    }

    #[test]
    fn shared_scheduler_arms_cancels_and_pushes_deadlines_without_churn() {
        let mut rt = super::super::JsRuntime::new();
        let began = std::time::Instant::now();
        for _ in 0..200 {
            let wd = rt.arm_watchdog(std::time::Duration::from_secs(30));
            assert!(!rt.disarm_watchdog(wd));
        }
        assert!(
            began.elapsed() < std::time::Duration::from_millis(200),
            "200 shared-scheduler arm/disarm cycles took {:?}",
            began.elapsed()
        );
        // Pushing a short watchdog past its initial 40ms budget prevents firing.
        let wd = rt.arm_watchdog(std::time::Duration::from_millis(40));
        wd.push_deadline(std::time::Duration::from_millis(400));
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert!(
            !rt.disarm_watchdog(wd),
            "pushed watchdog must not fire before extended deadline"
        );
    }

    #[test]
    fn zombie_verdict_is_realm_attributed_and_refcounted() {
        let tid = std::thread::spawn(|| {}).thread().id();
        assert!(!is_zombie_thread(tid));
        assert!(!is_zombie_realm(tid, 101));

        mark_zombie_realm(tid, 101);
        mark_zombie_realm(tid, 101);
        mark_zombie_realm(tid, 202);

        assert!(is_zombie_thread(tid));
        assert!(is_zombie_realm(tid, 101));
        assert!(is_zombie_realm(tid, 202));
        assert!(
            !is_zombie_realm(tid, 303),
            "innocent sibling realm 303 must not be marked as culprit"
        );

        // First unmark decrements 101 from 2 -> 1 without clearing it.
        assert!(!unmark_zombie_realm(tid, 101));
        assert!(is_zombie_realm(tid, 101));

        // Second unmark clears 101 while 202 keeps the thread marked.
        assert!(unmark_zombie_realm(tid, 101));
        assert!(!is_zombie_realm(tid, 101));
        assert!(is_zombie_thread(tid));

        // Clearing 202 lifts the thread verdict completely.
        assert!(unmark_zombie_realm(tid, 202));
        assert!(!is_zombie_thread(tid));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn explicit_eval_watchdog_terminates_sync_spin_fast_with_ms_message() {
        assert_eq!(
            super::super::JsRuntime::eval_watchdog_duration_explicit(10),
            std::time::Duration::from_millis(50)
        );
        assert_eq!(
            super::super::JsRuntime::eval_watchdog_duration_explicit(200),
            std::time::Duration::from_millis(200)
        );

        let mut rt = super::super::JsRuntime::new();
        for budget_ms in [50u64, 200u64] {
            let t0 = std::time::Instant::now();
            let err = rt
                .evaluate_remote_outcome_strict(
                    "while (true) {}",
                    true,
                    true,
                    budget_ms,
                    None,
                    super::super::EvalInput::Forgiving,
                )
                .await
                .expect_err("sync infinite loop must time out under strict eval watchdog");
            let elapsed = t0.elapsed();
            assert!(
                elapsed < std::time::Duration::from_millis(1000),
                "strict {budget_ms}ms eval took {elapsed:?} (must be < 1000ms)"
            );
            assert!(
                err.contains(&format!("{budget_ms}ms")),
                "sub-second timeout error must format ms, got: {err}"
            );
        }
        // Runtime remains usable after recovery.
        let ok = rt
            .evaluate_remote_outcome_strict(
                "40 + 2",
                true,
                true,
                200,
                None,
                super::super::EvalInput::Forgiving,
            )
            .await
            .expect("runtime must recover after strict watchdog fire");
        assert_eq!(ok.info.value, Some(serde_json::json!(42)));
    }

    #[test]
    fn strict_script_timeout_returns_js_timeout_and_latches_flag() {
        let mut rt = super::super::JsRuntime::new();
        rt.set_script_timeout_ms(80);
        rt.set_strict_script_timeout(true);
        let t0 = std::time::Instant::now();
        let err = rt
            .execute_script_guarded("<spin>", "while (true) {}")
            .expect_err("strict script timeout must return Err, not Ok(())");
        assert!(t0.elapsed() < std::time::Duration::from_millis(1000));
        assert!(err.contains("JS_TIMEOUT"), "got: {err}");
        assert!(err.contains("80ms"), "got: {err}");
        assert!(rt.take_script_timed_out());
        assert!(!rt.take_script_timed_out());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn offline_client_blocks_websocket_and_sse_and_records_violations() {
        let rt = super::super::JsRuntime::with_base_url("https://app.test/");
        let hc = std::sync::Arc::new(diting_net::HttpClient::new());
        hc.set_offline(true);
        rt.set_http_client(hc.clone());
        let ws_res = crate::ws::op_ws_open_body(
            rt.state.clone(),
            "wss://example.com/ws".to_string(),
            "[]".to_string(),
            true,
        )
        .await;
        assert!(
            ws_res.contains("ERR_INTERNET_DISCONNECTED"),
            "offline WS must be blocked: {ws_res}"
        );
        let sse_res = crate::sse::op_sse_open_body(
            rt.state.clone(),
            "https://example.com/events".to_string(),
            String::new(),
            false,
        )
        .await;
        assert!(
            sse_res.contains("ERR_INTERNET_DISCONNECTED"),
            "offline SSE must be blocked: {sse_res}"
        );
        let violations = hc.take_sandbox_violations();
        assert_eq!(violations.len(), 2, "expected 2 violations: {violations:?}");
    }

    #[test]
    fn tc_reset_safe_preserves_termination_and_resets_normal_exceptions() {
        let mut rt = super::super::JsRuntime::new();
        // 1. Ordinary JS exception is reset cleanly by `tc_reset_safe!`.
        let normal_ok = rt.runtime.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            {
                v8::tc_scope!(let inner, outer);
                let src = v8::String::new(inner, "throw new Error('boom')").unwrap();
                let script = v8::Script::compile(inner, src, None).unwrap();
                let _ = script.run(inner);
                assert!(inner.has_caught());
                assert!(!inner.has_terminated());
                diting_runtime::tc_reset_safe!(inner);
                assert!(!inner.has_caught(), "ordinary exception must be reset");
            }
            !outer.has_caught()
        });
        assert!(
            normal_ok,
            "resetting ordinary exception must not leak to outer TryCatch"
        );

        // 2. Watchdog `TerminateExecution()` is NEVER swallowed by `tc_reset_safe!`
        //    and `tc_reset_or_terminate!(inner, break)` exits a Rust loop immediately.
        let handle = rt.isolate_handle.clone();
        let (outer_terminated, loop_iters) = rt.runtime.with_scope(|scope| {
            v8::tc_scope!(let outer, scope);
            let mut iters = 0usize;
            {
                v8::tc_scope!(let inner, outer);
                let src = v8::String::new(inner, "1 + 1").unwrap();
                let script = v8::Script::compile(inner, src, None).unwrap();
                handle.terminate_execution();
                for _ in 0..10_000 {
                    iters += 1;
                    let _ = script.run(inner);
                    diting_runtime::tc_reset_or_terminate!(inner, break);
                }
            }
            let term = outer.has_terminated() || outer.is_execution_terminating();
            (term, iters)
        });
        handle.cancel_terminate_execution();
        assert!(
            outer_terminated,
            "tc_reset_safe!/tc_reset_or_terminate! must rethrow TerminateExecution to outer scope"
        );
        assert_eq!(
            loop_iters, 1,
            "terminating Rust loop must break on the very first iteration"
        );
    }
}
