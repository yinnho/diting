//! Process-wide (`BrowserContext`-scoped) threaded `SharedWorker` registry and
//! cross-session popup `WirePayload` mailbox (`SharedOriginContext`).
//!
//! Keeps `SharedWorker` instances alive across same-origin tabs/popups/iframes
//! inside a `BrowserContext`, honours HTML §10.2.6 `extendedLifetime` grace
//! windows, and cascades deterministic termination + lock/child teardown when
//! the last active owner disconnects (or `self.close()` is invoked).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::worker_bridge::{RealmWaker, ThreadedWorkerControl, WorkerInboundCmd};
use crate::worker_wire::WirePayload;

/// Grace period for `extendedLifetime: true` SharedWorkers after all active
/// client documents disconnect.
pub const EXTENDED_LIFETIME_GRACE: Duration = Duration::from_secs(10);

const MAX_SHARED_WORKERS_PER_CONTEXT: usize = 64;
const MAX_POPUP_MAILBOX_ENTRIES: usize = 512;

struct SharedLifecycleInner {
    /// Active owners (`owner_id -> (realm_id, refcount)`).
    owners: HashMap<String, (String, usize)>,
    /// Client wakers waiting for bootstrap errors during initial script load.
    error_wakers: Vec<RealmWaker>,
    /// Set once `owners` drops to 0 on an `extended_lifetime` SharedWorker;
    /// cleared immediately if a new client reconnects.
    grace_deadline: Option<Instant>,
}

/// Shared lifetime & bootstrap-error coordinator between a threaded
/// `SharedWorker` and all its connected clients across realms.
pub struct SharedWorkerLifecycle {
    pub extended_lifetime: bool,
    pub bootstrap_failed: AtomicBool,
    pub bootstrap_settled: AtomicBool,
    inner: Mutex<SharedLifecycleInner>,
}

impl SharedWorkerLifecycle {
    pub fn new(extended_lifetime: bool) -> Self {
        Self {
            extended_lifetime,
            bootstrap_failed: AtomicBool::new(false),
            bootstrap_settled: AtomicBool::new(false),
            inner: Mutex::new(SharedLifecycleInner {
                owners: HashMap::new(),
                error_wakers: Vec::new(),
                grace_deadline: None,
            }),
        }
    }

    pub fn add_owner(&self, owner_id: &str, realm_id: &str, waker: Option<RealmWaker>) {
        if let Ok(mut g) = self.inner.lock() {
            g.grace_deadline = None;
            g.owners
                .entry(owner_id.to_string())
                .and_modify(|(_, count)| *count = count.saturating_add(1))
                .or_insert_with(|| (realm_id.to_string(), 1));
            if !self.bootstrap_settled.load(Ordering::SeqCst) {
                if let Some(w) = waker {
                    g.error_wakers.push(w);
                }
            }
        }
    }

    /// Remove all references held by `owner_id`. Returns `true` if `owners` is
    /// now completely empty.
    pub fn remove_owner(&self, owner_id: &str) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        if g.owners.remove(owner_id).is_some() && g.owners.is_empty() {
            if self.extended_lifetime && g.grace_deadline.is_none() {
                g.grace_deadline = Some(Instant::now() + EXTENDED_LIFETIME_GRACE);
            }
            return true;
        }
        false
    }

    /// Remove all owners belonging to `realm_id`. Returns `true` if `owners` is
    /// now completely empty.
    pub fn remove_realm(&self, realm_id: &str) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        let before = g.owners.len();
        g.owners.retain(|_, (rid, _)| rid != realm_id);
        if g.owners.len() < before && g.owners.is_empty() {
            if self.extended_lifetime && g.grace_deadline.is_none() {
                g.grace_deadline = Some(Instant::now() + EXTENDED_LIFETIME_GRACE);
            }
            return true;
        }
        false
    }

    pub fn mark_bootstrap_ok(&self) {
        self.bootstrap_settled.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.inner.lock() {
            g.error_wakers.clear();
        }
    }

    pub fn mark_bootstrap_failed(&self) {
        self.bootstrap_failed.store(true, Ordering::SeqCst);
        self.bootstrap_settled.store(true, Ordering::SeqCst);
        let wakers: Vec<RealmWaker> = match self.inner.lock() {
            Ok(mut g) => std::mem::take(&mut g.error_wakers),
            Err(_) => Vec::new(),
        };
        for w in wakers {
            w();
        }
    }

    /// Check whether this SharedWorker should exit now (`Ok(true)`), keep
    /// running indefinitely (`Ok(false)`), or wake up at `Err(deadline)` to
    /// re-check its `extendedLifetime` grace deadline.
    pub fn check_exit_or_deadline(&self, now: Instant) -> Result<bool, Instant> {
        let Ok(mut g) = self.inner.lock() else {
            return Ok(true);
        };
        if !g.owners.is_empty() {
            return Ok(false);
        }
        if !self.extended_lifetime {
            return Ok(true);
        }
        let deadline = *g
            .grace_deadline
            .get_or_insert_with(|| now + EXTENDED_LIFETIME_GRACE);
        if now >= deadline {
            Ok(true)
        } else {
            Err(deadline)
        }
    }
}

