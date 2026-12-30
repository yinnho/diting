//! Session teardown and close-wait helpers split from `manager.rs`
//! (ARCHITECTURE.md §6 P2).

use std::sync::atomic::Ordering;
use tokio::sync::oneshot;

use super::super::commands::SessionCommand;
use super::{SESSIONS, SessionManager, pause_eval, pool};

/// The two halves of a close-and-wait. Removal and the Close command belong
/// under the manager lock; the thread ack does not. A navigation or a
/// watchdog-bounded eval can legitimately keep that ack away for seconds,
/// and holding SESSIONS across it turned one closing page into a process-wide
/// creation/command freeze.
pub(super) enum CloseWait {
    Done(bool),
    Pending {
        session_id: String,
        rx: oneshot::Receiver<()>,
    },
}

impl CloseWait {
    pub(super) async fn finish(self) -> bool {
        match self {
            CloseWait::Done(done) => done,
            CloseWait::Pending { session_id, mut rx } => {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
                let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // Consume the immediate first tick; `begin_close_inner` just
                // pulsed `terminate_execution`.
                tick.tick().await;
                let closed = loop {
                    tokio::select! {
                        biased;
                        res = &mut rx => break matches!(res, Ok(()) | Err(_)),
                        _ = tokio::time::sleep_until(deadline) => break false,
                        _ = tick.tick() => {
                            pause_eval::terminate_execution_for_close(&session_id);
                        }
                    }
                };
                if !closed {
                    pause_eval::clear_pause_handle(&session_id);
                    pause_eval::clear_isolate_handle(&session_id);
                    pause_eval::clear_session_worker_handles(&session_id);
                }
                closed
            }
        }
    }
}

/// Close a session through the global manager without holding that manager
/// across the thread-ack wait. The session is removed and its Close is queued
/// in one short locked section; the bounded wait then runs lock-free, so a
/// stuck navigation contains itself instead of freezing every other target.
///
/// Once the closing actor acknowledges (after dropping its Page/Isolate and
/// purging its thread-local caches), if no live sessions remain we also flush
/// idle process-global engine caches and release freed segments to the OS.
pub(crate) async fn close_session_and_wait(session_id: &str) -> bool {
    let (wait, delete_snapshot, snapshots) = {
        let mut mgr = SESSIONS.lock().await;
        let snapshots = mgr.snapshots.clone();
        let (wait, delete_snapshot) = mgr.begin_close_inner(session_id, false);
        (wait, delete_snapshot, snapshots)
    };
    if delete_snapshot {
        let sid = session_id.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            snapshots.delete(&sid);
        })
        .await;
    }
    let closed = wait.finish().await;
    if closed {
        let no_active_sessions = {
            let mgr = SESSIONS.lock().await;
            mgr.sessions.is_empty()
        };
        if no_active_sessions {
            diting::flush_idle_global_caches();
            crate::server::clear_idle_caches();
            let _ = tokio::task::spawn_blocking(crate::store::shrink_memory).await;
            crate::release_mem::release_to_os();
        }
    }
    closed
}

impl SessionManager {
    pub(super) fn close_inner_with_wait_inner(
        &mut self,
        session_id: &str,
        drop_snapshot: bool,
        delete_snapshot_inline: bool,
    ) -> Option<oneshot::Receiver<()>> {
        if drop_snapshot {
            pool::clear_session_quarantine(session_id);
        }
        self.dormant.remove(session_id);
        let wait = if let Some(session) = self.sessions.remove(session_id) {
            // Raise close flag and wake any sleeping/throttled actor BEFORE
            // terminating V8 so the actor cannot enter a fresh turn or sleep.
            session.close_requested.store(true, Ordering::SeqCst);
            if drop_snapshot {
                session.drop_snapshot_on_close.store(true, Ordering::SeqCst);
            }
            session.close_notify.notify_waiters();
            pause_eval::terminate_execution_for_close(session_id);
            let (tx, rx) = oneshot::channel();
            match session.cmd_tx.try_send(SessionCommand::Close { reply: tx }) {
                Ok(()) => Some(rx),
                Err(tokio::sync::mpsc::error::TrySendError::Full(cmd)) => {
                    let cmd_tx = session.cmd_tx.clone();
                    tokio::spawn(async move {
                        let _ = cmd_tx.send(cmd).await;
                    });
                    Some(rx)
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    pause_eval::clear_pause_handle(session_id);
                    pause_eval::clear_isolate_handle(session_id);
                    pause_eval::clear_session_worker_handles(session_id);
                    None
                }
            }
        } else {
            pause_eval::terminate_execution_for_close(session_id);
            pause_eval::clear_pause_handle(session_id);
            pause_eval::clear_isolate_handle(session_id);
            pause_eval::clear_session_worker_handles(session_id);
            None
        };
        if drop_snapshot && delete_snapshot_inline {
            self.snapshots.delete(session_id);
        }
        wait
    }

