//! Cross-Isolate W3C Web Locks API (`navigator.locks`) state manager.
//!
//! Hosted on [`crate::worker_bridge::SharedOriginContext`] so all sibling
//! pages, iframes, DedicatedWorkers, and SharedWorkers within the same
//! `BrowserContext` coordinate `exclusive` / `shared` locks, `ifAvailable`,
//! `steal`, `AbortSignal` cancellation, `query()`, and automatic lock release
//! when a worker terminates or a document unloads.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::worker_bridge::RealmWaker;

static NEXT_LOCK_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMode {
    Exclusive,
    Shared,
}

impl LockMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LockMode::Exclusive => "exclusive",
            LockMode::Shared => "shared",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "exclusive" => Some(LockMode::Exclusive),
            "shared" => Some(LockMode::Shared),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LockInfoSnapshot {
    pub name: String,
    pub mode: LockMode,
    pub client_id: String,
}

#[derive(Clone, Debug)]
pub struct LockGrantNotification {
    pub req_id: u64,
    pub lock_id: u64,
    pub part_key: String,
    pub name: String,
    pub mode: LockMode,
}

/// Per-realm notification queue drained on each event-loop turn by
/// `poll_realm_worker_bridges`.
#[derive(Default)]
pub struct RealmLockEndpoint {
    pub granted: Mutex<VecDeque<LockGrantNotification>>,
    pub waker: Arc<Mutex<Option<RealmWaker>>>,
}

impl RealmLockEndpoint {
    pub fn new(waker: Arc<Mutex<Option<RealmWaker>>>) -> Self {
        Self {
            granted: Mutex::new(VecDeque::new()),
            waker,
        }
    }

    pub fn push_grant(&self, note: LockGrantNotification) {
        if let Ok(mut q) = self.granted.lock() {
            q.push_back(note);
        }
        let w = self.waker.lock().ok().and_then(|g| g.clone());
        if let Some(waker) = w {
            waker();
        }
    }

    pub fn drain_grants(&self) -> Vec<LockGrantNotification> {
        let Ok(mut q) = self.granted.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }
}

struct HeldLock {
    lock_id: u64,
    name: String,
    mode: LockMode,
    client_id: String,
}

struct PendingLockReq {
    req_id: u64,
    name: String,
    mode: LockMode,
    client_id: String,
    endpoint: Arc<RealmLockEndpoint>,
}

#[derive(Default)]
struct PartitionLocks {
    held: Vec<HeldLock>,
    pending: VecDeque<PendingLockReq>,
}

impl PartitionLocks {
    fn is_grantable(&self, name: &str, mode: LockMode) -> bool {
        let mut any_held = false;
        let mut any_exclusive = false;
        for h in &self.held {
            if h.name == name {
                any_held = true;
                if h.mode == LockMode::Exclusive {
                    any_exclusive = true;
                    break;
                }
            }
        }
        match mode {
            LockMode::Exclusive => !any_held,
            LockMode::Shared => !any_exclusive,
        }
    }

    fn has_pending_for(&self, name: &str) -> bool {
        self.pending.iter().any(|p| p.name == name)
    }

    /// Promote as many queued requests as are now grantable in strict FIFO
    /// per-name order (a queued exclusive request blocks later shared requests
    /// on the same name).
    fn process_queue(
        &mut self,
        part_key: &str,
    ) -> Vec<(Arc<RealmLockEndpoint>, LockGrantNotification)> {
        let mut wakes = Vec::new();
        let mut blocked_names: Vec<String> = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.pending.len());
        while let Some(req) = self.pending.pop_front() {
            let blocked = blocked_names.iter().any(|n| n == &req.name);
            if !blocked && self.is_grantable(&req.name, req.mode) {
                let lock_id = NEXT_LOCK_ID.fetch_add(1, Ordering::Relaxed);
                self.held.push(HeldLock {
                    lock_id,
                    name: req.name.clone(),
                    mode: req.mode,
                    client_id: req.client_id.clone(),
                });
                wakes.push((
                    req.endpoint,
                    LockGrantNotification {
                        req_id: req.req_id,
                        lock_id,
                        part_key: part_key.to_string(),
                        name: req.name,
                        mode: req.mode,
                    },
                ));
            } else {
                if !blocked {
                    blocked_names.push(req.name.clone());
                }
                remaining.push_back(req);
            }
        }
        self.pending = remaining;
        wakes
    }
}