#[derive(Clone)]
pub struct SharedWorkerEntry {
    pub key: String,
    pub wid: String,
    pub worker_type: String,
    pub credentials: String,
    pub extended_lifetime: bool,
    pub ctrl: Arc<ThreadedWorkerControl>,
    pub lifecycle: Arc<SharedWorkerLifecycle>,
}

#[derive(Default)]
struct SharedWorkerRegistryInner {
    entries: HashMap<String, SharedWorkerEntry>,
}

/// `BrowserContext`-scoped registry of live threaded `SharedWorker`s keyed by
/// `(partition_key, resolved_url, name)`.
#[derive(Clone, Default)]
pub struct SharedWorkerRegistry {
    inner: Arc<Mutex<SharedWorkerRegistryInner>>,
}

pub enum SharedWorkerInsertOutcome {
    Inserted,
    Existing(SharedWorkerEntry),
    CapacityFull,
}

impl SharedWorkerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lookup_live(&self, key: &str) -> Option<SharedWorkerEntry> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = g.entries.get(key)?;
        if entry.ctrl.terminated.load(Ordering::SeqCst)
            || entry.ctrl.closing.load(Ordering::SeqCst)
            || entry.lifecycle.bootstrap_failed.load(Ordering::SeqCst)
        {
            g.entries.remove(key);
            return None;
        }
        Some(entry.clone())
    }

    /// Atomically insert `entry` if no live `SharedWorker` is already registered
    /// for `entry.key`. When two tabs race to create the same `SharedWorker`,
    /// returns `Existing(winner)` so the loser can terminate its duplicate thread
    /// and connect its port to `winner` without leaking OS threads or splitting state.
    pub fn insert_or_get_existing(&self, entry: SharedWorkerEntry) -> SharedWorkerInsertOutcome {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.entries.retain(|_, e| {
            !e.ctrl.terminated.load(Ordering::SeqCst)
                && !e.ctrl.closing.load(Ordering::SeqCst)
                && !e.lifecycle.bootstrap_failed.load(Ordering::SeqCst)
        });
        if let Some(existing) = g.entries.get(&entry.key) {
            return SharedWorkerInsertOutcome::Existing(existing.clone());
        }
        if g.entries.len() >= MAX_SHARED_WORKERS_PER_CONTEXT {
            return SharedWorkerInsertOutcome::CapacityFull;
        }
        g.entries.insert(entry.key.clone(), entry);
        SharedWorkerInsertOutcome::Inserted
    }

    pub fn insert(&self, entry: SharedWorkerEntry) -> bool {
        matches!(
            self.insert_or_get_existing(entry),
            SharedWorkerInsertOutcome::Inserted
        )
    }

    pub fn remove_if_wid(&self, key: &str, wid: &str) {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.entries.get(key).is_some_and(|e| e.wid == wid) {
            g.entries.remove(key);
        }
    }

    pub fn disconnect_owner(&self, owner_id: &str) {
        let mut to_terminate = Vec::new();
        let mut to_notify = Vec::new();
        {
            let mut g = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut drop_keys = Vec::new();
            for (k, e) in &g.entries {
                if e.lifecycle.remove_owner(owner_id) {
                    if e.extended_lifetime {
                        to_notify.push(e.ctrl.clone());
                    } else {
                        drop_keys.push(k.clone());
                        to_terminate.push(e.ctrl.clone());
                    }
                }
            }
            for k in drop_keys {
                g.entries.remove(&k);
            }
        }
        for ctrl in to_terminate {
            ctrl.terminate_now();
        }
        for ctrl in to_notify {
            let _ = ctrl.send_cmd(WorkerInboundCmd::ClientDisconnected);
        }
    }

    pub fn disconnect_realm(&self, realm_id: &str) {
        let mut to_terminate = Vec::new();
        let mut to_notify = Vec::new();
        {
            let mut g = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut drop_keys = Vec::new();
            for (k, e) in &g.entries {
                if e.lifecycle.remove_realm(realm_id) {
                    if e.extended_lifetime {
                        to_notify.push(e.ctrl.clone());
                    } else {
                        drop_keys.push(k.clone());
                        to_terminate.push(e.ctrl.clone());
                    }
                }
            }
            for k in drop_keys {
                g.entries.remove(&k);
            }
        }
        for ctrl in to_terminate {
            ctrl.terminate_now();
        }
        for ctrl in to_notify {
            let _ = ctrl.send_cmd(WorkerInboundCmd::ClientDisconnected);
        }
    }

    pub fn terminate_all(&self) {
        let ctrls: Vec<Arc<ThreadedWorkerControl>> = {
            let mut g = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.entries.drain().map(|(_, e)| e.ctrl).collect()
        };
        for ctrl in ctrls {
            ctrl.terminate_now();
        }
    }
}

