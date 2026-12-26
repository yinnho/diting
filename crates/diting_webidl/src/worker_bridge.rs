//! Cross-Isolate shared runtime primitives for Dedicated OS-Thread + Independent
//! `v8::Isolate` Web Workers (`v0.15.0`).
//!
//! Keeps `diting_runtime` 100% dependency-pure (zero `tokio` or `diting_net`
//! imports) while allowing WebIDL bindings on both the main Page Isolate and
//! dedicated/nested Worker Isolates to share:
//! - [`SharedBlobRegistry`]: lossless binary `blob:` URL table (FIFO bounded at
//!   `512` entries / `64 MiB`), eliminating triple-copy UTF-8 string corruption;
//! - [`SharedOpfsStore`]: origin-scoped virtual filesystem so transferred
//!   `FileSystemFileHandle` / `FileSystemDirectoryHandle` capabilities operate
//!   on the same origin state across threads;
//! - [`SharedBroadcastBus`]: cross-Isolate `BroadcastChannel` pub/sub bus;
//! - [`CrossThreadPortEndpoint`]: entangled bidirectional `MessagePort` pipe;
//! - [`WorkerHost`]: trait implemented in `diting_js` and stored in `OpState`
//!   so `new Worker(...)` lazily spawns a real OS thread + independent `Vm`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};

use crate::worker_wire::WirePayload;

/// Waker callback registered by an Isolate's event-loop host (`JsRuntime` or
/// Worker thread loop) to wake a parked event loop when cross-thread messages
/// arrive.
pub type RealmWaker = Arc<dyn Fn() + Send + Sync>;

static NEXT_REALM_BUS_ID: AtomicU64 = AtomicU64::new(1);

// ============================================================================
// 1. Lossless Shared Blob URL Registry (FIFO bounded 512 entries / 64 MiB)
// ============================================================================

const MAX_BLOB_ENTRIES: usize = 512;
const MAX_BLOB_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_BLOB_META_BYTES: usize = 4096;
pub const MAX_OPFS_ORIGINS: usize = 64;
pub const MAX_OPFS_DIRS_PER_ORIGIN: usize = 4096;
pub const MAX_OPFS_FILES_PER_ORIGIN: usize = 4096;
pub const MAX_OPFS_BYTES_PER_ORIGIN: usize = 64 * 1024 * 1024;
pub const MAX_CHANNEL_MESSAGES: usize = 4096;
pub const MAX_CHANNEL_BYTES: usize = 64 * 1024 * 1024;
const MAX_BC_SUBSCRIBERS: usize = 512;
const MAX_BC_BUCKETS_PER_REALM: usize = 4096;
const MAX_BC_BUCKET_KEY_BYTES: usize = 64 * 1024;
const MAX_REMOTE_PORTS_PER_REALM: usize = 4096;
const MAX_CHILD_WORKERS_PER_REALM: usize = 256;
pub const MAX_INITIAL_PORT_QUEUE: usize = 4096;
pub const MAX_PARENT_STAGING: usize = 4096;

#[derive(Clone, Debug)]
pub struct SharedBlobEntry {
    pub bytes: Arc<[u8]>,
    pub mime: String,
    pub origin: String,
    pub partition_key: String,
    pub owner_id: String,
}

impl SharedBlobEntry {
    fn footprint(&self, url_len: usize) -> usize {
        self.bytes
            .len()
            .saturating_add(self.mime.len())
            .saturating_add(url_len)
    }
}

/// True when a caller with `(caller_origin, caller_part)` is allowed to read or
/// revoke a `blob:` URL registered under `(entry_origin, entry_part)`.
pub fn blob_access_allowed(
    entry_origin: &str,
    entry_part: &str,
    caller_origin: &str,
    caller_part: &str,
) -> bool {
    if (!entry_origin.is_empty() || !caller_origin.is_empty()) && entry_origin != caller_origin {
        return false;
    }
    if (entry_part.starts_with("opaque:") || caller_part.starts_with("opaque:"))
        && entry_part != caller_part
    {
        return false;
    }
    if !entry_part.is_empty() && entry_part != caller_part {
        return false;
    }
    true
}

#[derive(Default)]
struct BlobStoreInner {
    entries: HashMap<String, SharedBlobEntry>,
    fifo: VecDeque<String>,
    total_bytes: usize,
}

#[derive(Clone, Default)]
pub struct SharedBlobRegistry {
    inner: Arc<RwLock<BlobStoreInner>>,
}

impl SharedBlobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &self,
        url: String,
        bytes: impl Into<Arc<[u8]>>,
        mime: String,
        origin: String,
    ) -> bool {
        self.insert_with_partition(url, bytes, mime, origin, String::new())
    }

    pub fn insert_with_partition(
        &self,
        url: String,
        bytes: impl Into<Arc<[u8]>>,
        mime: String,
        origin: String,
        partition_key: String,
    ) -> bool {
        self.insert_with_owner(url, bytes, mime, origin, partition_key, String::new())
    }

    pub fn insert_with_owner(
        &self,
        url: String,
        bytes: impl Into<Arc<[u8]>>,
        mime: String,
        origin: String,
        partition_key: String,
        owner_id: String,
    ) -> bool {
        if url.len() > MAX_BLOB_META_BYTES
            || mime.len() > MAX_BLOB_META_BYTES
            || origin.len() > MAX_BLOB_META_BYTES
            || partition_key.len() > MAX_BLOB_META_BYTES
        {
            return false;
        }
        let bytes: Arc<[u8]> = bytes.into();
        let entry_len = bytes
            .len()
            .saturating_add(mime.len())
            .saturating_add(url.len());
        // Reject a single blob exceeding the registry byte ceiling instead of
        // evicting every entry and still exceeding MAX_BLOB_TOTAL_BYTES.
        if entry_len > MAX_BLOB_TOTAL_BYTES {
            return false;
        }
        let Ok(mut g) = self.inner.write() else {
            return false;
        };
        if let Some(prev) = g.entries.remove(&url) {
            g.total_bytes = g.total_bytes.saturating_sub(prev.footprint(url.len()));
            g.fifo.retain(|k| k != &url);
        }
        while !g.fifo.is_empty()
            && (g.entries.len() >= MAX_BLOB_ENTRIES
                || (g.total_bytes.saturating_add(entry_len) > MAX_BLOB_TOTAL_BYTES
                    && !g.entries.is_empty()))
        {
            let Some(evicted_key) = g.fifo.pop_front() else {
                break;
            };
            if let Some(evicted) = g.entries.remove(&evicted_key) {
                g.total_bytes = g
                    .total_bytes
                    .saturating_sub(evicted.footprint(evicted_key.len()));
            }
        }
        g.total_bytes = g.total_bytes.saturating_add(entry_len);
        g.fifo.push_back(url.clone());
        g.entries.insert(
            url,
            SharedBlobEntry {
                bytes,
                mime,
                origin,
                partition_key,
                owner_id,
            },
        );
        true
    }

    pub fn remove_by_owner(&self, owner_id: &str) -> Vec<String> {
        if owner_id.is_empty() {
            return Vec::new();
        }
        let Ok(mut g) = self.inner.write() else {
            return Vec::new();
        };
        let to_remove: Vec<String> = g
            .entries
            .iter()
            .filter(|(_, e)| e.owner_id == owner_id)
            .map(|(k, _)| k.clone())
            .collect();
        for k in &to_remove {
            if let Some(removed) = g.entries.remove(k) {
                g.total_bytes = g.total_bytes.saturating_sub(removed.footprint(k.len()));
            }
        }
        if !to_remove.is_empty() {
            let inner = &mut *g;
            inner.fifo.retain(|k| inner.entries.contains_key(k));
        }
        to_remove
    }

    pub fn get(&self, url: &str) -> Option<SharedBlobEntry> {
        let key = strip_blob_fragment(url);
        self.inner.read().ok()?.entries.get(key).cloned()
    }

    pub fn get_for_context(
        &self,
        url: &str,
        caller_origin: &str,
        caller_part: &str,
    ) -> Option<SharedBlobEntry> {
        let entry = self.get(url)?;
        if !blob_access_allowed(
            &entry.origin,
            &entry.partition_key,
            caller_origin,
            caller_part,
        ) {
            return None;
        }
        Some(entry)
    }

    pub fn remove(&self, url: &str) -> bool {
        if url.contains('#') {
            return false;
        }
        let Ok(mut g) = self.inner.write() else {
            return false;
        };
        if let Some(prev) = g.entries.remove(url) {
            g.total_bytes = g.total_bytes.saturating_sub(prev.footprint(url.len()));
            g.fifo.retain(|k| k != url);
            true
        } else {
            false
        }
    }

    pub fn remove_for_context(&self, url: &str, caller_origin: &str, caller_part: &str) -> bool {
        if url.contains('#') {
            return false;
        }
        let Ok(mut g) = self.inner.write() else {
            return false;
        };
        let allowed = g.entries.get(url).is_some_and(|e| {
            blob_access_allowed(&e.origin, &e.partition_key, caller_origin, caller_part)
        });
        if !allowed {
            return false;
        }
        if let Some(prev) = g.entries.remove(url) {
            g.total_bytes = g.total_bytes.saturating_sub(prev.footprint(url.len()));
            g.fifo.retain(|k| k != url);
            true
        } else {
            false
        }
    }

    pub fn len(&self) -> usize {
        self.inner.read().map(|g| g.entries.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn strip_blob_fragment(url: &str) -> &str {
    match url.find('#') {
        Some(idx) => &url[..idx],
        None => url,
    }
}

pub fn extract_blob_url_origin(blob_url: &str) -> String {
    if blob_url
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"blob:"))
    {
        return diting_runtime::whatwg_url_origin_str(blob_url)
            .unwrap_or_else(|| "null".to_string());
    }
    if blob_url
        .as_bytes()
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"filesystem:"))
    {
        return diting_runtime::whatwg_url_origin_str(&blob_url[11..])
            .unwrap_or_else(|| "null".to_string());
    }
    "null".to_string()
}

