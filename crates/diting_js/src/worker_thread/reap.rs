//! Worker thread reaping, closing-worker join before cap, and bounded teardown
//! helpers for `JsWorkerSupervisor`.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use diting_webidl::worker_bridge::{RealmWaker, ThreadedWorkerControl, WorkerOutboundEvent};

use super::{JsWorkerSupervisor, ManagedWorkerEntry};

impl JsWorkerSupervisor {
    pub(super) fn reap_finished_locked(
        g: &mut HashMap<String, ManagedWorkerEntry>,
        keep_active: bool,
    ) {
        let dead: Vec<String> = g
            .iter()
            .filter(|(_, e)| {
                e.join.as_ref().is_some_and(|j| j.is_finished())
                    && (!keep_active || !e.ctrl.is_active())
            })
            .map(|(k, _)| k.clone())
            .collect();
        for wid in dead {
            if let Some(mut entry) = g.remove(&wid)
                && let Some(j) = entry.join.take()
            {
                let _ = j.join();
            }
        }
    }

    /// Extract handles for workers already marked `closing` or `terminated`,
    /// drop `self.workers`, and join them up to `budget` so they finish
    /// `SerializedDropRuntime::drop` and release `GLOBAL_LIVE_WORKERS`.
    pub(super) fn join_closing_workers(&self, budget: Duration) -> bool {
        let mut pending: Vec<(String, ManagedWorkerEntry)> = {
            let Ok(mut g) = self.workers.lock() else {
                return false;
            };
            let wids: Vec<String> = g
                .iter()
                .filter(|(_, e)| {
                    e.join.is_some()
                        && (e.ctrl.closing.load(Ordering::SeqCst)
                            || e.ctrl.terminated.load(Ordering::SeqCst))
                })
                .map(|(k, _)| k.clone())
                .collect();
            wids.into_iter()
                .filter_map(|k| g.remove_entry(&k))
                .collect()
        };
        if pending.is_empty() {
            return false;
        }
        let deadline = Instant::now() + budget;
        let mut joined_any = false;
        while !pending.is_empty() {
            let mut still = Vec::new();
            for (wid, mut entry) in pending {
                if entry.join.as_ref().is_some_and(|j| j.is_finished()) {
                    if let Some(j) = entry.join.take() {
                        let _ = j.join();
                    }
                    joined_any = true;
                } else {
                    still.push((wid, entry));
                }
            }
            if still.is_empty() || Instant::now() >= deadline {
                if !still.is_empty()
                    && let Ok(mut g) = self.workers.lock()
                {
                    let down = self.shutting_down.load(Ordering::SeqCst);
                    for (wid, entry) in still {
                        if down {
                            entry.ctrl.terminate_now();
                        } else {
                            g.insert(wid, entry);
                        }
                    }
                }
                break;
            }
            pending = still;
            std::thread::sleep(Duration::from_millis(1));
        }
        joined_any
    }

    /// Bounded `#332` teardown: preemptively interrupt all live Dedicated Worker
    /// Isolates, join finished OS threads up to a shared `budget` (`150 ms`),
    /// and detach any straggler without blocking page teardown.
    pub fn shutdown_all_bounded(&self, budget: Duration) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let entries: Vec<(String, ManagedWorkerEntry)> = match self.workers.lock() {
            Ok(mut g) => g.drain().collect(),
            Err(_) => return,
        };
        if entries.is_empty() {
            return;
        }
        for (_, entry) in &entries {
            entry.ctrl.terminate_now();
        }
        let deadline = Instant::now() + budget;
        let mut pending_joins: Vec<(String, std::thread::JoinHandle<()>)> = entries
            .into_iter()
            .filter_map(|(wid, mut e)| e.join.take().map(|j| (wid, j)))
            .collect();

        while !pending_joins.is_empty() {
            let mut still_running = Vec::new();
            for (wid, handle) in pending_joins {
                if handle.is_finished() {
                    let _ = handle.join();
                } else {
                    still_running.push((wid, handle));
                }
            }
            if still_running.is_empty() || Instant::now() >= deadline {
                for (wid, _detached) in still_running {
                    tracing::warn!(
                        "#332: detaching dedicated worker thread {wid} after {:?} teardown budget",
                        budget
                    );
                }
                break;
            }
            pending_joins = still_running;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Finalize a worker thread exit after its `Vm` (`OpState` / `WorkerSelfBridge`)
/// has been dropped: drop the final `evt_tx` sender BEFORE clearing `worker_busy`
/// and waking the parent so the parent immediately observes `Disconnected` once
/// all queued outbound messages are drained.
pub(super) fn finish_worker_exit(
    ctrl: &ThreadedWorkerControl,
    evt_tx: mpsc::SyncSender<WorkerOutboundEvent>,
    sup: &JsWorkerSupervisor,
    waker: Option<&RealmWaker>,
) {
    ctrl.closing.store(true, Ordering::SeqCst);
    drop(evt_tx);
    ctrl.worker_busy.store(false, Ordering::SeqCst);
    ctrl.pending_cmds.store(0, Ordering::SeqCst);
    if let Some(w) = waker {
        w();
    }
    sup.parent_notify.notify_one();
}
