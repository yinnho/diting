// web 存储与字节仓：localStorage 持久化 + cookie 双 op + blob 注册 + 图片字节 — split out of the god file (ratchet, #75).

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::sync::PoisonError;

use diting_ops::diting_op;
use diting_runtime::state::OpState;

#[cfg(feature = "screenshot")]
use super::JsState;
use super::SharedState;

fn truncate_utf8(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s[..cut].to_string()
}

/// Record a local fetch failure (such as fetching a revoked `blob:` URL) into
/// `js_network_events` so CDP observers receive `Network.requestWillBeSent` +
/// `Network.loadingFailed` matching Chromium.
#[diting_op]
pub(super) fn op_fetch_record_failure(
    state: &OpState,
    #[string] url: String,
    #[string] method: String,
    #[string] reason: String,
) {
    let url = truncate_utf8(url, 8 * 1024);
    let method = truncate_utf8(method, 64);
    let reason = truncate_utf8(reason, 1024);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let shared = state.borrow::<SharedState>().clone();
    let mut gs = shared.borrow_mut();
    const MAX_JS_NETWORK_EVENTS: usize = 4096;
    if gs.js_network_events.len() >= MAX_JS_NETWORK_EVENTS {
        gs.js_network_events.remove(0);
    }
    let seq = gs.js_network_events.len() + 1;
    gs.js_network_events.push(super::JsNetworkEvent {
        request_id: format!("local-fail-{seq}-{}", (now * 1000.0) as u64),
        url: url.clone(),
        method,
        status: 0,
        response_headers: HashMap::new(),
        request_headers: HashMap::new(),
        body_size: 0,
        timestamp: now,
        started: now,
        error: Some(reason),
        failure: Some(diting_net::NetFailure::Other),
        final_url: url,
        redirects: Vec::new(),
        post_data: None,
    });
}

#[cfg(feature = "screenshot")]
const IMAGE_TABLE_CAP: usize = 64;
#[cfg(feature = "screenshot")]
const IMAGE_TABLE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Insert a fetched image body into [`JsState::image_bytes`] (FIFO eviction
/// at the entry-count and total-byte caps) and drop `layout_cache`:
/// placeholder boxes and real intrinsic sizes can reflow differently, so
/// memoized geometry from the pre-fetch run must not survive the insert.
#[cfg(feature = "screenshot")]
pub fn store_image_bytes(gs: &mut JsState, url: String, bytes: Vec<u8>) {
    store_image_bytes_with_limits(gs, url, bytes, IMAGE_TABLE_CAP, IMAGE_TABLE_MAX_BYTES);
}

#[cfg(feature = "screenshot")]
fn store_image_bytes_with_limits(
    gs: &mut JsState,
    url: String,
    bytes: Vec<u8>,
    max_entries: usize,
    max_total_bytes: usize,
) {
    let new_bytes = bytes.len();
    if max_entries == 0 || max_total_bytes == 0 || new_bytes > max_total_bytes {
        return;
    }
    {
        let mut map = gs.image_bytes.borrow_mut();
        if map.contains_key(&url) {
            return;
        }
        let mut order = gs.image_order.borrow_mut();
        let mut total_bytes: usize = map
            .values()
            .map(|v| v.len())
            .fold(0usize, usize::saturating_add);
        while map.len() >= max_entries || total_bytes.saturating_add(new_bytes) > max_total_bytes {
            let Some(oldest) = order.pop_front() else {
                map.clear();
                break;
            };
            if let Some(removed) = map.remove(&oldest) {
                total_bytes = total_bytes.saturating_sub(removed.len());
            }
        }
        map.insert(url.clone(), std::sync::Arc::new(bytes));
        order.push_back(url);
    }
    gs.drop_layout();
}

fn resolve_same_origin_cookie_url(realm_url_str: &str, doc_url_str: &str) -> Option<url::Url> {
    let realm = url::Url::parse(realm_url_str).ok()?;
    let trimmed = doc_url_str.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("about:blank")
        || trimmed.eq_ignore_ascii_case("about:srcdoc")
    {
        return Some(realm);
    }
    let cand = url::Url::parse(trimmed).ok()?;
    if cand.origin() == realm.origin() {
        Some(cand)
    } else {
        None
    }
}

#[diting_op]
#[string]
pub(super) fn op_get_cookies(state: &OpState) -> String {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let jar = match &gs.cookie_jar {
        Some(j) => j,
        None => return String::new(),
    };
    let url = match url::Url::parse(&gs.document.url()) {
        Ok(u) => u,
        Err(_) => return String::new(),
    };
    jar.get_js_visible_cookies(&url)
}

#[diting_op]
#[string]
pub(super) fn op_get_cookies_for(state: &OpState, #[string] doc_url: &str) -> String {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let jar = match &gs.cookie_jar {
        Some(j) => j,
        None => return String::new(),
    };
    let Some(url) = resolve_same_origin_cookie_url(&gs.document.url(), doc_url) else {
        return String::new();
    };
    jar.get_js_visible_cookies(&url)
}

#[diting_op]
pub(super) fn op_set_cookie(state: &OpState, #[string] cookie_str: &str) {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let jar = match &gs.cookie_jar {
        Some(j) => j,
        None => return,
    };
    let url = match url::Url::parse(&gs.document.url()) {
        Ok(u) => u,
        Err(_) => return,
    };
    jar.set_cookie_from_js(cookie_str, &url);
}

#[diting_op]
pub(super) fn op_set_cookie_for(
    state: &OpState,
    #[string] doc_url: &str,
    #[string] cookie_str: &str,
) {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let jar = match &gs.cookie_jar {
        Some(j) => j,
        None => return,
    };
    let Some(url) = resolve_same_origin_cookie_url(&gs.document.url(), doc_url) else {
        return;
    };
    jar.set_cookie_from_js(cookie_str, &url);
}