// ============================================================================
// 2. Shared Origin Private File System (OPFS) Store
// ============================================================================

#[derive(Default)]
pub struct OriginOpfsData {
    pub dirs: HashSet<String>,
    pub files: HashMap<String, Arc<[u8]>>,
    pub total_bytes: usize,
}

impl OriginOpfsData {
    fn new_with_root() -> Self {
        let mut dirs = HashSet::new();
        dirs.insert(String::new());
        Self {
            dirs,
            files: HashMap::new(),
            total_bytes: 0,
        }
    }

    pub fn insert_dir(&mut self, path: String) -> Result<(), &'static str> {
        if self.dirs.contains(&path) {
            return Ok(());
        }
        if self.dirs.len() >= MAX_OPFS_DIRS_PER_ORIGIN {
            return Err("OPFS directory quota exceeded.");
        }
        self.dirs.insert(path);
        Ok(())
    }

    pub fn insert_file(&mut self, path: String, data: Arc<[u8]>) -> Result<(), &'static str> {
        let prev_len = self.files.get(&path).map(|b| b.len());
        if prev_len.is_none() && self.files.len() >= MAX_OPFS_FILES_PER_ORIGIN {
            return Err("OPFS file count quota exceeded.");
        }
        let next_total = self
            .total_bytes
            .saturating_sub(prev_len.unwrap_or(0))
            .saturating_add(data.len());
        if next_total > MAX_OPFS_BYTES_PER_ORIGIN {
            return Err("OPFS origin storage quota exceeded.");
        }
        self.total_bytes = next_total;
        self.files.insert(path, data);
        Ok(())
    }

    pub fn remove_file(&mut self, path: &str) -> bool {
        if let Some(prev) = self.files.remove(path) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.len());
            true
        } else {
            false
        }
    }

    pub fn remove_subtree(&mut self, target: &str, prefix: &str) {
        let mut freed = 0usize;
        self.files.retain(|k, v| {
            let drop = k.starts_with(prefix);
            if drop {
                freed = freed.saturating_add(v.len());
            }
            !drop
        });
        self.total_bytes = self.total_bytes.saturating_sub(freed);
        self.dirs.retain(|k| k != target && !k.starts_with(prefix));
    }
}

#[derive(Clone, Default)]
pub struct SharedOpfsStore {
    inner: Arc<RwLock<HashMap<String, OriginOpfsData>>>,
}

impl SharedOpfsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_origin(&self, origin: &str) -> bool {
        if let Ok(mut g) = self.inner.write() {
            if g.contains_key(origin) {
                return true;
            }
            if g.len() >= MAX_OPFS_ORIGINS {
                return false;
            }
            g.insert(origin.to_string(), OriginOpfsData::new_with_root());
            return true;
        }
        false
    }

    pub fn with_origin_read<R>(
        &self,
        origin: &str,
        f: impl FnOnce(&OriginOpfsData) -> R,
    ) -> Option<R> {
        if !self.ensure_origin(origin) {
            return None;
        }
        let g = self.inner.read().ok()?;
        let data = g.get(origin)?;
        Some(f(data))
    }

    pub fn with_origin_write<R>(
        &self,
        origin: &str,
        f: impl FnOnce(&mut OriginOpfsData) -> R,
    ) -> Option<R> {
        let mut g = self.inner.write().ok()?;
        if !g.contains_key(origin) {
            if g.len() >= MAX_OPFS_ORIGINS {
                return None;
            }
            g.insert(origin.to_string(), OriginOpfsData::new_with_root());
        }
        let data = g.get_mut(origin)?;
        Some(f(data))
    }
}

// ============================================================================
// 3. Cross-Isolate BroadcastChannel Pub/Sub Bus
// ============================================================================

pub fn try_reserve_bytes(counter: &AtomicUsize, add: usize, cap: usize) -> bool {
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let Some(next) = cur.checked_add(add) else {
            return false;
        };
        if next > cap {
            return false;
        }
        match counter.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}

pub fn release_bytes(counter: &AtomicUsize, sub: usize) {
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let next = cur.saturating_sub(sub);
        match counter.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return,
            Err(actual) => cur = actual,
        }
    }
}

pub struct BroadcastPacket {
    pub bucket_key: String,
    pub sender_origin: String,
    pub payload: WirePayload,
    pub approx_bytes: usize,
}

struct BroadcastSubscriber {
    tx: mpsc::SyncSender<BroadcastPacket>,
    queued_bytes: Arc<AtomicUsize>,
    waker: Arc<Mutex<Option<RealmWaker>>>,
    buckets: HashMap<String, usize>,
}

