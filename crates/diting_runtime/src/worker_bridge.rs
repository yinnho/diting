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

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};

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

#[derive(Clone, Debug)]
pub struct SharedBlobEntry {
    pub bytes: Arc<[u8]>,
    pub mime: String,
    pub origin: String,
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

    pub fn insert(&self, url: String, bytes: impl Into<Arc<[u8]>>, mime: String, origin: String) {
        let bytes: Arc<[u8]> = bytes.into();
        let entry_len = bytes.len();
        let Ok(mut g) = self.inner.write() else {
            return;
        };
        if let Some(prev) = g.entries.remove(&url) {
            g.total_bytes = g.total_bytes.saturating_sub(prev.bytes.len());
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
                g.total_bytes = g.total_bytes.saturating_sub(evicted.bytes.len());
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
            },
        );
    }

    pub fn get(&self, url: &str) -> Option<SharedBlobEntry> {
        let key = strip_blob_fragment(url);
        self.inner.read().ok()?.entries.get(key).cloned()
    }

    pub fn remove(&self, url: &str) -> bool {
        let Ok(mut g) = self.inner.write() else {
            return false;
        };
        if let Some(prev) = g.entries.remove(url) {
            g.total_bytes = g.total_bytes.saturating_sub(prev.bytes.len());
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
    let rest = blob_url
        .strip_prefix("blob:")
        .or_else(|| blob_url.strip_prefix("BLOB:"))
        .unwrap_or("");
    if rest.starts_with("null/") || rest == "null" {
        return "null".to_string();
    }
    url::Url::parse(rest)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "null".to_string())
}

// ============================================================================
// 2. Shared Origin Private File System (OPFS) Store
// ============================================================================

#[derive(Default)]
pub struct OriginOpfsData {
    pub dirs: HashSet<String>,
    pub files: HashMap<String, Arc<[u8]>>,
}