// localStorage persistence (obscura#629 class): the bootstrap store is a
// plain JS map, so logins/flags a page keeps in localStorage died with the
// process. The store now loads through op_storage_read on first access and
// applies per-key mutations through op_storage_write; the authoritative copy
// lives in this process-global map, mirrored (by a debounced background
// flusher, see flush_local_storage_now) to one JSON file per origin
// under DITING_STORAGE_DIR (falling back to the cookie store dir). Mutation
// writes, not whole-object snapshots, keep same-origin realms from clobbering
// each other. sessionStorage deliberately stays memory-only — per-tab
// lifetime is the spec'd behavior. Both locks recover from poison (#336):
// they are process-wide, and the guarded sections are single insert/get calls.
/// Global cap on distinct origins retained in-memory per process-wide storage
/// table (`LOCAL_STORAGE` / `IDB_STORAGE`), with LRU eviction keeping active
/// origins resident while bounding multi-origin memory growth.
const MAX_STORAGE_ORIGINS: usize = 64;
/// Global total-byte cap across all in-memory origins per table (64 MiB),
/// still allowing any single active origin up to `MAX_ORIGIN_STORAGE_BYTES`.
const MAX_TOTAL_STORAGE_BYTES: usize = 64 * 1024 * 1024;
/// Cap on `*_LOADED` disk-probe sets so visiting thousands of empty origins
/// cannot accumulate unbounded origin strings in memory.
const MAX_STORAGE_LOADED: usize = MAX_STORAGE_ORIGINS * 4;

struct StorageBucket {
    entries: HashMap<String, String>,
    bytes: usize,
    last_used: u64,
}

type EvictedOrigins = Vec<(String, HashMap<String, String>)>;

pub(super) struct OriginStorageCache {
    buckets: HashMap<String, StorageBucket>,
    total_bytes: usize,
    tick: u64,
    max_origins: usize,
    max_total_bytes: usize,
}

impl OriginStorageCache {
    fn new() -> Self {
        Self::with_limits(MAX_STORAGE_ORIGINS, MAX_TOTAL_STORAGE_BYTES)
    }