/// Client-side watch entry registered in `RealmBridgeState` so bootstrap errors
/// on a connecting `SharedWorker` fire a trusted `error` event on every client
/// `SharedWorker` JS object.
pub struct SharedWorkerClientWatch {
    pub handle_id: u64,
    pub lifecycle: Arc<SharedWorkerLifecycle>,
    pub delivered: AtomicBool,
}

static NEXT_SW_CLIENT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_sw_client_handle_id() -> u64 {
    NEXT_SW_CLIENT_HANDLE_ID.fetch_add(1, Ordering::Relaxed)
}

// ============================================================================
// Cross-Session Popup Wire Mailbox (Wave 3D)
// ============================================================================

static NEXT_POPUP_WIRE_TOKEN: AtomicU64 = AtomicU64::new(1);

struct PopupMailboxInner {
    items: HashMap<u64, (WirePayload, Instant)>,
    order: HashSet<u64>,
}

/// Process-local (`BrowserContext`-scoped) mailbox carrying structured-clone
/// [`WirePayload`]s (with transferred `MessagePort`s, `CryptoKey`s, `ImageBitmap`s,
/// etc.) across CDP popup/opener `JsRuntime` sessions.
#[derive(Clone)]
pub struct SharedPopupMailbox {
    inner: Arc<Mutex<PopupMailboxInner>>,
}

impl Default for SharedPopupMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedPopupMailbox {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(PopupMailboxInner {
                items: HashMap::new(),
                order: HashSet::new(),
            })),
        }
    }

    pub fn put(&self, payload: WirePayload) -> Option<u64> {
        let mut g = self.inner.lock().ok()?;
        let now = Instant::now();
        if g.items.len() >= MAX_POPUP_MAILBOX_ENTRIES {
            let ttl = Duration::from_secs(60);
            let stale: Vec<u64> = g
                .items
                .iter()
                .filter(|(_, (_, ts))| now.duration_since(*ts) > ttl)
                .map(|(&k, _)| k)
                .collect();
            for k in stale {
                g.items.remove(&k);
                g.order.remove(&k);
            }
            if g.items.len() >= MAX_POPUP_MAILBOX_ENTRIES {
                return None;
            }
        }
        let tok = NEXT_POPUP_WIRE_TOKEN.fetch_add(1, Ordering::Relaxed);
        g.items.insert(tok, (payload, now));
        g.order.insert(tok);
        Some(tok)
    }

    pub fn take(&self, token: u64) -> Option<WirePayload> {
        let mut g = self.inner.lock().ok()?;
        g.order.remove(&token);
        g.items.remove(&token).map(|(p, _)| p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    fn make_entry(key: &str, wid: &str) -> (SharedWorkerEntry, Arc<AtomicBool>) {
        let (cmd_tx, _cmd_rx) = std::sync::mpsc::sync_channel(4);
        let (_evt_tx, evt_rx) = std::sync::mpsc::channel();
        let killed = Arc::new(AtomicBool::new(false));
        let killed_c = killed.clone();
        let ctrl = Arc::new(ThreadedWorkerControl {
            wid: wid.to_string(),
            terminated: Arc::new(AtomicBool::new(false)),
            closing: Arc::new(AtomicBool::new(false)),
            worker_busy: Arc::new(AtomicBool::new(false)),
            pending_cmds: Arc::new(AtomicUsize::new(0)),
            pending_out_events: Arc::new(AtomicUsize::new(0)),
            inbound_bytes: Arc::new(AtomicUsize::new(0)),
            outbound_bytes: Arc::new(AtomicUsize::new(0)),
            cmd_tx,
            evt_rx: Mutex::new(evt_rx),
            parent_staging: Mutex::new(VecDeque::new()),
            worker_waker: Arc::new(|| {}),
            terminate_fn: Arc::new(move || {
                killed_c.store(true, Ordering::SeqCst);
            }),
        });
        let entry = SharedWorkerEntry {
            key: key.to_string(),
            wid: wid.to_string(),
            worker_type: "classic".to_string(),
            credentials: "same-origin".to_string(),
            extended_lifetime: false,
            ctrl,
            lifecycle: Arc::new(SharedWorkerLifecycle::new(false)),
        };
        (entry, killed)
    }

    #[test]
    fn wave_r_p1_12_insert_or_get_existing_dedups_and_recovers_poisoned_mutex() {
        let reg = SharedWorkerRegistry::new();
        let (e1, k1) = make_entry("k1", "w1");
        let (e2, _k2) = make_entry("k1", "w2");
        assert!(matches!(
            reg.insert_or_get_existing(e1),
            SharedWorkerInsertOutcome::Inserted
        ));
        match reg.insert_or_get_existing(e2) {
            SharedWorkerInsertOutcome::Existing(winner) => assert_eq!(winner.wid, "w1"),
            _ => panic!("concurrent insert for same key must return Existing(winner)"),
        }
        // Poison the registry mutex and confirm `terminate_all` still terminates w1!
        let reg_clone = reg.clone();
        let _ = std::thread::spawn(move || {
            let _g = reg_clone.inner.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        reg.terminate_all();
        assert!(
            k1.load(Ordering::SeqCst),
            "terminate_all must recover from poisoned Mutex and kill live worker"
        );
    }
}