    pub(super) fn close_inner_with_wait(
        &mut self,
        session_id: &str,
        drop_snapshot: bool,
    ) -> Option<oneshot::Receiver<()>> {
        self.close_inner_with_wait_inner(session_id, drop_snapshot, true)
    }

    pub(in crate::session) fn close_inner(&mut self, session_id: &str, drop_snapshot: bool) {
        let _ = self.close_inner_with_wait(session_id, drop_snapshot);
    }

    /// The locked half of close-and-wait: remove the session and queue its
    /// Close. The returned wait is deliberately separable so global callers
    /// can drop the manager lock before awaiting the thread ack and (when
    /// `delete_snapshot_inline == false`) deleting the SQLite snapshot off the
    /// Tokio worker thread.
    pub(super) fn begin_close_inner(
        &mut self,
        session_id: &str,
        delete_snapshot_inline: bool,
    ) -> (CloseWait, bool) {
        pool::clear_session_quarantine(session_id);
        if let Some(session) = self.sessions.remove(session_id) {
            // Signal close & wake parked sleeps/pumps BEFORE terminating V8 so
            // a busy-throttled realm cannot slip into a new multi-second turn
            // or uninterruptible sleep; leave isolate handles registered so
            // `CloseWait::finish` can keep pulsing `terminate_execution` until
            // `SessionActor::drop` cleans them up.
            session.close_requested.store(true, Ordering::SeqCst);
            session.drop_snapshot_on_close.store(true, Ordering::SeqCst);
            session.close_notify.notify_waiters();
            pause_eval::terminate_execution_for_close(session_id);
            if delete_snapshot_inline {
                self.snapshots.delete(session_id);
            }
            let (tx, rx) = oneshot::channel();
            match session.cmd_tx.try_send(SessionCommand::Close { reply: tx }) {
                Ok(()) => (
                    CloseWait::Pending {
                        session_id: session_id.to_string(),
                        rx,
                    },
                    !delete_snapshot_inline,
                ),
                Err(tokio::sync::mpsc::error::TrySendError::Full(cmd)) => {
                    let cmd_tx = session.cmd_tx.clone();
                    tokio::spawn(async move {
                        let _ = cmd_tx.send(cmd).await;
                    });
                    (
                        CloseWait::Pending {
                            session_id: session_id.to_string(),
                            rx,
                        },
                        !delete_snapshot_inline,
                    )
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    pause_eval::clear_pause_handle(session_id);
                    pause_eval::clear_isolate_handle(session_id);
                    pause_eval::clear_session_worker_handles(session_id);
                    (CloseWait::Done(true), !delete_snapshot_inline)
                }
            }
        } else if self.dormant.remove(session_id).is_some() {
            pause_eval::clear_pause_handle(session_id);
            pause_eval::clear_isolate_handle(session_id);
            pause_eval::clear_session_worker_handles(session_id);
            // A shell has no thread to wait on; close means done — the
            // snapshot goes with it, same as a live close.
            if delete_snapshot_inline {
                self.snapshots.delete(session_id);
            }
            (CloseWait::Done(true), !delete_snapshot_inline)
        } else {
            pause_eval::clear_pause_handle(session_id);
            pause_eval::clear_isolate_handle(session_id);
            pause_eval::clear_session_worker_handles(session_id);
            (CloseWait::Done(false), false)
        }
    }

    #[cfg(test)]
    pub(super) fn begin_close(&mut self, session_id: &str) -> CloseWait {
        self.begin_close_inner(session_id, true).0
    }

    /// Close and wait (bounded) for the session thread to acknowledge. Returns
    /// true if the thread exited (or was already dead); false means it did not
    /// ack within the budget - the command stays queued and the thread will
    /// exit when its current (watchdog-bounded) command finishes. Production
    /// callers use the lock-free global helper above; this direct form is the
    /// local-manager test face.
    #[cfg(test)]
    pub async fn close_and_wait(&mut self, session_id: &str) -> bool {
        self.begin_close(session_id).finish().await
    }
}