    fn with_limits(max_origins: usize, max_total_bytes: usize) -> Self {
        Self {
            buckets: HashMap::new(),
            total_bytes: 0,
            tick: 0,
            max_origins,
            max_total_bytes,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get_touch(&mut self, key: &str) -> Option<&HashMap<String, String>> {
        let tick = self.next_tick();
        let bucket = self.buckets.get_mut(key)?;
        bucket.last_used = tick;
        Some(&bucket.entries)
    }

    fn get(&self, key: &str) -> Option<&HashMap<String, String>> {
        self.buckets.get(key).map(|b| &b.entries)
    }

    fn contains_key(&self, key: &str) -> bool {
        self.buckets.contains_key(key)
    }

    fn evict_lru_except(&mut self, protected: &str) -> EvictedOrigins {
        let mut evicted = Vec::new();
        while self.buckets.len() > self.max_origins || self.total_bytes > self.max_total_bytes {
            let victim = self
                .buckets
                .iter()
                .filter(|(k, _)| k.as_str() != protected)
                .min_by_key(|(k, b)| (b.last_used, k.as_str()))
                .map(|(k, _)| k.clone());
            let Some(victim_key) = victim else {
                break;
            };
            if let Some(removed) = self.buckets.remove(&victim_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                evicted.push((victim_key, removed.entries));
            }
        }
        evicted
    }

    fn insert_loaded(&mut self, key: String, entries: HashMap<String, String>) -> EvictedOrigins {
        let tick = self.next_tick();
        let bytes = bucket_bytes(&entries);
        if let Some(prev) = self.buckets.insert(
            key.clone(),
            StorageBucket {
                entries,
                bytes,
                last_used: tick,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.evict_lru_except(&key)
    }

    fn merge_loaded(
        &mut self,
        key: String,
        entries: HashMap<String, String>,
        overwrite_existing: bool,
    ) -> EvictedOrigins {
        let tick = self.next_tick();
        let bucket = self
            .buckets
            .entry(key.clone())
            .or_insert_with(|| StorageBucket {
                entries: HashMap::new(),
                bytes: 0,
                last_used: tick,
            });
        let old_bytes = bucket.bytes;
        for (k, v) in entries {
            if overwrite_existing {
                bucket.entries.insert(k, v);
            } else {
                bucket.entries.entry(k).or_insert(v);
            }
        }
        bucket.bytes = bucket_bytes(&bucket.entries);
        bucket.last_used = tick;
        self.total_bytes = self
            .total_bytes
            .saturating_sub(old_bytes)
            .saturating_add(bucket.bytes);
        self.evict_lru_except(&key)
    }

    fn apply_write(&mut self, key: &str, write: &serde_json::Value) -> (bool, EvictedOrigins) {
        let tick = self.next_tick();
        if let Some(bucket) = self.buckets.get_mut(key) {
            if !apply_storage_write(&mut bucket.entries, write) {
                return (false, Vec::new());
            }
            let old_bytes = bucket.bytes;
            bucket.bytes = bucket_bytes(&bucket.entries);
            bucket.last_used = tick;
            self.total_bytes = self
                .total_bytes
                .saturating_sub(old_bytes)
                .saturating_add(bucket.bytes);
            let evicted = self.evict_lru_except(key);
            return (true, evicted);
        }
        let mut fresh = HashMap::new();
        if !apply_storage_write(&mut fresh, write) {
            return (false, Vec::new());
        }
        let bytes = bucket_bytes(&fresh);
        self.buckets.insert(
            key.to_string(),
            StorageBucket {
                entries: fresh,
                bytes,
                last_used: tick,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        let evicted = self.evict_lru_except(key);
        (true, evicted)
    }

    fn retain_keys<F>(&mut self, mut keep: F)
    where
        F: FnMut(&str) -> bool,
    {
        self.buckets.retain(|k, b| {
            if keep(k) {
                true
            } else {
                self.total_bytes = self.total_bytes.saturating_sub(b.bytes);
                false
            }
        });
    }

    fn compact_repack(&mut self) {
        if self.buckets.is_empty() {
            if self.buckets.capacity() > 0 {
                self.buckets = HashMap::new();
            }
            self.total_bytes = 0;
            return;
        }
        let non_empty = self
            .buckets
            .values()
            .filter(|b| !b.entries.is_empty())
            .count();
        if non_empty == 0 {
            self.buckets = HashMap::new();
            self.total_bytes = 0;
            return;
        }
        let mut fresh = HashMap::with_capacity(non_empty);
        let mut total = 0usize;
        for (origin, bucket) in self.buckets.drain() {
            if bucket.entries.is_empty() {
                continue;
            }
            let mut entries = HashMap::with_capacity(bucket.entries.len());
            for (k, v) in bucket.entries {
                entries.insert(String::from(k.as_str()), String::from(v.as_str()));
            }
            let bytes = bucket_bytes(&entries);
            total = total.saturating_add(bytes);
            fresh.insert(
                String::from(origin.as_str()),
                StorageBucket {
                    entries,
                    bytes,
                    last_used: bucket.last_used,
                },
            );
        }
        self.buckets = fresh;
        self.total_bytes = total;
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.buckets.clear();
        self.total_bytes = 0;
        self.tick = 0;
    }
}

pub(super) static LOCAL_STORAGE: std::sync::LazyLock<std::sync::Mutex<OriginStorageCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(OriginStorageCache::new()));
static LOCAL_STORAGE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn bump_local_storage_epoch() -> u64 {
    LOCAL_STORAGE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}
pub(super) static LOCAL_STORAGE_LOADED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));
pub(super) static IDB_STORAGE: std::sync::LazyLock<std::sync::Mutex<OriginStorageCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(OriginStorageCache::new()));
pub(super) static IDB_STORAGE_LOADED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

const LEGACY_IDB_PREFIX: &str = "__diting_idb__";

fn origin_bucket_file(subdir: &str, origin: &str) -> Option<std::path::PathBuf> {
    if diting_env::env_knobs::ephemeral() {
        return None;
    }
    let dir =
        diting_env::env_knobs::storage_data_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    const MAX_PREFIX_LEN: usize = 120;
    let mut sanitized = String::with_capacity(origin.len().min(MAX_PREFIX_LEN));
    for c in origin.chars() {
        if sanitized.len() >= MAX_PREFIX_LEN {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
            sanitized.push(c);
        } else {
            sanitized.push('_');
        }
    }
    // FNV-1a suffix: sanitized names collide ("a:b" vs "a_b"); the hash does not.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in origin.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Some(
        dir.join(subdir)
            .join(format!("{sanitized}-{:016x}.json", hash)),
    )
}

pub(super) fn storage_file(origin: &str) -> Option<std::path::PathBuf> {
    origin_bucket_file("localStorage", origin)
}

fn idb_storage_file(origin: &str) -> Option<std::path::PathBuf> {
    origin_bucket_file("indexedDB", origin)
}

/// Hard Rust-side byte cap per origin bucket (above Web Storage's 5 MiB JS
/// quota to leave headroom for IndexedDB metadata while blocking multi-GB
/// RAM/disk OOM bombs through direct `_OPS.op_storage_write` calls).
const MAX_ORIGIN_STORAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STORAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// Schemeful site (`scheme://registrable-domain`) for an HTTP(S) (or
/// `blob:http(s)://...`) URL or origin string.
fn schemeful_site(origin: &str) -> Option<String> {
    let u = url::Url::parse(origin).ok()?;
    let u = if u.scheme() == "blob" {
        url::Url::parse(&u.origin().ascii_serialization()).ok()?
    } else {
        u
    };
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = u.host_str()?;
    let reg = diting_net::registrable_domain(host);
    if reg.is_empty() {
        return None;
    }
    Some(format!("{}://{reg}", u.scheme()))
}

/// Verify that `raw` is a canonical serialized `http(s)://host[:port]` origin
/// with no path, query, fragment, or userinfo so callers cannot mint arbitrary
/// per-path storage buckets (`https://evil.com/1`, `/2`, ...).
fn is_canonical_http_origin(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else {
        return false;
    };
    matches!(u.scheme(), "http" | "https") && u.origin().ascii_serialization() == raw
}

/// Authoritative same-site / partition-scoped gate for `_OPS.op_storage_*` and
/// `_OPS.op_idb_*` so untrusted page JS on `https://evil.example/` cannot read
/// or overwrite another origin's persistent `localStorage` / `IndexedDB` by
/// passing a spoofed `origin` string, nor mint unbounded path-varied buckets.
fn storage_key_allowed_for_doc(doc_url: &str, requested: &str) -> bool {
    if requested.is_empty()
        || requested == "null"
        || requested.len() > 512
        || requested.bytes().any(|b| b <= 0x1F || b == 0x7F)
    {
        return false;
    }
    let Some(doc_site) = schemeful_site(doc_url) else {
        return false;
    };
    if let Some((frame_origin, part_top_site)) = requested.split_once("^0") {
        // Third-party partitioned iframe key (`{frame_origin}^0{top_site}`).
        return !frame_origin.contains('^')
            && !part_top_site.contains('^')
            && is_canonical_http_origin(frame_origin)
            && is_canonical_http_origin(part_top_site)
            && part_top_site == doc_site;
    }
    if let Some(frame_origin) = requested.strip_suffix("^31") {
        // A-B-A cross-site ancestor key (`{frame_origin}^31`).
        return !frame_origin.contains('^')
            && is_canonical_http_origin(frame_origin)
            && schemeful_site(frame_origin).as_deref() == Some(doc_site.as_str());
    }
    if requested.contains('^') || !is_canonical_http_origin(requested) {
        return false;
    }
    schemeful_site(requested).as_deref() == Some(doc_site.as_str())
}

fn read_bounded_storage_file(path: &std::path::Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STORAGE_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn finalize_evicted_local(evicted: Vec<(String, HashMap<String, String>)>, drop_from_loaded: bool) {
    if evicted.is_empty() {
        return;
    }
    if drop_from_loaded {
        let mut loaded = LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (k, _) in &evicted {
            loaded.remove(k);
        }
    }
    let mut to_write = Vec::new();
    {
        let mut dirty = STORAGE_DIRTY
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (k, entries) in evicted {
            if let Some(path) = dirty.remove(&k) {
                to_write.push((path, entries));
            }
        }
    }
    if !to_write.is_empty() {
        let _io = STORAGE_FLUSH_IO
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (path, entries) in to_write {
            let payload = serde_json::to_string(&entries).unwrap_or_else(|_| "{}".to_string());
            let _ = write_storage_file(&path, &payload);
        }
    }
}

fn finalize_evicted_idb(evicted: Vec<(String, HashMap<String, String>)>, drop_from_loaded: bool) {
    if evicted.is_empty() {
        return;
    }
    if drop_from_loaded {
        let mut loaded = IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (k, _) in &evicted {
            loaded.remove(k);
        }
    }
    let mut to_write = Vec::new();
    {
        let mut dirty = IDB_DIRTY.lock().unwrap_or_else(PoisonError::into_inner);
        for (k, entries) in evicted {
            if let Some(path) = dirty.remove(&k) {
                to_write.push((path, entries));
            }
        }
    }
    if !to_write.is_empty() {
        let _io = STORAGE_FLUSH_IO
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (path, entries) in to_write {
            let payload = serde_json::to_string(&entries).unwrap_or_else(|_| "{}".to_string());
            let _ = write_storage_file(&path, &payload);
        }
    }
}

pub(super) fn storage_load_locked(origin: &str) {
    let (evicted_local, evicted_idb) = {
        let mut loaded = LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if loaded.len() >= MAX_STORAGE_LOADED && !loaded.contains(origin) {
            let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            loaded.retain(|k| map.contains_key(k));
        }
        if !loaded.insert(origin.to_string()) {
            return;
        }
        let Some(path) = storage_file(origin) else {
            return;
        };
        let Some(raw) = read_bounded_storage_file(&path) else {
            return;
        };
        let Ok(mut entries) = serde_json::from_str::<HashMap<String, String>>(&raw) else {
            return;
        };
        let mut migrated_idb = HashMap::new();
        entries.retain(|k, v| {
            if let Some(db_name) = k.strip_prefix(LEGACY_IDB_PREFIX) {
                migrated_idb.insert(db_name.to_string(), v.clone());
                false
            } else {
                true
            }
        });
        let evicted_local = LOCAL_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert_loaded(origin.to_string(), entries);
        for (k, _) in &evicted_local {
            loaded.remove(k);
        }
        let evicted_idb = if !migrated_idb.is_empty() {
            IDB_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .merge_loaded(origin.to_string(), migrated_idb, false)
        } else {
            Vec::new()
        };
        (evicted_local, evicted_idb)
    };
    finalize_evicted_local(evicted_local, false);
    finalize_evicted_idb(evicted_idb, true);
}

fn idb_load_locked(origin: &str) {
    storage_load_locked(origin);
    let evicted_idb = {
        let mut loaded = IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if loaded.len() >= MAX_STORAGE_LOADED && !loaded.contains(origin) {
            let map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            loaded.retain(|k| map.contains_key(k));
        }
        if !loaded.insert(origin.to_string()) {
            return;
        }
        let Some(path) = idb_storage_file(origin) else {
            return;
        };
        let Some(raw) = read_bounded_storage_file(&path) else {
            return;
        };
        let Ok(entries) = serde_json::from_str::<HashMap<String, String>>(&raw) else {
            return;
        };
        let evicted = IDB_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .merge_loaded(origin.to_string(), entries, true);
        for (k, _) in &evicted {
            loaded.remove(k);
        }
        evicted
    };
    finalize_evicted_idb(evicted_idb, false);
}

#[diting_op]
pub(super) fn op_storage_epoch() -> f64 {
    LOCAL_STORAGE_EPOCH.load(std::sync::atomic::Ordering::Acquire) as f64
}

#[diting_op]
#[string]
pub(super) fn op_storage_read(state: &OpState, #[string] origin: &str) -> String {
    let (doc_url, partition) = {
        let shared = state.borrow::<SharedState>();
        let gs = shared.borrow();
        (gs.document.url(), gs.storage_partition.clone())
    };
    if !storage_key_allowed_for_doc(&doc_url, origin) {
        return "{}".to_string();
    }
    let key = match partition {
        Some(part) => format!("{part}::{origin}"),
        None => {
            storage_load_locked(origin);
            origin.to_string()
        }
    };
    let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let entries = map.get_touch(&key);
    serde_json::to_string(&entries.unwrap_or(&HashMap::new())).unwrap_or_else(|_| "{}".to_string())
}

fn bucket_bytes(entries: &HashMap<String, String>) -> usize {
    entries.iter().fold(0usize, |acc, (k, v)| {
        acc.saturating_add(k.len()).saturating_add(v.len())
    })
}

fn apply_storage_write(entries: &mut HashMap<String, String>, write: &serde_json::Value) -> bool {
    if let Some(op) = write.get("__diting_op").and_then(|v| v.as_str()) {
        match op {
            "set" => {
                let Some(key) = write.get("key").and_then(|v| v.as_str()) else {
                    return false;
                };
                let Some(value) = write.get("value").and_then(|v| v.as_str()) else {
                    return false;
                };
                let prev_bytes = entries
                    .get(key)
                    .map(|old| key.len().saturating_add(old.len()))
                    .unwrap_or(0);
                let new_bytes = key.len().saturating_add(value.len());
                let projected = bucket_bytes(entries)
                    .saturating_sub(prev_bytes)
                    .saturating_add(new_bytes);
                if projected > MAX_ORIGIN_STORAGE_BYTES {
                    return false;
                }
                entries.insert(key.to_string(), value.to_string());
            }
            "remove" => {
                let Some(key) = write.get("key").and_then(|v| v.as_str()) else {
                    return false;
                };
                entries.remove(key);
            }
            "clear" => entries.clear(),
            _ => return false,
        }
        return true;
    }
    // Pre-delta callers passed the realm's whole object. Keep that shape as a
    // fallback for a stale injected bundle; current platform code always uses
    // the mutation arm above.
    match serde_json::from_value::<HashMap<String, String>>(write.clone()) {
        Ok(snapshot) => {
            if bucket_bytes(&snapshot) > MAX_ORIGIN_STORAGE_BYTES {
                return false;
            }
            *entries = snapshot;
            true
        }
        Err(_) => false,
    }
}

const MAX_STORAGE_WRITE_JSON_BYTES: usize = MAX_ORIGIN_STORAGE_BYTES * 2;

#[diting_op]
pub(super) fn op_storage_write(
    state: &OpState,
    #[string] origin: &str,
    #[string] json: &str,
) -> f64 {
    if json.len() > MAX_STORAGE_WRITE_JSON_BYTES {
        return 0.0;
    }
    let (doc_url, partition) = {
        let shared = state.borrow::<SharedState>();
        let gs = shared.borrow();
        (gs.document.url(), gs.storage_partition.clone())
    };
    if !storage_key_allowed_for_doc(&doc_url, origin) {
        return 0.0;
    }
    let Ok(write) = serde_json::from_str::<serde_json::Value>(json) else {
        return 0.0;
    };
    let partitioned = partition.is_some();
    let key = match partition {
        Some(part) => format!("{part}::{origin}"),
        None => {
            // Load-first: a write for a never-read origin must not be clobbered by
            // the on-disk copy when the reader side initializes later.
            storage_load_locked(origin);
            origin.to_string()
        }
    };
    let storage_path = if partitioned {
        None
    } else {
        storage_file(origin)
    };
    let (next_epoch, evicted) = {
        let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let (ok, evicted) = map.apply_write(&key, &write);
        if !ok {
            return 0.0;
        }
        (bump_local_storage_epoch(), evicted)
    };
    finalize_evicted_local(evicted, true);
    // Disk is the flusher's job: a setItem storm used to serialize the whole
    // origin and tmp+rename it on THIS thread, under the process-wide map
    // lock, once per call. Marked after the mutation so the next flush pass
    // serializes a map that already holds it.
    if let Some(path) = storage_path {
        mark_storage_dirty(&key, path);
    }
    next_epoch as f64
}

#[diting_op]
#[string]
pub(super) fn op_idb_read(state: &OpState, #[string] origin: &str) -> String {
    let (doc_url, partition) = {
        let shared = state.borrow::<SharedState>();
        let gs = shared.borrow();
        (gs.document.url(), gs.storage_partition.clone())
    };
    if !storage_key_allowed_for_doc(&doc_url, origin) {
        return "{}".to_string();
    }
    let key = match partition {
        Some(part) => format!("{part}::{origin}"),
        None => {
            idb_load_locked(origin);
            origin.to_string()
        }
    };
    let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let entries = map.get_touch(&key);
    serde_json::to_string(&entries.unwrap_or(&HashMap::new())).unwrap_or_else(|_| "{}".to_string())
}

#[diting_op]
pub(super) fn op_idb_write(state: &OpState, #[string] origin: &str, #[string] json: &str) {
    if json.len() > MAX_STORAGE_WRITE_JSON_BYTES {
        return;
    }
    let (doc_url, partition) = {
        let shared = state.borrow::<SharedState>();
        let gs = shared.borrow();
        (gs.document.url(), gs.storage_partition.clone())
    };
    if !storage_key_allowed_for_doc(&doc_url, origin) {
        return;
    }
    let Ok(write) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    let partitioned = partition.is_some();
    let key = match partition {
        Some(part) => format!("{part}::{origin}"),
        None => {
            idb_load_locked(origin);
            origin.to_string()
        }
    };
    let storage_path = if partitioned {
        None
    } else {
        idb_storage_file(origin)
    };
    let evicted = {
        let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let (ok, evicted) = map.apply_write(&key, &write);
        if !ok {
            return;
        }
        evicted
    };
    finalize_evicted_idb(evicted, true);
    if let Some(path) = storage_path {
        mark_idb_dirty(&key, path);
    }
}

/// Origins whose in-memory map is ahead of disk → the file to write.
/// The path is captured at mutation time (the storage dir is env-derived).
static STORAGE_DIRTY: std::sync::LazyLock<(
    std::sync::Mutex<HashMap<String, std::path::PathBuf>>,
    std::sync::Condvar,
)> = std::sync::LazyLock::new(|| {
    (
        std::sync::Mutex::new(HashMap::new()),
        std::sync::Condvar::new(),
    )
});
/// Serializes whole flush passes (the background thread vs
/// [`flush_local_storage_now`]). Taking the dirty set and serializing both
/// happen inside it, so a later pass always writes a newer-or-equal payload
/// — the ordering the old hold-the-map-lock-through-rename gave, without
/// holding the map lock across file IO.
static STORAGE_FLUSH_IO: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Debounce window: writes landing inside it coalesce into one file swap.
const STORAGE_FLUSH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);

static IDB_DIRTY: std::sync::LazyLock<std::sync::Mutex<HashMap<String, std::path::PathBuf>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn ensure_storage_flusher() {
    static FLUSHER: std::sync::Once = std::sync::Once::new();
    FLUSHER.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("localstorage-flush".to_string())
            .spawn(|| loop {
                let (lock, cvar) = &*STORAGE_DIRTY;
                let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                let guard = cvar
                    .wait_while(guard, |dirty| {
                        dirty.is_empty()
                            && IDB_DIRTY
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .is_empty()
                    })
                    .unwrap_or_else(PoisonError::into_inner);
                drop(guard);
                std::thread::sleep(STORAGE_FLUSH_DEBOUNCE);
                flush_local_storage_now();
            });
        if let Err(e) = spawned {
            tracing::warn!("localStorage persist: flusher thread spawn failed: {}", e);
        }
    });
}