pub enum LockRequestDecision {
    /// Lock acquired immediately with `lock_id`.
    Granted(u64),
    /// `ifAvailable: true` and lock could not be granted immediately.
    NotAvailable,
    /// Queued with `req_id`; grant will be pushed to the realm's [`RealmLockEndpoint`].
    Queued(u64),
}

const MAX_LOCK_PARTITIONS: usize = 1024;
const MAX_LOCKS_PER_PARTITION: usize = 1024;
const MAX_LOCK_NAME_BYTES: usize = 4096;

#[derive(Clone, Default)]
pub struct SharedLockManager {
    inner: Arc<Mutex<HashMap<String, PartitionLocks>>>,
}

impl SharedLockManager {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)] // Web Locks request() mirrors W3C LockOptions fields directly
    pub fn request(
        &self,
        part_key: &str,
        client_id: &str,
        name: &str,
        mode: LockMode,
        if_available: bool,
        steal: bool,
        endpoint: Arc<RealmLockEndpoint>,
    ) -> LockRequestDecision {
        if name.len() > MAX_LOCK_NAME_BYTES {
            return LockRequestDecision::NotAvailable;
        }
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(part_key) && map.len() >= MAX_LOCK_PARTITIONS {
            return LockRequestDecision::NotAvailable;
        }
        let part = map.entry(part_key.to_string()).or_default();
        if part.held.len().saturating_add(part.pending.len()) >= MAX_LOCKS_PER_PARTITION {
            return LockRequestDecision::NotAvailable;
        }
        if steal {
            // W3C Web Locks §5.3: release any currently held locks with the same
            // name and grant immediately at the head of the queue.
            part.held.retain(|h| h.name != name);
            let lock_id = NEXT_LOCK_ID.fetch_add(1, Ordering::Relaxed);
            part.held.push(HeldLock {
                lock_id,
                name: name.to_string(),
                mode: LockMode::Exclusive,
                client_id: client_id.to_string(),
            });
            return LockRequestDecision::Granted(lock_id);
        }
        if !part.has_pending_for(name) && part.is_grantable(name, mode) {
            let lock_id = NEXT_LOCK_ID.fetch_add(1, Ordering::Relaxed);
            part.held.push(HeldLock {
                lock_id,
                name: name.to_string(),
                mode,
                client_id: client_id.to_string(),
            });
            return LockRequestDecision::Granted(lock_id);
        }
        if if_available {
            return LockRequestDecision::NotAvailable;
        }
        let req_id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
        part.pending.push_back(PendingLockReq {
            req_id,
            name: name.to_string(),
            mode,
            client_id: client_id.to_string(),
            endpoint,
        });
        LockRequestDecision::Queued(req_id)
    }

    pub fn release(&self, part_key: &str, lock_id: u64) {
        let wakes = {
            let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(part) = map.get_mut(part_key) else {
                return;
            };
            part.held.retain(|h| h.lock_id != lock_id);
            let wakes = part.process_queue(part_key);
            if part.held.is_empty() && part.pending.is_empty() {
                map.remove(part_key);
            }
            wakes
        };
        for (ep, note) in wakes {
            ep.push_grant(note);
        }
    }

    pub fn abort_pending(&self, part_key: &str, req_id: u64) -> bool {
        let (removed, wakes) = {
            let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(part) = map.get_mut(part_key) else {
                return false;
            };
            let before = part.pending.len();
            part.pending.retain(|r| r.req_id != req_id);
            let removed = part.pending.len() < before;
            let wakes = if removed {
                part.process_queue(part_key)
            } else {
                Vec::new()
            };
            if part.held.is_empty() && part.pending.is_empty() {
                map.remove(part_key);
            }
            (removed, wakes)
        };
        for (ep, note) in wakes {
            ep.push_grant(note);
        }
        removed
    }

    /// Release all held and pending locks owned by `client_id` (or whose
    /// `client_id` starts with `client_prefix` when tearing down an entire
    /// realm/worker tree).
    pub fn release_all_for_client(&self, client_id: &str) {
        if client_id.is_empty() {
            return;
        }
        let child_prefix = format!("{client_id}:");
        let matches_client = |cid: &str| cid == client_id || cid.starts_with(&child_prefix);
        let mut all_wakes = Vec::new();
        {
            let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut empty_keys = Vec::new();
            for (pk, part) in map.iter_mut() {
                let before_h = part.held.len();
                let before_p = part.pending.len();
                part.held.retain(|h| !matches_client(&h.client_id));
                part.pending.retain(|p| !matches_client(&p.client_id));
                if part.held.len() != before_h || part.pending.len() != before_p {
                    all_wakes.extend(part.process_queue(pk));
                }
                if part.held.is_empty() && part.pending.is_empty() {
                    empty_keys.push(pk.clone());
                }
            }
            for k in empty_keys {
                map.remove(&k);
            }
        }
        for (ep, note) in all_wakes {
            ep.push_grant(note);
        }
    }

    pub fn query(&self, part_key: &str) -> (Vec<LockInfoSnapshot>, Vec<LockInfoSnapshot>) {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(part) = map.get(part_key) else {
            return (Vec::new(), Vec::new());
        };
        let held = part
            .held
            .iter()
            .map(|h| LockInfoSnapshot {
                name: h.name.clone(),
                mode: h.mode,
                client_id: h.client_id.clone(),
            })
            .collect();
        let pending = part
            .pending
            .iter()
            .map(|p| LockInfoSnapshot {
                name: p.name.clone(),
                mode: p.mode,
                client_id: p.client_id.clone(),
            })
            .collect();
        (held, pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_r_p1_13_release_all_for_client_matches_child_win_prefix_and_enforces_caps() {
        let mgr = SharedLockManager::new();
        let ep1 = Arc::new(RealmLockEndpoint::new(Arc::new(Mutex::new(None))));
        let ep2 = Arc::new(RealmLockEndpoint::new(Arc::new(Mutex::new(None))));

        // Child iframe holds exclusive lock with client_id "realm_1:win:42".
        let d1 = mgr.request(
            "https://app.test",
            "realm_1:win:42",
            "res",
            LockMode::Exclusive,
            false,
            false,
            ep1,
        );
        assert!(matches!(d1, LockRequestDecision::Granted(_)));

        // Second tab queues behind the iframe's lock.
        let d2 = mgr.request(
            "https://app.test",
            "realm_2",
            "res",
            LockMode::Exclusive,
            false,
            false,
            ep2.clone(),
        );
        assert!(matches!(d2, LockRequestDecision::Queued(_)));

        // Tearing down parent realm "realm_1" must release "realm_1:win:42" and wake "realm_2"!
        mgr.release_all_for_client("realm_1");
        let grants: Vec<_> = ep2.granted.lock().unwrap().drain(..).collect();
        assert_eq!(
            grants.len(),
            1,
            "releasing parent realm must wake queued waiter held by child iframe"
        );
        let (held, pending) = mgr.query("https://app.test");
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].client_id, "realm_2");
        assert!(pending.is_empty());

        // Oversized lock name must be rejected cleanly without growing Rust heap.
        let huge = "a".repeat(MAX_LOCK_NAME_BYTES + 1);
        let d_huge = mgr.request(
            "https://app.test",
            "realm_2",
            &huge,
            LockMode::Exclusive,
            false,
            false,
            ep2,
        );
        assert!(
            matches!(d_huge, LockRequestDecision::NotAvailable),
            "lock name exceeding MAX_LOCK_NAME_BYTES must be rejected"
        );
    }
}