#[derive(Clone, Default)]
pub struct SharedBroadcastBus {
    subscribers: Arc<Mutex<HashMap<u64, BroadcastSubscriber>>>,
}

pub struct RealmBroadcastEndpoint {
    pub realm_id: u64,
    pub rx: Mutex<mpsc::Receiver<BroadcastPacket>>,
    pub queued_bytes: Arc<AtomicUsize>,
    pub waker: Arc<Mutex<Option<RealmWaker>>>,
    bus: SharedBroadcastBus,
}

impl RealmBroadcastEndpoint {
    pub fn drain_packets(&self) -> Vec<BroadcastPacket> {
        let mut list = Vec::new();
        let mut freed = 0usize;
        if let Ok(rx) = self.rx.lock() {
            while let Ok(pkt) = rx.try_recv() {
                freed = freed.saturating_add(pkt.approx_bytes);
                list.push(pkt);
            }
        }
        if freed > 0 {
            release_bytes(&self.queued_bytes, freed);
        }
        list
    }
}

impl Drop for RealmBroadcastEndpoint {
    fn drop(&mut self) {
        if let Ok(mut subs) = self.bus.subscribers.lock() {
            subs.remove(&self.realm_id);
        }
    }
}

impl SharedBroadcastBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_realm(&self) -> Arc<RealmBroadcastEndpoint> {
        let realm_id = NEXT_REALM_BUS_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(MAX_CHANNEL_MESSAGES);
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let waker = Arc::new(Mutex::new(None));
        if let Ok(mut subs) = self.subscribers.lock()
            && subs.len() < MAX_BC_SUBSCRIBERS
        {
            subs.insert(
                realm_id,
                BroadcastSubscriber {
                    tx,
                    queued_bytes: queued_bytes.clone(),
                    waker: waker.clone(),
                    buckets: HashMap::new(),
                },
            );
        }
        Arc::new(RealmBroadcastEndpoint {
            realm_id,
            rx: Mutex::new(rx),
            queued_bytes,
            waker,
            bus: self.clone(),
        })
    }

    pub fn subscribe_bucket(&self, realm_id: u64, bucket_key: &str) {
        if bucket_key.len() > MAX_BC_BUCKET_KEY_BYTES {
            return;
        }
        if let Ok(mut subs) = self.subscribers.lock()
            && let Some(sub) = subs.get_mut(&realm_id)
            && (sub.buckets.contains_key(bucket_key)
                || sub.buckets.len() < MAX_BC_BUCKETS_PER_REALM)
        {
            *sub.buckets.entry(bucket_key.to_string()).or_insert(0) += 1;
        }
    }

    pub fn unsubscribe_bucket(&self, realm_id: u64, bucket_key: &str) {
        if let Ok(mut subs) = self.subscribers.lock()
            && let Some(sub) = subs.get_mut(&realm_id)
            && let Some(cnt) = sub.buckets.get_mut(bucket_key)
        {
            *cnt = cnt.saturating_sub(1);
            if *cnt == 0 {
                sub.buckets.remove(bucket_key);
            }
        }
    }

    pub fn has_remote_subscribers(&self, sender_realm_id: u64, bucket_key: &str) -> bool {
        let Ok(subs) = self.subscribers.lock() else {
            return false;
        };
        subs.iter().any(|(&rid, sub)| {
            rid != sender_realm_id && sub.buckets.get(bucket_key).copied().unwrap_or(0) > 0
        })
    }

    pub fn publish(
        &self,
        sender_realm_id: u64,
        bucket_key: &str,
        sender_origin: &str,
        payload: &WirePayload,
    ) {
        let approx_bytes = payload.approx_bytes();
        let targets: Vec<(
            mpsc::SyncSender<BroadcastPacket>,
            Arc<AtomicUsize>,
            Option<RealmWaker>,
        )> = {
            let Ok(subs) = self.subscribers.lock() else {
                return;
            };
            subs.iter()
                .filter(|(rid, sub)| {
                    **rid != sender_realm_id
                        && sub.buckets.get(bucket_key).copied().unwrap_or(0) > 0
                })
                .map(|(_, sub)| {
                    let w = sub.waker.lock().ok().and_then(|g| g.clone());
                    (sub.tx.clone(), sub.queued_bytes.clone(), w)
                })
                .collect()
        };
        for (tx, queued_bytes, waker) in targets {
            if !try_reserve_bytes(&queued_bytes, approx_bytes, MAX_CHANNEL_BYTES) {
                continue;
            }
            let Some(cloned) = payload.try_clone_without_ports() else {
                release_bytes(&queued_bytes, approx_bytes);
                continue;
            };
            if tx
                .try_send(BroadcastPacket {
                    bucket_key: bucket_key.to_string(),
                    sender_origin: sender_origin.to_string(),
                    payload: cloned,
                    approx_bytes,
                })
                .is_ok()
            {
                if let Some(w) = waker {
                    w();
                }
            } else {
                release_bytes(&queued_bytes, approx_bytes);
            }
        }
    }
}

// ============================================================================
// 4. Cross-Thread Entangled MessagePort Pipe
// ============================================================================

pub enum CrossThreadPortPacket {
    Message(WirePayload),
    Close,
}

pub struct CrossThreadPortEndpoint {
    pub tx: mpsc::SyncSender<CrossThreadPortPacket>,
    pub rx: Mutex<mpsc::Receiver<CrossThreadPortPacket>>,
    my_queued_bytes: Arc<AtomicUsize>,
    peer_queued_bytes: Arc<AtomicUsize>,
    pub my_waker: Arc<Mutex<Option<RealmWaker>>>,
    pub peer_waker: Arc<Mutex<Option<RealmWaker>>>,
    pub peer_closed: Arc<AtomicBool>,
    peer_peer_closed: Arc<AtomicBool>,
    close_delivered: AtomicBool,
    pub initial_queue: Mutex<Vec<WirePayload>>,
}

impl CrossThreadPortEndpoint {
    pub fn new_entangled_pair() -> (Arc<Self>, Arc<Self>) {
        let (tx_ab, rx_ba) = mpsc::sync_channel(MAX_CHANNEL_MESSAGES);
        let (tx_ba, rx_ab) = mpsc::sync_channel(MAX_CHANNEL_MESSAGES);
        let qbytes_a = Arc::new(AtomicUsize::new(0));
        let qbytes_b = Arc::new(AtomicUsize::new(0));
        let waker_a = Arc::new(Mutex::new(None));
        let waker_b = Arc::new(Mutex::new(None));
        let closed_a = Arc::new(AtomicBool::new(false));
        let closed_b = Arc::new(AtomicBool::new(false));

        let end_a = Arc::new(Self {
            tx: tx_ab,
            rx: Mutex::new(rx_ab),
            my_queued_bytes: qbytes_a.clone(),
            peer_queued_bytes: qbytes_b.clone(),
            my_waker: waker_a.clone(),
            peer_waker: waker_b.clone(),
            peer_closed: closed_b.clone(),
            peer_peer_closed: closed_a.clone(),
            close_delivered: AtomicBool::new(false),
            initial_queue: Mutex::new(Vec::new()),
        });
        let end_b = Arc::new(Self {
            tx: tx_ba,
            rx: Mutex::new(rx_ba),
            my_queued_bytes: qbytes_b,
            peer_queued_bytes: qbytes_a,
            my_waker: waker_b,
            peer_waker: waker_a,
            peer_closed: closed_a,
            peer_peer_closed: closed_b,
            close_delivered: AtomicBool::new(false),
            initial_queue: Mutex::new(Vec::new()),
        });
        (end_a, end_b)
    }