fn mark_storage_dirty(origin: &str, path: std::path::PathBuf) {
    ensure_storage_flusher();
    let (lock, cvar) = &*STORAGE_DIRTY;
    lock.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(origin.to_string(), path);
    cvar.notify_one();
}

fn mark_idb_dirty(origin: &str, path: std::path::PathBuf) {
    ensure_storage_flusher();
    let (lock, cvar) = &*STORAGE_DIRTY;
    let _wake_guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    IDB_DIRTY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(origin.to_string(), path);
    cvar.notify_one();
}

/// Synchronously write every dirty localStorage and IndexedDB origin to disk.
/// The background flusher calls this after its debounce; shutdown paths (and
/// tests that read the file right after a setItem) call it directly.
pub fn flush_local_storage_now() {
    let io_guard = STORAGE_FLUSH_IO
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let _ = flush_local_storage_with_io_lock(&io_guard);
}

fn flush_local_storage_with_io_lock(
    _io: &std::sync::MutexGuard<'_, ()>,
) -> (HashSet<String>, HashSet<String>) {
    let dirty = std::mem::take(
        &mut *STORAGE_DIRTY
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let idb_dirty = std::mem::take(&mut *IDB_DIRTY.lock().unwrap_or_else(PoisonError::into_inner));
    let mut failed_local = HashSet::new();
    let mut failed_idb = HashSet::new();
    for (origin, path) in dirty {
        // Short lock: serialize this origin only. A missing entry (the map
        // was reset) is skipped — writing "{}" would wipe the disk copy.
        let payload = {
            let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(&origin) {
                Some(entries) => {
                    serde_json::to_string(entries).unwrap_or_else(|_| "{}".to_string())
                }
                None => continue,
            }
        };
        if !write_storage_file(&path, &payload) {
            failed_local.insert(origin);
        }
    }
    for (origin, path) in idb_dirty {
        let payload = {
            let map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(&origin) {
                Some(entries) => {
                    serde_json::to_string(entries).unwrap_or_else(|_| "{}".to_string())
                }
                None => continue,
            }
        };
        if !write_storage_file(&path, &payload) {
            failed_idb.insert(origin);
        }
    }
    (failed_local, failed_idb)
}

/// Flush all dirty `LOCAL_STORAGE` / `IDB_STORAGE` entries to disk, then evict
/// clean disk-backed origins from the in-memory caches so zero-session
/// processes do not retain megabytes of idle origin JSON in RAM. Subsequent
/// sessions reload lazily from disk on first access.
///
/// Under `DITING_EPHEMERAL=1` (in-memory only, no disk backing), non-empty
/// entries are preserved so cross-session ephemeral storage is not lost, but
/// empty buckets are dropped and surviving keys/values are compacted/repacked
/// onto the calling thread's allocator heap so closed worker threads do not
/// leave abandoned allocator pages pinned behind storage maps. Partitioned
/// (`{part}::{origin}`) entries and origins marked dirty concurrently (or
/// whose disk write failed) are also preserved and compacted.
pub(crate) fn flush_and_evict_idle_storage() {
    if diting_env::env_knobs::ephemeral() {
        LOCAL_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .compact_repack();
        {
            let mut loaded = LOCAL_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            loaded.clear();
            loaded.shrink_to_fit();
        }
        IDB_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .compact_repack();
        {
            let mut loaded = IDB_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            loaded.clear();
            loaded.shrink_to_fit();
        }
        return;
    }
    let io_guard = STORAGE_FLUSH_IO
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let (failed_local, failed_idb) = flush_local_storage_with_io_lock(&io_guard);
    // Lock order: STORAGE_FLUSH_IO -> *_LOADED -> *_STORAGE -> *_DIRTY
    // (matches `storage_load_locked`'s LOADED -> STORAGE order).
    {
        let mut loaded = LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let dirty = STORAGE_DIRTY
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map.retain_keys(|k| k.contains("::") || dirty.contains_key(k) || failed_local.contains(k));
        map.compact_repack();
        loaded.retain(|k| dirty.contains_key(k) || failed_local.contains(k));
        loaded.shrink_to_fit();
    }
    {
        let mut loaded = IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let dirty = IDB_DIRTY.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain_keys(|k| k.contains("::") || dirty.contains_key(k) || failed_idb.contains(k));
        map.compact_repack();
        loaded.retain(|k| dirty.contains_key(k) || failed_idb.contains(k));
        loaded.shrink_to_fit();
    }
    drop(io_guard);
}

fn write_storage_file(path: &std::path::Path, payload: &str) -> bool {
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            // An unwritable store must be loud (obscura#855 item 1 shape):
            // silently returning here loses every subsequent localStorage
            // write with zero diagnostics.
            tracing::warn!(
                "localStorage persist: create_dir_all({}) failed: {}",
                parent.display(),
                e
            );
            return false;
        }
    }
    // tmp + rename so a mid-write kill never leaves a truncated store;
    // 0600 to match the cookie store — this file carries login tokens too
    // (the xinzao-class session shape).
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    let write_ok = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(payload.as_bytes()))
            .is_ok()
    };
    // Windows has no mode bits; the file lives in the per-user app-data
    // directory (config::app_data_dir), whose ACLs already scope it to the
    // user.
    #[cfg(not(unix))]
    let write_ok = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(payload.as_bytes()))
        .is_ok();
    if write_ok {
        if let Err(e) = std::fs::rename(&tmp, path) {
            tracing::warn!(
                "localStorage persist: rename to {} failed: {}",
                path.display(),
                e
            );
            false
        } else {
            true
        }
    } else {
        tracing::warn!("localStorage persist: write to {} failed", tmp.display());
        false
    }
}