impl OriginOpfsData {
    fn new_with_root() -> Self {
        let mut dirs = HashSet::new();
        dirs.insert(String::new());
        Self {
            dirs,
            files: HashMap::new(),
        }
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

    pub fn ensure_origin(&self, origin: &str) {
        if let Ok(mut g) = self.inner.write() {
            g.entry(origin.to_string())
                .or_insert_with(OriginOpfsData::new_with_root);
        }
    }

    pub fn with_origin_read<R>(
        &self,
        origin: &str,
        f: impl FnOnce(&OriginOpfsData) -> R,
    ) -> Option<R> {
        self.ensure_origin(origin);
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
        let data = g
            .entry(origin.to_string())
            .or_insert_with(OriginOpfsData::new_with_root);
        Some(f(data))
    }
}

// ============================================================================
// 3. Cross-Isolate BroadcastChannel Pub/Sub Bus
// ============================================================================

pub struct BroadcastPacket {
    pub bucket_key: String,
    pub sender_origin: String,
    pub payload: WirePayload,
}

struct BroadcastSubscriber {
    tx: mpsc::Sender<BroadcastPacket>,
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
    pub waker: Arc<Mutex<Option<RealmWaker>>>,
    bus: SharedBroadcastBus,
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
        let (tx, rx) = mpsc::channel();
        let waker = Arc::new(Mutex::new(None));
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.insert(
                realm_id,
                BroadcastSubscriber {
                    tx,
                    waker: waker.clone(),
                    buckets: HashMap::new(),
                },
            );
        }
        Arc::new(RealmBroadcastEndpoint {
            realm_id,
            rx: Mutex::new(rx),
            waker,
            bus: self.clone(),
        })
    }

    pub fn subscribe_bucket(&self, realm_id: u64, bucket_key: &str) {
        if let Ok(mut subs) = self.subscribers.lock() {
            if let Some(sub) = subs.get_mut(&realm_id) {
                *sub.buckets.entry(bucket_key.to_string()).or_insert(0) += 1;
            }
        }
    }

    pub fn unsubscribe_bucket(&self, realm_id: u64, bucket_key: &str) {
        if let Ok(mut subs) = self.subscribers.lock() {
            if let Some(sub) = subs.get_mut(&realm_id) {
                if let Some(cnt) = sub.buckets.get_mut(bucket_key) {
                    *cnt = cnt.saturating_sub(1);
                    if *cnt == 0 {
                        sub.buckets.remove(bucket_key);
                    }
                }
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
        let targets: Vec<(mpsc::Sender<BroadcastPacket>, Option<RealmWaker>)> = {
            let Ok(subs) = self.subscribers.lock() else {
                return;
            };
            subs.iter()
                .filter(|(&rid, sub)| {
                    rid != sender_realm_id && sub.buckets.get(bucket_key).copied().unwrap_or(0) > 0
                })
                .map(|(_, sub)| {
                    let w = sub.waker.lock().ok().and_then(|g| g.clone());
                    (sub.tx.clone(), w)
                })
                .collect()
        };
        for (tx, waker) in targets {
            if let Some(cloned) = payload.try_clone_without_ports() {
                let _ = tx.send(BroadcastPacket {
                    bucket_key: bucket_key.to_string(),
                    sender_origin: sender_origin.to_string(),
                    payload: cloned,
                });
                if let Some(w) = waker {
                    w();
                }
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
    pub tx: mpsc::Sender<CrossThreadPortPacket>,
    pub rx: Mutex<mpsc::Receiver<CrossThreadPortPacket>>,
    pub my_waker: Arc<Mutex<Option<RealmWaker>>>,
    pub peer_waker: Arc<Mutex<Option<RealmWaker>>>,
    pub peer_closed: Arc<AtomicBool>,
    pub initial_queue: Mutex<Vec<WirePayload>>,
}

impl CrossThreadPortEndpoint {
    pub fn new_entangled_pair() -> (Arc<Self>, Arc<Self>) {
        let (tx_ab, rx_ba) = mpsc::channel();
        let (tx_ba, rx_ab) = mpsc::channel();
        let waker_a = Arc::new(Mutex::new(None));
        let waker_b = Arc::new(Mutex::new(None));
        let closed_a = Arc::new(AtomicBool::new(false));
        let closed_b = Arc::new(AtomicBool::new(false));

        let end_a = Arc::new(Self {
            tx: tx_ab,
            rx: Mutex::new(rx_ab),
            my_waker: waker_a.clone(),
            peer_waker: waker_b.clone(),
            peer_closed: closed_b,
            initial_queue: Mutex::new(Vec::new()),
        });
        let end_b = Arc::new(Self {
            tx: tx_ba,
            rx: Mutex::new(rx_ba),
            my_waker: waker_b,
            peer_waker: waker_a,
            peer_closed: closed_a,
            initial_queue: Mutex::new(Vec::new()),
        });
        (end_a, end_b)
    }

    pub fn bind_realm_waker(&self, waker: Option<RealmWaker>) {
        if let Ok(mut g) = self.my_waker.lock() {
            *g = waker;
        }
    }

    pub fn send_message(&self, payload: WirePayload) {
        if self
            .tx
            .send(CrossThreadPortPacket::Message(payload))
            .is_ok()
        {
            self.wake_peer();
        }
    }

    pub fn send_close(&self) {
        let _ = self.tx.send(CrossThreadPortPacket::Close);
        self.wake_peer();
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
        }
    }
}

/// Per-Isolate bridge state stored in `OpState` so WebIDL callbacks can wake
/// the owning event loop and poll cross-thread channels.
pub struct RealmBridgeState {
    pub origin_ctx: SharedOriginContext,
    pub broadcast_ep: Arc<RealmBroadcastEndpoint>,
    pub waker: Arc<Mutex<Option<RealmWaker>>>,
    pub remote_ports: Mutex<HashMap<u64, Arc<CrossThreadPortEndpoint>>>,
    pub child_workers: Mutex<HashMap<String, Arc<ThreadedWorkerControl>>>,
}

static NEXT_PORT_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

impl RealmBridgeState {
    pub fn new(origin_ctx: SharedOriginContext) -> Self {
        let broadcast_ep = origin_ctx.broadcast.attach_realm();
        let waker = broadcast_ep.waker.clone();
        Self {
            origin_ctx,
            broadcast_ep,
            waker,
            remote_ports: Mutex::new(HashMap::new()),
            child_workers: Mutex::new(HashMap::new()),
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

    pub fn register_remote_port(&self, ep: Arc<CrossThreadPortEndpoint>) -> u64 {
        let id = NEXT_PORT_BRIDGE_ID.fetch_add(1, Ordering::Relaxed);
        ep.bind_realm_waker(self.current_waker());
        if let Ok(mut g) = self.remote_ports.lock() {
            g.insert(id, ep);
        }
        id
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

    pub fn register_child_worker(&self, ctrl: Arc<ThreadedWorkerControl>) {
        if let Ok(mut g) = self.child_workers.lock() {
            g.insert(ctrl.wid.clone(), ctrl);
        }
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

    pub fn close_all_remote_ports(&self) {
        let ports: Vec<Arc<CrossThreadPortEndpoint>> = match self.remote_ports.lock() {
            Ok(mut g) => g.drain().map(|(_, ep)| ep).collect(),
            Err(_) => Vec::new(),
        };
        for ep in ports {
            ep.bind_realm_waker(None);
            ep.send_close();
        }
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
    pub csp_blocked: bool,
    pub navigator: WorkerNavigatorInit,
    pub snapshotted_blob: Option<SharedBlobEntry>,
    pub nesting_depth: u32,
    pub parent_waker: Option<RealmWaker>,
}

pub enum WorkerInboundCmd {
    PostMessage(WirePayload),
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

pub enum WorkerOutboundEvent {
    Message(WirePayload),
    RuntimeError {
        message: String,
        filename: String,
        lineno: i32,
        colno: i32,
    },
    BootstrapError,
}

pub struct ThreadedWorkerControl {
    pub wid: String,
    pub terminated: Arc<AtomicBool>,
    pub closing: Arc<AtomicBool>,
    pub worker_busy: Arc<AtomicBool>,
    pub pending_cmds: Arc<AtomicUsize>,
    pub pending_out_events: Arc<AtomicUsize>,
    pub cmd_tx: mpsc::Sender<WorkerInboundCmd>,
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
        if tracks_pending {
            self.pending_cmds.fetch_add(1, Ordering::SeqCst);
        }
        let ok = self.cmd_tx.send(cmd).is_ok();
        if ok {
            (self.worker_waker)();
        } else if tracks_pending {
            self.pending_cmds.fetch_sub(1, Ordering::SeqCst);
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
    scope: &v8::Isolate,
    f: impl FnOnce(&RealmBridgeState) -> R,
) -> Option<R> {
    crate::webidl::with_op_state(scope, |cell| {
        let st = cell.try_borrow().ok()?;
        let bridge = st.try_borrow::<RealmBridgeState>()?;
        Some(f(bridge))
    })
    .flatten()
}

pub fn blob_registry_insert(
    scope: &v8::Isolate,
    url: &str,
    bytes: impl Into<Arc<[u8]>>,
    mime: &str,
) {
    let origin = extract_blob_url_origin(url);
    let _ = with_realm_bridge(scope, |bridge| {
        bridge
            .origin_ctx
            .blobs
            .insert(url.to_string(), bytes, mime.to_string(), origin);
    });
}

pub fn blob_registry_get(scope: &v8::Isolate, url: &str) -> Option<SharedBlobEntry> {
    with_realm_bridge(scope, |bridge| bridge.origin_ctx.blobs.get(url)).flatten()
}

pub fn blob_registry_remove(scope: &v8::Isolate, url: &str) -> bool {
    with_realm_bridge(scope, |bridge| bridge.origin_ctx.blobs.remove(url)).unwrap_or(false)
}

pub fn shared_opfs_of(scope: &v8::Isolate) -> Option<SharedOpfsStore> {
    with_realm_bridge(scope, |bridge| bridge.origin_ctx.opfs.clone())
}

pub fn worker_host_of(scope: &v8::Isolate) -> Option<WorkerHostSlot> {
    crate::webidl::with_op_state(scope, |cell| {
        let st = cell.try_borrow().ok()?;
        st.try_borrow::<WorkerHostSlot>().cloned()
    })
    .flatten()
}

pub fn realm_waker_of(scope: &v8::Isolate) -> Option<RealmWaker> {
    with_realm_bridge(scope, |bridge| bridge.current_waker()).flatten()
}

pub fn has_realm_bridge(scope: &v8::Isolate) -> bool {
    with_realm_bridge(scope, |_| ()).is_some()
}