    pub fn bind_realm_waker(&self, waker: Option<RealmWaker>) {
        if let Ok(mut g) = self.my_waker.lock() {
            *g = waker;
        }
    }

    pub fn send_message(&self, payload: WirePayload) -> bool {
        let approx = payload.approx_bytes();
        if !try_reserve_bytes(&self.peer_queued_bytes, approx, MAX_CHANNEL_BYTES) {
            return false;
        }
        if self
            .tx
            .try_send(CrossThreadPortPacket::Message(payload))
            .is_ok()
        {
            self.wake_peer();
            true
        } else {
            release_bytes(&self.peer_queued_bytes, approx);
            false
        }
    }

    pub fn send_close(&self) {
        self.peer_peer_closed.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(CrossThreadPortPacket::Close);
        self.wake_peer();
    }

    pub fn drain_packets(&self) -> Vec<CrossThreadPortPacket> {
        let mut out = Vec::new();
        let mut saw_close = false;
        let mut freed = 0usize;
        if let Ok(rx) = self.rx.lock() {
            while let Ok(pkt) = rx.try_recv() {
                match &pkt {
                    CrossThreadPortPacket::Message(wp) => {
                        freed = freed.saturating_add(wp.approx_bytes());
                    }
                    CrossThreadPortPacket::Close => {
                        saw_close = true;
                        self.close_delivered.store(true, Ordering::SeqCst);
                    }
                }
                out.push(pkt);
            }
        }
        if freed > 0 {
            release_bytes(&self.my_queued_bytes, freed);
        }
        if !saw_close
            && self.peer_closed.load(Ordering::SeqCst)
            && !self.close_delivered.swap(true, Ordering::SeqCst)
        {
            out.push(CrossThreadPortPacket::Close);
        }
        out
    }

    pub fn wake_peer(&self) {
        let w = self.peer_waker.lock().ok().and_then(|g| g.clone());
        if let Some(waker) = w {
            waker();
        }
    }
}

// ============================================================================
// 5. SharedOriginContext & WorkerHost Trait (Stored in Vm OpState)
// ============================================================================

/// Shared cross-Isolate context attached to a Page's `OpState` and inherited
/// by every Dedicated / Nested Worker spawned by that Page.
#[derive(Clone)]
pub struct SharedOriginContext {
    pub blobs: SharedBlobRegistry,
    pub opfs: SharedOpfsStore,
    pub broadcast: SharedBroadcastBus,
    pub locks: crate::lock_manager::SharedLockManager,
    pub shared_workers: crate::shared_worker_registry::SharedWorkerRegistry,
    pub popup_mailbox: crate::shared_worker_registry::SharedPopupMailbox,
}