/// Drop every in-memory localStorage entry whose key begins with `prefix`
/// (called when a CDP BrowserContext is disposed or a CDP socket closes).
pub fn clear_storage_partition(prefix: &str) {
    LOCAL_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain_keys(|k| !k.starts_with(prefix));
    bump_local_storage_epoch();
    IDB_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain_keys(|k| !k.starts_with(prefix));
}

#[cfg(test)]
pub(crate) fn reset_local_storage_for_tests() {
    LOCAL_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    bump_local_storage_epoch();
    LOCAL_STORAGE_LOADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    STORAGE_DIRTY
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    IDB_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    IDB_STORAGE_LOADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    IDB_DIRTY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

#[cfg(test)]
mod tests {
    use super::apply_storage_write;
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn storage_delta_set_preserves_keys_written_by_other_realms() {
        let mut entries = HashMap::from([("other".to_string(), "kept".to_string())]);
        assert!(apply_storage_write(
            &mut entries,
            &json!({"__diting_op": "set", "key": "token", "value": "abc"})
        ));
        assert_eq!(
            entries,
            HashMap::from([
                ("other".to_string(), "kept".to_string()),
                ("token".to_string(), "abc".to_string())
            ])
        );
    }

    #[test]
    fn storage_delta_remove_and_clear_do_not_resurrect_unrelated_keys() {
        let mut entries = HashMap::from([
            ("token".to_string(), "abc".to_string()),
            ("other".to_string(), "kept".to_string()),
        ]);
        assert!(apply_storage_write(
            &mut entries,
            &json!({"__diting_op": "remove", "key": "token"})
        ));
        assert_eq!(
            entries,
            HashMap::from([("other".to_string(), "kept".to_string())])
        );
        assert!(apply_storage_write(
            &mut entries,
            &json!({"__diting_op": "clear"})
        ));
        assert!(entries.is_empty());
    }

    #[test]
    fn storage_legacy_snapshot_still_replaces_and_malformed_delta_is_ignored() {
        let mut entries = HashMap::from([("old".to_string(), "gone".to_string())]);
        assert!(apply_storage_write(
            &mut entries,
            &json!({"fresh": "value"})
        ));
        assert_eq!(
            entries,
            HashMap::from([("fresh".to_string(), "value".to_string())])
        );
        assert!(!apply_storage_write(
            &mut entries,
            &json!({"__diting_op": "set", "key": "missing-value"})
        ));
        assert_eq!(
            entries,
            HashMap::from([("fresh".to_string(), "value".to_string())])
        );
    }

    #[test]
    fn round49_storage_key_blocks_cross_site_spoofing_and_enforces_quota() {
        use super::{storage_key_allowed_for_doc, MAX_ORIGIN_STORAGE_BYTES};

        // Same-site & partitioned-under-self keys are allowed.
        assert!(storage_key_allowed_for_doc(
            "https://app.example.com/page",
            "https://app.example.com"
        ));
        assert!(storage_key_allowed_for_doc(
            "https://app.example.com/page",
            "https://sub.example.com"
        ));
        assert!(storage_key_allowed_for_doc(
            "https://app.example.com/page",
            "https://third.party^0https://example.com"
        ));
        assert!(storage_key_allowed_for_doc(
            "https://app.example.com/page",
            "https://app.example.com^31"
        ));
        assert!(storage_key_allowed_for_doc(
            "blob:https://app.example.com/550e8400-e29b-41d4-a716-446655440000",
            "https://app.example.com"
        ));

        // Cross-site unpartitioned, wrong-partition, scheme-mismatch, and opaque docs are blocked.
        assert!(!storage_key_allowed_for_doc(
            "https://evil.example/page",
            "https://bank.example"
        ));
        assert!(!storage_key_allowed_for_doc(
            "http://example.com/page",
            "https://example.com"
        ));
        assert!(!storage_key_allowed_for_doc(
            "https://evil.example/page",
            "https://bank.example^0https://other.example"
        ));
        assert!(!storage_key_allowed_for_doc(
            "data:text/html,hi",
            "https://bank.example"
        ));
        assert!(!storage_key_allowed_for_doc(
            "about:blank",
            "https://bank.example"
        ));

        // Quota rejects writes exceeding MAX_ORIGIN_STORAGE_BYTES.
        let mut entries = HashMap::new();
        let huge = "a".repeat(MAX_ORIGIN_STORAGE_BYTES + 1);
        assert!(!apply_storage_write(
            &mut entries,
            &json!({"__diting_op": "set", "key": "k", "value": huge})
        ));
        assert!(entries.is_empty());

        // Non-canonical path/query bucket minting must be rejected.
        assert!(!storage_key_allowed_for_doc(
            "https://evil.example/page",
            "https://evil.example/bucket1"
        ));
        assert!(!storage_key_allowed_for_doc(
            "https://evil.example/page",
            "https://evil.example?b=1"
        ));
        // Multi-tenant PSL suffix must not collapse to the bare public suffix.
        assert!(!storage_key_allowed_for_doc(
            "https://tenant-a.vercel.app/page",
            "https://victim.example^0https://vercel.app"
        ));
    }

    #[test]
    fn origin_storage_cache_caps_origins_with_lru_and_protects_active_origin() {
        use super::{OriginStorageCache, MAX_ORIGIN_STORAGE_BYTES, MAX_STORAGE_ORIGINS};

        let mut cache = OriginStorageCache::with_limits(4, 1024 * 1024);
        for i in 0..4 {
            let origin = format!("https://o{i}.example");
            let (ok, evicted) = cache.apply_write(
                &origin,
                &json!({"__diting_op": "set", "key": "k", "value": format!("v{i}")}),
            );
            assert!(ok);
            assert!(evicted.is_empty());
        }
        // Touch o0 so it stays hotter than o1.
        assert_eq!(
            cache.get_touch("https://o0.example").unwrap().get("k"),
            Some(&"v0".to_string())
        );
        // Writing a 5th origin must evict o1 (LRU), preserving o0 (recently read) and o4 (active write).
        let (ok, evicted) = cache.apply_write(
            "https://o4.example",
            &json!({"__diting_op": "set", "key": "k", "value": "v4"}),
        );
        assert!(ok);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].0, "https://o1.example");
        assert!(cache.contains_key("https://o0.example"));
        assert!(!cache.contains_key("https://o1.example"));
        assert!(cache.contains_key("https://o4.example"));
        assert_eq!(cache.buckets.len(), 4);

        // Failed oversized write must not insert or evict existing origins.
        let huge = "x".repeat(MAX_ORIGIN_STORAGE_BYTES + 1);
        let (ok, evicted) = cache.apply_write(
            "https://o5.example",
            &json!({"__diting_op": "set", "key": "k", "value": huge}),
        );
        assert!(!ok);
        assert!(evicted.is_empty());
        assert_eq!(cache.buckets.len(), 4);

        // Default cache caps total distinct origins at MAX_STORAGE_ORIGINS (64).
        let mut default_cache = OriginStorageCache::new();
        for i in 0..(MAX_STORAGE_ORIGINS + 16) {
            let origin = format!("https://site-{i}.example");
            let (ok, _) = default_cache.apply_write(
                &origin,
                &json!({"__diting_op": "set", "key": "k", "value": "v"}),
            );
            assert!(ok);
            assert!(default_cache.buckets.len() <= MAX_STORAGE_ORIGINS);
            assert!(default_cache.contains_key(&origin));
        }
        assert_eq!(default_cache.buckets.len(), MAX_STORAGE_ORIGINS);

        // Total-byte cap evicts LRU origins while never evicting the active write origin.
        let mut byte_cache = OriginStorageCache::with_limits(64, 100);
        let (ok, _) = byte_cache.apply_write(
            "https://a.example",
            &json!({"__diting_op": "set", "key": "k", "value": "a".repeat(60)}),
        );
        assert!(ok);
        let (ok, evicted) = byte_cache.apply_write(
            "https://b.example",
            &json!({"__diting_op": "set", "key": "k", "value": "b".repeat(60)}),
        );
        assert!(ok);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].0, "https://a.example");
        assert!(byte_cache.contains_key("https://b.example"));
        assert!(byte_cache.total_bytes <= 100);
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn store_image_bytes_enforces_total_byte_and_entry_caps() {
        use super::{store_image_bytes_with_limits, JsState};

        let mut gs = JsState::new();
        let cap_bytes = 1024 * 1024;
        for i in 0..4 {
            store_image_bytes_with_limits(
                &mut gs,
                format!("https://cdn.example/img{i}.png"),
                vec![i as u8; 400 * 1024],
                64,
                cap_bytes,
            );
            let total: usize = gs.image_bytes.borrow().values().map(|v| v.len()).sum();
            assert!(
                total <= cap_bytes,
                "image_bytes total {total} exceeded cap {cap_bytes}"
            );
        }
        {
            let map = gs.image_bytes.borrow();
            assert!(!map.contains_key("https://cdn.example/img0.png"));
            assert!(!map.contains_key("https://cdn.example/img1.png"));
            assert!(map.contains_key("https://cdn.example/img2.png"));
            assert!(map.contains_key("https://cdn.example/img3.png"));
        }

        // Single image > total byte cap is skipped without evicting live images.
        store_image_bytes_with_limits(
            &mut gs,
            "https://cdn.example/giant.png".to_string(),
            vec![0xFF; cap_bytes + 1],
            64,
            cap_bytes,
        );
        {
            let map = gs.image_bytes.borrow();
            assert!(!map.contains_key("https://cdn.example/giant.png"));
            assert!(map.contains_key("https://cdn.example/img2.png"));
            assert!(map.contains_key("https://cdn.example/img3.png"));
        }

        // Entry-count cap still evicts FIFO for small images.
        let mut gs_small = JsState::new();
        for i in 0..5 {
            store_image_bytes_with_limits(
                &mut gs_small,
                format!("https://cdn.example/s{i}.png"),
                vec![1u8; 64],
                3,
                cap_bytes,
            );
        }
        assert_eq!(gs_small.image_bytes.borrow().len(), 3);
        assert!(!gs_small
            .image_bytes
            .borrow()
            .contains_key("https://cdn.example/s0.png"));
        assert!(gs_small
            .image_bytes
            .borrow()
            .contains_key("https://cdn.example/s4.png"));
    }

    #[test]
    fn flush_and_evict_idle_storage_persists_disk_backed_and_preserves_ephemeral_and_partitions() {
        use super::{
            clear_storage_partition, flush_and_evict_idle_storage, idb_load_locked,
            idb_storage_file, mark_idb_dirty, mark_storage_dirty, storage_file,
            storage_load_locked, IDB_STORAGE, IDB_STORAGE_LOADED, LOCAL_STORAGE,
            LOCAL_STORAGE_LOADED,
        };
        use std::sync::PoisonError;

        struct EnvGuard {
            prev_dir: Option<std::ffi::OsString>,
            prev_eph: Option<std::ffi::OsString>,
            temp_dir: std::path::PathBuf,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.prev_dir {
                    Some(v) => std::env::set_var("DITING_STORAGE_DIR", v),
                    None => std::env::remove_var("DITING_STORAGE_DIR"),
                }
                match &self.prev_eph {
                    Some(v) => std::env::set_var("DITING_EPHEMERAL", v),
                    None => std::env::remove_var("DITING_EPHEMERAL"),
                }
                let _ = std::fs::remove_dir_all(&self.temp_dir);
            }
        }

        let _ephemeral = diting_env::env_knobs::EPHEMERAL_ENV_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let temp_dir =
            std::env::temp_dir().join(format!("diting-idle-storage-evict-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let _guard = EnvGuard {
            prev_dir: std::env::var_os("DITING_STORAGE_DIR"),
            prev_eph: std::env::var_os("DITING_EPHEMERAL"),
            temp_dir: temp_dir.clone(),
        };
        std::env::remove_var("DITING_EPHEMERAL");
        std::env::set_var("DITING_STORAGE_DIR", &temp_dir);

        let origin = "https://idle-evict-disk.example";
        let part_key = "cdp:ctx:test::https://idle-evict-disk.example";
        let ls_path = storage_file(origin).expect("disk-backed localStorage path");
        let idb_path = idb_storage_file(origin).expect("disk-backed idb path");

        {
            let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = map.apply_write(
                origin,
                &json!({"__diting_op": "set", "key": "tok", "value": "persisted"}),
            );
            let _ = map.apply_write(
                part_key,
                &json!({"__diting_op": "set", "key": "incog", "value": "kept"}),
            );
        }
        LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(origin.to_string());
        mark_storage_dirty(origin, ls_path.clone());

        {
            let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = map.apply_write(
                origin,
                &json!({"__diting_op": "set", "key": "db1", "value": "v1"}),
            );
        }
        IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(origin.to_string());
        mark_idb_dirty(origin, idb_path.clone());

        // Disk-backed flush + evict writes dirty origins to disk, drops them from
        // RAM + *_LOADED, and preserves partitioned incognito entries.
        flush_and_evict_idle_storage();

        assert!(std::fs::read_to_string(&ls_path)
            .expect("flushed localStorage file")
            .contains("\"tok\":\"persisted\""));
        assert!(std::fs::read_to_string(&idb_path)
            .expect("flushed idb file")
            .contains("\"db1\":\"v1\""));
        {
            let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(!map.contains_key(origin), "idle disk-backed origin evicted");
            assert!(
                map.contains_key(part_key),
                "partitioned entry must survive idle flush"
            );
        }
        assert!(!LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(origin));
        assert!(!IDB_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(origin));
        assert!(!IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(origin));

        // Subsequent access lazily reloads both from disk.
        storage_load_locked(origin);
        idb_load_locked(origin);
        assert_eq!(
            LOCAL_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(origin)
                .and_then(|m| m.get("tok"))
                .map(String::as_str),
            Some("persisted")
        );
        assert_eq!(
            IDB_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(origin)
                .and_then(|m| m.get("db1"))
                .map(String::as_str),
            Some("v1")
        );

        // Under DITING_EPHEMERAL=1 (no disk backing), idle flush must not discard
        // non-empty in-memory storage, while dropping empty buckets and clearing
        // disk-probe sets.
        std::env::set_var("DITING_EPHEMERAL", "1");
        let eph_origin = "https://idle-evict-ephemeral.example";
        let empty_eph_origin = "https://idle-evict-ephemeral-empty.example";
        {
            let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = map.apply_write(
                eph_origin,
                &json!({"__diting_op": "set", "key": "mem", "value": "stay"}),
            );
            let _ = map.apply_write(
                empty_eph_origin,
                &json!({"__diting_op": "set", "key": "tmp", "value": "gone"}),
            );
            let _ = map.apply_write(empty_eph_origin, &json!({"__diting_op": "clear"}));
        }
        LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(eph_origin.to_string());
        flush_and_evict_idle_storage();
        {
            let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(
                map.get(eph_origin)
                    .and_then(|m| m.get("mem"))
                    .map(String::as_str),
                Some("stay"),
                "ephemeral in-memory storage must not be evicted"
            );
            assert!(
                !map.contains_key(empty_eph_origin),
                "empty ephemeral bucket must be dropped on idle compact"
            );
        }
        assert!(
            LOCAL_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty(),
            "ephemeral idle flush should clear *_LOADED"
        );

        clear_storage_partition("cdp:ctx:test::");
        LOCAL_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain_keys(|k| k != origin && k != eph_origin);
        LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(origin);
        IDB_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain_keys(|k| k != origin);
        IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(origin);
    }
}