impl Default for SharedOriginContext {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedOriginContext {
    pub fn new() -> Self {
        Self {
            blobs: SharedBlobRegistry::new(),
            opfs: SharedOpfsStore::new(),
            broadcast: SharedBroadcastBus::new(),
            locks: crate::lock_manager::SharedLockManager::new(),
            shared_workers: crate::shared_worker_registry::SharedWorkerRegistry::new(),
            popup_mailbox: crate::shared_worker_registry::SharedPopupMailbox::new(),
        }
    }
}

/// Per-Isolate bridge state stored in `OpState` so WebIDL callbacks can wake
/// the owning event loop and poll cross-thread channels.
pub struct RealmBridgeState {
    pub client_id: String,
    pub origin_ctx: SharedOriginContext,
    pub broadcast_ep: Arc<RealmBroadcastEndpoint>,
    pub lock_ep: Arc<crate::lock_manager::RealmLockEndpoint>,
    pub waker: Arc<Mutex<Option<RealmWaker>>>,
    pub remote_ports: Mutex<BTreeMap<u64, Arc<CrossThreadPortEndpoint>>>,
    pub child_workers: Mutex<HashMap<String, Arc<ThreadedWorkerControl>>>,
    pub sw_watches:
        Mutex<HashMap<u64, Arc<crate::shared_worker_registry::SharedWorkerClientWatch>>>,
}

static NEXT_PORT_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

impl RealmBridgeState {
    pub fn new(origin_ctx: SharedOriginContext) -> Self {
        let broadcast_ep = origin_ctx.broadcast.attach_realm();
        let waker = broadcast_ep.waker.clone();
        let client_id = format!("realm-{}", broadcast_ep.realm_id);
        let lock_ep = Arc::new(crate::lock_manager::RealmLockEndpoint::new(waker.clone()));
        Self {
            client_id,
            origin_ctx,
            broadcast_ep,
            lock_ep,
            waker,
            remote_ports: Mutex::new(BTreeMap::new()),
            child_workers: Mutex::new(HashMap::new()),
            sw_watches: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_waker(&self, waker: RealmWaker) {
        if let Ok(mut g) = self.waker.lock() {
            *g = Some(waker.clone());
        }
        if let Ok(ports) = self.remote_ports.lock() {
            for ep in ports.values() {
                ep.bind_realm_waker(Some(waker.clone()));
            }
        }
    }

    pub fn current_waker(&self) -> Option<RealmWaker> {
        self.waker.lock().ok().and_then(|g| g.clone())
    }

    pub fn register_remote_port(&self, ep: Arc<CrossThreadPortEndpoint>) -> Option<u64> {
        let id = NEXT_PORT_BRIDGE_ID.fetch_add(1, Ordering::Relaxed);
        let mut g = self.remote_ports.lock().ok()?;
        if g.len() >= MAX_REMOTE_PORTS_PER_REALM {
            return None;
        }
        ep.bind_realm_waker(self.current_waker());
        g.insert(id, ep);
        Some(id)
    }

    pub fn get_remote_port(&self, id: u64) -> Option<Arc<CrossThreadPortEndpoint>> {
        self.remote_ports.lock().ok()?.get(&id).cloned()
    }

    pub fn take_remote_port(&self, id: u64) -> Option<Arc<CrossThreadPortEndpoint>> {
        let ep = self.remote_ports.lock().ok()?.remove(&id)?;
        ep.bind_realm_waker(None);
        Some(ep)
    }

    pub fn snapshot_remote_ports(&self) -> Vec<(u64, Arc<CrossThreadPortEndpoint>)> {
        let Ok(g) = self.remote_ports.lock() else {
            return Vec::new();
        };
        g.iter().map(|(&id, ep)| (id, ep.clone())).collect()
    }

    pub fn register_child_worker(&self, ctrl: Arc<ThreadedWorkerControl>) -> bool {
        self.register_child_worker_reaping(ctrl).0
    }

    pub fn register_child_worker_reaping(
        &self,
        ctrl: Arc<ThreadedWorkerControl>,
    ) -> (bool, Vec<String>) {
        let Ok(mut g) = self.child_workers.lock() else {
            return (false, Vec::new());
        };
        let mut reaped = Vec::new();
        g.retain(|wid, c| {
            if c.is_closed_and_drained() {
                reaped.push(wid.clone());
                false
            } else {
                true
            }
        });
        let ok = if g.contains_key(&ctrl.wid) || g.len() < MAX_CHILD_WORKERS_PER_REALM {
            g.insert(ctrl.wid.clone(), ctrl);
            true
        } else {
            false
        };
        (ok, reaped)
    }

    pub fn child_worker_count(&self) -> usize {
        self.child_workers.lock().map_or(0, |g| g.len())
    }

    pub fn get_child_worker(&self, wid: &str) -> Option<Arc<ThreadedWorkerControl>> {
        self.child_workers.lock().ok()?.get(wid).cloned()
    }

    pub fn take_child_worker(&self, wid: &str) -> Option<Arc<ThreadedWorkerControl>> {
        self.child_workers.lock().ok()?.remove(wid)
    }

    pub fn snapshot_child_workers(&self) -> Vec<(String, Arc<ThreadedWorkerControl>)> {
        let Ok(g) = self.child_workers.lock() else {
            return Vec::new();
        };
        g.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    pub fn terminate_all_children(&self) {
        let children: Vec<Arc<ThreadedWorkerControl>> = match self.child_workers.lock() {
            Ok(mut g) => g.drain().map(|(_, c)| c).collect(),
            Err(_) => Vec::new(),
        };
        for c in children {
            c.terminate_now();
        }
    }

    pub fn register_sw_watch(
        &self,
        watch: Arc<crate::shared_worker_registry::SharedWorkerClientWatch>,
    ) {
        if let Ok(mut g) = self.sw_watches.lock() {
            g.insert(watch.handle_id, watch);
        }
    }

    pub fn snapshot_sw_watches(
        &self,
    ) -> Vec<Arc<crate::shared_worker_registry::SharedWorkerClientWatch>> {
        self.sw_watches
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn remove_sw_watch(&self, handle_id: u64) {
        if let Ok(mut g) = self.sw_watches.lock() {
            g.remove(&handle_id);
        }
    }

    pub fn close_all_remote_ports(&self) {
        self.origin_ctx
            .locks
            .release_all_for_client(&self.client_id);
        self.origin_ctx
            .shared_workers
            .disconnect_realm(&self.client_id);
        let ports: Vec<Arc<CrossThreadPortEndpoint>> = match self.remote_ports.lock() {
            Ok(mut g) => std::mem::take(&mut *g).into_values().collect(),
            Err(_) => Vec::new(),
        };
        for ep in ports {
            ep.bind_realm_waker(None);
            ep.send_close();
        }
    }
}

impl Drop for RealmBridgeState {
    fn drop(&mut self) {
        self.origin_ctx
            .locks
            .release_all_for_client(&self.client_id);
        self.origin_ctx
            .shared_workers
            .disconnect_realm(&self.client_id);
    }
}

#[derive(Clone, Debug)]
pub struct WorkerNavigatorInit {
    pub user_agent: String,
    pub app_version: String,
    pub platform: String,
    pub hardware_concurrency: u32,
    pub device_memory: f64,
    pub language: String,
    pub languages: Vec<String>,
    pub on_line: bool,
    pub fp_seed: Option<i32>,
}

impl Default for WorkerNavigatorInit {
    fn default() -> Self {
        Self {
            user_agent: String::new(),
            app_version: String::new(),
            platform: "MacIntel".to_string(),
            hardware_concurrency: 8,
            device_memory: 8.0,
            language: "en-US".to_string(),
            languages: vec!["en-US".to_string(), "en".to_string()],
            on_line: true,
            fp_seed: None,
        }
    }
}

#[derive(Clone)]
pub struct WorkerSpawnSpec {
    pub wid: String,
    pub script_url: String,
    pub name: String,
    pub is_module: bool,
    pub credentials: String,
    pub caller_origin: String,
    pub partition_key: String,
    pub parent_href: String,
    pub parent_time_origin: f64,
    pub parent_is_secure_context: bool,
    pub parent_coi: bool,
    pub is_shared: bool,
    pub extended_lifetime: bool,
    pub initial_connect_port: Option<Arc<CrossThreadPortEndpoint>>,
    pub shared_key: Option<String>,
    pub shared_lifecycle: Option<Arc<crate::shared_worker_registry::SharedWorkerLifecycle>>,
    pub csp_blocked: bool,
    pub creator_csp: String,
    pub creator_csp_ro: String,
    pub creator_reporting_endpoints: String,
    pub creator_report_to: String,
    pub creator_referrer: String,
    pub creator_referrer_policy: String,
    pub navigator: WorkerNavigatorInit,
    pub snapshotted_blob: Option<SharedBlobEntry>,
    pub nesting_depth: u32,
    pub parent_wid: Option<String>,
    pub parent_waker: Option<RealmWaker>,
}

pub enum WorkerInboundCmd {
    PostMessage(WirePayload),
    ConnectPort(Arc<CrossThreadPortEndpoint>),
    ClientDisconnected,
    CdpEval {
        expr: String,
        is_call: bool,
        args_json: String,
        await_promise: bool,
        reply: Box<dyn FnOnce(Result<String, String>) + Send>,
    },
    UpdateEnv {
        navigator_lang: Option<String>,
        timezone: Option<String>,
        locale: Option<String>,
    },
    SetCpuProfiler {
        active: bool,
        harvest_reply: Option<Box<dyn FnOnce(Option<String>) + Send>>,
    },
    Terminate,
}

impl WorkerInboundCmd {
    pub fn approx_bytes(&self) -> usize {
        match self {
            WorkerInboundCmd::PostMessage(p) => p.approx_bytes(),
            WorkerInboundCmd::ConnectPort(_) => 128,
            WorkerInboundCmd::ClientDisconnected => 64,
            WorkerInboundCmd::CdpEval {
                expr, args_json, ..
            } => expr.len().saturating_add(args_json.len()).max(64),
            WorkerInboundCmd::UpdateEnv {
                navigator_lang,
                timezone,
                locale,
            } => navigator_lang
                .as_ref()
                .map_or(0, String::len)
                .saturating_add(timezone.as_ref().map_or(0, String::len))
                .saturating_add(locale.as_ref().map_or(0, String::len))
                .max(64),
            WorkerInboundCmd::SetCpuProfiler { .. } => 64,
            WorkerInboundCmd::Terminate => 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WorkerTopScriptTiming {
    pub req_url: String,
    pub final_url: String,
    pub is_module: bool,
    pub status: u16,
    pub start_epoch_ms: f64,
    pub duration_ms: f64,
    pub encoded_body_size: usize,
    pub decoded_body_size: usize,
    pub content_type: String,
    pub content_encoding: String,
    pub next_hop_protocol: String,
    pub from_cache: bool,
    pub headers: Vec<(String, String)>,
}

pub enum WorkerOutboundEvent {
    Message(WirePayload),
    RuntimeError {
        message: String,
        filename: String,
        lineno: i32,
        colno: i32,
    },
    BootstrapError,
    TopScriptTiming(Box<WorkerTopScriptTiming>),
}

impl WorkerOutboundEvent {
    pub fn approx_bytes(&self) -> usize {
        match self {
            WorkerOutboundEvent::Message(p) => p.approx_bytes(),
            WorkerOutboundEvent::RuntimeError {
                message, filename, ..
            } => message.len().saturating_add(filename.len()).max(64),
            WorkerOutboundEvent::BootstrapError => 64,
            WorkerOutboundEvent::TopScriptTiming(t) => {
                t.req_url.len().saturating_add(t.final_url.len()).max(128)
            }
        }
    }
}

pub struct ThreadedWorkerControl {
    pub wid: String,
    pub terminated: Arc<AtomicBool>,
    pub closing: Arc<AtomicBool>,
    pub worker_busy: Arc<AtomicBool>,
    pub pending_cmds: Arc<AtomicUsize>,
    pub pending_out_events: Arc<AtomicUsize>,
    pub inbound_bytes: Arc<AtomicUsize>,
    pub outbound_bytes: Arc<AtomicUsize>,
    pub cmd_tx: mpsc::SyncSender<WorkerInboundCmd>,
    pub evt_rx: Mutex<mpsc::Receiver<WorkerOutboundEvent>>,
    pub parent_staging: Mutex<VecDeque<WorkerOutboundEvent>>,
    pub worker_waker: Arc<dyn Fn() + Send + Sync>,
    pub terminate_fn: Arc<dyn Fn() + Send + Sync>,
}

impl ThreadedWorkerControl {
    pub fn is_active(&self) -> bool {
        !self.terminated.load(Ordering::SeqCst)
            && (self.worker_busy.load(Ordering::SeqCst)
                || self.pending_cmds.load(Ordering::SeqCst) > 0
                || self.pending_out_events.load(Ordering::SeqCst) > 0)
    }

    pub fn is_closed_and_drained(&self) -> bool {
        if self.terminated.load(Ordering::SeqCst) {
            return true;
        }
        if !self.closing.load(Ordering::SeqCst)
            || self.worker_busy.load(Ordering::SeqCst)
            || self.pending_out_events.load(Ordering::SeqCst) != 0
        {
            return false;
        }
        let Ok(rx) = self.evt_rx.lock() else {
            return false;
        };
        let Ok(mut staging) = self.parent_staging.lock() else {
            return false;
        };
        if !staging.is_empty() {
            return false;
        }
        match rx.try_recv() {
            Ok(ev) => {
                staging.push_back(ev);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending_out_events.load(Ordering::SeqCst) == 0
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    pub fn dec_pending_out_event(&self) {
        let mut cur = self.pending_out_events.load(Ordering::SeqCst);
        while cur > 0 {
            match self.pending_out_events.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }

    pub fn send_cmd(&self, cmd: WorkerInboundCmd) -> bool {
        if self.terminated.load(Ordering::SeqCst) {
            return false;
        }
        let tracks_pending = !matches!(cmd, WorkerInboundCmd::Terminate);
        let cmd_bytes = if tracks_pending {
            cmd.approx_bytes()
        } else {
            0
        };
        if tracks_pending {
            if !try_reserve_bytes(&self.inbound_bytes, cmd_bytes, MAX_CHANNEL_BYTES) {
                return false;
            }
            self.pending_cmds.fetch_add(1, Ordering::SeqCst);
        }
        let ok = self.cmd_tx.try_send(cmd).is_ok();
        if ok {
            (self.worker_waker)();
        } else if tracks_pending {
            self.pending_cmds.fetch_sub(1, Ordering::SeqCst);
            release_bytes(&self.inbound_bytes, cmd_bytes);
        }
        ok
    }

    pub fn terminate_now(&self) {
        self.terminated.store(true, Ordering::SeqCst);
        self.closing.store(true, Ordering::SeqCst);
        (self.terminate_fn)();
        // Atomically discard all pending outbound events not yet popped onto
        // the parent realm (HTML §10.2.3.1 terminate a worker).
        if let Ok(rx) = self.evt_rx.lock() {
            while rx.try_recv().is_ok() {}
        }
        if let Ok(mut staging) = self.parent_staging.lock() {
            staging.clear();
        }
        self.worker_busy.store(false, Ordering::SeqCst);
        self.pending_cmds.store(0, Ordering::SeqCst);
        self.pending_out_events.store(0, Ordering::SeqCst);
        self.inbound_bytes.store(0, Ordering::SeqCst);
        self.outbound_bytes.store(0, Ordering::SeqCst);
    }
}

pub trait WorkerHost: Send + Sync {
    fn spawn_worker(&self, spec: WorkerSpawnSpec) -> Result<Arc<ThreadedWorkerControl>, String>;
}

pub type WorkerHostSlot = Arc<dyn WorkerHost>;

// ============================================================================
// Convenience OpState Accessors for WebIDL Callbacks
// ============================================================================

pub fn with_realm_bridge<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&RealmBridgeState) -> R,
) -> Option<R> {
    crate::webidl::with_op_state_from_scope(scope, |cell| {
        let st = cell.try_borrow().ok()?;
        let bridge = st.try_borrow::<RealmBridgeState>()?;
        Some(f(bridge))
    })
    .flatten()
}

pub fn blob_registry_insert_for_context(
    scope: &v8::PinScope<'_, '_>,
    url: &str,
    bytes: impl Into<Arc<[u8]>>,
    mime: &str,
    origin: &str,
    partition_key: &str,
) -> bool {
    blob_registry_insert_with_owner(scope, url, bytes, mime, origin, partition_key, "")
}

pub fn blob_registry_insert_with_owner(
    scope: &v8::PinScope<'_, '_>,
    url: &str,
    bytes: impl Into<Arc<[u8]>>,
    mime: &str,
    origin: &str,
    partition_key: &str,
    owner_id: &str,
) -> bool {
    with_realm_bridge(scope, |bridge| {
        bridge.origin_ctx.blobs.insert_with_owner(
            url.to_string(),
            bytes,
            mime.to_string(),
            origin.to_string(),
            partition_key.to_string(),
            owner_id.to_string(),
        )
    })
    .unwrap_or(false)
}

pub fn blob_registry_get_any_partition(
    scope: &v8::PinScope<'_, '_>,
    url: &str,
) -> Option<SharedBlobEntry> {
    with_realm_bridge(scope, |bridge| bridge.origin_ctx.blobs.get(url)).flatten()
}

pub fn blob_registry_remove_by_owner(scope: &v8::PinScope<'_, '_>, owner_id: &str) -> Vec<String> {
    with_realm_bridge(scope, |bridge| {
        bridge.origin_ctx.blobs.remove_by_owner(owner_id)
    })
    .unwrap_or_default()
}

pub fn blob_registry_get_for_context(
    scope: &v8::PinScope<'_, '_>,
    url: &str,
    caller_origin: &str,
    caller_part: &str,
) -> Option<SharedBlobEntry> {
    with_realm_bridge(scope, |bridge| {
        bridge
            .origin_ctx
            .blobs
            .get_for_context(url, caller_origin, caller_part)
    })
    .flatten()
}

pub fn blob_registry_remove_for_context(
    scope: &v8::PinScope<'_, '_>,
    url: &str,
    caller_origin: &str,
    caller_part: &str,
) -> bool {
    with_realm_bridge(scope, |bridge| {
        bridge
            .origin_ctx
            .blobs
            .remove_for_context(url, caller_origin, caller_part)
    })
    .unwrap_or(false)
}

pub fn shared_opfs_of(scope: &v8::PinScope<'_, '_>) -> Option<SharedOpfsStore> {
    with_realm_bridge(scope, |bridge| bridge.origin_ctx.opfs.clone())
}

pub fn worker_host_of(scope: &v8::PinScope<'_, '_>) -> Option<WorkerHostSlot> {
    crate::webidl::with_op_state_from_scope(scope, |cell| {
        let st = cell.try_borrow().ok()?;
        st.try_borrow::<WorkerHostSlot>().cloned()
    })
    .flatten()
}

pub fn realm_waker_of(scope: &v8::PinScope<'_, '_>) -> Option<RealmWaker> {
    with_realm_bridge(scope, |bridge| bridge.current_waker()).flatten()
}

pub fn has_realm_bridge(scope: &v8::PinScope<'_, '_>) -> bool {
    with_realm_bridge(scope, |_| ()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker_wire::{WireNode, WireVal};

    fn make_payload_bytes(len: usize) -> WirePayload {
        let buf: Arc<[u8]> = vec![0xABu8; len].into();
        WirePayload {
            nodes: vec![WireNode::ArrayBuffer(buf)],
            root: WireVal::Node(0),
            ports: Vec::new(),
            stream_ports: Vec::new(),
        }
    }

    #[test]
    fn round56_blob_registry_rejects_oversized_entry_and_enforces_context_isolation() {
        let reg = SharedBlobRegistry::new();
        assert!(reg.insert_with_partition(
            "blob:https://a.test/1".to_string(),
            vec![1u8, 2, 3],
            "text/plain".to_string(),
            "https://a.test".to_string(),
            "https://a.test".to_string(),
        ));

        // Single blob exceeding MAX_BLOB_TOTAL_BYTES is rejected WITHOUT evicting
        // existing healthy entries.
        let oversized = vec![0u8; MAX_BLOB_TOTAL_BYTES + 1];
        assert!(!reg.insert_with_partition(
            "blob:https://a.test/huge".to_string(),
            oversized,
            "application/octet-stream".to_string(),
            "https://a.test".to_string(),
            "https://a.test".to_string(),
        ));
        assert!(
            reg.get_for_context("blob:https://a.test/1", "https://a.test", "https://a.test")
                .is_some()
        );

        // Cross-origin and cross-partition callers are rejected for both get and remove.
        assert!(
            reg.get_for_context("blob:https://a.test/1", "https://b.test", "https://b.test")
                .is_none()
        );
        assert!(
            reg.get_for_context(
                "blob:https://a.test/1",
                "https://a.test",
                "https://other-top.test"
            )
            .is_none()
        );
        assert!(
            reg.get_for_context("blob:https://a.test/1", "null", "opaque:worker:1")
                .is_none()
        );
        assert!(!reg.remove_for_context(
            "blob:https://a.test/1",
            "https://b.test",
            "https://b.test"
        ));
        assert!(!reg.remove_for_context("blob:https://a.test/1", "null", "opaque:worker:1"));

        // Opaque partition isolation: two opaque realms ("null") with distinct
        // `opaque:` keys cannot read each other's blobs, nor can an unpartitioned
        // caller read an opaque worker's blob.
        assert!(reg.insert_with_partition(
            "blob:null/opaque-1".to_string(),
            vec![9u8],
            "text/javascript".to_string(),
            "null".to_string(),
            "opaque:worker:1".to_string(),
        ));
        assert!(
            reg.get_for_context("blob:null/opaque-1", "null", "opaque:worker:2")
                .is_none()
        );
        assert!(
            reg.get_for_context("blob:null/opaque-1", "null", "")
                .is_none()
        );
        assert!(
            reg.get_for_context("blob:null/opaque-1", "null", "opaque:worker:1")
                .is_some()
        );

        // Same-origin + same-partition revoke succeeds.
        assert!(reg.remove_for_context(
            "blob:https://a.test/1",
            "https://a.test",
            "https://a.test"
        ));
        assert!(reg.get("blob:https://a.test/1").is_none());
    }

    #[test]
    fn round56_opfs_store_enforces_origin_dir_file_and_byte_quotas() {
        let store = SharedOpfsStore::new();

        // Origin count quota (MAX_OPFS_ORIGINS = 64).
        for i in 0..MAX_OPFS_ORIGINS {
            assert!(store.ensure_origin(&format!("https://o{i}.test")));
        }
        assert!(!store.ensure_origin("https://overflow.test"));

        // Byte quota and reclamation via overwrite, remove_file, and remove_subtree.
        let origin = "https://o0.test";
        let half = MAX_OPFS_BYTES_PER_ORIGIN / 2;
        let big: Arc<[u8]> = vec![7u8; half].into();
        let res1 = store
            .with_origin_write(origin, |d| d.insert_file("a.bin".to_string(), big.clone()))
            .unwrap();
        assert!(res1.is_ok());
        let res2 = store
            .with_origin_write(origin, |d| {
                d.insert_file("dir/b.bin".to_string(), big.clone())
            })
            .unwrap();
        assert!(res2.is_ok());

        // Adding 1 more byte overflows MAX_OPFS_BYTES_PER_ORIGIN.
        let overflow = store
            .with_origin_write(origin, |d| {
                d.insert_file("c.bin".to_string(), Arc::from(&[1u8][..]))
            })
            .unwrap();
        assert!(overflow.is_err());

        // Overwriting a.bin with a tiny slice reclaims space.
        let shrink = store
            .with_origin_write(origin, |d| {
                d.insert_file("a.bin".to_string(), Arc::from(&[1u8, 2][..]))
            })
            .unwrap();
        assert!(shrink.is_ok());

        // Removing subtree reclaims dir/b.bin bytes cleanly.
        store.with_origin_write(origin, |d| {
            d.insert_dir("dir".to_string()).unwrap();
            d.remove_subtree("dir", "dir/");
            assert_eq!(d.total_bytes, 2);
            assert!(d.remove_file("a.bin"));
            assert_eq!(d.total_bytes, 0);
        });
    }

    #[test]
    fn round56_bounded_port_and_broadcast_channels_drop_overflow_and_preserve_close() {
        // 1. MessagePort pipe: flooding past MAX_CHANNEL_MESSAGES never blocks,
        //    send_close() still delivers Close via atomic flag even when full,
        //    and drain_packets() reclaims queued_bytes.
        let (a, b) = CrossThreadPortEndpoint::new_entangled_pair();
        let mut accepted = 0usize;
        for _ in 0..(MAX_CHANNEL_MESSAGES + 64) {
            if a.send_message(WirePayload {
                nodes: Vec::new(),
                root: WireVal::Number(1.0),
                ports: Vec::new(),
                stream_ports: Vec::new(),
            }) {
                accepted += 1;
            }
        }
        assert_eq!(accepted, MAX_CHANNEL_MESSAGES);
        // Channel is now completely full; send_close() must still reach peer B.
        a.send_close();
        let drained = b.drain_packets();
        assert_eq!(drained.len(), MAX_CHANNEL_MESSAGES + 1);
        assert!(matches!(drained.last(), Some(CrossThreadPortPacket::Close)));
        assert_eq!(b.my_queued_bytes.load(Ordering::Relaxed), 0);

        // 2. BroadcastChannel bus: byte ceiling drops oversized bursts without
        //    blocking and drain_packets() frees capacity for subsequent posts.
        let bus = SharedBroadcastBus::new();
        let sender = bus.attach_realm();
        let recv = bus.attach_realm();
        bus.subscribe_bucket(recv.realm_id, "origin|ch");
        let chunk = make_payload_bytes(8 * 1024 * 1024); // 8 MiB
        for _ in 0..16 {
            bus.publish(sender.realm_id, "origin|ch", "https://a.test", &chunk);
        }
        let first_batch = recv.drain_packets();
        assert!(!first_batch.is_empty());
        assert!(first_batch.len() <= MAX_CHANNEL_BYTES / (8 * 1024 * 1024));
        assert_eq!(recv.queued_bytes.load(Ordering::Relaxed), 0);

        // After draining, fresh messages flow again.
        bus.publish(sender.realm_id, "origin|ch", "https://a.test", &chunk);
        assert_eq!(recv.drain_packets().len(), 1);
    }

    #[test]
    fn round65_threaded_worker_control_enforces_channel_byte_budget() {
        let (cmd_tx, cmd_rx) = mpsc::sync_channel(MAX_CHANNEL_MESSAGES);
        let (_evt_tx, evt_rx) = mpsc::sync_channel(MAX_CHANNEL_MESSAGES);
        let ctrl = ThreadedWorkerControl {
            wid: "w-r65".to_string(),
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
            terminate_fn: Arc::new(|| {}),
        };
        let mut accepted = 0usize;
        for _ in 0..16 {
            let payload = make_payload_bytes(16 * 1024 * 1024); // 16 MiB
            if ctrl.send_cmd(WorkerInboundCmd::PostMessage(payload)) {
                accepted += 1;
            }
        }
        assert!((1..=MAX_CHANNEL_BYTES / (16 * 1024 * 1024)).contains(&accepted));
        assert!(ctrl.inbound_bytes.load(Ordering::Relaxed) <= MAX_CHANNEL_BYTES);

        // Draining releases inbound_bytes so fresh commands fit again.
        while let Ok(cmd) = cmd_rx.try_recv() {
            release_bytes(&ctrl.inbound_bytes, cmd.approx_bytes());
        }
        assert_eq!(ctrl.inbound_bytes.load(Ordering::Relaxed), 0);
        assert!(ctrl.send_cmd(WorkerInboundCmd::PostMessage(make_payload_bytes(1024))));
        ctrl.terminate_now();
        assert_eq!(ctrl.inbound_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(ctrl.outbound_bytes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn blob_access_fail_closed_metadata_caps_and_bc_bucket_key_cap() {
        // Empty caller origin or empty caller partition against a partitioned
        // entry must fail closed (cannot bypass origin/partition isolation).
        assert!(!blob_access_allowed(
            "https://a.test",
            "https://a.test",
            "",
            "https://a.test"
        ));
        assert!(!blob_access_allowed(
            "https://a.test",
            "https://top-a.test",
            "https://a.test",
            ""
        ));
        assert!(blob_access_allowed(
            "https://a.test",
            "",
            "https://a.test",
            ""
        ));
        assert!(blob_access_allowed(
            "https://a.test",
            "https://a.test",
            "https://a.test",
            "https://a.test"
        ));

        // Oversized metadata (mime/url) is rejected without polluting the registry.
        let reg = SharedBlobRegistry::new();
        assert!(!reg.insert_with_partition(
            "blob:https://a.test/bigmime".to_string(),
            vec![1u8],
            "x".repeat(MAX_BLOB_META_BYTES + 1),
            "https://a.test".to_string(),
            "https://a.test".to_string(),
        ));
        assert!(reg.is_empty());

        // Entry-count FIFO cap (MAX_BLOB_ENTRIES = 512) bounds table size.
        for i in 0..(MAX_BLOB_ENTRIES + 32) {
            assert!(reg.insert_with_partition(
                format!("blob:https://a.test/{i}"),
                vec![0u8; 8],
                "text/plain".to_string(),
                "https://a.test".to_string(),
                "https://a.test".to_string(),
            ));
        }
        assert_eq!(reg.len(), MAX_BLOB_ENTRIES);
        assert!(
            reg.get_for_context("blob:https://a.test/0", "https://a.test", "https://a.test")
                .is_none()
        );

        // Oversized BroadcastChannel bucket key (> 64 KiB) is dropped cleanly.
        let bus = SharedBroadcastBus::new();
        let sender = bus.attach_realm();
        let recv = bus.attach_realm();
        let huge_key = "k".repeat(MAX_BC_BUCKET_KEY_BYTES + 1);
        bus.subscribe_bucket(recv.realm_id, &huge_key);
        assert!(!bus.has_remote_subscribers(sender.realm_id, &huge_key));
    }

    #[test]
    fn closed_and_drained_reaping_preserves_buffered_events_and_enforces_cap() {
        let mut live_txs = Vec::new();
        let mut make_ctrl =
            |wid: &str, closing: bool, busy: bool, pending: usize, drop_tx: bool| {
                let (cmd_tx, _cmd_rx) = mpsc::sync_channel(4);
                let (evt_tx, evt_rx) = mpsc::sync_channel(4);
                if drop_tx {
                    drop(evt_tx);
                } else {
                    live_txs.push(evt_tx);
                }
                Arc::new(ThreadedWorkerControl {
                    wid: wid.to_string(),
                    terminated: Arc::new(AtomicBool::new(false)),
                    closing: Arc::new(AtomicBool::new(closing)),
                    worker_busy: Arc::new(AtomicBool::new(busy)),
                    pending_cmds: Arc::new(AtomicUsize::new(0)),
                    pending_out_events: Arc::new(AtomicUsize::new(pending)),
                    inbound_bytes: Arc::new(AtomicUsize::new(0)),
                    outbound_bytes: Arc::new(AtomicUsize::new(0)),
                    cmd_tx,
                    evt_rx: Mutex::new(evt_rx),
                    parent_staging: Mutex::new(VecDeque::new()),
                    worker_waker: Arc::new(|| {}),
                    terminate_fn: Arc::new(|| {}),
                })
            };

        // Still running / connected / busy / pending -> NOT closed_and_drained.
        assert!(!make_ctrl("open", false, false, 0, true).is_closed_and_drained());
        assert!(!make_ctrl("busy", true, true, 0, true).is_closed_and_drained());
        assert!(!make_ctrl("pending", true, false, 1, true).is_closed_and_drained());
        assert!(!make_ctrl("connected", true, false, 0, false).is_closed_and_drained());
        // Closed + idle + pending == 0 + staging empty + disconnected -> closed_and_drained.
        assert!(make_ctrl("dead", true, false, 0, true).is_closed_and_drained());

        // RealmBridgeState reaps dead workers before enforcing MAX_CHILD_WORKERS_PER_REALM
        // and returns false once genuinely full of live workers.
        let bridge = RealmBridgeState::new(SharedOriginContext::new());
        for i in 0..MAX_CHILD_WORKERS_PER_REALM {
            let c = make_ctrl(&format!("dead-{i}"), true, false, 0, true);
            assert!(bridge.register_child_worker(c));
        }
        // Adding a live worker reaps all 256 dead entries and succeeds.
        assert!(bridge.register_child_worker(make_ctrl("live-0", false, false, 0, false)));
        assert_eq!(bridge.child_worker_count(), 1);
        for i in 1..MAX_CHILD_WORKERS_PER_REALM {
            assert!(bridge.register_child_worker(make_ctrl(
                &format!("live-{i}"),
                false,
                false,
                0,
                false
            )));
        }
        assert!(!bridge.register_child_worker(make_ctrl("overflow", false, false, 0, false)));
    }
}
